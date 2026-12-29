//! Issue 483: the published `@otisk/preview` bundle makes no print masters.
//!
//! `@otisk/preview` is the browser package: it rasterises a page to RGBA8
//! so an editor can paint print geometry on a canvas, and since Issue 489
//! it also makes a free **sRGB PDF/A-2b** document. What it must not do is
//! make a print master (a PDF/X-4 with a CMYK output intent). Those come
//! from exactly one place, `otisk-server` / the `otisk` CLI.
//!
//! Until this gate existed, the npm bundle also exported `render_pdf`.
//! Not as a documented feature: as a side effect of the publish job
//! passing `--features raster-preview` without `--no-default-features`,
//! which quietly kept the default set (and with it the PDF exports)
//! switched on. `render_pdf` takes any output intent and any conformance
//! target, so a browser could call the obvious-looking export and get a
//! well-formed FOGRA39 PDF/X-4 that passes preflight.
//!
//! Issue 489 correction: this header used to say WASM cannot run `lcms2`,
//! so a WASM PDF's colour was an approximation the native PDF's was not.
//! That was never true. No production crate links lcms2; `otisk-color` is
//! pure Rust on both targets and `wasm_parity` holds native and WASM PDFs
//! byte-identical. The line this gate holds is about which files a
//! browser can make, not about one target being more accurate.
//!
//! The sole known consumer had already reached the same conclusion and
//! written it down (`apps/web/src/lib/render-wasm.ts`: "As of
//! @otisk/preview@1.1.6 the package ALSO exports `render_pdf`, but we
//! deliberately keep PDF generation server-side"). That is the shape
//! this repo keeps finding and closing: a rule that holds only while
//! everyone remembers it. Splitting the exports behind a `pdf-export`
//! feature and dropping it from the published build makes the artefact
//! enforce it.
//!
//! ## What this gate checks, and what it does not
//!
//! It checks the three things that are answerable in-tree for free:
//!
//! 1. the publish job builds with `--no-default-features` and with
//!    `document-pdf`,
//! 2. neither `raster-preview` nor `document-pdf` can transitively
//!    re-enable `pdf-export`,
//! 3. both PDF exports in `otisk-wasm` carry the `pdf-export` gate,
//! 4. both document exports carry the `document-pdf` gate and render
//!    with the pinned sRGB / PDF/A-2b constants. What those constants
//!    produce is checked on the bytes in
//!    `crates/otisk-wasm/tests/issue_489_document_pdf.rs`.
//!
//! It does **not** disassemble the published `.wasm` and enumerate its
//! exports — that needs a multi-minute `wasm-pack` build this suite
//! deliberately does not carry (`wasm_parity` is already the one slow
//! WASM gate). So a green run here is evidence that the build command,
//! the feature graph, and the source gates all still agree; it is not a
//! direct observation of the shipped bytes. To observe those:
//!
//! ```sh
//! wasm-pack build crates/otisk-wasm --target web --release \
//!     --out-dir pkg -- --no-default-features --features raster-preview,document-pdf
//! grep -c 'render_pdf(' crates/otisk-wasm/pkg/otisk_wasm.d.ts           # expect 0
//! grep -c 'render_document_pdf(' crates/otisk-wasm/pkg/otisk_wasm.d.ts  # expect 1
//! ```

use std::path::{Path, PathBuf};
use std::process::Command;

/// The workspace root — `CARGO_MANIFEST_DIR` is `crates/otisk`.
fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/otisk has a workspace parent")
        .to_path_buf()
}

fn read(rel: &str) -> String {
    let path = workspace_root().join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()))
}

/// Builds the npm package, for the publish job and for CI.
const BUILD_SCRIPT: &str = "crates/otisk-wasm/npm/build-package.sh";

/// The `wasm-pack build` lines of [`BUILD_SCRIPT`]: the one that becomes
/// `@otisk/preview`, then the one for `@otisk/preview/slim`.
fn publish_wasm_pack_commands() -> [String; 2] {
    let script = read(BUILD_SCRIPT);
    let hits = script
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("wasm-pack build"))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let [full, slim]: [String; 2] = hits.try_into().unwrap_or_else(|hits| {
        panic!(
            "expected two `wasm-pack build` lines in {BUILD_SCRIPT}, `@otisk/preview` and \
             `@otisk/preview/slim`, found {hits:#?}\n\
             A further WASM artefact needs the same checks as these two.",
        )
    });
    assert!(
        full.contains("--out-dir pkg --"),
        "not the build of `@otisk/preview`:\n  {full}",
    );
    assert!(
        slim.contains("--out-dir pkg/slim --"),
        "not the build of `@otisk/preview/slim`:\n  {slim}",
    );
    [full, slim]
}

