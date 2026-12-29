//! Issue 450 — **PDF/A-2b (ISO 19005-2 level B) conformance gate.**
//!
//! ## Why this gate is so much cheaper than its PDF/X-4 siblings
//!
//! veraPDF ships **no PDF/X-4 validation profile**, so the three X-4 gates
//! in this directory are all workarounds:
//!
//! * `verapdf_preflight.rs` — `verapdf -f 4` (PDF/A-4) as a *proxy*, with
//!   the Issue 433 allow-list of six documented PDF/A-4-vs-PDF/X-4
//!   contradictions. Negative framing.
//! * `verapdf_pdfx4_direct.rs` — Issue 433-A, a Schematron *Policy* over
//!   the feature-extraction report.
//! * `verapdf_pdfx4_profile.rs` — Issue 433-B, a hand-authored custom
//!   validation profile (`xtask/pdfx4-profile.xml`).
//!
//! **None of that applies here.** `verapdf -f 2b` validates PDF/A-2b
//! *directly and natively*: it is the reference implementation of the
//! standard the file claims. So this gate has **no allow-list, no
//! expected-failure count and no custom profile** — it asserts
//! `failedRules="0"` and `isCompliant="true"` outright, and any failure is
//! a genuine ISO 19005-2 violation.
//!
//! ## What is validated
//!
//! `brand_brochure` — the Phase-4 colour-management deliverable (CMYK
//! fills, spot colorants, overprint, transparency groups, an untagged
//! PNG, links, footnotes) — rendered under
//! [`ConformanceTarget::PdfA2b`](otisk::ConformanceTarget::PdfA2b) ×
//! **both** output intents:
//!
//! * × [`ColorProfile::Fogra39`](otisk::ColorProfile::Fogra39) — the
//!   Issue 450 case.
//! * × [`ColorProfile::SrgbOnly`](otisk::ColorProfile::SrgbOnly) — added
//!   by **Issue 451**. Under sRGB the document used to trip §6.2.4.3 t3
//!   with four checks, because the spot ink's and the registration
//!   mark's `/Separation` colour spaces declared a `/DeviceCMYK`
//!   *alternate* regardless of the intent. Issue 451 makes the alternate
//!   follow the OutputIntent.
//!
//! Running both is what makes the lane load-bearing: fogra39 proves the
//! CMYK alternates survive where a profile backs them, sRGB proves they
//! are not emitted where nothing does.
//!
//! **Issue 452** adds a second fixture, `svg_gradient_cmyk`, at both
//! intents — the SVG-payload counterpart of the same invariant. It is
//! the one place in this file that does **not** assert
//! `failedRules="0"`: the fixture carries an unrelated `.notdef` font
//! defect (§6.2.11.8 t1) that Issue 452 explicitly does not own, so the
//! gate asserts "§6.2.4.3 t3 absent, and §6.2.11.8 t1 is the only
//! tolerated failure" instead. See the test's own docs.
//!
//! The fixture is **rendered at test time**, not checked in as bytes —
//! same discipline as `verapdf_pdfx4_direct.rs` /
//! `verapdf_pdfx4_profile.rs`. A committed PDF would validate a snapshot
//! of the emitter rather than the emitter, and would need regenerating on
//! every unrelated emit change.
//!
//! ## Negative cases
//!
//! Three byte-length-preserving injections, each reverting exactly one of
//! Issue 448's three A-2b identity changes, each expected to fire the
//! clause the Issue 450 probe observed:
//!
//! | Injection | Reverts | Expected rule |
//! |---|---|---|
//! | blank the `pdfaid:` identification properties | XMP `pdfaid:part`/`conformance` | §6.6.4 t1 |
//! | `/S /GTS_PDFA1` → `/S /GTS_PDFX ` | OutputIntent subtype | §6.2.4.3 t3 |
//! | reintroduce `<pdf:Trapped>` into the packet | dropped XMP property | §6.6.2.3.1 t1 + t2 |
//!
//! Plus the mode-leakage counterpart: the **default PDF/X-4 render** must
//! be reported non-compliant by `-f 2b` (it is not PDF/A and must never
//! claim to be).
//!
//! ## Running locally
//!
//! Feature-gated behind `verapdf` *and* skips silently when the binary is
//! absent from `PATH` — the cross-platform `test` job runs
//! `--all-features` on macOS/Windows where veraPDF is not installed, so a
//! hard failure there would be a false alarm.
//!
//! ```text
//! cargo test -p otisk --features verapdf --locked \
//!   --test verapdf_pdfa2b -- --nocapture
//! ```

#![cfg(feature = "verapdf")]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use otisk::{AssetResolver, ColorProfile, ConformanceTarget, Engine, InMemoryResolver};

// -----------------------------------------------------------------------------
// Rendering (mirrors verapdf_pdfx4_direct.rs::render_brand_brochure, with the
// conformance target as the one difference)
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

