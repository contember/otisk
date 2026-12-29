//! Issue 67 / Issue 433 — veraPDF preflight CI gate (PDF/A-4 ≈ PDF/X-4),
//! now a **rule-clause-keyed allow-list** instead of a numeric baseline.
//!
//! ## History
//!
//! Phase 3's closing report counted veraPDF rule failures (5/109) on the
//! Phase-1 deliverable; the original Issue 67 gate committed that integer
//! per fixture (`tests/fixtures/verapdf/<name>.baseline.txt`) and asserted
//! `current_failedRules <= baseline`. **Issue 433 retired that mechanism.**
//! A numeric baseline is content-dependent and masks regressions:
//!
//! * The aggregate `failedRules` count can never be zero (a conformant
//!   PDF/X-4 file always trips the same PDF/A-4-vs-PDF/X-4 contradictions),
//!   so the gate accepted a non-zero floor.
//! * A genuinely-new violation that landed *under* a fixture's floor, or
//!   that added failed *checks* to a rule already in the contradiction set,
//!   was invisible. As the engine added DeviceCMYK surfaces (Issue 432
//!   gradients; Issue 262 fills; CMYK text) the §6.2.4.3 failed-CHECK count
//!   grew with content, making the integer an ever-coarser oracle.
//!
//! ## What it does now (Issue 433)
//!
//! 1. Renders the feature-dense fixtures via the public `Engine::render`
//!    API.
//! 2. Shells out to `verapdf -f 4 --format xml <tempfile.pdf>` for each
//!    one and parses, **per failed `<rule>`**, its `(clause, testNumber)`
//!    identity out of the XML report (NOT the aggregate `failedRules`
//!    integer, and NOT the per-rule `failedChecks` count).
//! 3. Compares the set of failed-rule identities against the
//!    [`ALLOW_LIST`] — the documented PDF/A-4-vs-PDF/X-4 contradictions
//!    (DEVIATIONS Issue 107 + `docs/verapdf.md`). **The gate fails
//!    iff any failed rule's `(clause, testNumber)` is NOT in the
//!    allow-list**, regardless of how many checks failed within it.
//!
//! This makes the gate **count-independent and content-independent**:
//! adding more DeviceCMYK fills/gradients multiplies the failed *checks*
//! of the already-allowed §6.2.4.3 rule but never flips the verdict; a
//! brand-new rule failure (a `(clause, testNumber)` outside the
//! contradiction set) fails CI immediately. The `xtask/verapdf.sh` local
//! gate applies the same allow-list.
//!
//! ## Why PDF/A-4 and not PDF/X-4
//!
//! veraPDF 1.30 ships PDF/A (1a–4f) and PDF/UA validation profiles only —
//! no PDF/X-4 profile exists (DEVIATIONS.md entry 55.4). PDF/A-4 is the
//! closest structural overlap with PDF/X-4: same ICC-based colour
//! discipline, same XMP / OutputIntent / Trapped requirements, same ban on
//! transparency-heavy features. The handful of PDF/A-4-specific rules a
//! conformant PDF/X-4 file *must* trip are the [`ALLOW_LIST`]; everything
//! else is a real regression. Issue 433-A scopes a direct PDF/X-4 gate
//! (a custom veraPDF validation/Policy profile); until it lands, this
//! allow-list is the automated guard.
//!
//! ## How to run locally
//!
//! veraPDF is NOT required for default `cargo test`. The test is gated
//! behind the `verapdf` Cargo feature *and* it silently skips when
//! `verapdf` is missing from `PATH`. To exercise it:
//!
//! ```text
//! # macOS:
//! brew install --cask verapdf
//! # Linux (manual install — apt does not package it):
//! curl -fL -o /tmp/verapdf-installer.zip \
//!   "https://software.verapdf.org/releases/verapdf-installer.zip"
//! unzip -q /tmp/verapdf-installer.zip -d /tmp
//! sudo java -jar /tmp/verapdf-greenfield-*/verapdf-izpack-installer-*.jar \
//!   /path/to/auto-install.xml   # see ci.yml `verapdf-preflight` job
//!
//! cargo test -p otisk --features verapdf --locked --test verapdf_preflight \
//!   -- --nocapture
//! ```
//!
//! ## Changing the allow-list
//!
//! The allow-list is the machine-checked form of the DEVIATIONS Issue 107
//! contradiction set. A *new* entry is warranted only when a fixture
//! legitimately trips a fresh PDF/A-4-vs-PDF/X-4 contradiction (a rule
//! that a conformant PDF/X-4 file cannot avoid). Adding an entry requires
//! a matching paragraph in DEVIATIONS + `docs/verapdf.md`
//! explaining why the rule is irreducible. A bump that lets a genuine
//! bug slip through is exactly the failure mode Issue 433 closed — do not
//! add an entry to silence a real violation.

#![cfg(feature = "verapdf")]

#[path = "support/fixture_assets.rs"]
mod fixture_assets;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use otisk::{ColorProfile, Engine};

// -----------------------------------------------------------------------------
// The allow-list — documented PDF/A-4-vs-PDF/X-4 contradictions
// -----------------------------------------------------------------------------

