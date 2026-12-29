//! Issue 104 — engine-side self-preflight pass.
//! Issue 449 — the same pass, mode-aware.
//!
//! veraPDF is the canonical external conformance validator; otisk
//! additionally ships a built-in preflight pass that surfaces a
//! curated subset of compliance issues to the caller without shelling
//! out. The pass is intentionally narrow — Phase 6 will deepen it;
//! today's surface covers the eight rules the spec's §7 Fáze 5 item 7
//! calls out, plus the identification-schema rules Issue 449 adds.
//!
//! # The rule table
//!
//! Which rules run is keyed on the [`ConformanceTarget`] the document
//! claims (Issue 447/448). Six rules are **shared** — the two standards
//! state the same requirement, so the same check answers for both:
//!
//! 1. **PDFX-4.1** — box-containment per page (Issue 100 invariants).
//! 3. **PDFX-4.3** — every page has `/TrimBox`.
//! 4. **PDFX-4.4** — no PDF/X-4 §6.4 forbidden annotation subtypes
//!    (Issue 102 byte-grep). ISO 19005-2 §6.3.1 forbids the same set
//!    plus more; the shared check is the conservative intersection.
//! 5. **PDFX-4.5** — every transparency group declares `/CS`
//!    (Issue 78 / 80 wiring; heuristic byte-grep here — false
//!    positives explicitly endorsed by the Issue 104 spec).
//! 6. **PDFX-4.6** — every image XObject declares `/ColorSpace`
//!    (Issue 79 + Issue 103 wiring; heuristic byte-grep here).
//! 8. **PDFX-4.8** — XMP `/Type /Metadata /Subtype /XML` stream
//!    present.
//! 10. **PDFX-4.10** — every device colour space is backed by the
//!     OutputIntent: no `/DeviceCMYK` under a non-CMYK intent, no
//!     `/DeviceRGB` under a CMYK one (Issue 451). ISO 15930-7 §6.2.4 and
//!     ISO 19005-2 §6.2.4.3 (testNumber 2 / testNumber 3) state the same
//!     requirement, so one check answers for both profiles. Heuristic
//!     byte-grep, same tier as rules 5 and 6 — it reaches the *alternate*
//!     space of a `/Separation` array (the Issue 451 leak) but not the
//!     `k` / `K` operators inside a compressed content stream, which are
//!     covered structurally by the `OutputIntent::is_cmyk` dispatch in
//!     `crate::pdf::content` / `crate::pdf::shadow` — and, since Issue
//!     452, in `crate::svg_emit::emit`'s Form-XObject paint rewrite too.
//!
//! The rest are **target-specific**, because the requirement itself
//! differs. Under [`ConformanceTarget::PdfX4`]:
//!
//! 2. **PDFX-4.2** — `/OutputIntents` present + `/S /GTS_PDFX`.
//! 7. **PDFX-4.7** — `/Trapped` set to `/True` or `/False` (PDF/X-4
//!    §6.2.6 forbids `/Unknown` / absent).
//! 9. **PDFX-4.9** — the XMP packet declares
//!    `pdfxid:GTS_PDFXVersion = PDF/X-4` (ISO 15930-7:2010 §6.2.4).
//!
//! Under [`ConformanceTarget::PdfA2b`]:
//!
//! * **PDFA-2B.1** — `/OutputIntents` present + `/S /GTS_PDFA1` (ISO
//!   19005-2 §6.2.2 retains the PDF/A-1 subtype value). This is the
//!   rule that motivated Issue 449: PDFX-4.2 asserts the *opposite*
//!   token, so before the split it reported a failure on a **correct**
//!   A-2b file.
//! * **PDFA-2B.2** — the XMP packet declares `pdfaid:part = 2` and
//!   `pdfaid:conformance = B` (ISO 19005-2 §6.6.4).
//! * **PDFA-2B.3** — the XMP packet carries no PDF/X-4 identification
//!   residue: no `pdfxid:` property, no `pdf:Trapped` (ISO 19005-2
//!   §6.6.2.3.1 — the property is neither predefined nor declared in an
//!   extension schema, so Issue 448 drops it).
//!
//! PDF/A-2b **permits** an Info-dict `/Trapped` but does not require
//! one, so PDFX-4.7 simply does not run under `PdfA2b`; the engine
//! still emits `/Trapped /False` either way (Issue 448).
//!
//! ## Rule-identifier scheme
//!
//! A rule id names the standard whose clause the rule cites:
//! `PDFX-4.<n>` for ISO 15930-7 §6, `PDFA-2B.<n>` for ISO 19005-2. No
//! `PDFX-4.*` id is ever emitted by a check PDF/X-4 does not itself
//! mandate, and no A-2b-specific requirement reuses a `PDFX-4.*` id.
//!
//! The six **shared** rules deliberately keep their historical Issue 104
//! `PDFX-4.*` ids under *both* profiles rather than being duplicated
//! under `PDFA-2B.*` synonyms. The id is a stable handle consumers match
//! on (the `otisk` CLI surfaces the JSON verbatim); minting a synonym
//! would mean a caller keyed on `PDFX-4.4` silently stops seeing
//! forbidden annotations the moment the target flips. The report stays
//! self-describing because every *target-specific* id names its profile
//! and every target-specific `detail` string repeats it.
//!
//! [`PreflightReport`] and [`PreflightReport::to_json`] are unchanged by
//! Issue 449 — same fields, same JSON keys, same nesting.
//!
//! Wiring sketch:
//!
//! * The PDF emit pass is the side-channel source: only it knows the
//!   per-page TrimBox / BleedBox / ArtBox geometry (the box tree
//!   doesn't carry those — they're derived inside
//!   `crate::pdf::emit::emit_inner`). [`run_preflight`] takes that
//!   geometry table as a second argument alongside the serialised
//!   PDF bytes so rule 1 (box containment) and rule 3 (every page
//!   has TrimBox) have something to check against the byte stream.
//! * The serialised PDF is the byte-grep source for every rule bar
//!   1 and 3. We deliberately do NOT re-parse the PDF: the scanner is a
//!   stdlib-only byte slide, matching the Issue 102
//!   [`crate::pdf::emit::validate_no_forbidden_annotations`] style.
//!   Adversarial PDFs (compressed object streams etc.) are out of
//!   scope — Phase 6.
//!
//! Output:
//!
//! * [`PreflightReport`] carries `failed_rules: Vec<Rule>` plus
//!   `warnings: Vec<Warning>`. The two are kept distinct because
//!   `PreflightLevel::Fail` turns failed rules into an error but
//!   leaves warnings advisory.
//! * [`PreflightReport::to_json`] hand-rolls a minimal stable JSON
//!   shape so IDE / CLI consumers (Issue 113 — `otisk` CLI) can parse
//!   it without pulling in `serde_json`.

use pdf_writer::Rect;

use crate::pdf::emit::{
    check_box_invariants, validate_no_forbidden_annotations, ConformanceTarget, OutputIntent,
};

/// Caller-facing summary of a preflight pass.
///
/// `failed_rules` carries one entry per conformance rule the pass
/// flagged; `warnings` carries advisory findings (today: the XMP
/// identification schema could not be reached in the byte stream, so
/// its check was skipped). Both are deterministic in iteration order —
/// rules fire in a fixed evaluation order, with each target-specific
/// rule evaluated at the position of the shared rule it replaces (so a
/// `PdfA2b` report reads `PDFX-4.1, PDFA-2B.1, PDFX-4.3, …`).
///
/// **Shape is stable across Issue 449** — the struct gained no field
/// and [`Self::to_json`] emits the same two keys it always has. The
/// conformance profile the pass ran under is discoverable from the
/// target-specific rule ids and `detail` strings rather than from a new
/// field, precisely so existing consumers keep parsing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreflightReport {
    /// Conformance rules that the byte stream / geometry table
    /// violated. Empty means the PDF passed every rule the engine
    /// currently knows how to check *for the requested target*.
    pub failed_rules: Vec<Rule>,
    /// Advisory findings — informational notes that don't trip a
    /// conformance error today.
    pub warnings: Vec<Warning>,
}

/// One conformance rule the preflight pass evaluates.
///
/// `id` is a stable identifier the caller can match against to drive
/// UI: `"PDFX-4.<n>"` for a rule citing ISO 15930-7 §6, `"PDFA-2B.<n>"`
/// for one citing ISO 19005-2 (see the module docs' *Rule-identifier
/// scheme*). `description` is a static human-readable summary; `detail`
/// is the per-render specific diagnostic (e.g. the page index that
/// violated box containment) and, for target-specific rules, names the
/// profile the pass ran under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    /// Stable rule identifier, e.g. `"PDFX-4.1"`.
    pub id: &'static str,
    /// Static description of what the rule checks.
    pub description: &'static str,
    /// Per-render diagnostic — names the offending page, byte
    /// offset, or rule-specific context.
    pub detail: String,
}

