//! Issue 433-B — **full custom veraPDF PDF/X-4 validation profile gate.**
//!
//! ## Why this exists alongside the other two veraPDF gates
//!
//! * `verapdf_preflight.rs` — the PDF/A-4 (`-f 4`) proxy with the
//!   allow-list of documented PDF/A-4-vs-PDF/X-4 contradictions. NEGATIVE:
//!   "every PDF/A-4 rule we fail is a known contradiction".
//! * `verapdf_pdfx4_direct.rs` (Issue 433-A) — a Schematron *Policy* over
//!   the feature-extraction report. POSITIVE, but only over the descriptors
//!   the feature report surfaces (header, OutputIntent, Info keys, XMP).
//! * **This file (Issue 433-B)** — a real veraPDF **validation profile**
//!   (`xtask/pdfx4-profile.xml`) run via `verapdf -p <profile> -f <pdf>`.
//!   It runs over the *full parsed object model* (the same model the
//!   built-in PDF/A profiles use), encoding ISO 15930-7 DIRECTLY with zero
//!   false positives — it asserts no PDF/A-only rule, so a conformant
//!   PDF/X-4 file reports `isCompliant="true"`, `failedRules="0"` with NO
//!   allow-list. See the profile's own header for the per-rule rationale
//!   and `docs/verapdf.md` for how the gates fit together.
//!
//! ## What the profile asserts (and what it deliberately omits)
//!
//! | Requirement | Profile rule | Model object/property |
//! |---|---|---|
//! | header `%PDF-1.4`–`1.7` | 6.2.2 t1 | `CosDocument.{headerOffset,header}` |
//! | trailer `/Info` reference | 6.2.6 t1 | `CosDocument.containsInfo` |
//! | five named Info descriptors | 6.2.6 t2 | `CosInfo.{Title,Creator,Producer,CreationDate,ModDate}` |
//! | sixth Info key = Trapped | 6.2.6 t3 | `CosInfo.size == 6` |
//! | OutputIntent `/S /GTS_PDFX` + DestOutputProfile | 6.2.4 t1 | `PDOutputIntent.{S,destOutputProfileIndirect}` |
//! | DestOutputProfile colour model = CMYK | 6.2.4 t2 | `ICCOutputProfile.colorSpace` |
//! | no `pdfaid:` PDF/A claim | 6.2.4 t3 | `MainXMPPackage.containsPDFAIdentification` |
//! | transparency group blend space | 6.2.5 t1 | `PDPage.{containsTransparency,containsGroupCS}` |
//!
//! The five PDF/A-4-vs-PDF/X-4 contradictions (DEVIATIONS Issue 107) are
//! absent by construction — that is the whole point of an X-4-native
//! profile. Because the profile sees the full object model it also covers
//! the three requirements the 433-A feature-report Policy could not (the
//! trailer `/Info` reference, `/PieceInfo` absence via `containsInfo`, and
//! the per-page transparency-group blend space), so the
//! `pdfx4_strict_conformance.rs` byte-pins for those are now also asserted
//! here directly.
//!
//! ## Running locally
//!
//! Feature-gated behind `verapdf` and skips silently when `verapdf` is
//! absent from `PATH` (same convention as the sibling gates):
//!
//! ```text
//! cargo test -p otisk --features verapdf --locked \
//!   --test verapdf_pdfx4_profile -- --nocapture
//! ```

#![cfg(feature = "verapdf")]

use std::path::{Path, PathBuf};
use std::process::Command;

use otisk::{AssetResolver, ColorProfile, Engine, InMemoryResolver};

// -----------------------------------------------------------------------------
// Profile location
// -----------------------------------------------------------------------------

/// Repo-root-relative path to the Issue 433-B validation profile.
fn profile_file(manifest_dir: &Path) -> PathBuf {
    // `crates/otisk` → repo root is two levels up.
    manifest_dir
        .parent()
        .and_then(Path::parent)
        .expect("crates/otisk lives two levels under the repo root")
        .join("xtask")
        .join("pdfx4-profile.xml")
}

