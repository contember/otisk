//! Issue 449 — the engine-side self-preflight pass is mode-aware.
//!
//! Issue 104 shipped a curated PDF/X-4 §6 preflight so callers get
//! findings without shelling out to veraPDF. Issue 448 then made the
//! emitter able to produce PDF/A-2b — at which point that pass started
//! reporting a **wrong** answer rather than merely an incomplete one:
//! rule PDFX-4.2 asserts `/GTS_PDFX`, which a correct A-2b file
//! deliberately does not carry.
//!
//! Issue 449 splits the rule table on
//! [`ConformanceTarget`](otisk::ConformanceTarget):
//!
//! * shared — box containment, `/TrimBox`, forbidden annotations,
//!   transparency-group `/CS`, image `/ColorSpace`, XMP stream presence;
//! * `PdfX4`-only — `/S /GTS_PDFX` (PDFX-4.2), Info-dict `/Trapped`
//!   (PDFX-4.7), `pdfxid:GTS_PDFXVersion` (PDFX-4.9);
//! * `PdfA2b`-only — `/S /GTS_PDFA1` (PDFA-2B.1), `pdfaid:part` = 2 +
//!   `pdfaid:conformance` = B (PDFA-2B.2), no `pdfxid:` / `pdf:Trapped`
//!   residue (PDFA-2B.3).
//!
//! `crates/otisk-pdf/src/pdf/preflight.rs` owns the byte-stand-in unit
//! tests (one positive + one negative per target-specific rule, in the
//! Issue 433-A injection style). This file is the end-to-end half: it
//! drives the real `otisk::Engine` at `PreflightLevel::Fail`, which is
//! the acceptance criterion's literal wording — *a correct A-2b render
//! reports zero failed rules*.

use otisk::pdf::{run_preflight, run_preflight_with_conformance, OutputIntent};
use otisk::{ColorProfile, ConformanceTarget, Engine, PreflightLevel, RenderError};

/// Enough surface — text, a background, a border, a nested block — that
/// a rule keyed on content (transparency groups, image colour spaces)
/// has something to look at.
const HTML: &str = "<html><body><h1>Konformita</h1><p>Příliš žluťoučký kůň \
                    úpěl ďábelské ódy.</p><div class=\"box\"><span>x</span></div></body></html>";
const CSS: &str = ".box { background: #eef; border: 1pt solid #334; padding: 4pt; } \
                   h1 { font-size: 18pt; } p { font-size: 11pt; }";

/// Render at `PreflightLevel::Fail` and return the bytes plus a report.
///
/// A `Fail`-level render that returns `Ok` has, by construction, passed
/// every rule against the real page geometry. The returned report re-runs
/// the same conformance-keyed rule table over the emitted bytes (with no
/// geometry, so only the byte-level rules speak), and the callers assert
/// it is empty too, so a future change to the gate cannot quietly turn the
/// acceptance test into a tautology.
fn render_at_fail_level(
    target: ConformanceTarget,
    profile: ColorProfile,
) -> (Vec<u8>, otisk::PreflightReport) {
    let engine = Engine::builder()
        .with_color_profile(profile)
        .with_conformance(target)
        .with_preflight(PreflightLevel::Fail)
        .build()
        .expect("engine builds");
    let bytes = match engine.render(HTML, CSS) {
        Ok(result) => result.bytes,
        Err(RenderError::Preflight(json)) => panic!(
            "{target:?} x {profile:?} render tripped PreflightLevel::Fail: \
             the self-preflight reported a failure on a correct file:\n{json}",
        ),
        Err(e) => panic!("{target:?} x {profile:?} render failed for an unrelated reason: {e}"),
    };
    let intent = match profile {
        ColorProfile::SrgbOnly => OutputIntent::Srgb,
        ColorProfile::Fogra39 => OutputIntent::Fogra39,
        ColorProfile::SwopV2 => OutputIntent::SwopV2,
    };
    let report = run_preflight_with_conformance(&bytes, &[], intent, target);
    (bytes, report)
}

/// **The acceptance test.** A correct PDF/A-2b render reports zero failed
/// rules at `PreflightLevel::Fail`, under every colour profile. Before
/// the split this render failed on PDFX-4.2 (`/GTS_PDFX` absent).
#[test]
fn issue_449_a2b_render_reports_zero_failed_rules_at_fail_level() {
    for profile in [
        ColorProfile::SrgbOnly,
        ColorProfile::Fogra39,
        ColorProfile::SwopV2,
    ] {
        let (bytes, report) = render_at_fail_level(ConformanceTarget::PdfA2b, profile);
        assert!(
            report.failed_rules.is_empty(),
            "A-2b x {profile:?}: expected zero failed rules, got {:#?}",
            report.failed_rules,
        );
        // The A-2b rules did not merely stay silent — the identification
        // surfaces they check are really in the bytes (Issue 448).
        for needle in [
            &b"/S /GTS_PDFA1"[..],
            b"<pdfaid:part>2</pdfaid:part>",
            b"<pdfaid:conformance>B</pdfaid:conformance>",
        ] {
            assert!(
                contains(&bytes, needle),
                "A-2b x {profile:?}: bytes must carry {:?}",
                String::from_utf8_lossy(needle),
            );
        }
        eprintln!(
            "ok    A-2b x {profile:?} PreflightLevel::Fail → {}",
            report.to_json()
        );
    }
}

