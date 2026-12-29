//! Issue 433-A — **direct PDF/X-4 (ISO 15930-7) conformance gate.**
//!
//! ## Why this exists alongside `verapdf_preflight.rs`
//!
//! `verapdf_preflight.rs` validates the engine's output against veraPDF's
//! **PDF/A-4** profile and tolerates the six documented
//! PDF/A-4-vs-PDF/X-4 contradictions via an allow-list. That gate is a
//! *negative* proxy: it proves "every PDF/A-4 rule we fail is a known
//! contradiction", but it does **not positively assert** the ISO 15930-7
//! requirements that PDF/A-4 happens not to also check (or that PDF/A-4
//! actively contradicts — e.g. the `%PDF-1.x` header, the six Info
//! descriptors, the `pdfxid:` XMP claim).
//!
//! This file is the **positive** half (Issue 433-A Task 2a): a veraPDF
//! **Policy** (`xtask/pdfx4.policy.sch`, a Schematron) run over veraPDF's
//! *feature-extraction* report. Each schematron rule asserts a positive
//! PDF/X-4 requirement the feature report surfaces:
//!
//! | Property | Feature report element | Policy pattern |
//! |---|---|---|
//! | header `%PDF-1.4`–`1.7` | `lowLevelInfo/pdfVersion` | `pdfx4-header-version` |
//! | OutputIntent `/S /GTS_PDFX` + DestOutputProfile | `outputIntents/outputIntent/{subtype,destOutputIntent}` | `pdfx4-output-intent` |
//! | DestOutputProfile colour model = CMYK | `iccProfiles/iccProfile/dataColorSpace` | `pdfx4-dest-profile-colour-model` |
//! | Info descriptors | `informationDict/entry/@key` | `pdfx4-info-descriptors` |
//! | XMP `pdfxid:GTS_PDFXVersion` + no `pdfaid:` | `metadata/xmpPackage/...` | `pdfx4-xmp-pdfxid` |
//!
//! ## The direct gate is a UNION
//!
//! `direct gate = Policy(feature report) ∪ byte-pins(pdfx4_strict_conformance.rs)`.
//! A handful of PDF/X-4 requirements are **not** in the feature report —
//! the trailer `/Info` *reference*, the `/PieceInfo` absence, and the
//! per-page transparency-group blend space — so those stay pinned
//! structurally in `pdfx4_strict_conformance.rs`. This file covers the
//! five descriptor classes the feature report does surface, and proves
//! the Policy FAILS on each of the four acceptance injection cases.
//!
//! ## Running locally
//!
//! Feature-gated behind `verapdf` *and* skips silently when `verapdf` is
//! absent from `PATH` (same convention as `verapdf_preflight.rs`):
//!
//! ```text
//! cargo test -p otisk --features verapdf --locked \
//!   --test verapdf_pdfx4_direct -- --nocapture
//! ```

#![cfg(feature = "verapdf")]

use std::path::{Path, PathBuf};
use std::process::Command;

use otisk::{AssetResolver, ColorProfile, Engine, InMemoryResolver};

// -----------------------------------------------------------------------------
// Feature categories the policy needs from the feature report. Anything the
// policy contexts touch must be extracted; keep in sync with the `-x` list in
// `xtask/verapdf.sh`'s policy invocation.
// -----------------------------------------------------------------------------

const EXTRACT_FEATURES: &str = "informationDict,outputIntent,iccProfile,metadata,lowLevelInfo";

/// Repo-root-relative path to the Issue 433-A policy schematron.
fn policy_file(manifest_dir: &Path) -> PathBuf {
    // `crates/otisk` → repo root is two levels up.
    manifest_dir
        .parent()
        .and_then(Path::parent)
        .expect("crates/otisk lives two levels under the repo root")
        .join("xtask")
        .join("pdfx4.policy.sch")
}

// -----------------------------------------------------------------------------
// Rendering (mirrors verapdf_preflight.rs::render_fixture for brand_brochure)
// -----------------------------------------------------------------------------

fn brand_brochure_resolver() -> Box<dyn AssetResolver> {
    let mut r = InMemoryResolver::new();
    r.add(
        "CoatedFOGRA39.icc",
        otisk::color::IccProfile::fogra39().bytes().to_vec(),
    );
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let png = std::fs::read(manifest_dir.join("tests/fixtures/visual/assets/logo.png"))
        .expect("read tests/fixtures/visual/assets/logo.png");
    r.add("assets/logo.png", png);
    Box::new(r)
}