// -----------------------------------------------------------------------------
// Rendering (mirrors verapdf_pdfx4_direct.rs::render_brand_brochure — the
// FOGRA39 colour-management deliverable, byte-identical to the copy the other
// veraPDF gates validate).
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
// veraPDF `-p` invocation + report parsing
// -----------------------------------------------------------------------------

/// One `verapdf -p` run: the `failedRules` count off the `<details>`
/// element plus the `<errorMessage>` text of each failed check (so a test
/// can assert *which* rule fired, by its `[PDFX4-…]` tag, not just the
/// count).
struct ProfileOutcome {
    failed_rules: usize,
    messages: Vec<String>,
}

impl ProfileOutcome {
    fn passed(&self) -> bool {
        self.failed_rules == 0
    }
    fn mentions(&self, tag: &str) -> bool {
        self.messages.iter().any(|m| m.contains(tag))
    }
}

/// Write `pdf` to the per-target temp dir and run
/// `verapdf -p <profile> --format xml <path>`, returning the parsed
/// `<validationReport>` outcome.
///
/// With `-p`, veraPDF runs ONLY the custom profile's rules (it does not
/// also run any built-in PDF/A rule set), so `failedRules="0"` is the PASS
/// signal. veraPDF exits 1 whenever a file is non-compliant, so the exit
/// code is not the gate signal — we parse the report.
fn run_profile(
    verapdf: &Path,
    profile: &Path,
    pdf: &[u8],
    stem: &str,
) -> Result<ProfileOutcome, String> {
    let tmp_root = std::env::var_os("CARGO_TARGET_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    std::fs::create_dir_all(&tmp_root).map_err(|e| format!("mkdir {}: {e}", tmp_root.display()))?;
    let pdf_path = tmp_root.join(format!("pdfx4_profile_{stem}.pdf"));
    std::fs::write(&pdf_path, pdf).map_err(|e| format!("write {}: {e}", pdf_path.display()))?;

    let output = Command::new(verapdf)
        .arg("-p")
        .arg(profile)
        .arg("--format")
        .arg("xml")
        .arg(&pdf_path)
        .output()
        .map_err(|e| format!("spawn verapdf: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if !stdout.contains("<validationReport") {
        return Err(format!(
            "veraPDF produced no <validationReport> for {} (stdout:\n{stdout}\nstderr:\n{})",
            pdf_path.display(),
            String::from_utf8_lossy(&output.stderr),
        ));
    }
    Ok(parse_validation_report(&stdout))
}

/// Extract the verdict from veraPDF's `-p` XML: the `failedRules` count on
/// the `<details>` element plus the `<errorMessage>` text of each failed
/// `<check>`.
fn parse_validation_report(xml: &str) -> ProfileOutcome {
    let failed_rules = attr_after(xml, "<details", "failedRules")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    let mut messages = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<errorMessage>") {
        let after = &rest[start + "<errorMessage>".len()..];
        if let Some(end) = after.find("</errorMessage>") {
            messages.push(after[..end].to_string());
            rest = &after[end..];
        } else {
            break;
        }
    }
    ProfileOutcome {
        failed_rules,
        messages,
    }
}

/// Find `attr="…"` appearing after the first occurrence of `marker`. The
/// `<details>` start tag is on one line; we scan from the tag to the next
/// `>`.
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
// veraPDF can still parse the file to walk its object model.
// -----------------------------------------------------------------------------

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && needle.len() <= haystack.len()
        && haystack.windows(needle.len()).any(|w| w == needle)
}

/// Replace every non-overlapping occurrence of `from` with equal-length
/// `to`. Asserts length equality so the xref stays valid.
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

// PDF/A identification namespace URI veraPDF keys `containsPDFAIdentification`
// on, and the NPES PDF/X identification URI the engine actually emits. Both
// are 31 bytes, so swapping one for the other is length-preserving — it turns
// the engine's `pdfxid` block into a block veraPDF recognises as a *real*
// PDF/A identification, which a PDF/X-4 file must never carry.
const NPES_PDFX_NS: &[u8] = b"http://www.npes.org/pdfx/ns/id/";
const AIIM_PDFA_NS: &[u8] = b"http://www.aiim.org/pdfa/ns/id/";

// -----------------------------------------------------------------------------
// Acceptance test 1 — the conformant Phase-4 deliverable PASSES the profile
// -----------------------------------------------------------------------------