/// Render `brand_brochure` under `target` × FOGRA39. `PdfA2b` is the
/// Issue 450 fixture; `PdfX4` is the same document with the default
/// (non-PDF/A) identity, used by the mode-leakage test below.
fn render_brand_brochure(manifest_dir: &Path, target: ConformanceTarget) -> Vec<u8> {
    render_brand_brochure_with_profile(manifest_dir, target, ColorProfile::Fogra39)
}

/// Issue 451 — the profile-parameterised form. The A-2b lane now covers
/// **both** output intents: FOGRA39 (Issue 450) and the default sRGB,
/// which is the combination Issue 451 unblocked.
fn render_brand_brochure_with_profile(
    manifest_dir: &Path,
    target: ConformanceTarget,
    profile: ColorProfile,
) -> Vec<u8> {
    let html =
        std::fs::read_to_string(manifest_dir.join("tests/fixtures/visual/brand_brochure.html"))
            .expect("read brand_brochure.html");
    let css =
        std::fs::read_to_string(manifest_dir.join("tests/fixtures/visual/brand_brochure.css"))
            .expect("read brand_brochure.css");
    let engine = Engine::builder()
        .with_asset_resolver(brand_brochure_resolver())
        .with_color_profile(profile)
        .with_conformance(target)
        .build()
        .expect("engine builder");
    engine
        .render(&html, &css)
        .expect("brand_brochure must render")
        .bytes
}

/// Issue 452 — render any `tests/fixtures/visual/<name>.{html,css}` pair
/// under `target` × `profile`. `brand_brochure` needs the resolver above;
/// every other fixture in the corpus is self-contained, and installing an
/// unused resolver is harmless, so one helper serves both.
fn render_fixture(
    manifest_dir: &Path,
    name: &str,
    target: ConformanceTarget,
    profile: ColorProfile,
) -> Vec<u8> {
    let dir = manifest_dir.join("tests/fixtures/visual");
    let html = std::fs::read_to_string(dir.join(format!("{name}.html")))
        .unwrap_or_else(|e| panic!("read {name}.html: {e}"));
    let css = std::fs::read_to_string(dir.join(format!("{name}.css")))
        .unwrap_or_else(|e| panic!("read {name}.css: {e}"));
    let engine = Engine::builder()
        .with_asset_resolver(brand_brochure_resolver())
        .with_color_profile(profile)
        .with_conformance(target)
        .build()
        .expect("engine builder");
    engine
        .render(&html, &css)
        .unwrap_or_else(|e| panic!("{name} must render: {e}"))
        .bytes
}

// -----------------------------------------------------------------------------
// veraPDF `-f 2b` invocation + report parsing
// -----------------------------------------------------------------------------

/// One `verapdf -f 2b` run: the headline verdict plus the
/// `(clause, testNumber)` identity of every failed rule, so a negative
/// test can assert *which* clause fired rather than only that something
/// did.
struct A2bReport {
    passed_rules: usize,
    failed_rules: usize,
    is_compliant: bool,
    failed: BTreeSet<(String, String)>,
}

impl A2bReport {
    /// The gate verdict. Both halves are asserted: `failedRules="0"` is
    /// the count, `isCompliant="true"` is veraPDF's own summary — a
    /// disagreement between them would mean the report shape drifted.
    fn conformant(&self) -> bool {
        self.failed_rules == 0 && self.is_compliant
    }

    /// `true` iff a rule with this clause failed (any test number).
    fn failed_clause(&self, clause: &str) -> bool {
        self.failed.iter().any(|(c, _)| c == clause)
    }

    /// `true` iff exactly this `(clause, testNumber)` failed.
    fn failed_rule(&self, clause: &str, test_number: &str) -> bool {
        self.failed
            .iter()
            .any(|(c, t)| c == clause && t == test_number)
    }