/// The cargo features a `wasm-pack build ... -- <cargo args>` (or a
/// `cargo build`) line enables, read from its `--features` argument(s).
fn enabled_features(cmd: &str) -> Vec<String> {
    let args: Vec<&str> = cmd.split_whitespace().collect();
    let mut out = Vec::new();
    for (i, a) in args.iter().enumerate() {
        let list = if let Some(v) = a.strip_prefix("--features=") {
            Some(v)
        } else if *a == "--features" || *a == "-F" {
            args.get(i + 1).copied()
        } else {
            None
        };
        if let Some(list) = list {
            out.extend(
                list.trim_matches('"')
                    .split([',', ' '])
                    .filter(|f| !f.is_empty())
                    .map(str::to_owned),
            );
        }
    }
    out
}

/// The publish job must opt out of the default feature set.
///
/// `--features raster-preview` is *additive*: on its own it leaves
/// `default` (and therefore `pdf-export`) enabled. Only
/// `--no-default-features` narrows the bundle to the preview surface.
#[test]
fn the_published_bundle_is_built_without_default_features() {
    for cmd in publish_wasm_pack_commands() {
        check_published_build(&cmd);
    }
}

fn check_published_build(cmd: &str) {
    assert!(
        cmd.contains("crates/otisk-wasm"),
        "the publish job's wasm-pack line no longer builds `crates/otisk-wasm`:\n  {cmd}",
    );
    assert!(
        cmd.contains("--features raster-preview"),
        "the published bundle must carry the raster-preview surface — that is the \
         package's entire purpose:\n  {cmd}",
    );
    assert!(
        !cmd.contains("--all-features"),
        "Issue 483: `--all-features` turns `pdf-export` back on for the published bundle:\n  {cmd}",
    );
    let enabled = enabled_features(cmd);
    assert!(
        !enabled.iter().any(|f| f == "pdf-export"),
        "Issue 483: the publish job names `pdf-export` directly, so `@otisk/preview` would \
         export `render_pdf` (CMYK PDF/X-4 print masters):\n  {cmd}",
    );
    assert!(
        cmd.contains("document-pdf"),
        "Issue 489: the published bundle carries the free sRGB PDF/A-2b document export; \
         the publish job's wasm-pack line no longer enables `document-pdf`:\n  {cmd}",
    );
    assert!(
        cmd.contains("--no-default-features"),
        "Issue 483: the `@otisk/preview` build MUST pass `--no-default-features`, or the \
         default set comes along and the published npm package re-gains the `render_pdf` \
         export, which makes CMYK PDF/X-4 print masters. Those come from otisk-server.\n\
         Offending command:\n  {cmd}",
    );
}

/// `npm/package.json` offers `./slim`, so a release has to carry its files:
/// the same build without the data, assembled into the package and tested
/// before `npm publish`.
#[test]
fn the_published_package_carries_the_slim_build() {
    let [full, slim] = publish_wasm_pack_commands().map(|cmd| {
        let mut features = enabled_features(&cmd);
        features.sort();
        features
    });
    let mut expected = full;
    expected.push("external-data".to_owned());
    expected.sort();
    assert_eq!(
        slim, expected,
        "slim is the full build plus `external-data`"
    );

    in_order(
        BUILD_SCRIPT,
        &[
            "\nset -euo pipefail\n",
            "--out-dir pkg/slim --",
            "\ncp crates/otisk-wasm/npm/package.json crates/otisk-wasm/pkg/package.json\n",
            "\ncrates/otisk-wasm/npm/assemble-slim.sh\n",
        ],
    );
    let build = &format!(" {BUILD_SCRIPT}\n");
    let test = " crates/otisk-wasm/npm/test-package.sh\n";
    in_order(
        ".github/workflows/publish.yml",
        &["\n  wasm:\n", build, test, "run: npm publish"],
    );
    // And a release is not the first to run them.
    in_order(
        ".github/workflows/ci.yml",
        &["\n  npm-package:\n", build, test],
    );
}

/// Fails unless the file at `rel` has every one of `steps`, in that order.
fn in_order(rel: &str, steps: &[&str]) {
    let text = read(rel);
    let mut from = 0;
    for step in steps {
        let at = text[from..]
            .find(step)
            .unwrap_or_else(|| panic!("{rel} does not have {step:?}, or has it in another order"));
        from += at + step.len();
    }
}