/// A single PDF/A-4 validation rule, keyed by the `clause` + `testNumber`
/// attributes veraPDF writes on each `<rule>` element of its XML report.
/// This is the *rule identity* — independent of how many `<check>` rows
/// (failed-check instances) it carries.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct RuleId {
    clause: &'static str,
    test_number: &'static str,
}

/// The complete set of PDF/A-4 rules a conformant PDF/X-4 file emitted by
/// this engine is *expected* to fail — the irreducible PDF/A-4-vs-PDF/X-4
/// contradictions. Each is documented in `docs/verapdf.md`
/// §"Why veraPDF reports 6 failures". A failed rule whose identity is NOT
/// in this list is a genuine regression and fails the gate.
///
/// Validated against reality (Issue 433): running `verapdf -f 4` over all
/// fixtures + the `spike-pdfx4` binary, the *only* rules any of them fail
/// are these six. The five-rule subset (everything except §6.2.4.2 t3) is
/// what the `otisk` fixtures trip; the spike binary additionally trips
/// §6.2.4.2 t3 because its page content stream references an ICCBased CMYK
/// colour space identical to the OutputIntent profile.
const ALLOW_LIST: &[RuleId] = &[
    // 107.A — ISO 19005-4 §6.1.2 t1: "The file header shall be %PDF-2.n".
    // PDF/X-4 (ISO 15930-7 §6.2.2) mandates PDF 1.4–1.7; the engine emits
    // `%PDF-1.7`. Flipping to 2.0 would make every PDF/X-4 reader reject
    // the file. Cannot resolve without breaking PDF/X-4.
    RuleId {
        clause: "6.1.2",
        test_number: "1",
    },
    // 107.B — ISO 19005-4 §6.1.3 t4: "Info forbidden in trailer unless a
    // PieceInfo entry exists in the catalog". PDF/X-4 (§6.2.6) *mandates*
    // the trailer `/Info` reference; `/PieceInfo` is private-data the
    // engine has no use for. Cannot resolve without breaking PDF/X-4.
    RuleId {
        clause: "6.1.3",
        test_number: "4",
    },
    // 107.B — ISO 19005-4 §6.1.3 t5: "Info dict shall only contain
    // ModDate". PDF/X-4 (§6.2.6) *mandates* Title/CreationDate/ModDate/
    // Producer/Creator/Trapped in the Info dict. Cannot resolve without
    // breaking PDF/X-4.
    RuleId {
        clause: "6.1.3",
        test_number: "5",
    },
    // (spike-only, docs/verapdf.md §"Why veraPDF reports 6
    // failures") — ISO 19005-4 §6.2.4.2 t3: "An ICCBased colour space
    // shall not be identical to the OutputIntent CMYK destination
    // profile". PDF/X-4 explicitly *encourages* reusing the destination
    // colour space for page content. The Phase 0 `spike-pdfx4` prototype
    // tripped this; the `otisk` fixtures use `/DeviceCMYK` directly (not
    // ICCBased), so they do not. Listed so both gates share one allow-list
    // and `xtask/verapdf.sh` accepts such a PDF when given one by path.
    // Cannot resolve without breaking PDF/X-4.
    RuleId {
        clause: "6.2.4.2",
        test_number: "3",
    },
    // 107.D — ISO 19005-4 §6.2.4.3 t3: "DeviceCMYK requires a PDF/A CMYK
    // OutputIntent (subtype GTS_PDFA1)". The engine's OutputIntent is
    // `/S /GTS_PDFX` (the mandatory PDF/X-4 subtype), invisible to
    // veraPDF's `gPageOutputCS`/`gDocumentOutputCS` walk which only counts
    // `GTS_PDFA1`. This is the rule whose failed-CHECK count scales with
    // DeviceCMYK content — the count-independence the allow-list buys.
    // Cannot resolve without misidentifying the file as PDF/A.
    RuleId {
        clause: "6.2.4.3",
        test_number: "3",
    },
    // 107.C — ISO 19005-4 §6.7.3 t1: "XMP must contain the PDF/A
    // Identification schema (pdfaid:)". PDF/X-4 uses the parallel
    // `pdfxid:` namespace (NPES) and the engine emits
    // `pdfxid:GTS_PDFXVersion = PDF/X-4`. Adding `pdfaid:` would claim
    // PDF/A. Cannot resolve without claiming PDF/A.
    RuleId {
        clause: "6.7.3",
        test_number: "1",
    },
];

/// `true` iff `(clause, test_number)` is a documented contradiction.
fn is_allowed(clause: &str, test_number: &str) -> bool {
    ALLOW_LIST
        .iter()
        .any(|r| r.clause == clause && r.test_number == test_number)
}

// -----------------------------------------------------------------------------
// Fixtures
// -----------------------------------------------------------------------------