    /// Human-readable failed-rule list for panic messages.
    fn failed_list(&self) -> String {
        self.failed
            .iter()
            .map(|(c, t)| format!("{c} t{t}"))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Write `pdf` to the per-target temp dir and run
/// `verapdf -f 2b --format xml <path>`. veraPDF exits 1 on any
/// non-compliance, so the exit status is not the signal — we parse the
/// report.
fn run_verapdf_2b(verapdf: &Path, pdf: &[u8], stem: &str) -> Result<A2bReport, String> {
    let tmp_root = std::env::var_os("CARGO_TARGET_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    std::fs::create_dir_all(&tmp_root).map_err(|e| format!("mkdir {}: {e}", tmp_root.display()))?;
    let pdf_path = tmp_root.join(format!("verapdf_pdfa2b_{stem}.pdf"));
    std::fs::write(&pdf_path, pdf).map_err(|e| format!("write {}: {e}", pdf_path.display()))?;

    let output = Command::new(verapdf)
        .arg("-f")
        .arg("2b")
        .arg("--format")
        .arg("xml")
        .arg(&pdf_path)
        .output()
        .map_err(|e| format!("spawn verapdf: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if !stdout.contains("<validationReport ") {
        return Err(format!(
            "veraPDF produced no <validationReport> for {} (stdout:\n{stdout}\nstderr:\n{})",
            pdf_path.display(),
            String::from_utf8_lossy(&output.stderr),
        ));
    }
    Ok(parse_a2b_report(&stdout))
}

/// Parse veraPDF's XML: `isCompliant` off the `<validationReport …>` start
/// tag, `passedRules` / `failedRules` off `<details …>`, and the distinct
/// `(clause, testNumber)` identity of each failed `<rule …>`.
///
/// Hand-rolled (no XML crate) to keep the feature-gated test dependency
/// free — same approach as the sibling gates. veraPDF's report format is
/// stable and a drift would surface immediately as "clean file reports 0
/// passed rules".
fn parse_a2b_report(xml: &str) -> A2bReport {
    // NB: `<validationReport ` with the trailing space — the summary
    // element `<validationReports compliant="1" …>` is a different tag.
    let is_compliant = attr_after(xml, "<validationReport ", "isCompliant") == Some("true");
    let passed_rules = attr_after(xml, "<details ", "passedRules")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let failed_rules = attr_after(xml, "<details ", "failedRules")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    A2bReport {
        passed_rules,
        failed_rules,
        is_compliant,
        failed: failed_rules_in(xml),
    }
}

/// Find `attr="…"` inside the start tag that begins at `marker`.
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

/// The distinct `(clause, testNumber)` identity of every failed `<rule>`.
/// A rule that fails 900 checks contributes one identity, not 900.
fn failed_rules_in(xml: &str) -> BTreeSet<(String, String)> {
    let mut out = BTreeSet::new();
    let mut rest = xml;
    while let Some(pos) = rest.find("<rule ") {
        let after = &rest[pos + "<rule ".len()..];
        let Some(tag_end) = after.find('>') else {
            break;
        };
        let attrs = &after[..tag_end];
        if attr_in(attrs, "status") == Some("failed") {
            if let (Some(clause), Some(test_number)) =
                (attr_in(attrs, "clause"), attr_in(attrs, "testNumber"))
            {
                out.insert((clause.to_string(), test_number.to_string()));
            }
        }
        rest = &after[tag_end..];
    }
    out
}

/// `attr="…"` lookup within a start-tag attribute string.
fn attr_in<'a>(attrs: &'a str, attr: &str) -> Option<&'a str> {
    let needle = format!("{attr}=\"");
    let start = attrs.find(&needle)? + needle.len();
    let rest = &attrs[start..];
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
// Byte helpers (zero-dep). EVERY mutation below is byte-length-preserving so
// the classic xref table stays valid and veraPDF still parses the file — an
// unparseable file would "fail" for the wrong reason and prove nothing.
// -----------------------------------------------------------------------------

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && needle.len() <= haystack.len()
        && haystack.windows(needle.len()).any(|w| w == needle)
}

/// Replace every non-overlapping occurrence of `from` with equal-length `to`.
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

/// Overwrite every occurrence of `needle` with ASCII spaces — a true
/// *removal* from the XMP (whitespace between XML elements is
/// insignificant) that keeps every byte offset intact.
fn blank_out(input: &[u8], needle: &[u8]) -> Vec<u8> {
    let spaces = vec![b' '; needle.len()];
    replace_all_bytes(input, needle, &spaces)
}

/// Replace the first `<open>…</open>` element (inclusive of both tags) with
/// `replacement`, right-padded with spaces to the original span length.
/// Returns `None` when the element is absent.
///
/// This is how a *longer-than-nothing* injection stays length-preserving:
/// a sacrificial element of at least the same size donates its bytes.
fn swap_element(input: &[u8], tag: &str, replacement: &[u8]) -> Option<Vec<u8>> {
    let open = format!("<{tag}>").into_bytes();
    let close = format!("</{tag}>").into_bytes();
    let start = input.windows(open.len()).position(|w| w == open)?;
    let close_at = input[start..]
        .windows(close.len())
        .position(|w| w == close)?
        + start;
    let end = close_at + close.len();
    let span = end - start;
    if replacement.len() > span {
        return None;
    }
    let mut out = Vec::with_capacity(input.len());
    out.extend_from_slice(&input[..start]);
    out.extend_from_slice(replacement);
    out.extend(std::iter::repeat_n(b' ', span - replacement.len()));
    out.extend_from_slice(&input[end..]);
    debug_assert_eq!(out.len(), input.len());
    Some(out)
}

// -----------------------------------------------------------------------------
// Acceptance test 1 — the A-2b deliverable PASSES `verapdf -f 2b` outright
// -----------------------------------------------------------------------------

/// **The headline gate.** `brand_brochure` under
/// `ConformanceTarget::PdfA2b` × FOGRA39 must be reported
/// `failedRules="0"` / `isCompliant="true"` by veraPDF's native PDF/A-2b
/// profile. No allow-list: every failed rule would be a genuine ISO
/// 19005-2 violation.
#[test]
fn pdfa2b_gate_passes_brand_brochure() {
    let Some(verapdf) = verapdf_binary() else {
        eprintln!("SKIP  verapdf binary not found on PATH (see module docs).");
        return;
    };
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let pdf = render_brand_brochure(&manifest_dir, ConformanceTarget::PdfA2b);

    // Cheap structural pre-check: if the identity is wrong, the veraPDF
    // verdict below would be confusing rather than informative.
    assert!(
        contains(&pdf, b"<pdfaid:part>2</pdfaid:part>")
            && contains(&pdf, b"<pdfaid:conformance>B</pdfaid:conformance>")
            && contains(&pdf, b"/S /GTS_PDFA1"),
        "the A-2b render must carry the Issue 448 identity before it is validated",
    );

    let report = run_verapdf_2b(&verapdf, &pdf, "brochure_clean").expect("verapdf -f 2b");
    assert!(
        report.conformant(),
        "brand_brochure under PdfA2b x Fogra39 must be PDF/A-2b conformant with ZERO failed \
         rules (this lane has no allow-list); got passedRules={} failedRules={} \
         isCompliant={} failed: [{}]",
        report.passed_rules,
        report.failed_rules,
        report.is_compliant,
        report.failed_list(),
    );
    assert!(
        report.passed_rules > 100,
        "a real PDF/A-2b run passes >100 rules; got {} — the report shape probably drifted",
        report.passed_rules,
    );
    eprintln!(
        "ok    brand_brochure A-2b x FOGRA39 — passedRules={} failedRules={} isCompliant={}",
        report.passed_rules, report.failed_rules, report.is_compliant,
    );
}

// -----------------------------------------------------------------------------
// Acceptance test 1b — Issue 451: the A-2b × sRGB combination
// -----------------------------------------------------------------------------

/// **The Issue 451 acceptance gate.** The same document under the
/// **default sRGB** OutputIntent must also report `failedRules="0"` /
/// `isCompliant="true"`.
///
/// Before Issue 451 this combination failed ISO 19005-2 §6.2.4.3
/// testNumber 3 with four checks: the spot ink's `/CS_pantone-185`
/// `/Separation` and the `marks: registration` `/Separation /All` both
/// declared a `/DeviceCMYK` **alternate** regardless of the intent, so
/// the file painted four ink plates that its own sRGB DestOutputProfile
/// could not back. veraPDF pointed at them via
/// `…/colorSpace[0]/alternate[0]` and `…/fillCS[0]/alternate[0]`.
///
/// The two intents together are what make the lane meaningful: the
/// fogra39 case above proves the CMYK alternates survive, this one
/// proves they are not emitted where nothing backs them.
#[test]
fn pdfa2b_gate_passes_brand_brochure_under_srgb_intent() {
    let Some(verapdf) = verapdf_binary() else {
        eprintln!("SKIP  verapdf binary not found on PATH (see module docs).");
        return;
    };
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let pdf = render_brand_brochure_with_profile(
        &manifest_dir,
        ConformanceTarget::PdfA2b,
        ColorProfile::SrgbOnly,
    );

    // Structural pre-check — the fix, stated directly. An sRGB
    // OutputIntent must leave no DeviceCMYK colour space anywhere, and
    // the document must still carry the spot / registration Separations
    // (otherwise the veraPDF pass below would be vacuous).
    assert!(
        !contains(&pdf, b"/DeviceCMYK"),
        "Issue 451: an sRGB OutputIntent must emit no /DeviceCMYK colour space",
    );
    assert!(
        contains(&pdf, b"/Separation /All /DeviceRGB") && contains(&pdf, b"/Separation /PANTONE"),
        "the sRGB render must still carry the registration + spot Separations, with /DeviceRGB \
         alternates",
    );

    let report = run_verapdf_2b(&verapdf, &pdf, "brochure_srgb").expect("verapdf -f 2b");
    assert!(
        report.conformant(),
        "brand_brochure under PdfA2b x sRGB must be PDF/A-2b conformant with ZERO failed rules \
         (Issue 451); got passedRules={} failedRules={} isCompliant={} failed: [{}]",
        report.passed_rules,
        report.failed_rules,
        report.is_compliant,
        report.failed_list(),
    );
    // Specifically: the clause the Issue 451 probe failed on.
    assert!(
        !report.failed_rule("6.2.4.3", "3"),
        "§6.2.4.3 t3 (DeviceCMYK without a CMYK output intent) must not fire; failed: [{}]",
        report.failed_list(),
    );
    assert!(
        report.passed_rules > 100,
        "a real PDF/A-2b run passes >100 rules; got {} — the report shape probably drifted",
        report.passed_rules,
    );
    eprintln!(
        "ok    brand_brochure A-2b x sRGB — passedRules={} failedRules={} isCompliant={}",
        report.passed_rules, report.failed_rules, report.is_compliant,
    );
}

// -----------------------------------------------------------------------------
// Acceptance test 1c — Issue 452: SVG payloads under the sRGB intent
// -----------------------------------------------------------------------------

/// **The Issue 452 acceptance gate.** `svg_gradient_cmyk` — an inline
/// `<svg>` whose linear gradient declares `device-cmyk()` stops — under
/// `PdfA2b` × the default sRGB OutputIntent.
///
/// ## Why this one is asserted rule-by-rule instead of `failedRules="0"`
///
/// Unlike `brand_brochure` this fixture has a **second, unrelated
/// defect**: a text-showing operator in `MNOMDE+NotoSans-Bold`
/// references `.notdef`, which trips ISO 19005-2 §6.2.11.8 t1. That is a
/// font/subsetting bug with nothing to do with colour, it is explicitly
/// out of Issue 452's scope, and `brand_brochure` is clean at 144/0 so
/// it is not systemic. Asserting `conformant()` here would either fail
/// on a defect this issue does not own, or force folding a font fix into
/// a colour change.
///
/// So the gate states exactly what Issue 452 owns:
///
/// * **§6.2.4.3 t3 must NOT fire** — no DeviceCMYK without a CMYK output
///   intent. Before 452 it fired with one check, pointing at
///   `…/shading[0]/colorSpace[0]`, because
///   `otisk_svg::cmyk_recovery::rewrite_gradient_shadings` rewrote the
///   shading to `/DeviceCMYK` without seeing the OutputIntent.
/// * **§6.2.11.8 t1 is tolerated, and only it** — any *other* new failed
///   rule fails the test, so this is an allow-list of exactly one known
///   defect rather than a blanket "some failures are fine".
///
/// The measured verdict at the time of writing is
/// `passedRules=143 failedRules=1`; before Issue 452 it was `142 / 2`.
#[test]
fn pdfa2b_gate_svg_gradient_cmyk_under_srgb_has_no_device_cmyk() {
    let Some(verapdf) = verapdf_binary() else {
        eprintln!("SKIP  verapdf binary not found on PATH (see module docs).");
        return;
    };
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let pdf = render_fixture(
        &manifest_dir,
        "svg_gradient_cmyk",
        ConformanceTarget::PdfA2b,
        ColorProfile::SrgbOnly,
    );

    // Structural pre-check: the colour fix, stated directly against the
    // bytes, so a failure is attributable before veraPDF is consulted.
    assert!(
        !contains(&pdf, b"/DeviceCMYK"),
        "Issue 452: an sRGB OutputIntent must leave no /DeviceCMYK colour space in an SVG payload",
    );
    assert!(
        contains(&pdf, b"/ColorSpace /DeviceRGB"),
        "the recovered gradient shading must still be rewritten — into /DeviceRGB",
    );

    let report = run_verapdf_2b(&verapdf, &pdf, "svg_gradient_cmyk_srgb").expect("verapdf -f 2b");
    assert!(
        !report.failed_rule("6.2.4.3", "3"),
        "Issue 452: §6.2.4.3 t3 (DeviceCMYK without a CMYK output intent) must not fire on an \
         SVG payload; passedRules={} failedRules={} failed: [{}]",
        report.passed_rules,
        report.failed_rules,
        report.failed_list(),
    );
    // The allow-list: §6.2.11.8 t1 only. Anything else is a regression.
    let unexpected: Vec<String> = report
        .failed
        .iter()
        .filter(|(c, t)| !(c == "6.2.11.8" && t == "1"))
        .map(|(c, t)| format!("{c} t{t}"))
        .collect();
    assert!(
        unexpected.is_empty(),
        "only the out-of-scope §6.2.11.8 t1 (.notdef reference) may fail on this fixture; \
         also got: {unexpected:?}",
    );
    assert!(
        report.passed_rules > 100,
        "a real PDF/A-2b run passes >100 rules; got {} — the report shape probably drifted",
        report.passed_rules,
    );
    eprintln!(
        "ok    svg_gradient_cmyk A-2b x sRGB — passedRules={} failedRules={} failed: [{}]",
        report.passed_rules,
        report.failed_rules,
        report.failed_list(),
    );
}

/// The CMYK half of the same fixture: under FOGRA39 the gradient must
/// still recover to a `/DeviceCMYK` shading, and §6.2.4.3 t3 must not
/// fire there either (a CMYK output intent backs it). Without this the
/// test above could pass by the recovery having stopped running.
#[test]
fn pdfa2b_gate_svg_gradient_cmyk_under_fogra39_keeps_device_cmyk() {
    let Some(verapdf) = verapdf_binary() else {
        eprintln!("SKIP  verapdf binary not found on PATH (see module docs).");
        return;
    };
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let pdf = render_fixture(
        &manifest_dir,
        "svg_gradient_cmyk",
        ConformanceTarget::PdfA2b,
        ColorProfile::Fogra39,
    );
    assert!(
        contains(&pdf, b"/ColorSpace /DeviceCMYK"),
        "under FOGRA39 the gradient must still recover to a /DeviceCMYK shading",
    );

    let report =
        run_verapdf_2b(&verapdf, &pdf, "svg_gradient_cmyk_fogra39").expect("verapdf -f 2b");
    assert!(
        !report.failed_rule("6.2.4.3", "3"),
        "a CMYK output intent backs the DeviceCMYK shading, so §6.2.4.3 t3 must not fire; \
         failed: [{}]",
        report.failed_list(),
    );
    eprintln!(
        "ok    svg_gradient_cmyk A-2b x FOGRA39 — passedRules={} failedRules={} failed: [{}]",
        report.passed_rules,
        report.failed_rules,
        report.failed_list(),
    );
}

// -----------------------------------------------------------------------------
// Acceptance test 2 — the gate BITES on each reverted identity change
// -----------------------------------------------------------------------------

/// Each injection reverts exactly one of Issue 448's three changes and
/// must make veraPDF report the clause the Issue 450 probe observed. All
/// are byte-length-preserving in-place edits, so the file still parses and
/// the failure is attributable to the injected defect alone.
#[test]
fn pdfa2b_gate_fails_on_injected_violations() {
    let Some(verapdf) = verapdf_binary() else {
        eprintln!("SKIP  verapdf binary not found on PATH (see module docs).");
        return;
    };
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let pristine = render_brand_brochure(&manifest_dir, ConformanceTarget::PdfA2b);

    // Sanity: pristine is conformant before any injection.
    let clean = run_verapdf_2b(&verapdf, &pristine, "inject_baseline").expect("verapdf -f 2b");
    assert!(
        clean.conformant(),
        "pristine A-2b brochure must be conformant before injection; failed: [{}]",
        clean.failed_list(),
    );

    // (i) The XMP PDF/A identification schema stripped — `pdfaid:part` and
    //     `pdfaid:conformance` blanked to whitespace. ISO 19005-2 §6.6.4:
    //     the file must declare its part + conformance level. Reverts
    //     Issue 448 change (1)+(2).
    {
        let part = b"<pdfaid:part>2</pdfaid:part>";
        let conformance = b"<pdfaid:conformance>B</pdfaid:conformance>";
        assert!(
            contains(&pristine, part) && contains(&pristine, conformance),
            "fixture XMP must declare the pdfaid identification schema",
        );
        let mangled = blank_out(&blank_out(&pristine, part), conformance);
        assert_eq!(mangled.len(), pristine.len());
        let o = run_verapdf_2b(&verapdf, &mangled, "inject_no_pdfaid").expect("verapdf -f 2b");
        assert!(
            !o.conformant() && o.failed_rule("6.6.4", "1"),
            "(i) stripping pdfaid:part must FAIL via §6.6.4 t1; got failedRules={} failed: [{}]",
            o.failed_rules,
            o.failed_list(),
        );
        eprintln!(
            "ok    (i) pdfaid identification stripped → FAIL [{}]",
            o.failed_list()
        );
    }

    // (i-b) The finer-grained variant: `pdfaid:part` alone blanked, the
    //       conformance level left in place. The schema object still
    //       exists, so §6.6.4 t2 ("part == 2") is what fires instead of
    //       t1. Pins that the gate distinguishes "no claim" from "wrong
    //       claim".
    {
        let part = b"<pdfaid:part>2</pdfaid:part>";
        let mangled = blank_out(&pristine, part);
        let o = run_verapdf_2b(&verapdf, &mangled, "inject_no_part").expect("verapdf -f 2b");
        assert!(
            !o.conformant() && o.failed_rule("6.6.4", "2"),
            "(i-b) blanking pdfaid:part alone must FAIL via §6.6.4 t2; got failed: [{}]",
            o.failed_list(),
        );
        eprintln!(
            "ok    (i-b) pdfaid:part blanked → FAIL [{}]",
            o.failed_list()
        );
    }

    // (ii) The OutputIntent subtype reverted to the PDF/X-4 value.
    //      `/S /GTS_PDFA1` → `/S /GTS_PDFX ` (13 bytes either way; the
    //      trailing space is insignificant inside a dictionary). veraPDF's
    //      PDF/A colour walk then sees no output intent and reports every
    //      DeviceCMYK fill under ISO 19005-2 §6.2.4.3 t3 — the exact
    //      failure Issue 448's subtype change closed.
    {
        assert!(
            contains(&pristine, b"/S /GTS_PDFA1"),
            "fixture must carry the /GTS_PDFA1 output-intent subtype",
        );
        let mangled = replace_all_bytes(&pristine, b"/S /GTS_PDFA1", b"/S /GTS_PDFX ");
        assert!(
            contains(&mangled, b"/S /GTS_PDFX") && !contains(&mangled, b"GTS_PDFA1"),
            "the injection must leave the PDF/X-4 subtype behind",
        );
        let o = run_verapdf_2b(&verapdf, &mangled, "inject_gts_pdfx").expect("verapdf -f 2b");
        assert!(
            !o.conformant() && o.failed_rule("6.2.4.3", "3"),
            "(ii) reverting the OutputIntent subtype to /GTS_PDFX must FAIL via §6.2.4.3 t3; \
             got failedRules={} failed: [{}]",
            o.failed_rules,
            o.failed_list(),
        );
        eprintln!(
            "ok    (ii) OutputIntent subtype reverted to /GTS_PDFX → FAIL [{}]",
            o.failed_list()
        );
    }

    // (iii) `pdf:Trapped` reintroduced into the XMP packet. ISO 19005-2
    //       §6.6.2.3.1: every XMP property must come from a predefined or
    //       extension schema, and `pdf:Trapped` is in neither of veraPDF's
    //       PDF/A-2 tables — which is why Issue 448 drops it (the Info
    //       dict `/Trapped /False` stays; §6.6.2.1's Info↔XMP consistency
    //       rule does not cover Trapped).
    //
    //       `xmp:MetadataDate` donates its bytes: it is the one XMP
    //       property in the packet with no Info-dict mirror, so removing
    //       it trips nothing on its own and the failure is attributable
    //       solely to the reintroduced `pdf:Trapped`.
    {
        assert!(
            !contains(&pristine, b"<pdf:Trapped>"),
            "the A-2b packet must not already carry pdf:Trapped",
        );
        let mangled = swap_element(
            &pristine,
            "xmp:MetadataDate",
            b"<pdf:Trapped>False</pdf:Trapped>",
        )
        .expect("xmp:MetadataDate must be present and long enough to donate its bytes");
        assert_eq!(mangled.len(), pristine.len());
        assert!(contains(&mangled, b"<pdf:Trapped>False</pdf:Trapped>"));
        let o = run_verapdf_2b(&verapdf, &mangled, "inject_trapped").expect("verapdf -f 2b");
        assert!(
            !o.conformant() && o.failed_clause("6.6.2.3.1"),
            "(iii) reintroducing pdf:Trapped must FAIL via §6.6.2.3.1; got failedRules={} \
             failed: [{}]",
            o.failed_rules,
            o.failed_list(),
        );
        eprintln!(
            "ok    (iii) pdf:Trapped reintroduced → FAIL [{}]",
            o.failed_list()
        );
    }
}

// -----------------------------------------------------------------------------
// Acceptance test 3 — mode leakage (Issue 450 task 5, the A-2b direction)
// -----------------------------------------------------------------------------

/// The default `ConformanceTarget::PdfX4` render must be reported
/// **non-conformant** by `-f 2b`. This is the assertion that makes the
/// headline gate meaningful: it proves the A-2b pass comes from the A-2b
/// emit arm and not from something `-f 2b` accepts unconditionally, and it
/// pins that a PDF/X-4 file never accidentally starts claiming PDF/A.
///
/// Its X-4 counterpart — a PDF/X-4 render must fail nothing outside the
/// Issue 433 allow-list — is `verapdf_preflight.rs`; the positive X-4
/// assertions live in `verapdf_pdfx4_direct.rs` /
/// `verapdf_pdfx4_profile.rs`. Those three suites build with
/// `Engine::builder()` and never call `with_conformance`, so they cannot
/// observe A-2b output.
#[test]
fn pdfa2b_gate_rejects_the_default_pdfx4_render() {
    let Some(verapdf) = verapdf_binary() else {
        eprintln!("SKIP  verapdf binary not found on PATH (see module docs).");
        return;
    };
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let x4 = render_brand_brochure(&manifest_dir, ConformanceTarget::PdfX4);
    assert!(
        contains(&x4, b"/S /GTS_PDFX") && !contains(&x4, b"pdfaid"),
        "the default render must still be PDF/X-4",
    );

    let o = run_verapdf_2b(&verapdf, &x4, "default_x4").expect("verapdf -f 2b");
    assert!(
        !o.conformant(),
        "a PDF/X-4 render must NOT validate as PDF/A-2b — it claims no PDF/A conformance; \
         got failedRules={} isCompliant={}",
        o.failed_rules,
        o.is_compliant,
    );
    // The two structural reasons, both of them Issue 448's doing.
    assert!(
        o.failed_clause("6.6.4"),
        "a PDF/X-4 render carries no pdfaid: schema, so §6.6.4 must fire; failed: [{}]",
        o.failed_list(),
    );
    assert!(
        o.failed_clause("6.2.4.3"),
        "a PDF/X-4 render's /GTS_PDFX output intent is invisible to the PDF/A colour walk, \
         so §6.2.4.3 must fire; failed: [{}]",
        o.failed_list(),
    );
    eprintln!(
        "ok    default PDF/X-4 render correctly REJECTED by -f 2b — failedRules={} failed: [{}]",
        o.failed_rules,
        o.failed_list(),
    );
}

// -----------------------------------------------------------------------------
// Unit tests for the parser + byte helpers (run without veraPDF present)
// -----------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    const COMPLIANT_XML: &str = r#"
<report>
  <validationReport jobEndStatus="normal" profileName="PDF/A-2b validation profile" isCompliant="true">
    <details passedRules="144" failedRules="0" passedChecks="12685" failedChecks="0"/>
  </validationReport>
  <validationReports compliant="1" nonCompliant="0" failedJobs="0"/>
</report>"#;

    const FAILING_XML: &str = r#"
<report>
  <validationReport jobEndStatus="normal" profileName="PDF/A-2b validation profile" isCompliant="false">
    <details passedRules="142" failedRules="2" passedChecks="12000" failedChecks="3">
      <rule specification="ISO 19005-2:2011" clause="6.6.2.3.1" testNumber="1" status="failed" failedChecks="1">
        <check status="failed"><context>pdf:Trapped</context></check>
      </rule>
      <rule specification="ISO 19005-2:2011" clause="6.6.2.3.1" testNumber="2" status="failed" failedChecks="1">
        <check status="failed"><context>pdf:Trapped</context></check>
      </rule>
      <rule specification="ISO 19005-2:2011" clause="6.2.4.3" testNumber="3" status="passed" failedChecks="0"/>
    </details>
  </validationReport>
</report>"#;

    #[test]
    fn parses_a_compliant_report() {
        let r = parse_a2b_report(COMPLIANT_XML);
        assert_eq!(r.passed_rules, 144);
        assert_eq!(r.failed_rules, 0);
        assert!(r.is_compliant);
        assert!(r.conformant());
        assert!(r.failed.is_empty());
    }

    /// The summary `<validationReports compliant="1">` element must not be
    /// mistaken for the per-file `<validationReport … isCompliant="…">`.
    #[test]
    fn parses_a_failing_report_with_distinct_rule_identities() {
        let r = parse_a2b_report(FAILING_XML);
        assert_eq!(r.passed_rules, 142);
        assert_eq!(r.failed_rules, 2);
        assert!(!r.is_compliant);
        assert!(!r.conformant());
        assert!(r.failed_rule("6.6.2.3.1", "1"));
        assert!(r.failed_rule("6.6.2.3.1", "2"));
        assert!(r.failed_clause("6.6.2.3.1"));
        // A rule with status="passed" is not a failure.
        assert!(!r.failed_clause("6.2.4.3"));
        assert_eq!(r.failed_list(), "6.6.2.3.1 t1, 6.6.2.3.1 t2");
    }

    /// A count/summary disagreement is never treated as a pass.
    #[test]
    fn both_halves_of_the_verdict_are_required() {
        let r = parse_a2b_report(
            r#"<validationReport isCompliant="false"><details passedRules="144" failedRules="0"/></validationReport>"#,
        );
        assert_eq!(r.failed_rules, 0);
        assert!(!r.conformant(), "isCompliant=false must veto the verdict");
    }

    #[test]
    fn replace_all_bytes_is_length_preserving() {
        let input = b"<< /S /GTS_PDFA1 /DestOutputProfile 3 0 R >>";
        let out = replace_all_bytes(input, b"/S /GTS_PDFA1", b"/S /GTS_PDFX ");
        assert_eq!(out.len(), input.len());
        assert!(contains(&out, b"/S /GTS_PDFX"));
        assert!(!contains(&out, b"GTS_PDFA1"));
    }

    #[test]
    fn blank_out_removes_the_element_without_moving_bytes() {
        let input = b"<a/><pdfaid:part>2</pdfaid:part><b/>";
        let out = blank_out(input, b"<pdfaid:part>2</pdfaid:part>");
        assert_eq!(out.len(), input.len());
        assert!(!contains(&out, b"pdfaid:part"));
        assert!(contains(&out, b"<a/>") && contains(&out, b"<b/>"));
    }

    #[test]
    fn swap_element_pads_to_the_original_span() {
        let input = b"<x/><xmp:MetadataDate>2026-01-01T00:00:00Z</xmp:MetadataDate><y/>";
        let out = swap_element(
            input,
            "xmp:MetadataDate",
            b"<pdf:Trapped>False</pdf:Trapped>",
        )
        .expect("element present");
        assert_eq!(out.len(), input.len());
        assert!(contains(&out, b"<pdf:Trapped>False</pdf:Trapped>"));
        assert!(!contains(&out, b"MetadataDate"));
        assert!(contains(&out, b"<x/>") && contains(&out, b"<y/>"));
    }

    /// A replacement longer than the donor span is refused rather than
    /// silently shifting every byte after it (which would break the xref).
    #[test]
    fn swap_element_refuses_to_grow_the_file() {
        let input = b"<xmp:MetadataDate>x</xmp:MetadataDate>";
        assert!(swap_element(input, "xmp:MetadataDate", &vec![b'z'; 1024]).is_none());
        assert!(swap_element(input, "xmp:NoSuchThing", b"short").is_none());
    }
}