/// `brand_brochure` (the FOGRA39 colour-management deliverable) must be
/// `isCompliant` against the PDF/X-4 validation profile with **zero**
/// failed rules — every ISO 15930-7 requirement the profile asserts is
/// satisfied, and the profile asserts no PDF/A-only rule, so there is no
/// allow-list.
#[test]
fn pdfx4_profile_passes_brand_brochure() {
    let Some(verapdf) = verapdf_binary() else {
        eprintln!("SKIP  verapdf binary not found on PATH (see module docs).");
        return;
    };
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let profile = profile_file(&manifest_dir);
    assert!(
        profile.is_file(),
        "profile must exist at {}",
        profile.display()
    );

    let pdf = render_brand_brochure(&manifest_dir);
    let outcome = run_profile(&verapdf, &profile, &pdf, "brochure_clean").expect("profile run");
    assert!(
        outcome.passed(),
        "brand_brochure must PASS the PDF/X-4 validation profile with 0 failed rules \
         (no allow-list); got {} failure(s): {:?}",
        outcome.failed_rules,
        outcome.messages,
    );
    eprintln!("ok    brand_brochure — PDF/X-4 profile PASS (0 failed rules, no allow-list)");
}

// -----------------------------------------------------------------------------
// Acceptance test 2 — the profile FAILS on each of the four injected violations
// -----------------------------------------------------------------------------