/// One fixture to render and validate.
///
/// Issue 82 added `assets` + `color_profile` so the Phase 4
/// `brand_brochure` deliverable can be plumbed through the same harness:
/// the brochure needs the bundled FOGRA39 ICC profile + the untagged-PNG
/// cover photograph in the resolver, and renders under the
/// `ColorProfile::Fogra39` output intent.
struct Fixture {
    name: &'static str,
    html_rel: &'static str,
    css_rel: &'static str,
    /// Seed assets for fixtures that reference external files (the
    /// brochure: ICC bytes + an untagged PNG). `None` renders with an
    /// empty resolver.
    assets: Option<fixture_assets::AssetBundleLoader>,
    /// Issue 82 — opt the render into a non-default output colour profile
    /// (Fogra39 / SwopV2). `None` keeps the `ColorProfile::SrgbOnly`
    /// default that every pre-Issue-82 fixture used.
    color_profile: Option<ColorProfile>,
}

/// Feature-dense fixtures — together they exercise the veraPDF-adjacent
/// code paths most likely to regress: page-box geometry (`bleed_crop`),
/// outline tree (`outline`), link annotations (`hyperlinks` → the Phase 3
/// audit FU3.1 regression), footnote layout (`footnotes`), Separation
/// colour (`spot_color`), transparency groups (`mix_blend_mode`), the
/// Phase-4 colour-management brochure (`brand_brochure`), and the svg2pdf
/// splice (`img_svg_logo` / `inline_svg_block`).
const FIXTURES: &[Fixture] = &[
    Fixture {
        name: "bleed_crop",
        html_rel: "tests/fixtures/visual/bleed_crop.html",
        css_rel: "tests/fixtures/visual/bleed_crop.css",
        assets: None,
        color_profile: None,
    },
    Fixture {
        name: "outline",
        html_rel: "tests/fixtures/visual/outline.html",
        css_rel: "tests/fixtures/visual/outline.css",
        assets: None,
        color_profile: None,
    },
    Fixture {
        name: "hyperlinks",
        html_rel: "tests/fixtures/visual/hyperlinks.html",
        css_rel: "tests/fixtures/visual/hyperlinks.css",
        assets: None,
        color_profile: None,
    },
    Fixture {
        name: "footnotes",
        html_rel: "tests/fixtures/visual/footnotes.html",
        css_rel: "tests/fixtures/visual/footnotes.css",
        assets: None,
        color_profile: None,
    },
    // Issue 76 — `@spot-color` + Separation colour space. Registers a
    // Pantone 185 C ink and paints two panels with it.
    //
    // Issue 451 — this fixture renders under the default sRGB output
    // intent, and the Separation's *alternate* now follows that intent
    // (`/DeviceRGB`), so it no longer trips §6.2.4.3 t3 at all. It used
    // to contribute ~6 failed checks of that allowed contradiction; the
    // count-independence regression test below renders it under FOGRA39
    // to keep a genuinely light-DeviceCMYK half.
    Fixture {
        name: "spot_color",
        html_rel: "tests/fixtures/visual/spot_color.html",
        css_rel: "tests/fixtures/visual/spot_color.css",
        assets: None,
        color_profile: None,
    },
    // Issue 80 — `mix-blend-mode: multiply` lowered into an isolated
    // transparency-group form XObject.
    Fixture {
        name: "mix_blend_mode",
        html_rel: "tests/fixtures/visual/mix_blend_mode.html",
        css_rel: "tests/fixtures/visual/mix_blend_mode.css",
        assets: None,
        color_profile: None,
    },
    // CSS `opacity` as a transparency group: nested groups, each invoked
    // through an ExtGState carrying `/ca` + `/CA`, with overlapping
    // children inside. Keeps the opacity construction measured against
    // the contradiction set rather than assumed to match `mix_blend_mode`.
    Fixture {
        name: "opacity_nested",
        html_rel: "tests/fixtures/visual/properties/color/opacity_nested.html",
        css_rel: "tests/fixtures/visual/properties/color/opacity_nested.css",
        assets: None,
        color_profile: None,
    },
    Fixture {
        name: "opacity_group_overlap",
        html_rel: "tests/fixtures/visual/properties/misc/opacity_group_overlap.html",
        css_rel: "tests/fixtures/visual/properties/misc/opacity_group_overlap.css",
        assets: None,
        color_profile: None,
    },
    // Issue 234 (M5) — a gradient mask exercises the same soft-mask
    // construction over a plane the engine computed rather than decoded.
    // The conformance surface is identical by design (`/S /Luminosity`
    // over `/CS /DeviceGray`, `/BC [0]`, no `/Interpolate`), and this
    // fixture is what keeps a new source kind from quietly reaching for
    // `/S /Alpha` because its resolved mode said "alpha".
    Fixture {
        name: "mask_gradient",
        html_rel: "tests/fixtures/visual/mask_gradient.html",
        css_rel: "tests/fixtures/visual/mask_gradient.css",
        assets: None,
        color_profile: None,
    },
    // Issue 234 (M3) — a CSS soft mask: an `/ExtGState /SMask` whose `/G`
    // is a `/CS /DeviceGray` luminosity transparency group holding a
    // `/DeviceGray` coverage plane. The spike measured this construction
    // as adding **no** failed rule to the mask-free baseline; this
    // fixture is what keeps that true for the real emitter.
    Fixture {
        name: "mask_image_png",
        html_rel: "tests/fixtures/visual/mask_image_png.html",
        css_rel: "tests/fixtures/visual/mask_image_png.css",
        assets: Some(fixture_assets::mask_image_png),
        color_profile: None,
    },
    // Issue 234 (M6) — the same construction with a mask group whose
    // `/BBox` is the **page** rather than the element's border box
    // (`mask-clip: no-clip`). A larger form XObject bbox touches no
    // conformance rule, and this fixture is what keeps that measured
    // rather than assumed.
    Fixture {
        name: "mask_clip_boxes",
        html_rel: "tests/fixtures/visual/mask_clip_boxes.html",
        css_rel: "tests/fixtures/visual/mask_clip_boxes.css",
        assets: Some(fixture_assets::mask_ramp),
        color_profile: None,
    },
    // Issue 234 (M4) — the same construction reached through the *initial*
    // `mask-mode`, over an **alpha-keyed** source. The emitted dictionary is
    // identical by design (a resolved `alpha` mode is still `/S /Luminosity`
    // over an opaque gray plane, never `/S /Alpha`), so this fixture is the
    // gate on that design holding: if a future change ever routed a
    // resolved-alpha mask through a PDF alpha group, the conformance
    // surface is where it would first show.
    Fixture {
        name: "mask_image_alpha",
        html_rel: "tests/fixtures/visual/mask_image_alpha.html",
        css_rel: "tests/fixtures/visual/mask_image_alpha.css",
        assets: Some(fixture_assets::mask_image_alpha),
        color_profile: None,
    },
    // Issue 234 (M7) — the multi-layer arm, and the only mask fixture
    // whose conformance surface is genuinely new: a stack composites its
    // layers into a *nested* `/SMask` (the `intersect` and `subtract`
    // panels), reached through a `/TR` transfer function in the soft-mask
    // dictionary and per-mask `/BM_<mode>` ExtGStates living inside a mask
    // group's own `/Resources`. None of the single-layer fixtures emits
    // any of that, so this is the row that would catch a nested
    // transparency group or a soft-mask `/TR` tripping a rule outside the
    // documented PDF/A-4-vs-PDF/X-4 contradiction set.
    Fixture {
        name: "mask_composite_stack",
        html_rel: "tests/fixtures/visual/mask_composite_stack.html",
        css_rel: "tests/fixtures/visual/mask_composite_stack.css",
        assets: Some(fixture_assets::mask_composite_stack),
        color_profile: None,
    },
    // Issue 82 — Phase 4 closing deliverable. A two-page brand brochure
    // that exercises every Phase 4 colour-management surface (CMYK
    // colours, ICC profile registration, spot ink, overprint, blend
    // modes, registration marks, untagged PNG) under the FOGRA39 output
    // intent. Its DeviceCMYK content trips §6.2.4.3 t3 at full force
    // (~900 failed checks) — the heavyweight half of the count-independence
    // regression test below.
    Fixture {
        name: "brand_brochure",
        html_rel: "tests/fixtures/visual/brand_brochure.html",
        css_rel: "tests/fixtures/visual/brand_brochure.css",
        assets: Some(fixture_assets::brand_brochure),
        color_profile: Some(ColorProfile::Fogra39),
    },
    // Issue 257 — SVG `<img>` payload converted to a PDF Form XObject via
    // svg2pdf (Issue 253).
    Fixture {
        name: "img_svg_logo",
        html_rel: "tests/fixtures/visual/img_svg_logo.html",
        css_rel: "tests/fixtures/visual/img_svg_logo.css",
        assets: Some(fixture_assets::svg_logo),
        color_profile: None,
    },
    // Issue 257 — inline `<svg>` element (Issue 256).
    Fixture {
        name: "inline_svg_block",
        html_rel: "tests/fixtures/visual/inline_svg_block.html",
        css_rel: "tests/fixtures/visual/inline_svg_block.css",
        assets: None,
        color_profile: None,
    },
    // Issue 439 — a linear-gradient background (PDF Type 2 axial shading
    // pattern + Type 3 stitching / Type 2 exponential functions). A
    // shading-based background must not break PDF/X-4 conformance: the
    // shading colour space is `/DeviceRGB` under the sRGB output intent
    // (matching solid backgrounds), no new forbidden rule should appear.
    Fixture {
        name: "bg_linear_gradient_multistop",
        html_rel: "tests/fixtures/visual/properties/background/bg_linear_gradient_multistop.html",
        css_rel: "tests/fixtures/visual/properties/background/bg_linear_gradient_multistop.css",
        assets: None,
        color_profile: None,
    },
    // Issue 440 — a radial-gradient background (PDF Type 3 radial shading
    // pattern + Type 3 stitching / Type 2 exponential functions, plus an
    // ellipse `/Matrix` scale). Like the linear case, the shading colour
    // space is `/DeviceRGB` under the sRGB output intent, so PDF/X-4
    // conformance must be preserved (no new forbidden rule).
    Fixture {
        name: "bg_radial_ellipse",
        html_rel: "tests/fixtures/visual/properties/background/bg_radial_ellipse.html",
        css_rel: "tests/fixtures/visual/properties/background/bg_radial_ellipse.css",
        assets: None,
        color_profile: None,
    },
    // Issue 446 — a conic-gradient background (PDF /ShadingType 1
    // function-based shading driven by a /FunctionType 4 PostScript
    // calculator). The LOAD-BEARING conformance gate for the issue's
    // emit-strategy choice: a Type 4 PostScript function must not break
    // PDF/X-4 preflight. The shading colour space is /DeviceRGB under the
    // sRGB output intent (matching solid backgrounds + the axial/radial
    // path), so no new forbidden rule should appear.
    Fixture {
        name: "bg_conic_basic",
        html_rel: "tests/fixtures/visual/properties/background/bg_conic_basic.html",
        css_rel: "tests/fixtures/visual/properties/background/bg_conic_basic.css",
        assets: None,
        color_profile: None,
    },
];

