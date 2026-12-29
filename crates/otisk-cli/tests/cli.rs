//! Integration tests for the `otisk` CLI binary.
//!
//! These tests shell out the compiled `otisk` binary via `assert_cmd` and
//! poke at its three observables: exit code, stdout, and the file the
//! binary writes to `--out`. They are integration tests in the cargo
//! sense (separate test crate under `tests/`) so the binary is rebuilt
//! and located by `assert_cmd::Command::cargo_bin("otisk")` automatically.
//!
//! ## Exit code contract (see `src/main.rs`)
//!
//! * `0` — render succeeded, PDF written.
//! * `1` — engine returned a `RenderError`.
//! * `2` — CLI / I/O error (missing input file, unreadable file, failed to
//!   write the output PDF, clap parse failure).
//!
//! ## Note on `RenderError::Parse`
//!
//! Phase 1's HTML and CSS parsers (html5ever, cssparser) are deliberately
//! permissive — they never surface a hard error to the pipeline (see
//! `crates/otisk/src/dom/parse.rs` and `style/css/parse.rs`). So we do
//! not have a CLI-reachable way to provoke `RenderError::Parse` in
//! Phase 1. Instead we assert the permissive behaviour explicitly
//! (garbage HTML still produces a PDF) — when Issue 26 adds strict-mode
//! parse errors, that test will flip and `expect_render_failure` will
//! gain an analog test.

use std::path::{Path, PathBuf};

use assert_cmd::Command;
use predicates::prelude::*;

/// Repo-rooted path to the named fixture file under `tests/fixtures/`.
fn fixture(name: &str) -> PathBuf {
    let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.push("tests");
    p.push("fixtures");
    p.push(name);
    p
}