/// Render `brand_brochure` under the FOGRA39 output intent — the
/// Phase-4 colour-management deliverable, byte-identical to the copy
/// `verapdf_preflight.rs` and `pdfx4_strict_conformance.rs` validate.
fn render_brand_brochure(manifest_dir: &Path) -> Vec<u8> {
    let html =
        std::fs::read_to_string(manifest_dir.join("tests/fixtures/visual/brand_brochure.html"))
            .expect("read brand_brochure.html");
    let css =
        std::fs::read_to_string(manifest_dir.join("tests/fixtures/visual/brand_brochure.css"))
            .expect("read brand_brochure.css");
    let engine = Engine::builder()
        .with_asset_resolver(brand_brochure_resolver())
        .with_color_profile(ColorProfile::Fogra39)
        .build()
        .expect("engine builder");
    engine
        .render(&html, &css)
        .expect("brand_brochure must render under FOGRA39")
        .bytes
}

// -----------------------------------------------------------------------------
// veraPDF policy invocation + report parsing
// -----------------------------------------------------------------------------

/// One veraPDF policy run: how many schematron assertions FAILED, and the
/// `<message>` text of each failure (so a test can assert *which* rule
/// fired, not just the count).
struct PolicyOutcome {
    failed_checks: usize,
    messages: Vec<String>,
}

impl PolicyOutcome {
    fn passed(&self) -> bool {
        self.failed_checks == 0
    }
    fn mentions(&self, tag: &str) -> bool {
        self.messages.iter().any(|m| m.contains(tag))
    }
}

/// Write `pdf` to the per-target temp dir and run veraPDF in feature
/// mode with the PDF/X-4 policy. Returns the parsed `<policyReport>`
/// outcome.
///
/// veraPDF exits 1 whenever the underlying PDF/A validation is
/// non-compliant (our PDF/X-4 files always are — they are not PDF/A), so
/// the exit code is *not* the gate signal. We parse the independent
/// `<policyReport failedChecks="N">` the Schematron produces over the
/// feature report.
fn run_policy(
    verapdf: &Path,
    policy: &Path,
    pdf: &[u8],
    stem: &str,
) -> Result<PolicyOutcome, String> {
    let tmp_root = std::env::var_os("CARGO_TARGET_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    std::fs::create_dir_all(&tmp_root).map_err(|e| format!("mkdir {}: {e}", tmp_root.display()))?;
    let pdf_path = tmp_root.join(format!("pdfx4_direct_{stem}.pdf"));
    std::fs::write(&pdf_path, pdf).map_err(|e| format!("write {}: {e}", pdf_path.display()))?;

    let output = Command::new(verapdf)
        .arg("--off") // feature mode — validation report is ignored, policy keys off features
        .arg("--format")
        .arg("xml")
        .arg("-x")
        .arg(EXTRACT_FEATURES)
        .arg("--policyfile")
        .arg(policy)
        .arg(&pdf_path)
        .output()
        .map_err(|e| format!("spawn verapdf: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if !stdout.contains("<policyReport") {
        return Err(format!(
            "veraPDF produced no <policyReport> for {} (stdout:\n{stdout}\nstderr:\n{})",
            pdf_path.display(),
            String::from_utf8_lossy(&output.stderr),
        ));
    }
    Ok(parse_policy_report(&stdout))
}

/// Extract the policy verdict from veraPDF's XML: the `failedChecks`
/// count on the `<policyReport>` element plus the `<message>` text of
/// each failed `<check>`.
///
/// veraPDF's policy report records only the FAILED assertions (a passing
/// schematron assert produces no `<check>` and does not increment
/// `passedChecks`), so `failedChecks="0"` is the PASS signal.
fn parse_policy_report(xml: &str) -> PolicyOutcome {
    let failed_checks = attr_after(xml, "<policyReport", "failedChecks")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    let mut messages = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<message>") {
        let after = &rest[start + "<message>".len()..];
        if let Some(end) = after.find("</message>") {
            messages.push(after[..end].to_string());
            rest = &after[end..];
        } else {
            break;
        }
    }
    PolicyOutcome {
        failed_checks,
        messages,
    }
}

/// Find `attr="…"` appearing *after* the first occurrence of `marker`.
/// The `<policyReport>` start tag spans several lines, so we scan from
/// the tag to the next `>`.
fn attr_after<'a>(xml: &'a str, marker: &str, attr: &str) -> Option<&'a str> {
    let from = xml.find(marker)? + marker.len();
    let tag_end = xml[from..].find('>')? + from;
    let tag = &xml[from..tag_end];
    let needle = format!("{attr}=\"");
    let start = tag.find(&needle)? + needle.len();
    let rest = &tag[start..];
    let end = rest.find('"')?;
    Some(&rest[..end])
}