/// The published features must not reach `pdf-export`, at any depth.
///
/// Test 1 pins the command; this pins the feature graph the command
/// resolves against, so re-adding `pdf-export` to some feature the
/// preview build *does* enable cannot quietly undo it.
#[test]
fn the_preview_feature_does_not_reach_pdf_export() {
    let out = Command::new(env!("CARGO"))
        .current_dir(workspace_root())
        .args(["metadata", "--format-version", "1", "--no-deps", "--locked"])
        .output()
        .expect("`cargo metadata` failed to launch");
    assert!(
        out.status.success(),
        "`cargo metadata --no-deps --locked` exited {:?}:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr),
    );
    let metadata: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("`cargo metadata` emitted valid JSON");

    let features = metadata["packages"]
        .as_array()
        .expect("`packages` is an array")
        .iter()
        .find(|p| p["name"] == "otisk-wasm")
        .expect("`otisk-wasm` is a workspace member")["features"]
        .as_object()
        .expect("`features` is an object")
        .clone();

    assert!(
        features.contains_key("pdf-export"),
        "Issue 483 split the PDF exports behind a `pdf-export` feature; it is gone from \
         `otisk-wasm/Cargo.toml`. If the split was deliberately reverted, this whole gate \
         needs revisiting — not deleting quietly. Declared features: {:?}",
        features.keys().collect::<Vec<_>>(),
    );

    // Transitive closure of what `--features raster-preview,document-pdf`
    // turns on *within this crate* (cross-crate `otisk/...` entries cannot
    // name an `otisk-wasm` feature, so they are simply not followed).
    assert!(
        features.contains_key("document-pdf"),
        "Issue 489: the published bundle's `document-pdf` feature is gone from \
         `otisk-wasm/Cargo.toml`, but the publish job still enables it. Declared: {:?}",
        features.keys().collect::<Vec<_>>(),
    );
    let mut reached = Vec::new();
    // Walk what the publish commands actually enable, not a list written
    // here, so a feature added to one of them is followed too.
    let mut queue: Vec<String> = publish_wasm_pack_commands()
        .iter()
        .flat_map(|cmd| enabled_features(cmd))
        .collect();
    assert!(
        !queue.is_empty(),
        "could not read any `--features` from the publish command",
    );
    while let Some(f) = queue.pop() {
        if reached.contains(&f) {
            continue;
        }
        if let Some(deps) = features.get(&f).and_then(|v| v.as_array()) {
            queue.extend(
                deps.iter()
                    .filter_map(|d| d.as_str())
                    .filter(|d| !d.contains('/'))
                    .map(str::to_owned),
            );
        }
        reached.push(f);
    }

    assert!(
        !reached.iter().any(|f| f == "pdf-export"),
        "Issue 483: the published feature set now transitively enables `pdf-export` (path \
         through {reached:?}), so `@otisk/preview` would export `render_pdf` again even with \
         `--no-default-features`. The npm bundle must not hand a browser a route to CMYK \
         PDF/X-4 print masters; its PDF export is `document-pdf` only.",
    );

    // The inverse direction is the ordinary-developer path and must keep
    // working: a plain `cargo build -p otisk-wasm` still gets PDF export.
    let default = features
        .get("default")
        .and_then(|v| v.as_array())
        .expect("`default` feature exists");
    assert!(
        default.iter().any(|d| d == "pdf-export"),
        "`pdf-export` must stay in the default set — every non-npm consumer (the web-ui \
         demo, the perf harness, downstream Rust) builds default features and still \
         expects `render_pdf`. Only the published bundle opts out. default = {default:?}",
    );
}

/// Both PDF exports carry the gate.
///
/// A feature nothing is gated on is decoration; this reads the source
/// and checks each `render_pdf` export site is actually behind it.
#[test]
fn both_pdf_exports_are_gated_on_the_feature() {
    let src = read("crates/otisk-wasm/src/lib.rs");
    let lines: Vec<&str> = src.lines().collect();

    // Export sites, not the raw parity-export C-ABI ones (`render_pdf_raw*`,
    // which never reach a browser — they exist for the wasmtime harness).
    let sites: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| {
            let t = l.trim();
            t == "pub fn render_pdf(" || t.starts_with("pub fn render_pdf(&self")
        })
        .map(|(i, _)| i)
        .collect();
    assert_eq!(
        sites.len(),
        2,
        "expected exactly 2 wasm-bindgen PDF export sites (the free `render_pdf` and \
         `OtiskEngine#renderPdf`), found {}. A third one needs the same gate.",
        sites.len(),
    );

    for site in sites {
        let window = lines[site.saturating_sub(14)..site].join("\n");
        assert!(
            window.contains(r#"feature = "pdf-export""#),
            "Issue 483: the PDF export at `crates/otisk-wasm/src/lib.rs:{}` is not gated on \
             `pdf-export`, so the published preview bundle would carry it. Preceding lines:\n{window}",
            site + 1,
        );
    }
}

