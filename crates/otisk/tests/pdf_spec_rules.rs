//! Issue 283 — PDF 32000-1 spec-rules gate.
//!
//! Walks every committed PDF in the corpus (10 examples + any
//! committed visual_regression goldens) through `qpdf --json`, then
//! applies a growable set of `SpecRule` implementations to the
//! resulting COS object tree. The integration test fails with a
//! single aggregated report listing every (rule × PDF × object)
//! violation.
//!
//! The gate exists to close the gap Issue 282 surfaced: PDF/A-4
//! veraPDF, `qpdf --check`, `pdfinfo`, `pdftotext`, the engine
//! `wasm_parity` / `visual_regression` / `examples` test gates, and
//! four locked-in regression tests ALL passed on the brand-brochure
//! despite the PDF carrying a forbidden DeviceN `/All` colour space
//! (PDF 32000-1:2008 §8.6.6.5). Only Acrobat 2025 caught it (Issue
//! 163, externally blocked). The growable rule list here is the
//! engine-side strict oracle that fills the gap.
//!
//! ## Module layout
//!
//! The per-rule implementations live in `pdf_spec_rules/` next to
//! this file. Rust's integration-test convention treats subdirs
//! under `tests/` as not-a-test, so we include them via an explicit
//! `#[path = ...]` mod attribute below.
//!
//! ## qpdf prerequisite
//!
//! The harness shells out to `qpdf --json`. Install via `brew install
//! qpdf` (macOS) or your OS package manager. The test panics with an
//! actionable message if `qpdf` isn't on `PATH`.

use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "pdf_spec_rules/mod.rs"]
mod rules;

use rules::{
    devicen_array_well_formed::DeviceNArrayWellFormed, no_all_in_devicen::NoAllInDeviceN,
    output_intent_required_keys::OutputIntentRequiredKeys, page_boxes_nested::PageBoxesNested,
    separation_array_well_formed::SeparationArrayWellFormed, SpecRule, Violation,
};

/// The full set of rules the gate enforces. Adding a rule is a
/// two-line change: a new module under `pdf_spec_rules/` and one
/// entry here.
fn all_rules() -> Vec<Box<dyn SpecRule>> {
    vec![
        Box::new(NoAllInDeviceN),
        Box::new(SeparationArrayWellFormed),
        Box::new(DeviceNArrayWellFormed),
        Box::new(OutputIntentRequiredKeys),
        Box::new(PageBoxesNested),
    ]
}

/// Repo root: `<CARGO_MANIFEST_DIR>/../../`. Mirrors `tests/examples.rs`.
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .map(PathBuf::from)
        .expect("`crates/otisk` lives two levels under the repo root")
}

/// Same slug list `tests/examples.rs` keeps — explicit so dropping a
/// new example without updating both lists is a deliberate edit.
const EXAMPLE_SLUGS: &[&str] = &[
    "book",
    "brand-brochure",
    "business-card",
    "contract",
    "data-table",
    "invoice",
    "letterhead",
    "paper",
    "poster",
    "report-with-notes",
    "vertical-jp",
];

/// Discover every committed PDF the gate should walk. Sources:
///   A. `examples/<slug>/output.pdf` — 10 deliverables.
///   B. `crates/otisk/tests/fixtures/visual/*.pdf` — chrome /
///      weasy reference PDFs committed alongside the visual fixtures.
///      Not engine output, but they're real-world PDFs in the corpus
///      and the gate exercising itself against them proves the rule
///      list does not flag legitimate non-engine PDFs.
fn collect_pdfs() -> Vec<PathBuf> {
    let root = repo_root();
    let mut pdfs: Vec<PathBuf> = Vec::new();
    for slug in EXAMPLE_SLUGS {
        let p = root.join("examples").join(slug).join("output.pdf");
        if p.is_file() {
            pdfs.push(p);
        }
    }
    let visual_dir = root.join("crates/otisk/tests/fixtures/visual");
    if visual_dir.is_dir() {
        let mut visual_pdfs: Vec<PathBuf> = std::fs::read_dir(&visual_dir)
            .expect("read fixtures/visual/")
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("pdf"))
            .collect();
        visual_pdfs.sort();
        pdfs.extend(visual_pdfs);
    }
    pdfs
}

/// Run `qpdf --json <pdf>` and return the parsed JSON. Panics with
/// an actionable message if `qpdf` is missing from PATH; panics with
/// stderr quoted if qpdf reports a problem with the PDF.
fn qpdf_json(pdf_path: &Path) -> serde_json::Value {
    let output = Command::new("qpdf")
        .arg("--json")
        .arg(pdf_path)
        .output()
        .expect(
            "qpdf binary not found in PATH — install via `brew install qpdf` (macOS) \
             or your OS equivalent. The PDF spec-rules gate (tests/pdf_spec_rules.rs) \
             shells out to qpdf to walk the COS object tree.",
        );
    if !output.status.success() {
        panic!(
            "qpdf --json failed on {pdf:?}:\nstderr: {stderr}",
            pdf = pdf_path,
            stderr = String::from_utf8_lossy(&output.stderr)
        );
    }
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|e| panic!("qpdf --json output for {pdf_path:?} is not valid JSON: {e}"))
}

/// Single integration entry point — walks every PDF in the corpus
/// through every rule and asserts the aggregated violation list is
/// empty. A failure here is a real bug: STOP and surface it, do not
/// relax the rule.
#[test]
fn spec_rules_gate_passes_on_corpus() {
    let rules = all_rules();
    let pdfs = collect_pdfs();
    assert!(
        !pdfs.is_empty(),
        "no PDFs found to inspect — expected at least the 10 examples/*/output.pdf deliverables"
    );

    // qpdf is provisioned on the Linux corpus/visual jobs, but not the
    // macOS/Windows `test` matrix (which still compiles and runs this
    // test). Skip the gate gracefully when the binary is absent rather
    // than panicking in `qpdf_json` — mirroring the pdfium round-trip
    // tests' degrade-to-skip behaviour. On the Linux job qpdf is present,
    // so the gate still runs in full there.
    if Command::new("qpdf").arg("--version").output().is_err() {
        eprintln!(
            "  skipping PDF spec-rules gate — `qpdf` not found on PATH \
             (install via `brew install qpdf` or your OS package manager)"
        );
        return;
    }

    let mut violations: Vec<Violation> = Vec::new();
    for pdf in &pdfs {
        let json = qpdf_json(pdf);
        for rule in &rules {
            violations.extend(rule.check(pdf, &json));
        }
    }

    if !violations.is_empty() {
        let rendered: Vec<String> = violations.iter().map(|v| v.render()).collect();
        panic!(
            "PDF 32000-1 spec-rules gate fired {n} violation(s) across {p} PDF(s) × {r} rule(s):\n  {body}",
            n = violations.len(),
            p = pdfs.len(),
            r = rules.len(),
            body = rendered.join("\n  ")
        );
    }
}