// -----------------------------------------------------------------------------
// Rendering + veraPDF invocation
// -----------------------------------------------------------------------------

/// Render a fixture to PDF bytes via the public `Engine::render` API.
fn render_fixture(fx: &Fixture, manifest_dir: &Path) -> Result<Vec<u8>, String> {
    let html_path = manifest_dir.join(fx.html_rel);
    let css_path = manifest_dir.join(fx.css_rel);
    let html = std::fs::read_to_string(&html_path)
        .map_err(|e| format!("read {}: {e}", html_path.display()))?;
    let css = std::fs::read_to_string(&css_path)
        .map_err(|e| format!("read {}: {e}", css_path.display()))?;
    let assets = fx.assets.map(|load| load()).unwrap_or_default();
    let mut builder =
        Engine::builder().with_asset_resolver(Box::new(fixture_assets::resolver(&assets)));
    if let Some(profile) = fx.color_profile {
        builder = builder.with_color_profile(profile);
    }
    let engine = builder
        .build()
        .map_err(|e| format!("engine builder: {e}"))?;
    let result = engine
        .render(&html, &css)
        .map_err(|e| format!("render: {e:?}"))?;
    Ok(result.bytes)
}

/// Write `pdf` to the per-target temp dir and run
/// `verapdf -f 4 --format xml <path>`, returning the XML report. veraPDF
/// exits 1 on any non-compliance, so we ignore the status and parse the
/// report ourselves.
fn run_verapdf(verapdf: &Path, pdf: &[u8], stem: &str) -> Result<String, String> {
    let tmp_root = std::env::var_os("CARGO_TARGET_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    std::fs::create_dir_all(&tmp_root).map_err(|e| format!("mkdir {}: {e}", tmp_root.display()))?;
    let pdf_path = tmp_root.join(format!("verapdf_{stem}.pdf"));
    std::fs::write(&pdf_path, pdf).map_err(|e| format!("write {}: {e}", pdf_path.display()))?;

    let output = Command::new(verapdf)
        .arg("-f")
        .arg("4")
        .arg("--format")
        .arg("xml")
        .arg(&pdf_path)
        .output()
        .map_err(|e| format!("spawn verapdf: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if !stdout.contains("<report") {
        return Err(format!(
            "veraPDF produced no <report> for {} (stdout:\n{stdout}\nstderr:\n{})",
            pdf_path.display(),
            String::from_utf8_lossy(&output.stderr),
        ));
    }
    Ok(stdout)
}

// -----------------------------------------------------------------------------
// Per-rule report parsing + the gate verdict
// -----------------------------------------------------------------------------

/// The verdict for one PDF: which failed-rule identities are allowed
/// contradictions, and which are NOT (the gate fails iff `disallowed` is
/// non-empty).
struct Verdict {
    allowed: BTreeSet<(String, String)>,
    disallowed: BTreeSet<(String, String)>,
}

/// Parse the veraPDF XML report and classify each failed rule against the
/// allow-list.
fn verdict_for(xml: &str) -> Verdict {
    let mut allowed = BTreeSet::new();
    let mut disallowed = BTreeSet::new();
    for (clause, test_number) in failed_rules(xml) {
        if is_allowed(&clause, &test_number) {
            allowed.insert((clause, test_number));
        } else {
            disallowed.insert((clause, test_number));
        }
    }
    Verdict {
        allowed,
        disallowed,
    }
}

// -----------------------------------------------------------------------------
// Harness entry point
// -----------------------------------------------------------------------------

fn verapdf_binary() -> Option<PathBuf> {
    // `which`-lite: walk `$PATH` until we find an executable named
    // `verapdf`. Done by hand to keep zero non-stdlib deps in the
    // feature-gated test.
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        for candidate in ["verapdf", "verapdf.bat", "verapdf.cmd"] {
            let full = dir.join(candidate);
            if full.is_file() {
                return Some(full);
            }
        }
    }
    None
}

/// The main gate: every fixture's failed rules must all be documented
/// contradictions (allow-list). Any failed rule outside the allow-list
/// fails the test, regardless of failed-check count.
#[test]
fn verapdf_preflight_only_allowed_contradictions() {
    let Some(verapdf) = verapdf_binary() else {
        eprintln!(
            "SKIP  verapdf binary not found on PATH — install with `brew install --cask verapdf` \
             on macOS or see tests/verapdf_preflight.rs module docs for Linux. \
             CI's `verapdf-preflight` job exercises this test on every PR.",
        );
        return;
    };
    eprintln!("found verapdf at {}", verapdf.display());

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));

    let mut failures: Vec<String> = Vec::new();
    for fx in FIXTURES {
        let pdf = match render_fixture(fx, &manifest_dir) {
            Ok(b) => b,
            Err(reason) => {
                failures.push(format!("{}: render: {reason}", fx.name));
                continue;
            }
        };
        let xml = match run_verapdf(&verapdf, &pdf, fx.name) {
            Ok(x) => x,
            Err(reason) => {
                failures.push(format!("{}: {reason}", fx.name));
                continue;
            }
        };
        let v = verdict_for(&xml);
        let allowed = v
            .allowed
            .iter()
            .map(|(c, t)| format!("{c}/t{t}"))
            .collect::<Vec<_>>()
            .join(", ");
        if v.disallowed.is_empty() {
            eprintln!(
                "ok    {} — {} failed rule(s), all documented contradictions: [{allowed}]",
                fx.name,
                v.allowed.len(),
            );
        } else {
            let bad = v
                .disallowed
                .iter()
                .map(|(c, t)| format!("{c}/t{t}"))
                .collect::<Vec<_>>()
                .join(", ");
            eprintln!("FAIL  {} — undocumented failed rule(s): [{bad}]", fx.name);
            failures.push(format!(
                "{}: failed rule(s) outside the allow-list: [{bad}] \
                 (allowed contradictions present: [{allowed}]). Either this is a genuine \
                 PDF/X-4 regression — fix it — or a newly-documented contradiction: add the \
                 (clause, testNumber) to ALLOW_LIST *and* a rationale paragraph to \
                 DEVIATIONS Issue 107 + docs/verapdf.md.",
                fx.name,
            ));
        }
    }

    assert!(
        failures.is_empty(),
        "verapdf preflight: {} of {} fixtures failed an undocumented rule:\n  - {}",
        failures.len(),
        FIXTURES.len(),
        failures.join("\n  - "),
    );
}