/// Each injected violation is a positive ISO 15930-7 requirement. All four
/// are byte-length-preserving in-place mutations so the xref stays valid
/// and veraPDF can still walk the (now-mangled) object model.
#[test]
fn pdfx4_profile_fails_on_injected_violations() {
    let Some(verapdf) = verapdf_binary() else {
        eprintln!("SKIP  verapdf binary not found on PATH (see module docs).");
        return;
    };
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let profile = profile_file(&manifest_dir);
    let pristine = render_brand_brochure(&manifest_dir);

    // Sanity: pristine passes before any injection.
    let clean = run_profile(&verapdf, &profile, &pristine, "inject_baseline").expect("profile run");
    assert!(
        clean.passed(),
        "pristine brand_brochure must pass before injection; got: {:?}",
        clean.messages,
    );

    // (i) header mangled to a non-1.x value. `%PDF-1.7` → `%PDF-2.0`.
    //     Asserts rule 6.2.2 t1 (PDFX4-HEADER).
    {
        assert!(
            contains(&pristine, b"%PDF-1.7"),
            "fixture must start %PDF-1.7"
        );
        let mangled = replace_all_bytes(&pristine, b"%PDF-1.7", b"%PDF-2.0");
        let o = run_profile(&verapdf, &profile, &mangled, "inject_header").expect("profile run");
        assert!(
            !o.passed() && o.mentions("PDFX4-HEADER"),
            "(i) a non-1.x header must FAIL the profile via PDFX4-HEADER; got {} failure(s): {:?}",
            o.failed_rules,
            o.messages,
        );
        eprintln!(
            "ok    (i) mangled header → FAIL ({} rule(s))",
            o.failed_rules
        );
    }

    // (ii) OutputIntent `/S /GTS_PDFX` stripped. `GTS_PDFX` → `GTS_PDFY`
    //      removes the subtype the profile keys on. Asserts rule 6.2.4 t1
    //      (PDFX4-OUTPUTINTENT).
    {
        assert!(
            contains(&pristine, b"GTS_PDFX"),
            "fixture must carry GTS_PDFX"
        );
        let mangled = replace_all_bytes(&pristine, b"GTS_PDFX", b"GTS_PDFY");
        let o =
            run_profile(&verapdf, &profile, &mangled, "inject_outputintent").expect("profile run");
        assert!(
            !o.passed() && o.mentions("PDFX4-OUTPUTINTENT"),
            "(ii) stripping /S /GTS_PDFX must FAIL via PDFX4-OUTPUTINTENT; got {} failure(s): {:?}",
            o.failed_rules,
            o.messages,
        );
        eprintln!(
            "ok    (ii) stripped OutputIntent subtype → FAIL ({} rule(s))",
            o.failed_rules
        );
    }

    // (iii) a real `pdfaid:` PDF/A claim injected. Renaming the XMP
    //       identification *prefix* alone is invisible to the object model
    //       (veraPDF keys on the namespace URI, not the prefix), so we swap
    //       the engine's NPES PDF/X id namespace URI for the genuine AIIM
    //       PDF/A id namespace URI — both 31 bytes, length-preserving. That
    //       turns the block into one veraPDF recognises as a PDF/A
    //       identification, which a PDF/X-4 file must never carry. Asserts
    //       rule 6.2.4 t3 (PDFX4-XMP).
    {
        assert!(
            contains(&pristine, NPES_PDFX_NS),
            "fixture XMP must declare the NPES pdfxid namespace"
        );
        let mangled = replace_all_bytes(&pristine, NPES_PDFX_NS, AIIM_PDFA_NS);
        let o = run_profile(&verapdf, &profile, &mangled, "inject_pdfaid").expect("profile run");
        assert!(
            !o.passed() && o.mentions("PDFX4-XMP"),
            "(iii) a real pdfaid: PDF/A claim must FAIL via PDFX4-XMP; got {} failure(s): {:?}",
            o.failed_rules,
            o.messages,
        );
        eprintln!(
            "ok    (iii) pdfaid claim injected → FAIL ({} rule(s))",
            o.failed_rules
        );
    }

    // (iv) a required Info descriptor removed. `/Title` → `/Titlx` drops the
    //      key (the model's CosInfo.Title getter goes null). Asserts rule
    //      6.2.6 t2 (PDFX4-INFO).
    {
        assert!(
            contains(&pristine, b"/Title"),
            "fixture Info must carry /Title"
        );
        let mangled = replace_all_bytes(&pristine, b"/Title", b"/Titlx");
        let o = run_profile(&verapdf, &profile, &mangled, "inject_info").expect("profile run");
        assert!(
            !o.passed() && o.mentions("PDFX4-INFO"),
            "(iv) removing /Title must FAIL via PDFX4-INFO; got {} failure(s): {:?}",
            o.failed_rules,
            o.messages,
        );
        eprintln!(
            "ok    (iv) removed Info descriptor → FAIL ({} rule(s))",
            o.failed_rules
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
    fn parses_failed_rules_count_and_messages() {
        let xml = r#"
<report>
  <validationReport isCompliant="false">
    <details passedRules="6" failedRules="2" passedChecks="6" failedChecks="2">
      <rule clause="6.2.2" testNumber="1" status="failed">
        <check status="failed"><errorMessage>[PDFX4-HEADER] bad header</errorMessage></check>
      </rule>
      <rule clause="6.2.6" testNumber="2" status="failed">
        <check status="failed"><errorMessage>[PDFX4-INFO] missing /Title</errorMessage></check>
      </rule>
    </details>
  </validationReport>
</report>"#;
        let o = parse_validation_report(xml);
        assert_eq!(o.failed_rules, 2);
        assert!(!o.passed());
        assert!(o.mentions("PDFX4-HEADER"));
        assert!(o.mentions("PDFX4-INFO"));
        assert!(!o.mentions("PDFX4-OUTPUTINTENT"));
    }

    #[test]
    fn zero_failed_rules_is_a_pass() {
        let xml = r#"<validationReport isCompliant="true"><details passedRules="8" failedRules="0" passedChecks="9" failedChecks="0"></details></validationReport>"#;
        let o = parse_validation_report(xml);
        assert_eq!(o.failed_rules, 0);
        assert!(o.passed());
        assert!(o.messages.is_empty());
    }

    #[test]
    fn replace_all_bytes_is_length_preserving() {
        let input = b"%PDF-1.7 ... GTS_PDFX ... http://www.npes.org/pdfx/ns/id/";
        let out = replace_all_bytes(input, NPES_PDFX_NS, AIIM_PDFA_NS);
        assert_eq!(out.len(), input.len());
        assert!(contains(&out, AIIM_PDFA_NS));
        assert!(!contains(&out, NPES_PDFX_NS));
    }

    #[test]
    fn pdfa_and_pdfx_namespace_uris_are_same_length() {
        assert_eq!(NPES_PDFX_NS.len(), AIIM_PDFA_NS.len());
    }
}