/// Per-test scratch directory under the OS temp dir, isolated by test
/// name + pid so parallel test runs don't collide.
fn scratch(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("otisk-cli-test-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

/// Assert that `path` exists, is non-empty, and begins with the PDF
/// magic header. The Phase 1 pipeline emits PDF 1.7 specifically.
fn assert_valid_pdf(path: &Path) {
    let bytes = std::fs::read(path).expect("output PDF must be readable");
    assert!(!bytes.is_empty(), "output PDF must be non-empty");
    assert!(
        bytes.starts_with(b"%PDF-1.7"),
        "output must start with %PDF-1.7 header; first 16 bytes = {:?}",
        &bytes[..bytes.len().min(16)],
    );
}

#[test]
fn render_happy_path_writes_valid_pdf() {
    let out = scratch("happy").join("hello.pdf");
    Command::cargo_bin("otisk")
        .unwrap()
        .args([
            "render",
            fixture("hello.html").to_str().unwrap(),
            fixture("hello.css").to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .assert()
        .success();
    assert_valid_pdf(&out);
}

#[test]
fn render_missing_html_file_exits_2() {
    let out = scratch("missing").join("nope.pdf");
    let missing = scratch("missing").join("does-not-exist.html");
    let assert = Command::cargo_bin("otisk")
        .unwrap()
        .args([
            "render",
            missing.to_str().unwrap(),
            fixture("hello.css").to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .assert()
        .failure()
        .code(2);
    // Stderr should mention the missing file's path so the designer
    // knows what we tried.
    assert.stderr(predicate::str::contains("does-not-exist.html"));
    assert!(
        !out.exists(),
        "no PDF should be written when the input is missing"
    );
}

#[test]
fn render_unwritable_output_exits_2() {
    // Pointing --out at a path whose parent directory does not exist
    // is the simplest portable way to make `std::fs::write` fail
    // without touching filesystem permissions.
    let bad_out = PathBuf::from(format!(
        "{}/no-such-dir/out.pdf",
        scratch("unwritable").display()
    ));
    let assert = Command::cargo_bin("otisk")
        .unwrap()
        .args([
            "render",
            fixture("hello.html").to_str().unwrap(),
            fixture("hello.css").to_str().unwrap(),
            "--out",
            bad_out.to_str().unwrap(),
        ])
        .assert()
        .failure()
        .code(2);
    assert.stderr(predicate::str::contains("failed to write PDF output"));
}

#[test]
fn render_with_custom_margins_succeeds() {
    // 50 mm is double the engine default (25 mm); shifts the content
    // origin inward. We only assert exit 0 + valid PDF — pixel-level
    // verification belongs to Issue 25's visual regression infra.
    let out = scratch("margins").join("hello-50mm.pdf");
    Command::cargo_bin("otisk")
        .unwrap()
        .args([
            "render",
            fixture("hello.html").to_str().unwrap(),
            fixture("hello.css").to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
            "--margins",
            "50",
        ])
        .assert()
        .success();
    assert_valid_pdf(&out);
}

#[test]
fn render_with_locale_flag_succeeds() {
    // `--locale` is currently a stub knob (§4.6 i18n bundles land in
    // Issue 26). All we can verify in Phase 1 is that passing one
    // doesn't crash the binary and still produces a valid PDF.
    let out = scratch("locale").join("hello-cs.pdf");
    Command::cargo_bin("otisk")
        .unwrap()
        .args([
            "render",
            fixture("hello.html").to_str().unwrap(),
            fixture("hello.css").to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
            "--locale",
            "cs",
        ])
        .assert()
        .success();
    assert_valid_pdf(&out);
}

#[test]
fn render_with_garbage_html_still_succeeds() {
    // Phase 1 parsers are permissive (see module docstring at the top).
    // The CLI should not surface a parse error for arbitrary garbage —
    // we render whatever the parser produces (an empty body in this
    // case). Issue 26 will introduce strict-mode parse errors and this
    // test will need to grow a `--strict` companion.
    let dir = scratch("garbage");
    let bad_html = dir.join("bad.html");
    std::fs::write(&bad_html, "<<>>>not really html<<<").unwrap();
    let out = dir.join("bad.pdf");
    Command::cargo_bin("otisk")
        .unwrap()
        .args([
            "render",
            bad_html.to_str().unwrap(),
            fixture("hello.css").to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .assert()
        .success();
    assert_valid_pdf(&out);
}

#[test]
fn render_with_color_profile_fogra39_succeeds() {
    // The CLI can now emit a FOGRA39 PDF/X-4 (the print-ready CMYK output the
    // server and WASM preview produce) via `--color-profile`. We assert exit 0
    // + a valid PDF; colour-accuracy verification belongs to the engine's own
    // colour/preflight suites.
    let out = scratch("fogra39").join("hello-fogra39.pdf");
    Command::cargo_bin("otisk")
        .unwrap()
        .args([
            "render",
            fixture("hello.html").to_str().unwrap(),
            fixture("hello.css").to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
            "--color-profile",
            "fogra39",
        ])
        .assert()
        .success();
    assert_valid_pdf(&out);
}

#[test]
fn render_with_bad_color_profile_exits_2_with_helpful_message() {
    // A typo'd `--color-profile` is a clap parse failure (exit 2), and the
    // message must list the accepted spellings so the designer can self-correct
    // — not silently fall back to the sRGB default.
    let out = scratch("bad-profile").join("never.pdf");
    let assert = Command::cargo_bin("otisk")
        .unwrap()
        .args([
            "render",
            fixture("hello.html").to_str().unwrap(),
            fixture("hello.css").to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
            "--color-profile",
            "cmyk-ish",
        ])
        .assert()
        .failure()
        .code(2);
    // The error names the offending value and the accepted spellings.
    assert
        .stderr(predicate::str::contains("cmyk-ish"))
        .stderr(predicate::str::contains("fogra39"))
        .stderr(predicate::str::contains("swop_v2"));
    assert!(
        !out.exists(),
        "no PDF should be written when an option value is rejected"
    );
}

#[test]
fn render_with_page_orientation_and_preflight_succeeds() {
    // The remaining print options (`--page-size`, `--orientation`,
    // `--preflight`) also drive the builder. A Letter/landscape render at
    // preflight `warn` must still exit 0 with a valid PDF.
    let out = scratch("page-opts").join("hello-letter-landscape.pdf");
    Command::cargo_bin("otisk")
        .unwrap()
        .args([
            "render",
            fixture("hello.html").to_str().unwrap(),
            fixture("hello.css").to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
            "--page-size",
            "Letter",
            "--orientation",
            "landscape",
            "--preflight",
            "warn",
        ])
        .assert()
        .success();
    assert_valid_pdf(&out);
}

#[test]
fn render_with_bad_orientation_exits_2_with_helpful_message() {
    // A bad `--orientation` is likewise a clean exit-2 with the accepted names.
    let out = scratch("bad-orient").join("never.pdf");
    Command::cargo_bin("otisk")
        .unwrap()
        .args([
            "render",
            fixture("hello.html").to_str().unwrap(),
            fixture("hello.css").to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
            "--orientation",
            "sideways",
        ])
        .assert()
        .failure()
        .code(2)
        .stderr(predicate::str::contains("portrait"))
        .stderr(predicate::str::contains("landscape"));
}

#[test]
fn render_with_missing_font_dir_exits_2() {
    // `--font-dir` pointed at a nonexistent path should fail fast with
    // a clear CLI error, not silently render with the fallback font.
    let dir = scratch("font-dir");
    let out = dir.join("ignored.pdf");
    let bogus = dir.join("no-such-fonts");
    let assert = Command::cargo_bin("otisk")
        .unwrap()
        .args([
            "render",
            fixture("hello.html").to_str().unwrap(),
            fixture("hello.css").to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
            "--font-dir",
            bogus.to_str().unwrap(),
        ])
        .assert()
        .failure()
        .code(2);
    assert.stderr(predicate::str::contains("font directory does not exist"));
}

#[test]
fn issue_447_render_with_conformance_pdfa2b_succeeds_and_is_observable() {
    // Issue 447 — `--conformance` parses and drives a real render.
    // Issue 448 gave it a consumer, so the assertions are now two-sided:
    // an explicit `PDF-X4` must still be byte-identical to the default
    // (that identity is what pins the wasm_parity SHA-256 corpus), while
    // `pdfa2b` must produce a file that claims PDF/A-2b — pdfaid: schema
    // + `/S /GTS_PDFA1`, no pdfxid: residue. Asserting the *content*
    // here (not just exit 0) is what stops the flag from silently
    // regressing to a no-op.
    let dir = scratch("conformance");
    let baseline = dir.join("hello-default.pdf");
    let a2b = dir.join("hello-pdfa2b.pdf");
    let x4 = dir.join("hello-pdfx4.pdf");

    for (out, extra) in [
        (&baseline, None),
        (&a2b, Some("pdfa2b")),
        (&x4, Some("PDF-X4")), // also pins the case/separator tolerance
    ] {
        let mut args = vec![
            "render".to_owned(),
            fixture("hello.html").to_str().unwrap().to_owned(),
            fixture("hello.css").to_str().unwrap().to_owned(),
            "--out".to_owned(),
            out.to_str().unwrap().to_owned(),
        ];
        if let Some(value) = extra {
            args.push("--conformance".to_owned());
            args.push(value.to_owned());
        }
        Command::cargo_bin("otisk")
            .unwrap()
            .args(&args)
            .assert()
            .success();
        assert_valid_pdf(out);
    }

    let baseline_bytes = std::fs::read(&baseline).unwrap();
    assert_eq!(
        baseline_bytes,
        std::fs::read(&x4).unwrap(),
        "--conformance PDF-X4 must emit the identical bytes as the default",
    );

    // Issue 448 — the A-2b arm is observable.
    let a2b_bytes = std::fs::read(&a2b).unwrap();
    assert_ne!(
        baseline_bytes, a2b_bytes,
        "--conformance pdfa2b must change the emitted identification bytes",
    );
    let a2b_text = String::from_utf8_lossy(&a2b_bytes);
    for needed in [
        "<pdfaid:part>2</pdfaid:part>",
        "<pdfaid:conformance>B</pdfaid:conformance>",
        "/S /GTS_PDFA1",
        "/Trapped /False", // Info dict entry is untouched
    ] {
        assert!(
            a2b_text.contains(needed),
            "--conformance pdfa2b output must contain `{needed}`",
        );
    }
    for forbidden in ["pdfxid", "GTS_PDFXVersion", "/S /GTS_PDFX", "<pdf:Trapped>"] {
        assert!(
            !a2b_text.contains(forbidden),
            "--conformance pdfa2b output must NOT contain `{forbidden}`",
        );
    }
    // And the default path still claims PDF/X-4 and nothing else.
    let baseline_text = String::from_utf8_lossy(&baseline_bytes);
    assert!(
        baseline_text.contains("pdfxid:GTS_PDFXVersion") && !baseline_text.contains("pdfaid"),
        "the default CLI render must still claim PDF/X-4",
    );
}

#[test]
fn issue_447_render_with_bad_conformance_exits_2_with_helpful_message() {
    // A typo'd or out-of-scope `--conformance` is a clap parse failure
    // (exit 2) listing the accepted spellings — never a silent fallback to
    // the PDF/X-4 default. `pdfa1b` is the sharp case: a real ISO level the
    // engine deliberately does NOT implement (see the issue's "Out of
    // scope"), so accepting it would be a conformance lie.
    let out = scratch("bad-conformance").join("never.pdf");
    let assert = Command::cargo_bin("otisk")
        .unwrap()
        .args([
            "render",
            fixture("hello.html").to_str().unwrap(),
            fixture("hello.css").to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
            "--conformance",
            "pdfa1b",
        ])
        .assert()
        .failure()
        .code(2);
    assert
        .stderr(predicate::str::contains("pdfa1b"))
        .stderr(predicate::str::contains("pdfx4"))
        .stderr(predicate::str::contains("pdfa2b"));
    assert!(
        !out.exists(),
        "no PDF should be written when an option value is rejected"
    );
}

#[test]
fn issue_447_conformance_and_color_profile_are_independent_flags() {
    // Spec Task 5 — the two axes are orthogonal: A-2b x FOGRA39 is as valid
    // a combination as A-2b x sRGB, and passing both must not make either
    // flag misbehave. Post-448 the A-2b arm changes the identification
    // surfaces, so the combined render differs from the
    // `--color-profile fogra39` render *only* there: same length-neutral
    // colour pipeline, same FOGRA39 output condition.
    let dir = scratch("conformance-x-profile");
    let profile_only = dir.join("fogra39.pdf");
    let both = dir.join("fogra39-pdfa2b.pdf");
    let html = fixture("hello.html");
    let css = fixture("hello.css");

    for (out, extra) in [
        (&profile_only, vec!["--color-profile", "fogra39"]),
        (
            &both,
            vec!["--color-profile", "fogra39", "--conformance", "pdfa2b"],
        ),
    ] {
        let mut argv = vec![
            "render",
            html.to_str().unwrap(),
            css.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ];
        argv.extend(extra);
        Command::cargo_bin("otisk")
            .unwrap()
            .args(&argv)
            .assert()
            .success();
        assert_valid_pdf(out);
    }

    let profile_only_bytes = std::fs::read(&profile_only).unwrap();
    let both_bytes = std::fs::read(&both).unwrap();
    assert_ne!(
        profile_only_bytes, both_bytes,
        "adding --conformance pdfa2b must change the identification bytes",
    );
    let both_text = String::from_utf8_lossy(&both_bytes);
    // The FOGRA39 output condition survives the conformance switch — the
    // colour axis is untouched by the identity axis.
    assert!(
        both_text.contains("FOGRA39") && both_text.contains("/S /GTS_PDFA1"),
        "--color-profile fogra39 --conformance pdfa2b must keep the FOGRA39 \
         output condition AND claim PDF/A-2b",
    );
    assert!(
        String::from_utf8_lossy(&profile_only_bytes).contains("FOGRA39"),
        "the profile-only render must still name FOGRA39",
    );
}

// ---------------------------------------------------------------------------
// Issue 454 — diagnostic reporting + exit-code contract.
//
// Before Issue 454 `otisk` discarded `RenderResult::diagnostics`, so a render
// whose `@font-face` sources and `<img src>` could not be resolved exited 0
// with an empty stderr while silently substituting the bundled fallback face
// and dropping every image. These tests pin, one arm at a time:
//
// * clean render  → nothing on stderr, exit 0  (the no-new-noise guard)
// * warnings      → printed on stderr, exit 0
// * warnings + `--strict` → printed, exit 3
// * an `Error`-severity diagnostic → printed, exit 3 even without `--strict`
// * `--locale cs` → the diagnostic text is Czech
// * assets resolved via `--asset-dir` (the `--font-dir` alias) → silent again
// * diagnostics never reach stdout
// ---------------------------------------------------------------------------

/// Repo-rooted path to a fixture owned by another crate. The otisk test
/// crate deliberately does not duplicate the ~350 KB font / 624 B PNG
/// binaries that `crates/otisk/tests/fixtures/visual/assets/` already
/// carries; the monorepo layout makes the relative hop stable.
fn workspace_asset(rel: &str) -> PathBuf {
    let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.push("..");
    p.push("..");
    p.push(rel);
    p
}

/// Populate `dir` with the two assets `fixtures/assets.css` +
/// `fixtures/assets.html` reference (`brand.ttf` and `logo.png`), so a
/// render rooted there resolves both.
fn seed_assets(dir: &Path) {
    std::fs::copy(
        workspace_asset(
            "crates/otisk/tests/fixtures/visual/assets/noto-weights/NotoSans-Regular.ttf",
        ),
        dir.join("brand.ttf"),
    )
    .expect("seed brand.ttf");
    std::fs::copy(
        workspace_asset("crates/otisk/tests/fixtures/visual/assets/logo.png"),
        dir.join("logo.png"),
    )
    .expect("seed logo.png");
}

/// Write a copy of `brand.ttf` into `dir` whose `OS/2.fsType` field is
/// `2` (Restricted License Embedding), which the engine refuses to embed
/// with an `E0005 FontFsTypeRestricted` diagnostic — the only
/// `Severity::Error` code reachable from the CLI. Patching two bytes at
/// test time avoids committing a deliberately-hostile binary fixture.
///
/// sfnt layout: `u32 tag, u16 numTables, …` then `numTables` × 16-byte
/// directory entries of `tag[4], checksum[4], offset[4], length[4]`. The
/// `OS/2` table's `fsType` is a `u16` at table-relative offset 8.
/// `ttf-parser` does not verify the (now stale) table checksum.
fn seed_restricted_font(dir: &Path) {
    let src = workspace_asset(
        "crates/otisk/tests/fixtures/visual/assets/noto-weights/NotoSans-Regular.ttf",
    );
    let mut bytes = std::fs::read(src).expect("read donor font");
    let num_tables = u16::from_be_bytes([bytes[4], bytes[5]]) as usize;
    let mut patched = false;
    for i in 0..num_tables {
        let entry = 12 + i * 16;
        if &bytes[entry..entry + 4] == b"OS/2" {
            let offset = u32::from_be_bytes([
                bytes[entry + 8],
                bytes[entry + 9],
                bytes[entry + 10],
                bytes[entry + 11],
            ]) as usize;
            // fsType = 2 (Restricted License Embedding).
            bytes[offset + 8] = 0x00;
            bytes[offset + 9] = 0x02;
            patched = true;
            break;
        }
    }
    assert!(patched, "donor font must carry an OS/2 table");
    std::fs::write(dir.join("brand.ttf"), bytes).expect("write restricted font");
}

/// The regression guard for the entire existing fixture suite: a render
/// that produces no diagnostics must print **nothing** at all. Issue 454
/// added a reporting channel, not a banner.
#[test]
fn issue_454_clean_render_prints_nothing() {
    let out = scratch("454-silent").join("hello.pdf");
    let assert = Command::cargo_bin("otisk")
        .unwrap()
        .args([
            "render",
            fixture("hello.html").to_str().unwrap(),
            fixture("hello.css").to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .assert()
        .success();
    let output = assert.get_output();
    assert!(
        output.stderr.is_empty(),
        "a diagnostic-free render must not write to stderr; got {:?}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(
        output.stdout.is_empty(),
        "otisk must never write to stdout; got {:?}",
        String::from_utf8_lossy(&output.stdout),
    );
    assert_valid_pdf(&out);
}

/// The reproduction. No `--font-dir`, so the engine has no resolver:
/// `@font-face` misses (`W0004`) and the `<img>` is dropped (`W0011`).
/// Both must be named on stderr — with the family and the URL — and
/// nothing may leak to stdout. Warnings alone keep the exit code at 0.
#[test]
fn issue_454_unresolved_font_and_image_are_reported_on_stderr() {
    let out = scratch("454-report").join("assets.pdf");
    let assert = Command::cargo_bin("otisk")
        .unwrap()
        .args([
            "render",
            fixture("assets.html").to_str().unwrap(),
            fixture("assets.css").to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .assert()
        .success();
    let output = assert.get_output();
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        stderr.contains("[W0004 Warning]") && stderr.contains("Issue454 Brand Face"),
        "the unresolved @font-face must be reported by code AND family; got {stderr}",
    );
    assert!(
        stderr.contains("[W0011 Warning]") && stderr.contains("logo.png"),
        "the unresolved <img> must be reported by code AND src; got {stderr}",
    );
    assert!(
        output.stdout.is_empty(),
        "diagnostics must go to stderr only; stdout was {:?}",
        String::from_utf8_lossy(&output.stdout),
    );
    assert_valid_pdf(&out);
}

/// Default failure threshold is `Severity::Error`, so warnings print but
/// exit 0. `--strict` lowers it to `Severity::Warning` → exit 3, and the
/// summary line says which knob did it.
#[test]
fn issue_454_strict_promotes_warnings_to_exit_3() {
    let out = scratch("454-strict").join("assets.pdf");
    let assert = Command::cargo_bin("otisk")
        .unwrap()
        .args([
            "render",
            fixture("assets.html").to_str().unwrap(),
            fixture("assets.css").to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
            "--strict",
        ])
        .assert()
        .code(3);
    let stderr = String::from_utf8_lossy(&assert.get_output().stderr).into_owned();
    assert!(
        stderr.contains("[W0004 Warning]") && stderr.contains("[W0011 Warning]"),
        "--strict must still print every diagnostic; got {stderr}",
    );
    assert!(
        stderr.contains("--strict promotes warnings to failures"),
        "the summary must explain why the exit code is 3; got {stderr}",
    );
    // The file is still written — exit 3 means "do not ship this", not
    // "there is nothing to look at".
    assert_valid_pdf(&out);
}

/// An `Error`-severity diagnostic fails the run without `--strict`. The
/// only CLI-reachable one is `E0005 FontFsTypeRestricted`.
#[test]
fn issue_454_error_severity_diagnostic_exits_3_without_strict() {
    let dir = scratch("454-restricted");
    seed_restricted_font(&dir);
    let out = dir.join("assets.pdf");
    let assert = Command::cargo_bin("otisk")
        .unwrap()
        .args([
            "render",
            fixture("assets.html").to_str().unwrap(),
            fixture("assets.css").to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
            "--font-dir",
            dir.to_str().unwrap(),
        ])
        .assert()
        .code(3);
    let stderr = String::from_utf8_lossy(&assert.get_output().stderr).into_owned();
    assert!(
        stderr.contains("[E0005 Error]"),
        "a restricted-license face must surface E0005; got {stderr}",
    );
    assert!(
        stderr.contains("1 error(s)"),
        "the summary must count the error; got {stderr}",
    );
    assert_valid_pdf(&out);
}

/// `--locale cs` must reach the diagnostic bundle, not just `RenderError`.
/// The engine localises at `Diagnostic` construction time, so this is a
/// wiring assertion on the CLI's side.
#[test]
fn issue_454_locale_cs_renders_diagnostics_in_czech() {
    let out = scratch("454-cs").join("assets.pdf");
    let assert = Command::cargo_bin("otisk")
        .unwrap()
        .args([
            "render",
            fixture("assets.html").to_str().unwrap(),
            fixture("assets.css").to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
            "--locale",
            "cs",
        ])
        .assert()
        .success();
    let stderr = String::from_utf8_lossy(&assert.get_output().stderr).into_owned();
    assert!(
        stderr.contains("Písmo „Issue454 Brand Face“ nebylo nalezeno"),
        "W0004 must render in Czech under --locale cs; got {stderr}",
    );
    assert!(
        stderr.contains("Obrázek „logo.png“ nelze načíst"),
        "W0011 must render in Czech under --locale cs; got {stderr}",
    );
    // The code slug is locale-independent — it is what a bug report cites.
    assert!(
        stderr.contains("[W0004 Warning]") && stderr.contains("[W0011 Warning]"),
        "the code slug must stay stable across locales; got {stderr}",
    );
}

/// `--asset-dir` is a visible alias for `--font-dir`, and the flag gates
/// **all** external assets: with it, the `@font-face` resolves AND the
/// `<img>` loads, so the render goes back to printing nothing. `--strict`
/// is on to prove there is genuinely nothing left to report.
#[test]
fn issue_454_asset_dir_alias_resolves_fonts_and_images() {
    let dir = scratch("454-asset-dir");
    seed_assets(&dir);
    let out = dir.join("assets.pdf");
    let assert = Command::cargo_bin("otisk")
        .unwrap()
        .args([
            "render",
            fixture("assets.html").to_str().unwrap(),
            fixture("assets.css").to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
            "--asset-dir",
            dir.to_str().unwrap(),
            "--strict",
        ])
        .assert()
        .success();
    let output = assert.get_output();
    assert!(
        output.stderr.is_empty(),
        "resolving every asset must silence the render; got {:?}",
        String::from_utf8_lossy(&output.stderr),
    );
    // The image really did land in the file (the flag's undocumented-
    // until-454 half).
    let bytes = std::fs::read(&out).unwrap();
    let text = String::from_utf8_lossy(&bytes);
    assert!(
        text.contains("/Subtype /Image"),
        "--asset-dir must resolve <img> as well as @font-face",
    );
}

/// `--font-dir` keeps working exactly as before — the alias is additive.
#[test]
fn issue_454_font_dir_spelling_is_unchanged() {
    let dir = scratch("454-font-dir");
    seed_assets(&dir);
    let out = dir.join("assets.pdf");
    Command::cargo_bin("otisk")
        .unwrap()
        .args([
            "render",
            fixture("assets.html").to_str().unwrap(),
            fixture("assets.css").to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
            "--font-dir",
            dir.to_str().unwrap(),
            "--strict",
        ])
        .assert()
        .success()
        .stderr(predicate::str::is_empty());
    assert_valid_pdf(&out);
}

/// The `--help` surface documents the contract: the exit codes, the
/// `--strict` knob, and the fact that `--font-dir` / `--asset-dir` gates
/// every external asset rather than just fonts.
#[test]
fn issue_454_help_documents_the_contract() {
    let assert = Command::cargo_bin("otisk")
        .unwrap()
        .args(["render", "--help"])
        .assert()
        .success();
    let help = String::from_utf8_lossy(&assert.get_output().stdout).into_owned();
    assert!(
        help.contains("--strict"),
        "--help must advertise --strict; got {help}",
    );
    assert!(
        help.contains("--asset-dir"),
        "--help must advertise the --asset-dir alias; got {help}",
    );
    assert!(
        help.contains("--font-dir"),
        "--help must keep advertising --font-dir; got {help}",
    );
    // Issue 448 shipped; the stale "carrier is inert today" note must be
    // gone from the --conformance help.
    assert!(
        !help.contains("carrier is inert"),
        "the pre-448 --conformance note must be gone; got {help}",
    );
}

/// Copy a real, usable face into `dir` so a font directory has something
/// in it that registers — the control for every GH #63 arm below.
fn seed_good_font(dir: &Path) {
    std::fs::copy(
        workspace_asset(
            "crates/otisk/tests/fixtures/visual/assets/noto-weights/NotoSans-Regular.ttf",
        ),
        dir.join("good.ttf"),
    )
    .expect("copy donor font");
}

/// GH #63 — a file in `--font-dir` the engine cannot use reaches stderr
/// as `W0035`, naming the file, and does **not** change the exit code:
/// warnings print, the PDF is written, exit stays 0.
///
/// The measurement in the issue is the inverse of this: `exit=0` with an
/// *empty* stderr, byte-size identical to pointing at an empty directory.
#[test]
fn gh63_font_dir_skip_is_reported_on_stderr() {
    let dir = scratch("gh63-report");
    seed_good_font(&dir);
    std::fs::write(dir.join("brand.woff2"), b"wOF2 and then nothing usable")
        .expect("write broken woff2");
    let out = dir.join("hello.pdf");
    let assert = Command::cargo_bin("otisk")
        .unwrap()
        .args([
            "render",
            fixture("hello.html").to_str().unwrap(),
            fixture("hello.css").to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
            "--font-dir",
            dir.to_str().unwrap(),
        ])
        .assert()
        .success();
    let stderr = String::from_utf8_lossy(&assert.get_output().stderr).into_owned();
    assert!(
        stderr.contains("[W0035 Warning]") && stderr.contains("brand.woff2"),
        "the skipped font file must be reported by code AND path; got {stderr}",
    );
    assert!(
        assert.get_output().stdout.is_empty(),
        "diagnostics must go to stderr only; stdout was {:?}",
        String::from_utf8_lossy(&assert.get_output().stdout),
    );
    assert_valid_pdf(&out);
}

/// GH #63 — and it is an ordinary warning, so `--strict` promotes it to
/// exit 3 like any other. The exit-code contract is unchanged: the PDF
/// is still written, so 3 (not 1, not 2) is the right code.
#[test]
fn gh63_strict_promotes_the_font_dir_skip_to_exit_3() {
    let dir = scratch("gh63-strict");
    seed_good_font(&dir);
    std::fs::write(dir.join("brand.woff2"), b"wOF2 and then nothing usable")
        .expect("write broken woff2");
    let out = dir.join("hello.pdf");
    let assert = Command::cargo_bin("otisk")
        .unwrap()
        .args([
            "render",
            fixture("hello.html").to_str().unwrap(),
            fixture("hello.css").to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
            "--font-dir",
            dir.to_str().unwrap(),
            "--strict",
        ])
        .assert()
        .code(3);
    let stderr = String::from_utf8_lossy(&assert.get_output().stderr).into_owned();
    assert!(
        stderr.contains("[W0035 Warning]"),
        "--strict must still print the diagnostic; got {stderr}",
    );
    assert_valid_pdf(&out);
}

/// GH #63 — a `--font-dir` whose font files **all** fail raises the
/// whole-directory `W0036` on top of the per-file `W0035`s, so a build
/// log can tell it apart from a directory with one bad file in it. It is
/// a warning: the PDF is written in the bundled fallback and the exit
/// code stays 0.
///
/// Was `gh63_font_dir_where_nothing_registered_exits_2`. v2.3.0
/// downgraded the hard error because promoting a silent fallback to a
/// hard error is a `docs/versioning.md` §2 breaking trigger — the one
/// whose parenthetical example is this exact case — and §2.2 keeps
/// majors to roughly yearly, so the next tag is a minor. A deployment
/// that wants the refusal back has `--strict`, which the test below
/// pins. Do not "fix" the exit code forward; that is a major.
#[test]
fn gh63_font_dir_where_nothing_registered_warns_and_still_renders() {
    let dir = scratch("gh63-allbroken");
    for name in ["a.woff2", "b.woff2", "c.woff2", "d.woff2"] {
        std::fs::write(dir.join(name), b"wOF2 and then nothing usable").expect("write broken");
    }
    let out = dir.join("hello.pdf");
    let assert = Command::cargo_bin("otisk")
        .unwrap()
        .args([
            "render",
            fixture("hello.html").to_str().unwrap(),
            fixture("hello.css").to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
            "--font-dir",
            dir.to_str().unwrap(),
        ])
        .assert()
        .success();
    let stderr = String::from_utf8_lossy(&assert.get_output().stderr).into_owned();
    assert!(
        stderr.contains("[W0036 Warning]") && stderr.contains("gh63-allbroken"),
        "the whole-directory verdict must name the directory; got {stderr}",
    );
    assert!(
        stderr.contains("[W0035 Warning]") && stderr.contains("a.woff2"),
        "every refused file must still name itself; got {stderr}",
    );
    assert_valid_pdf(&out);
}

/// …and `--strict` is the knob that gets the refusal back: the same
/// invocation exits **3**, the code that means "a PDF was written but
/// does not match the source — do not ship it". A deployment that
/// treated the old exit 2 as a gate keeps a gate; it moves from 2 to 3
/// and gains a written artifact it can inspect.
#[test]
fn gh63_strict_still_fails_a_font_dir_that_provisioned_nothing() {
    let dir = scratch("gh63-allbroken-strict");
    for name in ["a.woff2", "b.woff2"] {
        std::fs::write(dir.join(name), b"wOF2 and then nothing usable").expect("write broken");
    }
    let out = dir.join("hello.pdf");
    let assert = Command::cargo_bin("otisk")
        .unwrap()
        .args([
            "render",
            fixture("hello.html").to_str().unwrap(),
            fixture("hello.css").to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
            "--font-dir",
            dir.to_str().unwrap(),
            "--strict",
        ])
        .assert()
        .code(3);
    let stderr = String::from_utf8_lossy(&assert.get_output().stderr).into_owned();
    assert!(
        stderr.contains("[W0036 Warning]"),
        "--strict must still print the whole-directory verdict; got {stderr}",
    );
    assert_valid_pdf(&out);
}

/// GH #63 — the boundary that keeps the arm above from breaking the
/// flag's other half. `--font-dir` is also `--asset-dir`: pointing it at
/// a folder of images and stylesheets, with no font in it at all, must
/// stay a clean exit 0 with an empty stderr. Nothing was offered, so
/// nothing was refused.
#[test]
fn gh63_an_asset_dir_with_no_fonts_stays_silent() {
    let dir = scratch("gh63-assetdir");
    std::fs::write(dir.join("README.md"), b"# assets\n").expect("write readme");
    std::fs::write(dir.join(".DS_Store"), [0_u8; 32]).expect("write ds_store");
    std::fs::copy(
        workspace_asset("crates/otisk/tests/fixtures/visual/assets/logo.png"),
        dir.join("logo.png"),
    )
    .expect("copy logo");
    let out = dir.join("hello.pdf");
    let assert = Command::cargo_bin("otisk")
        .unwrap()
        .args([
            "render",
            fixture("hello.html").to_str().unwrap(),
            fixture("hello.css").to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
            "--asset-dir",
            dir.to_str().unwrap(),
        ])
        .assert()
        .success();
    assert!(
        assert.get_output().stderr.is_empty(),
        "a font-free asset directory must print nothing; got {:?}",
        String::from_utf8_lossy(&assert.get_output().stderr),
    );
    assert_valid_pdf(&out);
}

/// Issue 234 — the CSS Masking 1 family parses, cascades and is then
/// dropped by every backend. Through the shipped CLI that was measured as
/// a masked `<h1>` rendering **byte-identically** to the unmasked one at
/// `exit=0`, with the only masking-related line on stderr being `W0003
/// Unknown CSS property "-webkit-mask-image"` — which reads as "the
/// standard property was honoured".
///
/// This pins the observable half of the fix: the drop is announced as
/// `W0037`, the bytes are still identical (the diagnostic is a
/// diagnostic), exit stays `0`, and the prefixed alias does **not** also
/// come back as an unknown property.
#[test]
fn issue234_mask_declaration_warns_without_changing_the_bytes() {
    let dir = scratch("234-mask");
    // The two stylesheets differ in the masking block and nothing else,
    // so the byte comparison below is a comparison of the masking.
    let base = std::fs::read_to_string(fixture("hello.css")).expect("read hello.css");
    let plain_css = dir.join("plain.css");
    std::fs::write(&plain_css, &base).expect("write plain css");
    let masked_css = dir.join("masked.css");
    std::fs::write(
        &masked_css,
        format!(
            // Issue 234 (M5) — `url(mask.svg)` used to be the stock
            // unpaintable reference here; M5 paints an SVG mask source, so
            // the reference moved to an `<image>` production the engine has
            // no model for, which keeps this a test about the diagnostic.
            "{base}\nh1 {{ mask-image: image-set(\"m.png\" 1x); mask-mode: alpha; \
             -webkit-mask-image: image-set(\"m.png\" 1x); }}\n"
        ),
    )
    .expect("write masked css");
    let masked = dir.join("masked.pdf");
    let plain = dir.join("plain.pdf");

    let assert = Command::cargo_bin("otisk")
        .unwrap()
        .args([
            "render",
            fixture("hello.html").to_str().unwrap(),
            masked_css.to_str().unwrap(),
            "--out",
            masked.to_str().unwrap(),
        ])
        .assert()
        .success();
    let stderr = String::from_utf8_lossy(&assert.get_output().stderr).into_owned();
    assert!(
        stderr.contains("[W0037 Warning]"),
        "a dropped mask must be announced; got {stderr}",
    );
    assert!(
        stderr.contains("mask-image, mask-mode, -webkit-mask-image"),
        "one warning must name every masking property on the element; got {stderr}",
    );
    assert!(
        stderr.matches("[W0037").count() == 1,
        "three declarations on one element is one warning; got {stderr}",
    );
    assert!(
        !stderr.contains("[W0003"),
        "`-webkit-mask-image` is known-but-unsupported, not unknown — the two \
         warnings must not contradict each other; got {stderr}",
    );
    assert_valid_pdf(&masked);

    // The same document with no masking at all: silent, and byte-identical
    // to the masked render. That equality is the defect being reported,
    // asserted here so this change cannot be mistaken for the fix.
    let plain_assert = Command::cargo_bin("otisk")
        .unwrap()
        .args([
            "render",
            fixture("hello.html").to_str().unwrap(),
            plain_css.to_str().unwrap(),
            "--out",
            plain.to_str().unwrap(),
        ])
        .assert()
        .success();
    assert!(
        plain_assert.get_output().stderr.is_empty(),
        "a document with no masking must print nothing; got {:?}",
        String::from_utf8_lossy(&plain_assert.get_output().stderr),
    );
    let masked_bytes = std::fs::read(&masked).expect("masked pdf");
    let plain_bytes = std::fs::read(&plain).expect("plain pdf");
    assert!(
        masked_bytes == plain_bytes,
        "the diagnostic must not move one byte of output; \
         masked is {} bytes, unmasked is {}",
        masked_bytes.len(),
        plain_bytes.len(),
    );
}

/// Issue 234 — `mask-image: none` is the initial value and masks nothing,
/// so it prints nothing. A diagnostic that fires on the initial value is
/// noise, and noise is what gets it filtered out of the build log the one
/// time it matters.
#[test]
fn issue234_mask_image_none_prints_nothing() {
    let dir = scratch("234-none");
    let css = dir.join("none.css");
    std::fs::write(&css, "h1 { mask-image: none; mask-mode: alpha; }").expect("write css");
    let out = dir.join("none.pdf");
    let assert = Command::cargo_bin("otisk")
        .unwrap()
        .args([
            "render",
            fixture("hello.html").to_str().unwrap(),
            css.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .assert()
        .success();
    assert!(
        assert.get_output().stderr.is_empty(),
        "a mask that masks nothing must print nothing; got {:?}",
        String::from_utf8_lossy(&assert.get_output().stderr),
    );
    assert_valid_pdf(&out);
}

/// Issue 234 — and it is an ordinary warning, so `--strict` turns it into
/// a failing build. That is the knob a print shop sets: a banner whose
/// mask was silently dropped must not reach the press.
#[test]
fn issue234_strict_promotes_the_dropped_mask_to_exit_3() {
    let dir = scratch("234-strict");
    let css = dir.join("masked.css");
    // Issue 234 (M5) — see the sibling test: the reference has to be a
    // shape no issue in the lane will start painting.
    std::fs::write(&css, "h1 { mask: image-set(\"m.png\" 1x) alpha; }").expect("write masked css");
    let out = dir.join("masked.pdf");
    let assert = Command::cargo_bin("otisk")
        .unwrap()
        .args([
            "render",
            fixture("hello.html").to_str().unwrap(),
            css.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
            "--strict",
        ])
        .assert()
        .code(3);
    let stderr = String::from_utf8_lossy(&assert.get_output().stderr).into_owned();
    assert!(
        stderr.contains("[W0037 Warning]"),
        "--strict must still print the diagnostic; got {stderr}",
    );
    assert!(
        stderr.contains("--strict promotes warnings to failures"),
        "the summary must explain the exit code; got {stderr}",
    );
    // Exit 3 means "do not ship this", not "there is nothing to look at".
    assert_valid_pdf(&out);
}