/// Issue 433 — **count-independence.** Two fixtures with wildly different
/// amounts of DeviceCMYK content (`brand_brochure`: ~900 failed §6.2.4.3
/// checks; `spot_color`: ~6) must produce the SAME gate verdict: PASS,
/// with §6.2.4.3 t3 present as an *allowed* contradiction in both. Under
/// the old numeric baseline these carried different integers; under the
/// allow-list the verdict is content-independent. Adding more CMYK fills
/// multiplies failed checks of the already-allowed rule but never flips
/// pass→fail.
///
/// Issue 451 — the light half is now rendered under **FOGRA39** rather
/// than at the table's default sRGB. `spot_color`'s ~6 DeviceCMYK checks
/// came entirely from its `/Separation` alternate space, which under an
/// sRGB OutputIntent was unbacked; the alternate now follows the intent,
/// so the sRGB render carries no DeviceCMYK at all and could not play the
/// "light DeviceCMYK" role. Rendering the same fixture under a CMYK
/// intent restores it — and the property under test (verdict independent
/// of check *count*) is unchanged.
#[test]
fn verapdf_gate_is_count_independent_for_devicecmyk() {
    let Some(verapdf) = verapdf_binary() else {
        eprintln!("SKIP  verapdf binary not found on PATH (see module docs).");
        return;
    };
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));

    let heavy = FIXTURES
        .iter()
        .find(|f| f.name == "brand_brochure")
        .unwrap();
    let spot = FIXTURES.iter().find(|f| f.name == "spot_color").unwrap();
    // The light half, re-pointed at a CMYK output intent (see the doc
    // comment). Everything else about the fixture is unchanged.
    let light = Fixture {
        name: "spot_color_fogra39",
        html_rel: spot.html_rel,
        css_rel: spot.css_rel,
        assets: spot.assets,
        color_profile: Some(ColorProfile::Fogra39),
    };

    let cmyk_rule = ("6.2.4.3".to_string(), "3".to_string());

    // Issue 451, stated directly: under the *sRGB* intent the same spot
    // fixture trips the DeviceCMYK contradiction zero times. This is the
    // half of the gate that used to hide the leak — §6.2.4.3 t3 was an
    // allowed contradiction, so an unbacked Separation alternate could
    // ride along inside the allow-list unnoticed.
    let srgb_pdf = render_fixture(spot, &manifest_dir).expect("render");
    let srgb_verdict =
        verdict_for(&run_verapdf(&verapdf, &srgb_pdf, "spot_color_srgb").expect("verapdf"));
    assert!(
        !srgb_verdict.allowed.contains(&cmyk_rule) && srgb_verdict.disallowed.is_empty(),
        "Issue 451: spot_color under the sRGB output intent must not trip §6.2.4.3 t3 at all \
         (allowed: {:?}, disallowed: {:?})",
        srgb_verdict.allowed,
        srgb_verdict.disallowed,
    );

    let mut verdicts = Vec::new();
    for fx in [heavy, &light] {
        let pdf = render_fixture(fx, &manifest_dir).expect("render");
        let xml = run_verapdf(&verapdf, &pdf, fx.name).expect("verapdf");
        let v = verdict_for(&xml);
        assert!(
            v.disallowed.is_empty(),
            "{} unexpectedly failed an undocumented rule: {:?}",
            fx.name,
            v.disallowed,
        );
        assert!(
            v.allowed.contains(&cmyk_rule),
            "{} should trip the allowed DeviceCMYK rule §6.2.4.3 t3 (allowed set: {:?})",
            fx.name,
            v.allowed,
        );
        verdicts.push(v.allowed);
    }

    // Both PASS the gate — the *verdict* is identical (empty disallowed
    // set) even though `brand_brochure` carries two orders of magnitude
    // more failed §6.2.4.3 *checks* than `spot_color`. That is the
    // content-independence the allow-list buys.
    assert!(
        verdicts[0].contains(&cmyk_rule) && verdicts[1].contains(&cmyk_rule),
        "both heavy and light DeviceCMYK fixtures must pass with the same allowed CMYK rule",
    );
}