/// One advisory warning surfaced by the preflight pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    /// Stable warning identifier.
    pub id: &'static str,
    /// Per-render human-readable message.
    pub message: String,
}

// `PreflightLevel` (the render-reaction severity) moved to the engine
// config surface (`crate::options`) so the options crate can own it
// without depending up on the pdf emitter; re-exported through
// `otisk_options::options::PreflightLevel`.
pub use otisk_options::options::PreflightLevel;

/// Side-channel geometry table — one entry per page in source
/// order. The PDF emit pass is the only source that knows the
/// resolved trim / bleed / art / crop rects per page; preflight
/// rule 1 (box containment) and rule 3 (every page has TrimBox)
/// consume this alongside the serialised PDF.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PreflightPageGeometry {
    /// `/MediaBox` — the page boundary the imaging device sees.
    pub media: Rect,
    /// `/BleedBox` — the printable area including bleed. PDF 1.7
    /// §14.11.2: `MediaBox ⊇ BleedBox`.
    pub bleed: Rect,
    /// `/TrimBox` — the final trimmed page boundary. PDF 1.7
    /// §14.11.2 + PDF/X-4 §6.3: `BleedBox ⊇ TrimBox`.
    pub trim: Rect,
    /// `/ArtBox` — the meaningful content area inside the trim.
    /// PDF 1.7 §14.11.2 + PDF/X-4 §6.3: `TrimBox ⊇ ArtBox`.
    pub art: Rect,
    /// Optional `/CropBox` override. PDF 32000-1:2008 §14.11.2:
    /// `MediaBox ⊇ CropBox`. `None` lets PDF readers default to
    /// `MediaBox` per §14.11.2 — emitted only when the author
    /// declared a `crop-box: <length>` (Issue 127 / 284).
    pub crop: Option<Rect>,
}

/// Run the engine-side self-preflight pass against the **PDF/X-4**
/// rule table.
///
/// Equivalent to [`run_preflight_with_conformance`] with
/// [`ConformanceTarget::PdfX4`], which is the default target and the
/// only one that existed through Issue 448. Kept as the historical
/// three-argument entry point so Issue 104's contract — and every
/// downstream caller compiled against it — is unaffected by Issue 449.
///
/// `pdf_bytes` is the serialised PDF; `geometry` is the side-channel
/// per-page box table the PDF emit pass populates as it writes
/// each page (see [`PreflightPageGeometry`]). `declared_intent` is
/// the document-level `OutputIntent` the engine emitted — rule 2
/// checks the byte stream's `/OutputIntents` array against the
/// declared value.
///
/// The pass never panics: every check produces either an entry in
/// [`PreflightReport::failed_rules`] / [`PreflightReport::warnings`]
/// or, on a clean PDF, nothing at all. Idempotent and
/// side-effect-free.
#[must_use]
pub fn run_preflight(
    pdf_bytes: &[u8],
    geometry: &[PreflightPageGeometry],
    declared_intent: OutputIntent,
) -> PreflightReport {
    run_preflight_with_conformance(
        pdf_bytes,
        geometry,
        declared_intent,
        ConformanceTarget::PdfX4,
    )
}

/// Issue 449 — run the engine-side self-preflight pass against the rule
/// table for `conformance`.
///
/// The general form of [`run_preflight`]. `conformance` selects which
/// rules run: see the module docs' *rule table* for the shared /
/// `PdfX4`-only / `PdfA2b`-only split. Passing the target a document was
/// **actually emitted with** is load-bearing — the two standards
/// mandate mutually exclusive `/OutputIntents` subtypes and mutually
/// exclusive XMP identification schemas, so validating an A-2b file
/// against the PDF/X-4 table reports failures on a correct file (that
/// wrong answer is exactly what this issue fixes).
///
/// Same guarantees as [`run_preflight`]: never panics, idempotent,
/// side-effect-free, and it never inspects or mutates anything outside
/// its two input slices.
#[must_use]
pub fn run_preflight_with_conformance(
    pdf_bytes: &[u8],
    geometry: &[PreflightPageGeometry],
    declared_intent: OutputIntent,
    conformance: ConformanceTarget,
) -> PreflightReport {
    let mut failed_rules: Vec<Rule> = Vec::new();
    let mut warnings: Vec<Warning> = Vec::new();

    check_rule_1_box_containment(geometry, &mut failed_rules);
    // Rule 2's slot: the OutputIntent subtype the target mandates.
    // `/GTS_PDFX` and `/GTS_PDFA1` are mutually exclusive claims, so
    // exactly one of the two checks runs.
    match conformance {
        ConformanceTarget::PdfX4 => {
            check_rule_2_output_intent(pdf_bytes, declared_intent, &mut failed_rules);
        }
        ConformanceTarget::PdfA2b => {
            check_rule_a1_output_intent(pdf_bytes, declared_intent, &mut failed_rules);
        }
    }
    check_rule_3_every_page_has_trim_box(pdf_bytes, geometry, &mut failed_rules);
    check_rule_4_forbidden_annotations(pdf_bytes, &mut failed_rules);
    check_rule_5_transparency_groups_have_cs(pdf_bytes, &mut failed_rules);
    check_rule_6_image_xobjects_have_colorspace(pdf_bytes, &mut failed_rules);
    // Rule 7 is PDF/X-4-only in *requirement*: ISO 19005-2 permits an
    // Info-dict `/Trapped` but never requires one, so an A-2b document
    // that omits it is conformant.
    if matches!(conformance, ConformanceTarget::PdfX4) {
        check_rule_7_trapped_is_true_or_false(pdf_bytes, &mut failed_rules);
    }
    // Rule 8 (XMP stream present) is shared; the identification-schema
    // check it chains into is target-specific.
    check_rule_8_xmp_metadata_present(pdf_bytes, conformance, &mut failed_rules, &mut warnings);
    if matches!(conformance, ConformanceTarget::PdfA2b) {
        check_rule_a3_no_pdfx_identification_residue(pdf_bytes, &mut failed_rules);
    }
    // Rule 10 (Issue 451) is shared — both standards require every
    // device colour space to be backed by the OutputIntent. Appended
    // last so the `PdfX4` report still reads in ascending rule order
    // (`PDFX-4.1 … PDFX-4.9, PDFX-4.10`) and the `PdfA2b` report keeps
    // its Issue-449 prefix intact ahead of the new shared entry.
    check_rule_10_device_color_matches_output_intent(
        pdf_bytes,
        declared_intent,
        conformance,
        &mut failed_rules,
    );

    PreflightReport {
        failed_rules,
        warnings,
    }
}

impl PreflightReport {
    /// Serialise the report to a stable JSON string.
    ///
    /// Hand-rolled to avoid pulling `serde_json` into the engine's
    /// dependency graph — the shape is fixed and tiny, so the cost
    /// of a generic serialiser is not justified. Output shape:
    ///
    /// ```text
    /// {
    ///   "failed_rules": [
    ///     { "id": "PDFX-4.4", "description": "...", "detail": "..." }
    ///   ],
    ///   "warnings": [
    ///     { "id": "...", "message": "..." }
    ///   ]
    /// }
    /// ```
    ///
    /// All string values are escaped per RFC 8259 §7.
    ///
    /// **Unchanged by Issue 449.** The mode-aware rule table changes
    /// *which* rules can appear and the `id` values they carry
    /// (`PDFA-2B.<n>` joins `PDFX-4.<n>`), never the keys, nesting, or
    /// escaping — so the `otisk` CLI and any other consumer parsing this
    /// string keeps working verbatim.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut out = String::new();
        out.push('{');
        out.push_str("\"failed_rules\":[");
        for (i, rule) in self.failed_rules.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"id\":");
            push_json_string(&mut out, rule.id);
            out.push_str(",\"description\":");
            push_json_string(&mut out, rule.description);
            out.push_str(",\"detail\":");
            push_json_string(&mut out, &rule.detail);
            out.push('}');
        }
        out.push_str("],\"warnings\":[");
        for (i, w) in self.warnings.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"id\":");
            push_json_string(&mut out, w.id);
            out.push_str(",\"message\":");
            push_json_string(&mut out, &w.message);
            out.push('}');
        }
        out.push_str("]}");
        out
    }
}

/// RFC 8259 §7 minimal JSON string escape. Quotes the value with
/// surrounding `"`, escapes backslash / quote / control chars.
fn push_json_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0C' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

// -- Rule 1 ------------------------------------------------------------

fn check_rule_1_box_containment(geometry: &[PreflightPageGeometry], failed: &mut Vec<Rule>) {
    for (idx, g) in geometry.iter().enumerate() {
        if let Err(msg) = check_box_invariants(idx, g.media, g.bleed, g.trim, g.art, g.crop) {
            failed.push(Rule {
                id: "PDFX-4.1",
                description: "Per-page PDF 1.7 §14.11.2 box containment (Issue 100)",
                detail: msg,
            });
        }
    }
}