/// Issue 489: both document exports carry the `document-pdf` gate and
/// render with the pinned constants, never a caller-supplied profile.
///
/// The bytes those constants produce are checked in
/// `crates/otisk-wasm/tests/issue_489_document_pdf.rs`; this pins the
/// source, so a later edit that threads an `output_intent` argument into
/// the document export (or swaps a constant) fails here by name.
#[test]
fn both_document_exports_are_gated_and_pinned() {
    let src = read("crates/otisk-wasm/src/lib.rs");
    let lines: Vec<&str> = src.lines().collect();

    assert!(
        src.contains("const DOCUMENT_PDF_PROFILE: ColorProfile = ColorProfile::SrgbOnly;"),
        "Issue 489: the document export's output intent must be pinned to sRGB",
    );
    assert!(
        src.contains(
            "const DOCUMENT_PDF_CONFORMANCE: ConformanceTarget = ConformanceTarget::PdfA2b;"
        ),
        "Issue 489: the document export must claim PDF/A-2b, never PDF/X-4",
    );

    let sites: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.trim() == "pub fn render_document_pdf(")
        .map(|(i, _)| i)
        .collect();
    assert_eq!(
        sites.len(),
        2,
        "expected exactly 2 document PDF export sites (the free `render_document_pdf` and \
         `OtiskEngine#renderDocumentPdf`), found {}",
        sites.len(),
    );

    for site in sites {
        let before = lines[site.saturating_sub(4)..site].join("\n");
        assert!(
            before.contains(r#"feature = "document-pdf""#),
            "Issue 489: the document export at `crates/otisk-wasm/src/lib.rs:{}` is not \
             gated on `document-pdf`. Preceding lines:\n{before}",
            site + 1,
        );
        // The body, up to the closing brace at the export's own indent.
        let indent = lines[site].len() - lines[site].trim_start().len();
        let close = format!("{}}}", " ".repeat(indent));
        let end = lines[site..]
            .iter()
            .position(|l| *l == close)
            .map_or(lines.len(), |n| site + n);
        let body = lines[site..end].join("\n");
        assert!(
            body.contains("Some(DOCUMENT_PDF_PROFILE)")
                && body.contains("Some(DOCUMENT_PDF_CONFORMANCE)"),
            "Issue 489: the document export at `crates/otisk-wasm/src/lib.rs:{}` must build \
             its engine from the pinned constants, not from a caller argument:\n{body}",
            site + 1,
        );
        // The whole parameter list, so no new argument of any name can
        // carry a caller's output intent or conformance in. (An optional
        // `margin_mm` adds no way to choose either.)
        let sig_end = body.find(") -> ").expect("export has a return type");
        let params: String = body[body.find('(').expect("signature") + 1..sig_end]
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            params == "html: &str, css: &str, margin_mm: Option<f32>, assets: Option<JsValue>,"
                || params == "&self, html: &str, css: &str, assets: Option<JsValue>,",
            "Issue 489: the document export at `crates/otisk-wasm/src/lib.rs:{}` changed its \
             parameters to `{params}`. It takes the document and an asset resolver only; a \
             browser caller must not be able to choose an output intent or conformance target.",
            site + 1,
        );
    }
}

/// Issue 489 review: the published combinations are built in CI on every
/// PR, not first at release time. The CI step must name exactly the
/// features the publish job does, so the two cannot drift apart.
#[test]
fn ci_builds_the_published_feature_combination() {
    for publish in publish_wasm_pack_commands() {
        check_ci_builds(&publish);
    }
}

fn check_ci_builds(publish: &str) {
    let mut published = enabled_features(publish);
    published.sort();

    let ci = read(".github/workflows/ci.yml");
    let mut matched = false;
    for line in ci.lines().map(str::trim) {
        if line.contains("-p otisk-wasm") && line.contains("--no-default-features") {
            let mut f = enabled_features(line);
            f.sort();
            if f == published {
                matched = true;
            }
        }
    }
    assert!(
        matched,
        "ci.yml has no `cargo build -p otisk-wasm --no-default-features --features ...` line \
         enabling exactly the publish job's features {published:?}. Without it the published \
         combination is first compiled at release time.\n  publish: {publish}",
    );
}