/// Issue 433 — **genuine-violation-fails.** Inject a real, out-of-allow-list
/// PDF/A-4 violation and assert the gate FAILS. We corrupt the XMP packet's
/// `rdf:RDF` root element name (a byte-length-preserving in-place edit, so
/// the classic xref table stays valid) — veraPDF can no longer parse the
/// RDF and reports §6.7.2.1 t5 ("metadata stream well-formedness"), which
/// is NOT in the allow-list, while the four pre-existing contradictions
/// stay present. This is the proof the gate no longer masks regressions
/// the way the old numeric `current <= baseline` baseline did: a new rule
/// failure is caught regardless of the aggregate count.
#[test]
fn verapdf_gate_fails_on_injected_violation() {
    let Some(verapdf) = verapdf_binary() else {
        eprintln!("SKIP  verapdf binary not found on PATH (see module docs).");
        return;
    };
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let fx = FIXTURES.iter().find(|f| f.name == "bleed_crop").unwrap();

    // Sanity: the pristine fixture passes (all failed rules allow-listed).
    let pristine = render_fixture(fx, &manifest_dir).expect("render");
    let clean_xml = run_verapdf(&verapdf, &pristine, "violation_clean").expect("verapdf");
    let clean = verdict_for(&clean_xml);
    assert!(
        clean.disallowed.is_empty(),
        "pristine bleed_crop must pass before we inject a violation; got disallowed: {:?}",
        clean.disallowed,
    );

    // Inject: corrupt the XMP root element. `rdf:RDF` → `rdf:RDG` is
    // length-preserving, so byte offsets (and the classic xref table)
    // stay valid; veraPDF parses the file but cannot find well-formed RDF.
    assert!(
        contains(&pristine, b"rdf:RDF"),
        "fixture XMP must contain `rdf:RDF` for the injection to apply",
    );
    let mangled = replace_all_bytes(&pristine, b"rdf:RDF", b"rdf:RDG");
    assert_eq!(
        mangled.len(),
        pristine.len(),
        "injection must be byte-length-preserving to keep the xref valid",
    );

    let bad_xml = run_verapdf(&verapdf, &mangled, "violation_mangled").expect("verapdf");
    let bad = verdict_for(&bad_xml);

    assert!(
        !bad.disallowed.is_empty(),
        "the injected XMP corruption must make the gate FAIL — it should surface a failed rule \
         outside the allow-list, but the disallowed set was empty. \
         allowed set seen: {:?}. Full report:\n{bad_xml}",
        bad.allowed,
    );
    eprintln!(
        "ok    injected violation correctly FAILS the gate — disallowed rules: {:?}",
        bad.disallowed
            .iter()
            .map(|(c, t)| format!("{c}/t{t}"))
            .collect::<Vec<_>>(),
    );
}