// -- Rule 2 ------------------------------------------------------------

fn check_rule_2_output_intent(
    pdf_bytes: &[u8],
    declared_intent: OutputIntent,
    failed: &mut Vec<Rule>,
) {
    // PDF/X-4 §6.2.5 — `/OutputIntents` array with `/S /GTS_PDFX`.
    // We byte-grep for both tokens; if either is missing the rule
    // fires. We do not parse the array — Phase 6 will deepen this.
    let has_array = byte_contains(pdf_bytes, b"/OutputIntents");
    let has_gts = byte_contains(pdf_bytes, b"/GTS_PDFX");
    if !has_array || !has_gts {
        failed.push(Rule {
            id: "PDFX-4.2",
            description: "Document declares /OutputIntents with /S /GTS_PDFX (PDF/X-4 §6.2.5)",
            detail: format!(
                "missing token(s): /OutputIntents={}, /GTS_PDFX={} (declared intent: {:?})",
                has_array, has_gts, declared_intent
            ),
        });
    }
}

// -- Rule PDFA-2B.1 ----------------------------------------------------

fn check_rule_a1_output_intent(
    pdf_bytes: &[u8],
    declared_intent: OutputIntent,
    failed: &mut Vec<Rule>,
) {
    // ISO 19005-2 §6.2.2 — `/OutputIntents` array with `/S /GTS_PDFA1`
    // (PDF/A-2 retains the PDF/A-1 subtype value; there is no
    // `GTS_PDFA2`). The mirror of PDFX-4.2, and the reason the rule
    // table had to split: `/GTS_PDFX` and `/GTS_PDFA1` are mutually
    // exclusive claims about the same document, so PDFX-4.2 fires on a
    // *correct* A-2b file. Same byte-grep depth as PDFX-4.2 — we do not
    // parse the array.
    let has_array = byte_contains(pdf_bytes, b"/OutputIntents");
    let has_gts = byte_contains(pdf_bytes, b"/GTS_PDFA1");
    if !has_array || !has_gts {
        failed.push(Rule {
            id: "PDFA-2B.1",
            description: "Document declares /OutputIntents with /S /GTS_PDFA1 (PDF/A-2b, \
                          ISO 19005-2 §6.2.2)",
            detail: format!(
                "PDF/A-2b profile: missing token(s): /OutputIntents={}, /GTS_PDFA1={} \
                 (declared intent: {:?})",
                has_array, has_gts, declared_intent
            ),
        });
    }
}

// -- Rule 3 ------------------------------------------------------------

fn check_rule_3_every_page_has_trim_box(
    pdf_bytes: &[u8],
    geometry: &[PreflightPageGeometry],
    failed: &mut Vec<Rule>,
) {
    // PDF/X-4 §6.3 — every page object must declare `/TrimBox`. The
    // geometry table trivially carries one per page (the engine
    // synthesises it from the layout), so the check protects against
    // *drift* between the geometry side-channel and the serialised
    // emit pass: if geometry says N pages but the byte stream has
    // fewer `/TrimBox` tokens, something dropped a TrimBox on the
    // emit floor.
    let trim_token_count = count_token_occurrences(pdf_bytes, b"/TrimBox");
    if trim_token_count < geometry.len() {
        failed.push(Rule {
            id: "PDFX-4.3",
            description: "Every page declares a /TrimBox (PDF/X-4 §6.3)",
            detail: format!(
                "geometry declares {} pages but only {} /TrimBox token(s) found in PDF stream",
                geometry.len(),
                trim_token_count,
            ),
        });
    }
}

// -- Rule 4 ------------------------------------------------------------

fn check_rule_4_forbidden_annotations(pdf_bytes: &[u8], failed: &mut Vec<Rule>) {
    // Issue 102 byte-grep — exact same scanner the integration tier
    // uses. `Err(violations)` means at least one forbidden Name was
    // found; we flatten the per-occurrence vec into a single rule
    // entry so the JSON shape stays one-rule-per-id.
    if let Err(violations) = validate_no_forbidden_annotations(pdf_bytes) {
        failed.push(Rule {
            id: "PDFX-4.4",
            description: "No PDF/X-4 §6.4 forbidden annotation subtypes",
            detail: violations.join("; "),
        });
    }
}

// -- Rule 5 ------------------------------------------------------------

fn check_rule_5_transparency_groups_have_cs(pdf_bytes: &[u8], failed: &mut Vec<Rule>) {
    // Heuristic byte-grep per Issue 104 strategy section — count
    // `/S /Transparency` occurrences and require that each has a
    // sibling `/CS` Name within a small lookbehind / lookahead
    // window (~ 256 bytes — well over the typical group dict size).
    // False positives endorsed by the spec; Phase 6 will replace
    // this with a real dict-walk.
    let needle = b"/S /Transparency";
    let mut cursor = 0usize;
    let mut groups_seen = 0usize;
    let mut groups_missing_cs = 0usize;
    while cursor + needle.len() <= pdf_bytes.len() {
        // Try the exact form first; if not present, try the variant
        // `/S/Transparency` (no whitespace, PDF 1.7 §7.3.5).
        let match_len = if pdf_bytes[cursor..].starts_with(needle) {
            Some(needle.len())
        } else if pdf_bytes[cursor..].starts_with(b"/S/Transparency") {
            Some(b"/S/Transparency".len())
        } else {
            None
        };
        if let Some(len) = match_len {
            groups_seen += 1;
            // Window of ~ 256 bytes around the match. CS must appear
            // either immediately before (other dict entries first)
            // or after the `/S /Transparency` declaration.
            let win_lo = cursor.saturating_sub(256);
            let win_hi = (cursor + len + 256).min(pdf_bytes.len());
            if !byte_contains(&pdf_bytes[win_lo..win_hi], b"/CS") {
                groups_missing_cs += 1;
            }
            cursor += len;
        } else {
            cursor += 1;
        }
    }
    if groups_missing_cs > 0 {
        failed.push(Rule {
            id: "PDFX-4.5",
            description: "Every transparency group declares /CS (PDF/X-4 §6.4 / PDF 1.7 §11.6.6)",
            detail: format!(
                "{} of {} /S /Transparency group(s) missing a sibling /CS Name (heuristic)",
                groups_missing_cs, groups_seen,
            ),
        });
    }
}

// -- Rule 6 ------------------------------------------------------------

fn check_rule_6_image_xobjects_have_colorspace(pdf_bytes: &[u8], failed: &mut Vec<Rule>) {
    // Heuristic byte-grep — count `/Subtype /Image` occurrences and
    // require each to have a `/ColorSpace` Name within ~ 512 bytes
    // either side. The engine's Issue 79 + Issue 103 wiring puts
    // `/ColorSpace [/ICCBased <ref>]` directly into every image
    // XObject dict, so this is a thin regression guard.
    let mut cursor = 0usize;
    let mut images_seen = 0usize;
    let mut images_missing_cs = 0usize;
    let needles: [&[u8]; 2] = [b"/Subtype /Image", b"/Subtype/Image"];
    while cursor < pdf_bytes.len() {
        let mut matched_len: Option<usize> = None;
        for n in &needles {
            if pdf_bytes[cursor..].starts_with(n) {
                matched_len = Some(n.len());
                break;
            }
        }
        if let Some(len) = matched_len {
            // Ensure the match is at a word boundary (rule out
            // `/Subtype /ImageMask` — actually that IS an image
            // XObject too, but it doesn't end at `/Image` proper).
            // Use the same delimiter set as Issue 102.
            let after = cursor + len;
            let is_boundary = after >= pdf_bytes.len()
                || matches!(
                    pdf_bytes[after],
                    b'/' | b' '
                        | b'\t'
                        | b'\r'
                        | b'\n'
                        | 0x0C
                        | b'['
                        | b']'
                        | b'<'
                        | b'>'
                        | b'('
                        | b')'
                        | b'%'
                );
            if is_boundary {
                images_seen += 1;
                let win_lo = cursor.saturating_sub(512);
                let win_hi = (after + 512).min(pdf_bytes.len());
                if !byte_contains(&pdf_bytes[win_lo..win_hi], b"/ColorSpace") {
                    images_missing_cs += 1;
                }
            }
            cursor = after;
        } else {
            cursor += 1;
        }
    }
    if images_missing_cs > 0 {
        failed.push(Rule {
            id: "PDFX-4.6",
            description: "Every image XObject declares /ColorSpace (PDF/X-4 §6.2.4 / Issue 103)",
            detail: format!(
                "{} of {} /Subtype /Image XObject(s) missing /ColorSpace within heuristic window",
                images_missing_cs, images_seen,
            ),
        });
    }
}

// -- Rule 7 ------------------------------------------------------------