fn verapdf_binary() -> Option<PathBuf> {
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

// -----------------------------------------------------------------------------
// Byte helpers (zero-dep) for the injected-violation cases. Every mutation
// below is byte-length-preserving so the classic xref table stays valid and
// veraPDF can still parse the file to extract its features.
// -----------------------------------------------------------------------------

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && needle.len() <= haystack.len()
        && haystack.windows(needle.len()).any(|w| w == needle)
}

/// Replace every non-overlapping occurrence of `from` with equal-length
/// `to`. Asserts length equality at the call site to keep the xref valid.
fn replace_all_bytes(input: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    assert_eq!(from.len(), to.len(), "injection must be length-preserving");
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
// Acceptance test 1 — the conformant Phase-4 deliverable PASSES the gate
// -----------------------------------------------------------------------------

/// `brand_brochure` (the FOGRA39 colour-management deliverable) must
/// produce **zero** failed policy checks — every positive ISO 15930-7
/// requirement the feature report surfaces is satisfied.
#[test]
fn pdfx4_direct_gate_passes_brand_brochure() {
    let Some(verapdf) = verapdf_binary() else {
        eprintln!(
            "SKIP  verapdf binary not found on PATH (see module docs / verapdf_preflight.rs)."
        );
        return;
    };
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let policy = policy_file(&manifest_dir);
    assert!(
        policy.is_file(),
        "policy schematron must exist at {}",
        policy.display()
    );

    let pdf = render_brand_brochure(&manifest_dir);
    let outcome = run_policy(&verapdf, &policy, &pdf, "brochure_clean").expect("policy run");
    assert!(
        outcome.passed(),
        "brand_brochure must PASS the direct PDF/X-4 policy with 0 failed checks; \
         got {} failure(s): {:?}",
        outcome.failed_checks,
        outcome.messages,
    );
    eprintln!("ok    brand_brochure — direct PDF/X-4 policy PASS (0 failed checks)");
}

// -----------------------------------------------------------------------------
// Acceptance test 2 — the gate FAILS on each of the four injected violations
// -----------------------------------------------------------------------------

/// Each injected violation is a positive ISO 15930-7 requirement the
/// PDF/A-4 proxy gate does **not** assert. All four are byte-length-
/// preserving in-place mutations so the xref stays valid and veraPDF can
/// still extract the (now-mangled) feature report.
#[test]
fn pdfx4_direct_gate_fails_on_injected_violations() {
    let Some(verapdf) = verapdf_binary() else {
        eprintln!("SKIP  verapdf binary not found on PATH (see module docs).");
        return;
    };
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let policy = policy_file(&manifest_dir);
    let pristine = render_brand_brochure(&manifest_dir);

    // Sanity: pristine passes before any injection.
    let clean = run_policy(&verapdf, &policy, &pristine, "inject_baseline").expect("policy run");
    assert!(
        clean.passed(),
        "pristine brand_brochure must pass before injection; got: {:?}",
        clean.messages,
    );

    // (i) header mangled to a non-1.x value. `%PDF-1.7` → `%PDF-2.0`
    //     (length-preserving). Asserts pattern `pdfx4-header-version`.
    {
        assert!(
            contains(&pristine, b"%PDF-1.7"),
            "fixture must start %PDF-1.7"
        );
        let mangled = replace_all_bytes(&pristine, b"%PDF-1.7", b"%PDF-2.0");
        let o = run_policy(&verapdf, &policy, &mangled, "inject_header").expect("policy run");
        assert!(
            !o.passed() && o.mentions("PDFX4-HEADER"),
            "(i) a non-1.x header must FAIL the gate via PDFX4-HEADER; got {} failure(s): {:?}",
            o.failed_checks,
            o.messages,
        );
        eprintln!(
            "ok    (i) mangled header → FAIL ({} checks)",
            o.failed_checks
        );
    }

    // (ii) OutputIntent `/S /GTS_PDFX` stripped. `GTS_PDFX` → `GTS_PDFY`
    //      (length-preserving) removes the subtype the policy keys on.
    //      Asserts pattern `pdfx4-output-intent`.
    {
        assert!(
            contains(&pristine, b"GTS_PDFX"),
            "fixture must carry GTS_PDFX"
        );
        let mangled = replace_all_bytes(&pristine, b"GTS_PDFX", b"GTS_PDFY");
        let o = run_policy(&verapdf, &policy, &mangled, "inject_outputintent").expect("policy run");
        assert!(
            !o.passed() && o.mentions("PDFX4-OUTPUTINTENT"),
            "(ii) stripping /S /GTS_PDFX must FAIL via PDFX4-OUTPUTINTENT; got {} failure(s): {:?}",
            o.failed_checks,
            o.messages,
        );
        eprintln!(
            "ok    (ii) stripped OutputIntent subtype → FAIL ({} checks)",
            o.failed_checks
        );
    }

    // (iii) a `pdfaid:` PDF/A claim added. Rename the XMP identification
    //       prefix `pdfxid` → `pdfaid` (both 6 chars, length-preserving):
    //       the XMP now carries `pdfaid:`-prefixed elements, which the
    //       engine must never emit. Asserts pattern `pdfx4-xmp-pdfxid`'s
    //       absence clause.
    {
        assert!(
            contains(&pristine, b"pdfxid"),
            "fixture XMP must declare pdfxid"
        );
        let mangled = replace_all_bytes(&pristine, b"pdfxid", b"pdfaid");
        let o = run_policy(&verapdf, &policy, &mangled, "inject_pdfaid").expect("policy run");
        assert!(
            !o.passed() && o.mentions("PDFX4-XMP"),
            "(iii) a pdfaid: claim must FAIL via PDFX4-XMP; got {} failure(s): {:?}",
            o.failed_checks,
            o.messages,
        );
        eprintln!(
            "ok    (iii) pdfaid claim added → FAIL ({} checks)",
            o.failed_checks
        );
    }

    // (iv) a required Info descriptor removed. `/Title` → `/Titlx`
    //      (length-preserving) drops the Info key from the feature
    //      report. Asserts pattern `pdfx4-info-descriptors`.
    {
        assert!(
            contains(&pristine, b"/Title"),
            "fixture Info must carry /Title"
        );
        let mangled = replace_all_bytes(&pristine, b"/Title", b"/Titlx");
        let o = run_policy(&verapdf, &policy, &mangled, "inject_info").expect("policy run");
        assert!(
            !o.passed() && o.mentions("PDFX4-INFO"),
            "(iv) removing /Title must FAIL via PDFX4-INFO; got {} failure(s): {:?}",
            o.failed_checks,
            o.messages,
        );
        eprintln!(
            "ok    (iv) removed Info descriptor → FAIL ({} checks)",
            o.failed_checks
        );
    }
}

// -----------------------------------------------------------------------------
// Unit tests for the report parser (run without veraPDF present)
// -----------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_failed_checks_count_and_messages() {
        let xml = r#"
<report>
  <policyReport xmlns:vera="http://www.verapdf.org/MachineReadableReport"
                passedChecks="0"
                failedChecks="2">
    <passedChecks/>
    <failedChecks>
      <check status="failed" test="x" location="y">
        <message>[PDFX4-HEADER] bad header</message>
      </check>
      <check status="failed" test="z" location="w">
        <message>[PDFX4-INFO] missing /Title</message>
      </check>
    </failedChecks>
  </policyReport>
</report>"#;
        let o = parse_policy_report(xml);
        assert_eq!(o.failed_checks, 2);
        assert!(!o.passed());
        assert!(o.mentions("PDFX4-HEADER"));
        assert!(o.mentions("PDFX4-INFO"));
        assert!(!o.mentions("PDFX4-OUTPUTINTENT"));
    }

    #[test]
    fn zero_failed_checks_is_a_pass() {
        let xml = r#"<policyReport passedChecks="0" failedChecks="0"><passedChecks/><failedChecks/></policyReport>"#;
        let o = parse_policy_report(xml);
        assert_eq!(o.failed_checks, 0);
        assert!(o.passed());
        assert!(o.messages.is_empty());
    }

    #[test]
    fn replace_all_bytes_is_length_preserving() {
        let input = b"%PDF-1.7 ... GTS_PDFX ... pdfxid:Foo";
        let out = replace_all_bytes(input, b"GTS_PDFX", b"GTS_PDFY");
        assert_eq!(out.len(), input.len());
        assert!(contains(&out, b"GTS_PDFY"));
        assert!(!contains(&out, b"GTS_PDFX"));
    }
}