// -----------------------------------------------------------------------------
// Byte helpers (zero-dep) for the genuine-violation injection
// -----------------------------------------------------------------------------

/// `true` iff `needle` occurs anywhere in `haystack`.
fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Replace every non-overlapping occurrence of `from` with `to`. Used only
/// by the genuine-violation test with equal-length `from`/`to`, but written
/// generally and asserted length-preserving at the call site.
fn replace_all_bytes(input: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i..].starts_with(from) {
            out.extend_from_slice(to);
            i += from.len();
        } else {
            out.push(input[i]);
            i += 1;
        }
    }
    out
}

// -----------------------------------------------------------------------------
// Tiny XML scanner: failed `<rule>` identities
// -----------------------------------------------------------------------------

/// Extract the `(clause, testNumber)` identity of every `<rule … …>`
/// element whose `status` attribute is `failed`. Returns the *distinct*
/// set — a rule that fails 918 checks contributes one identity, not 918.
///
/// We scan by hand (no XML crate) because veraPDF's report format is
/// stable: each failed rule is a single `<rule specification="…"
/// clause="…" testNumber="…" status="failed" failedChecks="…">` element
/// with the attributes on one line. If veraPDF ever reorders the
/// attributes or splits them across lines, the gate would stop seeing
/// failures and the integration test would loudly report zero disallowed
/// rules on the injected-violation case — so a format drift is caught.
fn failed_rules(xml: &str) -> BTreeSet<(String, String)> {
    let mut out = BTreeSet::new();
    let mut rest = xml;
    while let Some(pos) = rest.find("<rule ") {
        let after = &rest[pos + "<rule ".len()..];
        // The attribute list ends at the closing `>` of the start tag.
        let Some(tag_end) = after.find('>') else {
            break;
        };
        let attrs = &after[..tag_end];
        if let Some(status) = attr_value(attrs, "status") {
            if status == "failed" {
                if let (Some(clause), Some(test_number)) =
                    (attr_value(attrs, "clause"), attr_value(attrs, "testNumber"))
                {
                    out.insert((clause.to_string(), test_number.to_string()));
                }
            }
        }
        rest = &after[tag_end..];
    }
    out
}