fn check_rule_7_trapped_is_true_or_false(pdf_bytes: &[u8], failed: &mut Vec<Rule>) {
    // PDF/X-4 §6.2.6 — `/Trapped` in the Info dict MUST be `/True`
    // or `/False`; `/Unknown` (the PDF 1.7 default) is forbidden.
    // We byte-grep for the `/Trapped` Name and inspect the next
    // non-whitespace Name.
    let token = b"/Trapped";
    let mut cursor = 0usize;
    let mut found_acceptable = false;
    let mut found_any = false;
    while cursor + token.len() <= pdf_bytes.len() {
        if &pdf_bytes[cursor..cursor + token.len()] != token {
            cursor += 1;
            continue;
        }
        // Ensure word-boundary.
        let after = cursor + token.len();
        if after < pdf_bytes.len()
            && !matches!(pdf_bytes[after], b'/' | b' ' | b'\t' | b'\r' | b'\n' | 0x0C)
        {
            cursor += 1;
            continue;
        }
        found_any = true;
        // Skip whitespace.
        let mut probe = after;
        while probe < pdf_bytes.len()
            && matches!(pdf_bytes[probe], b' ' | b'\t' | b'\r' | b'\n' | 0x0C)
        {
            probe += 1;
        }
        if probe < pdf_bytes.len() && pdf_bytes[probe] == b'/' {
            let val_start = probe + 1;
            if pdf_bytes[val_start..].starts_with(b"True")
                || pdf_bytes[val_start..].starts_with(b"False")
            {
                found_acceptable = true;
                break;
            }
        }
        cursor += 1;
    }
    if !found_any {
        failed.push(Rule {
            id: "PDFX-4.7",
            description: "Info dict /Trapped is /True or /False (PDF/X-4 §6.2.6)",
            detail: "no /Trapped Name found in PDF byte stream".to_owned(),
        });
    } else if !found_acceptable {
        failed.push(Rule {
            id: "PDFX-4.7",
            description: "Info dict /Trapped is /True or /False (PDF/X-4 §6.2.6)",
            detail: "/Trapped found but its value is neither /True nor /False".to_owned(),
        });
    }
}

// -- Rule 8 ------------------------------------------------------------

fn check_rule_8_xmp_metadata_present(
    pdf_bytes: &[u8],
    conformance: ConformanceTarget,
    failed: &mut Vec<Rule>,
    warnings: &mut Vec<Warning>,
) {
    // Shared rule — both PDF/X-4 §6.2.7 and ISO 19005-2 §6.6.1 require
    // an XMP metadata stream `/Type /Metadata /Subtype /XML`. We check
    // for both Names; *which* identification schema that stream has to
    // carry is target-specific and chains into
    // [`check_identification_schema`].
    let has_type =
        byte_contains(pdf_bytes, b"/Type /Metadata") || byte_contains(pdf_bytes, b"/Type/Metadata");
    let has_subtype =
        byte_contains(pdf_bytes, b"/Subtype /XML") || byte_contains(pdf_bytes, b"/Subtype/XML");
    if !has_type || !has_subtype {
        failed.push(Rule {
            id: "PDFX-4.8",
            description: "XMP metadata stream present (PDF/X-4 §6.2.7 / ISO 19005-2 §6.6.1)",
            detail: format!(
                "missing token(s): /Type /Metadata={}, /Subtype /XML={}",
                has_type, has_subtype
            ),
        });
    } else {
        check_identification_schema(pdf_bytes, conformance, failed, warnings);
    }
}

// -- Rules PDFX-4.9 / PDFA-2B.2 ----------------------------------------

/// The XMP *identification* schema — the property that tells a consumer
/// which standard the file claims. Issue 104 deferred this check to
/// Issue 105 and left an advisory warning in its place; Issue 449 does
/// it, because under `PdfA2b` the identification schema is the whole
/// difference between the two targets and a preflight that ignores it
/// cannot tell a correct A-2b file from a mislabelled one.
///
/// # Why the reachability gate
///
/// The pass is a byte slide, not a parser (Issue 104's explicit scope).
/// It can only validate a packet whose RDF body is literally present in
/// the byte stream. otisk writes the `/Metadata` stream in the clear —
/// even under the `compressed-objstm` feature, which packs *objects*,
/// not stream payloads — so the real emit path always lands on the
/// checked branch. A stream that declares `/Type /Metadata` without a
/// reachable `<rdf:Description>` (a compressed, encrypted, or synthetic
/// packet) is exactly the case Issue 105's deferral covers: we degrade
/// to the historical advisory warning rather than invent a failure we
/// cannot substantiate.
fn check_identification_schema(
    pdf_bytes: &[u8],
    conformance: ConformanceTarget,
    failed: &mut Vec<Rule>,
    warnings: &mut Vec<Warning>,
) {
    if !byte_contains(pdf_bytes, b"<rdf:Description") {
        warnings.push(Warning {
            id: match conformance {
                ConformanceTarget::PdfX4 => "PDFX-4.8-shallow",
                ConformanceTarget::PdfA2b => "PDFA-2B.2-shallow",
            },
            message: format!(
                "XMP metadata stream present but its <rdf:Description> body is not \
                 reachable in the byte stream; {} identification-schema validation \
                 skipped (byte-grep pass, see Issue 104 scope / Issue 105)",
                match conformance {
                    ConformanceTarget::PdfX4 => "pdfxid:GTS_PDFXVersion",
                    ConformanceTarget::PdfA2b => "pdfaid:part / pdfaid:conformance",
                },
            ),
        });
        return;
    }
    match conformance {
        ConformanceTarget::PdfX4 => {
            // ISO 15930-7:2010 §6.2.4 — the one identifier PDF/X-4 calls
            // for, with its value. `pdfx:GTS_PDFXConformance` is
            // PDF/X-1a-only and deliberately absent (Issue 105).
            if !byte_contains(pdf_bytes, b"GTS_PDFXVersion>PDF/X-4<") {
                failed.push(Rule {
                    id: "PDFX-4.9",
                    description: "XMP declares pdfxid:GTS_PDFXVersion = PDF/X-4 \
                                  (ISO 15930-7:2010 §6.2.4)",
                    detail: "PDF/X-4 profile: XMP packet reachable but carries no \
                             <pdfxid:GTS_PDFXVersion>PDF/X-4</pdfxid:GTS_PDFXVersion>"
                        .to_owned(),
                });
            }
        }
        ConformanceTarget::PdfA2b => {
            // ISO 19005-2 §6.6.4 — the PDF/A Identification Schema. Both
            // values matter: `part` = 1 or `conformance` = A would
            // validate against a different profile than the one the
            // engine emitted for.
            let has_part = byte_contains(pdf_bytes, b"<pdfaid:part>2</pdfaid:part>");
            let has_conformance =
                byte_contains(pdf_bytes, b"<pdfaid:conformance>B</pdfaid:conformance>");
            if !has_part || !has_conformance {
                failed.push(Rule {
                    id: "PDFA-2B.2",
                    description: "XMP declares pdfaid:part = 2 and pdfaid:conformance = B \
                                  (PDF/A-2b, ISO 19005-2 §6.6.4)",
                    detail: format!(
                        "PDF/A-2b profile: XMP packet reachable but missing \
                         <pdfaid:part>2</pdfaid:part>={}, \
                         <pdfaid:conformance>B</pdfaid:conformance>={}",
                        has_part, has_conformance
                    ),
                });
            }
        }
    }
}

// -- Rule PDFA-2B.3 ----------------------------------------------------

fn check_rule_a3_no_pdfx_identification_residue(pdf_bytes: &[u8], failed: &mut Vec<Rule>) {
    // A file claims exactly one standard. Two residues would make an
    // otherwise-correct A-2b document non-conformant:
    //
    // * any `pdfxid:` property — the document would claim PDF/X-4 too;
    // * `pdf:Trapped` in the packet — ISO 19005-2 §6.6.2.3.1 t1+t2:
    //   veraPDF's PDF/A-2 model treats it as neither a predefined
    //   Adobe-PDF-schema property nor one declared in an extension
    //   schema, so Issue 448 drops it from the A-2b packet.
    //
    // Pure negative check, so it needs no packet-reachability gate: an
    // absent packet trivially carries no residue, and PDFX-4.8 already
    // owns the "no XMP at all" failure. The `/Trapped` needle is the XMP
    // *element* (`<pdf:Trapped`) — the Info dict's `/Trapped /False`
    // stays, and PDF/A-2's Info↔XMP consistency rule (§6.6.2.1) does not
    // cover it.
    let has_pdfxid = byte_contains(pdf_bytes, b"pdfxid");
    let has_xmp_trapped = byte_contains(pdf_bytes, b"<pdf:Trapped");
    if has_pdfxid || has_xmp_trapped {
        failed.push(Rule {
            id: "PDFA-2B.3",
            description: "XMP carries no PDF/X-4 identification residue — no pdfxid: property, \
                          no pdf:Trapped (PDF/A-2b, ISO 19005-2 §6.6.2.3.1)",
            detail: format!(
                "PDF/A-2b profile: forbidden XMP token(s) present: pdfxid={}, pdf:Trapped={}",
                has_pdfxid, has_xmp_trapped
            ),
        });
    }
}