/// The PDF/X-4 lane is unchanged: the default target still renders clean
/// at `PreflightLevel::Fail`, under every colour profile.
#[test]
fn issue_449_pdfx4_render_is_unchanged_at_fail_level() {
    for profile in [
        ColorProfile::SrgbOnly,
        ColorProfile::Fogra39,
        ColorProfile::SwopV2,
    ] {
        let (bytes, report) = render_at_fail_level(ConformanceTarget::PdfX4, profile);
        assert!(
            report.failed_rules.is_empty(),
            "X-4 x {profile:?}: expected zero failed rules, got {:#?}",
            report.failed_rules,
        );
        assert!(contains(&bytes, b"/S /GTS_PDFX"));
        assert!(contains(&bytes, b"/Trapped /False"));
        assert!(contains(
            &bytes,
            b"<pdfxid:GTS_PDFXVersion>PDF/X-4</pdfxid:GTS_PDFXVersion>"
        ));
        eprintln!(
            "ok    X-4  x {profile:?} PreflightLevel::Fail → {}",
            report.to_json()
        );
    }
}

/// The defect, pinned on real engine bytes: validating a correct A-2b
/// render against the **PDF/X-4** rule table (what `run_preflight` did
/// for every target before Issue 449) reports failures on a file that is
/// conformant. This is what the split fixes; if it ever stops firing,
/// the two tables have merged back together.
#[test]
fn issue_449_a2b_bytes_against_the_x4_table_still_report_the_wrong_answer() {
    let (bytes, _) = render_at_fail_level(ConformanceTarget::PdfA2b, ColorProfile::Fogra39);

    // `run_preflight` is the PDF/X-4 arm by definition. Empty geometry
    // keeps the two geometry-driven rules silent so only the byte-grep
    // rules — the ones that actually invert between the targets — speak.
    let wrong = run_preflight(&bytes, &[], OutputIntent::Fogra39);
    let wrong_ids: Vec<&str> = wrong.failed_rules.iter().map(|r| r.id).collect();
    assert!(
        wrong_ids.contains(&"PDFX-4.2"),
        "the X-4 table must still (wrongly) flag correct A-2b bytes on PDFX-4.2: {wrong_ids:?}",
    );
    assert!(
        wrong_ids.contains(&"PDFX-4.9"),
        "…and on PDFX-4.9 (no pdfxid: claim in an A-2b packet): {wrong_ids:?}",
    );

    // The same bytes against the right table: clean.
    let right = run_preflight_with_conformance(
        &bytes,
        &[],
        OutputIntent::Fogra39,
        ConformanceTarget::PdfA2b,
    );
    assert!(
        right.failed_rules.is_empty(),
        "the A-2b table must report zero failed rules on the same bytes, got {:#?}",
        right.failed_rules,
    );
    eprintln!("ok    same A-2b bytes, wrong table → {}", wrong.to_json());
    eprintln!("ok    same A-2b bytes, right table → {}", right.to_json());
}

/// Preflight stays observation-only under the A-2b target too: flipping
/// the level must not move a single byte. The `wasm_parity` corpus and
/// the visual goldens both rest on this for PDF/X-4 (Issue 104); Issue
/// 449 extends the guarantee to the second target.
#[test]
fn issue_449_a2b_preflight_is_observation_only() {
    let quiet = Engine::builder()
        .with_conformance(ConformanceTarget::PdfA2b)
        .build()
        .expect("engine builds")
        .render(HTML, CSS)
        .expect("render succeeds")
        .bytes;
    let (loud, _) = render_at_fail_level(ConformanceTarget::PdfA2b, ColorProfile::SrgbOnly);
    assert_eq!(
        quiet.len(),
        loud.len(),
        "preflight must not change the byte length",
    );
    assert_eq!(
        quiet, loud,
        "PreflightLevel::Fail must produce byte-identical output to PreflightLevel::None",
    );
}

/// The report's JSON stays parseable by the shape the `otisk` CLI consumes:
/// the same two top-level keys, the same per-entry fields. Issue 449
/// widened the `id` vocabulary with `PDFA-2B.*` but changed no key.
#[test]
fn issue_449_report_json_shape_is_stable_for_both_targets() {
    for target in [ConformanceTarget::PdfX4, ConformanceTarget::PdfA2b] {
        let (_, report) = render_at_fail_level(target, ColorProfile::Fogra39);
        let json = report.to_json();
        assert!(
            json.starts_with('{') && json.ends_with('}'),
            "{target:?}: {json}",
        );
        assert!(json.contains("\"failed_rules\":["), "{target:?}: {json}");
        assert!(json.contains("\"warnings\":["), "{target:?}: {json}");
        // A clean render says so, in both lanes.
        assert_eq!(
            json, "{\"failed_rules\":[],\"warnings\":[]}",
            "{target:?}: a clean render must serialise to the empty report",
        );
    }
}

/// Zero-dependency byte-substring search over the emitted PDF.
fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && needle.len() <= haystack.len()
        && haystack.windows(needle.len()).any(|w| w == needle)
}