/// Find the value of `attr="…"` within a start-tag attribute string.
/// Returns `None` if the attribute is absent. Narrow by design: double
/// quotes only (veraPDF never single-quotes), no entity decoding (rule
/// clauses/tests are `[0-9.]`).
fn attr_value<'a>(attrs: &'a str, attr: &str) -> Option<&'a str> {
    let needle = format!("{attr}=\"");
    let start = attrs.find(&needle)? + needle.len();
    let rest = &attrs[start..];
    let end = rest.find('"')?;
    Some(&rest[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real shape veraPDF emits: a `<rule>` start tag with
    /// `specification`, `clause`, `testNumber`, `status`, `failedChecks`
    /// attributes. `failed_rules` returns the `(clause, testNumber)`
    /// identity exactly once per rule, regardless of how many `<check>`
    /// children it has.
    #[test]
    fn parses_distinct_failed_rule_identities() {
        let xml = r#"
<report>
  <details passedRules="104" failedRules="2" passedChecks="2339" failedChecks="920">
    <rule specification="ISO 19005-4:2020" clause="6.2.4.3" testNumber="3" status="failed" failedChecks="918">
      <check status="failed"><context>a</context></check>
      <check status="failed"><context>b</context></check>
    </rule>
    <rule specification="ISO 19005-4:2020" clause="6.1.2" testNumber="1" status="failed" failedChecks="1">
      <check status="failed"><context>c</context></check>
    </rule>
    <rule specification="ISO 19005-4:2020" clause="6.1.4" testNumber="2" status="passed" failedChecks="0"></rule>
  </details>
</report>"#;
        let got = failed_rules(xml);
        assert_eq!(got.len(), 2, "two distinct failed rules");
        assert!(got.contains(&("6.2.4.3".to_string(), "3".to_string())));
        assert!(got.contains(&("6.1.2".to_string(), "1".to_string())));
        // The passed rule is not included.
        assert!(!got.contains(&("6.1.4".to_string(), "2".to_string())));
    }

    /// Count-independence at the parse level: the §6.2.4.3 rule with 918
    /// failed checks and the same rule with 1 failed check yield the same
    /// single identity.
    #[test]
    fn count_independent_at_parse_level() {
        let many =
            r#"<rule clause="6.2.4.3" testNumber="3" status="failed" failedChecks="918"></rule>"#;
        let one =
            r#"<rule clause="6.2.4.3" testNumber="3" status="failed" failedChecks="1"></rule>"#;
        assert_eq!(failed_rules(many), failed_rules(one));
    }

    /// Every allow-list entry classifies as allowed; an unlisted rule does
    /// not.
    #[test]
    fn allow_list_membership() {
        for r in ALLOW_LIST {
            assert!(
                is_allowed(r.clause, r.test_number),
                "ALLOW_LIST entry {}/t{} must classify as allowed",
                r.clause,
                r.test_number,
            );
        }
        // A real PDF/A-4 rule that is NOT a PDF/X-4 contradiction (XMP
        // well-formedness) must be rejected — this is the injected
        // violation's rule.
        assert!(!is_allowed("6.7.2.1", "5"));
        assert!(!is_allowed("6.1.2", "2"));
    }

    /// The verdict splits failed rules into allowed vs disallowed buckets.
    #[test]
    fn verdict_partitions_allowed_and_disallowed() {
        let xml = r#"
<rule clause="6.1.2" testNumber="1" status="failed" failedChecks="1"></rule>
<rule clause="6.7.2.1" testNumber="5" status="failed" failedChecks="1"></rule>"#;
        let v = verdict_for(xml);
        assert!(v.allowed.contains(&("6.1.2".to_string(), "1".to_string())));
        assert!(v
            .disallowed
            .contains(&("6.7.2.1".to_string(), "5".to_string())));
    }

    /// `replace_all_bytes` is length-preserving for equal-length operands
    /// and substitutes every occurrence.
    #[test]
    fn replace_all_bytes_is_length_preserving() {
        let input = b"<rdf:RDF><rdf:Description/></rdf:RDF>";
        let out = replace_all_bytes(input, b"rdf:RDF", b"rdf:RDG");
        assert_eq!(out.len(), input.len());
        assert_eq!(out.windows(7).filter(|w| *w == b"rdf:RDG").count(), 2);
        assert!(!contains(&out, b"rdf:RDF"));
    }
}