// -- Rule PDFX-4.10 -----------------------------------------------------

fn check_rule_10_device_color_matches_output_intent(
    pdf_bytes: &[u8],
    declared_intent: OutputIntent,
    conformance: ConformanceTarget,
    failed: &mut Vec<Rule>,
) {
    // Issue 451 — a device colour space is only meaningful when the
    // document's OutputIntent backs it. ISO 15930-7:2010 §6.2.4 and ISO
    // 19005-2:2011 §6.2.4.3 (testNumber 2 for DeviceRGB, testNumber 3
    // for DeviceCMYK) state the same requirement, so this is a SHARED
    // rule and keeps a `PDFX-4.*` id per the module docs'
    // *Rule-identifier scheme*.
    //
    // The forbidden token is whichever device space the intent does NOT
    // back; the `detail` string names the intent so a caller reading the
    // JSON can tell the two directions apart. `/DeviceGray` is never
    // flagged — any output intent backs it (veraPDF's model asks only
    // that some output colour space exist).
    //
    // Byte-grep depth, same heuristic tier as rules 5 and 6: the scan
    // sees `/ColorSpace` entries, `/Group /CS` values, and — the case
    // that motivated the rule — the *alternate* space of a
    // `/Separation` / `/DeviceN` array, which veraPDF reports at
    // `…/colorSpace[0]/alternate[0]`. It does NOT see `k` / `K`
    // operators inside Flate-compressed content streams; those are
    // covered structurally instead, by every content-stream colour
    // dispatcher in `crate::pdf::content` / `::shadow` selecting its
    // operator from `OutputIntent::is_cmyk`, and by the byte-scan
    // regression test on the emitted streams.
    //
    // Issue 452 closed the last known source of findings on the sRGB
    // side: SVG payloads declaring `device-cmyk(…)` / `spot-color(…)`
    // used to re-inject `/DeviceCMYK` into svg2pdf's Form XObject
    // (Separation alternates, gradient shadings, and the solid `k`
    // rewrite) without seeing the document's OutputIntent, and this rule
    // reported them as a true positive. The intent now reaches
    // `crate::svg_emit::emit::emit_svg_form_xobject` as a parameter,
    // so the whole visual corpus rendered under the
    // default sRGB intent is clean. A finding here is a regression, not
    // a known gap.
    //
    // Still uncovered by the corpus: the reverse direction
    // (`/DeviceRGB` under a CMYK intent) has no fixture that trips it —
    // the rule's unit tests below drive it synthetically. Preflight
    // defaults to `PreflightLevel::None`, so this rule only surfaces
    // where a caller asked for it.
    let (forbidden, backed): (&[u8], &[u8]) = if declared_intent.is_cmyk() {
        (b"/DeviceRGB", b"/DeviceCMYK")
    } else {
        (b"/DeviceCMYK", b"/DeviceRGB")
    };
    let hits = count_token_occurrences(pdf_bytes, forbidden);
    if hits > 0 {
        failed.push(Rule {
            id: "PDFX-4.10",
            description: "Device colour spaces match the OutputIntent — no DeviceCMYK under a \
                          non-CMYK intent and no DeviceRGB under a CMYK intent (ISO 15930-7 \
                          §6.2.4 / ISO 19005-2 §6.2.4.3)",
            detail: format!(
                "{} profile, {:?} output intent (backs {}): {} unbacked {} token(s) in byte stream",
                match conformance {
                    ConformanceTarget::PdfX4 => "PDF/X-4",
                    ConformanceTarget::PdfA2b => "PDF/A-2b",
                },
                declared_intent,
                String::from_utf8_lossy(backed),
                hits,
                String::from_utf8_lossy(forbidden),
            ),
        });
    }
}

// -- Byte-grep helpers --------------------------------------------------

/// Returns `true` iff `haystack` contains `needle`. O(n·m) sliding
/// scan — the inputs are small enough that the constant-factor cost
/// of `memmem` is not justified, and the engine has no
/// `memchr::memmem` dependency in its non-dev graph.
fn byte_contains(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if haystack.len() < needle.len() {
        return false;
    }
    let last = haystack.len() - needle.len();
    let mut i = 0usize;
    while i <= last {
        if &haystack[i..i + needle.len()] == needle {
            return true;
        }
        i += 1;
    }
    false
}

/// Counts how many times `needle` appears in `haystack` as a
/// word-bounded match (delimiter after, per PDF 1.7 §7.2.2). Used
/// by rule 3 to count `/TrimBox` tokens.
fn count_token_occurrences(haystack: &[u8], needle: &[u8]) -> usize {
    if needle.is_empty() || haystack.len() < needle.len() {
        return 0;
    }
    let mut count = 0usize;
    let mut i = 0usize;
    let last = haystack.len() - needle.len();
    while i <= last {
        if &haystack[i..i + needle.len()] == needle {
            // Boundary check — Name terminators per PDF 1.7 §7.2.2.
            let after = i + needle.len();
            let is_boundary = after >= haystack.len()
                || matches!(
                    haystack[after],
                    b'/' | b' '
                        | b'\t'
                        | b'\r'
                        | b'\n'
                        | 0x0C
                        | b'['
                        | b']'
                        | b'<'
                        | b'>'
                        | b'('
                        | b')'
                        | b'%'
                );
            if is_boundary {
                count += 1;
                i = after;
                continue;
            }
        }
        i += 1;
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test 1 — `run_preflight` against a deliberately-broken byte
    /// stream that injects `/Subtype /Movie` fires rule PDFX-4.4.
    #[test]
    fn issue_104_run_preflight_flags_forbidden_movie_subtype() {
        // Hand-rolled PDF skeleton with a forbidden `/Movie`
        // annotation subtype. We give it just enough of the other
        // expected tokens that *only* rule 4 fires — the other
        // rules are exercised separately below.
        let pdf = b"\
%PDF-1.7\n\
/OutputIntents [<< /S /GTS_PDFX >>]\n\
/TrimBox [0 0 100 100]\n\
/Type /Metadata /Subtype /XML\n\
/Trapped /False\n\
/Subtype /Movie\n\
%%EOF";
        // No transparency groups, no images, so rules 5/6 stay
        // silent. Box-containment rule 1 needs `geometry` — pass
        // one well-formed page so it doesn't fire.
        let geometry = [PreflightPageGeometry {
            media: Rect::new(0.0, 0.0, 100.0, 100.0),
            bleed: Rect::new(0.0, 0.0, 100.0, 100.0),
            trim: Rect::new(0.0, 0.0, 100.0, 100.0),
            art: Rect::new(0.0, 0.0, 100.0, 100.0),
            crop: None,
        }];
        let report = run_preflight(pdf, &geometry, OutputIntent::Srgb);
        assert!(
            report.failed_rules.iter().any(|r| r.id == "PDFX-4.4"),
            "expected PDFX-4.4 in failed_rules, got: {:#?}",
            report.failed_rules,
        );
    }

    /// Test 2 — box-containment violation per Issue 100 — page with
    /// MediaBox smaller than BleedBox trips rule PDFX-4.1.
    #[test]
    fn issue_104_box_containment_violation_fires_rule_1() {
        let bad_geom = [PreflightPageGeometry {
            media: Rect::new(0.0, 0.0, 100.0, 100.0),
            // BleedBox extends past MediaBox on the right.
            bleed: Rect::new(0.0, 0.0, 120.0, 100.0),
            trim: Rect::new(0.0, 0.0, 100.0, 100.0),
            art: Rect::new(0.0, 0.0, 100.0, 100.0),
            crop: None,
        }];
        // Minimal byte stream with all the other tokens present so
        // *only* rule 1 fires.
        let pdf = b"\
/OutputIntents /GTS_PDFX /TrimBox /Trapped /False \
/Type /Metadata /Subtype /XML";
        let report = run_preflight(pdf, &bad_geom, OutputIntent::Srgb);
        let ids: Vec<&str> = report.failed_rules.iter().map(|r| r.id).collect();
        assert!(
            ids.contains(&"PDFX-4.1"),
            "expected PDFX-4.1 in failed_rules, got ids = {:?}",
            ids
        );
    }

    /// Test 3 — `to_json` round-trip on a populated report produces
    /// a parseable JSON shape. We string-match the expected
    /// substrings rather than pulling in `serde_json`.
    #[test]
    fn issue_104_to_json_emits_parseable_shape() {
        let report = PreflightReport {
            failed_rules: vec![Rule {
                id: "PDFX-4.4",
                description: "No forbidden annotations",
                detail: "Movie annotation at byte 42".to_owned(),
            }],
            warnings: vec![Warning {
                id: "PDFX-4.8-shallow",
                message: "schema deepening deferred to 105".to_owned(),
            }],
        };
        let json = report.to_json();
        assert!(json.starts_with('{'));
        assert!(json.ends_with('}'));
        assert!(json.contains("\"failed_rules\":["));
        assert!(json.contains("\"warnings\":["));
        assert!(json.contains("\"id\":\"PDFX-4.4\""));
        assert!(json.contains("\"description\":\"No forbidden annotations\""));
        assert!(json.contains("\"detail\":\"Movie annotation at byte 42\""));
        assert!(json.contains("\"id\":\"PDFX-4.8-shallow\""));
        assert!(json.contains("\"message\":\"schema deepening deferred to 105\""));
        // Quotes / control chars in the inputs are escaped.
        let tricky = PreflightReport {
            failed_rules: vec![Rule {
                id: "X",
                description: "X",
                detail: "with \"quotes\" and \nnewline".to_owned(),
            }],
            warnings: vec![],
        };
        let tj = tricky.to_json();
        assert!(tj.contains("\\\""), "must escape quotes: {}", tj);
        assert!(tj.contains("\\n"), "must escape newlines: {}", tj);
    }

    /// Test 4 — a clean engine-emitted PDF stand-in (all eight
    /// expected tokens present, single well-formed page) produces
    /// an empty `failed_rules` list. Acts as the "no false
    /// positives on the happy path" guard.
    #[test]
    fn issue_104_clean_stream_produces_empty_failed_rules() {
        let pdf = b"\
%PDF-1.7\n\
/OutputIntents [<< /S /GTS_PDFX >>]\n\
/TrimBox [0 0 100 100]\n\
/Type /Metadata /Subtype /XML\n\
/Trapped /True\n\
%%EOF";
        let geometry = [PreflightPageGeometry {
            media: Rect::new(0.0, 0.0, 100.0, 100.0),
            bleed: Rect::new(0.0, 0.0, 100.0, 100.0),
            trim: Rect::new(0.0, 0.0, 100.0, 100.0),
            art: Rect::new(0.0, 0.0, 100.0, 100.0),
            crop: None,
        }];
        let report = run_preflight(pdf, &geometry, OutputIntent::Srgb);
        assert!(
            report.failed_rules.is_empty(),
            "expected zero failed rules, got: {:#?}",
            report.failed_rules,
        );
        // Rule 8's advisory warning fires regardless of pass/fail.
        assert_eq!(report.warnings.len(), 1);
        assert_eq!(report.warnings[0].id, "PDFX-4.8-shallow");
    }

    /// Test 5 — missing OutputIntents trips rule 2, missing
    /// `/Trapped` trips rule 7, missing XMP `/Type /Metadata` trips
    /// rule 8. Verifies the three byte-grep rules fire independently
    /// of one another.
    #[test]
    fn issue_104_missing_tokens_fire_independent_rules() {
        // Stream is missing /OutputIntents, /Trapped, /Type /Metadata.
        let pdf = b"%PDF-1.7\n/TrimBox [0 0 100 100]\n%%EOF";
        let geometry = [PreflightPageGeometry {
            media: Rect::new(0.0, 0.0, 100.0, 100.0),
            bleed: Rect::new(0.0, 0.0, 100.0, 100.0),
            trim: Rect::new(0.0, 0.0, 100.0, 100.0),
            art: Rect::new(0.0, 0.0, 100.0, 100.0),
            crop: None,
        }];
        let report = run_preflight(pdf, &geometry, OutputIntent::Srgb);
        let ids: Vec<&str> = report.failed_rules.iter().map(|r| r.id).collect();
        assert!(ids.contains(&"PDFX-4.2"), "expected rule 2: {:?}", ids);
        assert!(ids.contains(&"PDFX-4.7"), "expected rule 7: {:?}", ids);
        assert!(ids.contains(&"PDFX-4.8"), "expected rule 8: {:?}", ids);
        // Rule 3 should NOT fire (one page, one /TrimBox token).
        assert!(
            !ids.contains(&"PDFX-4.3"),
            "rule 3 should not fire: {:?}",
            ids
        );
    }

    // Test 6 (preflight observation-only, no byte drift) drives the full
    // otisk::Engine; it moved to crates/otisk/tests/issue_104_preflight_byte_drift.rs.

    // ==================================================================
    // Issue 449 — mode-aware rule table.
    //
    // Every target-specific rule below gets a positive (correct file
    // passes) and a negative (injected violation is caught) test, in the
    // Issue 433-A injection style: start from a clean stand-in and mutate
    // exactly one token, so a failure names one cause.
    // ==================================================================

    /// One well-formed page — the geometry every Issue 449 stand-in uses,
    /// so rules PDFX-4.1 / PDFX-4.3 stay silent and the byte-grep rules
    /// are the only thing under test.
    fn one_clean_page() -> [PreflightPageGeometry; 1] {
        [PreflightPageGeometry {
            media: Rect::new(0.0, 0.0, 100.0, 100.0),
            bleed: Rect::new(0.0, 0.0, 100.0, 100.0),
            trim: Rect::new(0.0, 0.0, 100.0, 100.0),
            art: Rect::new(0.0, 0.0, 100.0, 100.0),
            crop: None,
        }]
    }

    /// A conformant **PDF/A-2b** byte stand-in: `/S /GTS_PDFA1`, the AIIM
    /// identification pair inside a reachable RDF body, no `pdfxid:`, no
    /// `<pdf:Trapped>`. Mirrors what Issue 448's emitter actually writes.
    const A2B_CLEAN: &[u8] = b"\
%PDF-1.7\n\
/OutputIntents [<< /S /GTS_PDFA1 /DestOutputProfile 9 0 R >>]\n\
/TrimBox [0 0 100 100]\n\
/Type /Metadata /Subtype /XML\n\
<rdf:Description rdf:about=\"\">\
<pdfaid:part>2</pdfaid:part>\
<pdfaid:conformance>B</pdfaid:conformance>\
</rdf:Description>\n\
%%EOF";

    /// A conformant **PDF/X-4** byte stand-in with a reachable RDF body —
    /// the Issue 104 stand-ins predate the identification rule and stop
    /// at the `/Type /Metadata` header, so rule PDFX-4.9 needs its own.
    const X4_CLEAN: &[u8] = b"\
%PDF-1.7\n\
/OutputIntents [<< /S /GTS_PDFX /DestOutputProfile 9 0 R >>]\n\
/TrimBox [0 0 100 100]\n\
/Type /Metadata /Subtype /XML\n\
/Trapped /False\n\
<rdf:Description rdf:about=\"\">\
<pdf:Trapped>False</pdf:Trapped>\
<pdfxid:GTS_PDFXVersion>PDF/X-4</pdfxid:GTS_PDFXVersion>\
</rdf:Description>\n\
%%EOF";

    /// Run the mode-aware pass over `pdf` and return the fired rule ids.
    fn ids_for(pdf: &[u8], target: ConformanceTarget) -> Vec<&'static str> {
        run_preflight_with_conformance(pdf, &one_clean_page(), OutputIntent::Srgb, target)
            .failed_rules
            .iter()
            .map(|r| r.id)
            .collect()
    }

    /// **The headline acceptance test.** A correct PDF/A-2b file reports
    /// **zero** failed rules under the A-2b table — including the two
    /// PDF/X-4-only rules whose requirement it deliberately does not
    /// satisfy (no `/GTS_PDFX`, no Info-dict `/Trapped`).
    #[test]
    fn issue_449_clean_a2b_stream_has_zero_failed_rules() {
        let report = run_preflight_with_conformance(
            A2B_CLEAN,
            &one_clean_page(),
            OutputIntent::Fogra39,
            ConformanceTarget::PdfA2b,
        );
        assert!(
            report.failed_rules.is_empty(),
            "a correct A-2b stream must report zero failed rules, got: {:#?}",
            report.failed_rules,
        );
        // The identification schema was actually validated, so there is
        // nothing left to defer.
        assert!(
            report.warnings.is_empty(),
            "reachable A-2b packet must not warn, got: {:#?}",
            report.warnings,
        );
    }

    /// The defect Issue 449 fixes, pinned from the other side: the very
    /// same correct A-2b bytes DO fail under the PDF/X-4 table, on
    /// exactly the rules whose requirement inverts (PDFX-4.2's
    /// `/GTS_PDFX`, PDFX-4.7's `/Trapped`, PDFX-4.9's `pdfxid:`). If this
    /// test ever goes green the rule table stopped being mode-aware.
    #[test]
    fn issue_449_a2b_stream_under_the_x4_table_is_the_wrong_answer() {
        let ids = ids_for(A2B_CLEAN, ConformanceTarget::PdfX4);
        for expected in ["PDFX-4.2", "PDFX-4.7", "PDFX-4.9"] {
            assert!(
                ids.contains(&expected),
                "the X-4 table must (wrongly) flag a correct A-2b file on {expected}: {ids:?}",
            );
        }
    }

    /// Mirror direction: a correct PDF/X-4 file fails under the A-2b
    /// table. Together with the test above this proves the two tables are
    /// genuinely disjoint on their target-specific rules rather than one
    /// being a superset that happens to pass.
    #[test]
    fn issue_449_x4_stream_under_the_a2b_table_is_the_wrong_answer() {
        let ids = ids_for(X4_CLEAN, ConformanceTarget::PdfA2b);
        for expected in ["PDFA-2B.1", "PDFA-2B.2", "PDFA-2B.3"] {
            assert!(
                ids.contains(&expected),
                "the A-2b table must (wrongly) flag a correct X-4 file on {expected}: {ids:?}",
            );
        }
    }

    /// PDFA-2B.1 positive / negative — `/OutputIntents` + `/S
    /// /GTS_PDFA1`. The negative injects the *PDF/X-4* subtype, which is
    /// the realistic regression (an emitter that forgot Issue 448's
    /// `write_catalog` branch).
    #[test]
    fn issue_449_rule_a1_output_intent_subtype_both_directions() {
        assert!(
            !ids_for(A2B_CLEAN, ConformanceTarget::PdfA2b).contains(&"PDFA-2B.1"),
            "positive: a /GTS_PDFA1 stream must not fire PDFA-2B.1",
        );
        let wrong_subtype = replace_once(A2B_CLEAN, b"/GTS_PDFA1", b"/GTS_PDFX ");
        assert!(
            ids_for(&wrong_subtype, ConformanceTarget::PdfA2b).contains(&"PDFA-2B.1"),
            "negative: /S /GTS_PDFX under the A-2b table must fire PDFA-2B.1",
        );
        let no_array = replace_once(A2B_CLEAN, b"/OutputIntents", b"/OutputXntents");
        assert!(
            ids_for(&no_array, ConformanceTarget::PdfA2b).contains(&"PDFA-2B.1"),
            "negative: a missing /OutputIntents array must fire PDFA-2B.1",
        );
    }

    /// PDFA-2B.2 positive / negative — `pdfaid:part` = 2 and
    /// `pdfaid:conformance` = B. Both halves get their own injection:
    /// `part` = 1 (wrong ISO part) and `conformance` = A (a level the
    /// engine does not emit for).
    #[test]
    fn issue_449_rule_a2_identification_schema_both_directions() {
        assert!(
            !ids_for(A2B_CLEAN, ConformanceTarget::PdfA2b).contains(&"PDFA-2B.2"),
            "positive: the AIIM pair must not fire PDFA-2B.2",
        );
        let wrong_part = replace_once(
            A2B_CLEAN,
            b"<pdfaid:part>2</pdfaid:part>",
            b"<pdfaid:part>1</pdfaid:part>",
        );
        assert!(
            ids_for(&wrong_part, ConformanceTarget::PdfA2b).contains(&"PDFA-2B.2"),
            "negative: pdfaid:part = 1 must fire PDFA-2B.2",
        );
        let wrong_level = replace_once(
            A2B_CLEAN,
            b"<pdfaid:conformance>B</pdfaid:conformance>",
            b"<pdfaid:conformance>A</pdfaid:conformance>",
        );
        assert!(
            ids_for(&wrong_level, ConformanceTarget::PdfA2b).contains(&"PDFA-2B.2"),
            "negative: pdfaid:conformance = A must fire PDFA-2B.2",
        );
    }

    /// PDFA-2B.3 positive / negative — no PDF/X-4 identification residue.
    /// Two independent injections, because either alone makes the file
    /// non-conformant: a `pdfxid:` property (a double claim) and
    /// `<pdf:Trapped>` (ISO 19005-2 §6.6.2.3.1).
    #[test]
    fn issue_449_rule_a3_no_pdfx_residue_both_directions() {
        assert!(
            !ids_for(A2B_CLEAN, ConformanceTarget::PdfA2b).contains(&"PDFA-2B.3"),
            "positive: a residue-free A-2b packet must not fire PDFA-2B.3",
        );
        let with_pdfxid = replace_once(
            A2B_CLEAN,
            b"<pdfaid:part>2</pdfaid:part>",
            b"<pdfxid:GTS_PDFXVersion>PDF/X-4</pdfxid:GTS_PDFXVersion>",
        );
        assert!(
            ids_for(&with_pdfxid, ConformanceTarget::PdfA2b).contains(&"PDFA-2B.3"),
            "negative: a pdfxid: property must fire PDFA-2B.3",
        );
        let with_xmp_trapped = replace_once(
            A2B_CLEAN,
            b"<pdfaid:part>",
            b"<pdf:Trapped>False</pdf:Trapped><pdfaid:part>",
        );
        assert!(
            ids_for(&with_xmp_trapped, ConformanceTarget::PdfA2b).contains(&"PDFA-2B.3"),
            "negative: <pdf:Trapped> in the packet must fire PDFA-2B.3",
        );
    }

    /// The Info-dict `/Trapped` is **permitted but not required** under
    /// PDF/A-2b: both an A-2b stream that carries it and one that omits
    /// it are clean, and neither fires PDFX-4.7.
    #[test]
    fn issue_449_a2b_permits_but_does_not_require_info_trapped() {
        let with_trapped = replace_once(A2B_CLEAN, b"%%EOF", b"/Trapped /False\n%%EOF");
        for (label, pdf) in [
            ("without /Trapped", A2B_CLEAN),
            ("with /Trapped /False", with_trapped.as_slice()),
        ] {
            let report = run_preflight_with_conformance(
                pdf,
                &one_clean_page(),
                OutputIntent::Fogra39,
                ConformanceTarget::PdfA2b,
            );
            assert!(
                report.failed_rules.is_empty(),
                "A-2b {label} must be clean, got: {:#?}",
                report.failed_rules,
            );
        }
    }

    /// PDFX-4.9 positive / negative — the PDF/X-4 identification
    /// property. Added by Issue 449 alongside its A-2b mirror so both
    /// targets validate their own claim rather than only the A-2b one.
    #[test]
    fn issue_449_rule_x4_9_identification_schema_both_directions() {
        assert!(
            !ids_for(X4_CLEAN, ConformanceTarget::PdfX4).contains(&"PDFX-4.9"),
            "positive: a pdfxid:GTS_PDFXVersion packet must not fire PDFX-4.9",
        );
        let wrong_version = replace_once(
            X4_CLEAN,
            b"<pdfxid:GTS_PDFXVersion>PDF/X-4</pdfxid:GTS_PDFXVersion>",
            b"<pdfxid:GTS_PDFXVersion>PDF/X-1a</pdfxid:GTS_PDFXVersion>",
        );
        assert!(
            ids_for(&wrong_version, ConformanceTarget::PdfX4).contains(&"PDFX-4.9"),
            "negative: a non-X-4 GTS_PDFXVersion value must fire PDFX-4.9",
        );
    }

    /// PDFX-4.2 / PDFX-4.7 positive direction under the X-4 table (the
    /// negatives are Issue 104's `issue_104_missing_tokens_fire_independent_rules`):
    /// a clean X-4 stream fires nothing at all, and in particular never
    /// an A-2b rule id.
    #[test]
    fn issue_449_clean_x4_stream_has_zero_failed_rules_and_no_a2b_ids() {
        let report = run_preflight_with_conformance(
            X4_CLEAN,
            &one_clean_page(),
            OutputIntent::Srgb,
            ConformanceTarget::PdfX4,
        );
        assert!(
            report.failed_rules.is_empty(),
            "a correct X-4 stream must report zero failed rules, got: {:#?}",
            report.failed_rules,
        );
        assert!(
            report.warnings.is_empty(),
            "reachable X-4 packet must not warn, got: {:#?}",
            report.warnings,
        );
    }

    /// Rule ids never cross profiles: an X-4 report carries no
    /// `PDFA-2B.*` id and an A-2b report carries no PDF/X-4-*specific*
    /// id. (The six shared rules deliberately keep their historical
    /// `PDFX-4.*` ids under both — see the module docs.)
    #[test]
    fn issue_449_target_specific_ids_never_cross_profiles() {
        // Deliberately maximal breakage so every rule that *can* fire
        // does: no OutputIntents, no XMP, no /Trapped, a Movie
        // annotation, and a box-containment violation.
        let broken = b"%PDF-1.7\n/Subtype /Movie\n%%EOF";
        let bad_geom = [PreflightPageGeometry {
            media: Rect::new(0.0, 0.0, 100.0, 100.0),
            bleed: Rect::new(0.0, 0.0, 120.0, 100.0),
            trim: Rect::new(0.0, 0.0, 100.0, 100.0),
            art: Rect::new(0.0, 0.0, 100.0, 100.0),
            crop: None,
        }];
        let x4: Vec<&str> = run_preflight_with_conformance(
            broken,
            &bad_geom,
            OutputIntent::Srgb,
            ConformanceTarget::PdfX4,
        )
        .failed_rules
        .iter()
        .map(|r| r.id)
        .collect();
        assert!(
            x4.iter().all(|id| id.starts_with("PDFX-4.")),
            "an X-4 report must carry only PDFX-4.* ids: {x4:?}",
        );
        let a2b: Vec<&str> = run_preflight_with_conformance(
            broken,
            &bad_geom,
            OutputIntent::Srgb,
            ConformanceTarget::PdfA2b,
        )
        .failed_rules
        .iter()
        .map(|r| r.id)
        .collect();
        for x4_only in ["PDFX-4.2", "PDFX-4.7", "PDFX-4.9"] {
            assert!(
                !a2b.contains(&x4_only),
                "an A-2b report must never carry the X-4-only id {x4_only}: {a2b:?}",
            );
        }
        // …but the shared rules DO keep their historical ids, which is
        // the documented half of the scheme.
        for shared in ["PDFX-4.1", "PDFX-4.4", "PDFX-4.8"] {
            assert!(
                a2b.contains(&shared),
                "an A-2b report must keep the shared id {shared}: {a2b:?}",
            );
        }
    }

    /// The three-argument [`run_preflight`] is exactly the PDF/X-4 arm —
    /// the compatibility guarantee that lets Issue 104's tests and every
    /// downstream caller keep compiling and keep getting the same answer.
    #[test]
    fn issue_449_run_preflight_is_the_pdfx4_arm() {
        for pdf in [A2B_CLEAN, X4_CLEAN] {
            let geometry = one_clean_page();
            assert_eq!(
                run_preflight(pdf, &geometry, OutputIntent::Srgb),
                run_preflight_with_conformance(
                    pdf,
                    &geometry,
                    OutputIntent::Srgb,
                    ConformanceTarget::PdfX4,
                ),
                "run_preflight must be run_preflight_with_conformance(.., PdfX4)",
            );
        }
    }

    /// An XMP stream whose RDF body is not reachable in the byte stream
    /// degrades to the historical advisory warning instead of inventing a
    /// failure — and the warning id names the profile that was skipped.
    #[test]
    fn issue_449_unreachable_xmp_packet_warns_per_profile() {
        let header_only = replace_once(
            A2B_CLEAN,
            b"<rdf:Description rdf:about=\"\">",
            b"<compressed-packet-body>",
        );
        for (target, expected_id) in [
            (ConformanceTarget::PdfX4, "PDFX-4.8-shallow"),
            (ConformanceTarget::PdfA2b, "PDFA-2B.2-shallow"),
        ] {
            let report = run_preflight_with_conformance(
                &header_only,
                &one_clean_page(),
                OutputIntent::Srgb,
                target,
            );
            let warn_ids: Vec<&str> = report.warnings.iter().map(|w| w.id).collect();
            assert_eq!(
                warn_ids,
                vec![expected_id],
                "{target:?}: unreachable packet must warn exactly once",
            );
            for schema_rule in ["PDFX-4.9", "PDFA-2B.2"] {
                assert!(
                    !report.failed_rules.iter().any(|r| r.id == schema_rule),
                    "{target:?}: an unreachable packet must not fail {schema_rule}",
                );
            }
        }
    }

    /// `to_json` is shape-stable across the split: an A-2b report
    /// serialises through the same two keys and the same per-entry
    /// fields, carrying the `PDFA-2B.*` ids verbatim. This is the pin the
    /// `otisk` consumer's parser relies on.
    #[test]
    fn issue_449_to_json_shape_is_unchanged_for_the_a2b_profile() {
        let report = run_preflight_with_conformance(
            X4_CLEAN,
            &one_clean_page(),
            OutputIntent::Srgb,
            ConformanceTarget::PdfA2b,
        );
        let json = report.to_json();
        assert!(json.starts_with('{') && json.ends_with('}'));
        assert!(json.contains("\"failed_rules\":["), "{json}");
        assert!(json.contains("\"warnings\":["), "{json}");
        assert!(json.contains("\"id\":\"PDFA-2B.1\""), "{json}");
        assert!(json.contains("\"description\":\""), "{json}");
        assert!(json.contains("\"detail\":\""), "{json}");
        // The profile is legible from the payload without a new field.
        assert!(json.contains("PDF/A-2b profile:"), "{json}");
    }

    /// Issue 451 — rule PDFX-4.10, sRGB direction. Positive: a clean
    /// stand-in under a non-CMYK intent stays silent. Negative: inject a
    /// `/Separation` whose **alternate** is `/DeviceCMYK` — the exact
    /// shape veraPDF flagged at `…/colorSpace[0]/alternate[0]` on the
    /// A-2b × sRGB `brand_brochure` probe — and the rule fires.
    #[test]
    fn issue_451_rule_10_device_cmyk_under_srgb_intent_both_directions() {
        for target in [ConformanceTarget::PdfX4, ConformanceTarget::PdfA2b] {
            let clean = match target {
                ConformanceTarget::PdfX4 => X4_CLEAN,
                ConformanceTarget::PdfA2b => A2B_CLEAN,
            };
            let ids = run_preflight_with_conformance(
                clean,
                &one_clean_page(),
                OutputIntent::Srgb,
                target,
            )
            .failed_rules
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>();
            assert!(
                !ids.contains(&"PDFX-4.10"),
                "{target:?} positive: a stream with no device-CMYK token must not fire \
                 PDFX-4.10: {ids:?}",
            );

            let leaking = replace_once(
                clean,
                b"%%EOF",
                b"[/Separation /All /DeviceCMYK << /FunctionType 2 >>]\n%%EOF",
            );
            let ids = run_preflight_with_conformance(
                &leaking,
                &one_clean_page(),
                OutputIntent::Srgb,
                target,
            )
            .failed_rules
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>();
            assert!(
                ids.contains(&"PDFX-4.10"),
                "{target:?} negative: a /DeviceCMYK alternate under an sRGB output intent \
                 must fire PDFX-4.10: {ids:?}",
            );
        }
    }

    /// Issue 451 — rule PDFX-4.10 is symmetric: under a CMYK intent it is
    /// `/DeviceRGB` that is unbacked (ISO 19005-2 §6.2.4.3 testNumber 2).
    /// Proves the rule is not a one-directional `/DeviceCMYK` grep, and
    /// that the intent — not the conformance target — picks the
    /// direction.
    #[test]
    fn issue_451_rule_10_device_rgb_under_cmyk_intent_both_directions() {
        let ids = run_preflight_with_conformance(
            A2B_CLEAN,
            &one_clean_page(),
            OutputIntent::Fogra39,
            ConformanceTarget::PdfA2b,
        )
        .failed_rules
        .iter()
        .map(|r| r.id)
        .collect::<Vec<_>>();
        assert!(
            !ids.contains(&"PDFX-4.10"),
            "positive: a stream with no device-RGB token must not fire PDFX-4.10: {ids:?}",
        );

        let leaking = replace_once(A2B_CLEAN, b"%%EOF", b"/ColorSpace /DeviceRGB\n%%EOF");
        let report = run_preflight_with_conformance(
            &leaking,
            &one_clean_page(),
            OutputIntent::Fogra39,
            ConformanceTarget::PdfA2b,
        );
        let rule = report
            .failed_rules
            .iter()
            .find(|r| r.id == "PDFX-4.10")
            .expect("a /DeviceRGB token under a FOGRA39 intent must fire PDFX-4.10");
        // The detail names the intent and the direction so a JSON
        // consumer can tell the two halves of the rule apart.
        assert!(
            rule.detail.contains("Fogra39") && rule.detail.contains("/DeviceRGB"),
            "detail must name the intent and the unbacked space: {}",
            rule.detail,
        );
        // Shared rule — it keeps its `PDFX-4.*` id under BOTH profiles
        // (module docs, *Rule-identifier scheme*), so the same injection
        // fires the same id on the X-4 table.
        let leaking_x4 = replace_once(X4_CLEAN, b"%%EOF", b"/ColorSpace /DeviceRGB\n%%EOF");
        assert!(
            run_preflight_with_conformance(
                &leaking_x4,
                &one_clean_page(),
                OutputIntent::Fogra39,
                ConformanceTarget::PdfX4,
            )
            .failed_rules
            .iter()
            .any(|r| r.id == "PDFX-4.10"),
            "PDFX-4.10 is shared — it must fire under the PDF/X-4 table too",
        );
    }

    /// Replace the first occurrence of `from` with `to`. Panics if `from`
    /// is absent, so a stand-in edited out from under a test fails loudly
    /// rather than silently testing nothing.
    fn replace_once(haystack: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
        let at = haystack
            .windows(from.len())
            .position(|w| w == from)
            .unwrap_or_else(|| {
                panic!(
                    "stand-in does not contain {:?}",
                    String::from_utf8_lossy(from)
                )
            });
        let mut out = haystack[..at].to_vec();
        out.extend_from_slice(to);
        out.extend_from_slice(&haystack[at + from.len()..]);
        out
    }
}
