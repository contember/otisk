#!/usr/bin/env bash
# Issue 07 / Issue 433: veraPDF gate for engine output.
#
# Usage:
#   xtask/verapdf.sh              : render the PDF/X-4 brand-brochure and validate it (PDF/X-4 lane)
#   xtask/verapdf.sh PATH.pdf     : validate an existing PDF (PDF/X-4 lane)
#   xtask/verapdf.sh 2b           : render the A-2b brand-brochure and validate it
#   xtask/verapdf.sh PATH.pdf 2b  : validate an existing PDF as PDF/A-2b
#
# Issue 450 — FLAVOUR argument. The optional trailing (or, when no PDF path
# is given, leading) argument selects the veraPDF flavour:
#
#   4   (DEFAULT) — the PDF/X-4 lane. `verapdf -f 4` as a PROXY, with the
#                   Issue 433 allow-list of PDF/A-4-vs-PDF/X-4
#                   contradictions, plus the 433-A Schematron Policy gate
#                   and the 433-B custom validation-profile gate. Omitting
#                   the argument reproduces today's invocation exactly.
#   2b            — the PDF/A-2b lane. `verapdf -f 2b` is a NATIVE,
#                   zero-false-positive profile, so there is no allow-list
#                   and no expected-failure count: the gate asserts
#                   `failedRules=0` + `isCompliant="true"` outright. The
#                   PDF/X-4-specific Policy/profile gates are NOT run — an
#                   A-2b file carries `/S /GTS_PDFA1` and `pdfaid:`, which
#                   those gates are built to reject.
#
# Exit code:
#   0 if veraPDF reports compliant OR if EVERY failed RULE is one of the
#     documented PDF/A-4-vs-PDF/X-4 contradictions in the allow-list below
#     (the same set the `verapdf_preflight` Rust gate enforces; see
#     DEVIATIONS Issue 107 + docs/verapdf.md §"Why veraPDF reports
#     6 failures").
#   non-zero on ANY failed rule outside the allow-list, or any tooling
#     error.
#
# Issue 433 — allow-list, NOT a numeric count. The gate keys off each
# failed rule's (clause, testNumber) IDENTITY, parsed from the
# `<rule … clause="…" testNumber="…" status="failed">` elements of the XML
# report. It is therefore count- and content-independent: more DeviceCMYK
# fills multiply the failed CHECKS of the already-allowed §6.2.4.3 rule but
# never flip the verdict; a brand-new failed rule (a clause/test outside
# the allow-list) fails the gate immediately. This replaces the old
# `EXPECTED_FAILURES=6` integer comparison, which masked any regression
# that kept the aggregate count unchanged.
#
# Pinned veraPDF version: 1.30.x (Homebrew) / GitHub Releases zip 1.26+.
#
# Why a shell script and not an xtask Rust crate? Phase 0 keeps the
# workspace minimal — a ~100-line bash gate is faster to read than a Rust
# subprocess wrapper. We migrate to `xtask` Rust if the script grows past
# ~200 lines.

set -euo pipefail

# Allow caller to pin the veraPDF binary (CI uses a downloaded build).
VERAPDF="${VERAPDF:-verapdf}"

# Repo root = parent of this script's directory.
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
cd "$REPO_ROOT"

if ! command -v "$VERAPDF" >/dev/null 2>&1; then
    cat >&2 <<EOF
verapdf binary not found on PATH (looked for: $VERAPDF).

Install options (any of):
  macOS:  brew install verapdf
  Linux:  curl -L -o verapdf-installer.zip \\
            https://software.verapdf.org/releases/verapdf-installer.zip
          unzip verapdf-installer.zip && cd verapdf-greenfield-* && ./verapdf-install
  CI:     see .github/workflows/ci.yml \`verapdf-preflight\` job for the pinned download.
EOF
    exit 127
fi

# ---------------------------------------------------------------------------
# Argument parsing (Issue 450). Backwards-compatible: `""`, `PATH.pdf` and
# `PATH.pdf 4` all behave exactly as before. A bare `4` / `2b` is read as a
# FLAVOUR rather than a path — no PDF file is ever literally named `4` or
# `2b`, so the two forms cannot collide.
PDF_PATH=""
FLAVOUR="4"
if [[ $# -ge 1 ]]; then
    case "$1" in
        4 | 2b) FLAVOUR="$1" ;;
        *) PDF_PATH="$1" ;;
    esac
    shift
fi
if [[ $# -ge 1 ]]; then
    FLAVOUR="$1"
    shift
fi
case "$FLAVOUR" in
    4 | 2b) ;;
    *)
        echo "✗ unknown veraPDF flavour '$FLAVOUR' (accepted: 4, 2b)" >&2
        exit 2
        ;;
esac

if [[ -z "$PDF_PATH" ]]; then
    # No PDF given: render the brand-brochure example (the FOGRA39
    # colour-management deliverable, the same document the Rust gates
    # `verapdf_pdfx4_direct` / `verapdf_pdfx4_profile` / `verapdf_pdfa2b`
    # validate) through the real engine under the requested conformance.
    # FOGRA39 is the headline intent: the sRGB intent has a known residual
    # DeviceCMYK leak under PDF/A-2b (Issue 451).
    if [[ "$FLAVOUR" == "2b" ]]; then
        CONFORMANCE="pdfa2b"
    else
        CONFORMANCE="pdfx4"
    fi
    PDF_PATH="$(mktemp -d)/brand-brochure-$CONFORMANCE.pdf"
    echo "→ Rendering examples/brand-brochure under $CONFORMANCE → $PDF_PATH"
    cargo run --quiet --release -p otisk-cli --locked -- render \
        "$REPO_ROOT/examples/brand-brochure/brand-brochure.html" \
        "$REPO_ROOT/examples/brand-brochure/brand-brochure.css" \
        --out "$PDF_PATH" \
        --color-profile fogra39 \
        --conformance "$CONFORMANCE"
fi

REPORT_DIR="$REPO_ROOT/target/verapdf"
mkdir -p "$REPORT_DIR"
REPORT="$REPORT_DIR/report.xml"

# ---------------------------------------------------------------------------
# Issue 433-A — direct PDF/X-4 (ISO 15930-7) Policy gate (run after the
# allow-list gate below). A veraPDF Schematron Policy over the *feature*
# report POSITIVELY asserts the ISO 15930-7 descriptors the PDF/A-4 proxy
# does not check (header %PDF-1.x, /S /GTS_PDFX OutputIntent + CMYK
# DestOutputProfile, the six Info descriptors, pdfxid: XMP claim with no
# pdfaid:). See xtask/pdfx4.policy.sch + DEVIATIONS Issue 433-A +
# docs/verapdf.md, and the mirror Rust gate
# crates/otisk/tests/verapdf_pdfx4_direct.rs.
#
# The gate passes iff the <policyReport> records failedChecks="0". veraPDF
# exits 1 whenever the underlying PDF/A validation is non-compliant (our
# PDF/X-4 files always are — they are not PDF/A), so the exit code is NOT
# the signal; we parse failedChecks ourselves.
POLICY="$REPO_ROOT/xtask/pdfx4.policy.sch"
POLICY_FEATURES="informationDict,outputIntent,iccProfile,metadata,lowLevelInfo"
POLICY_REPORT="$REPORT_DIR/policy-report.xml"

run_pdfx4_policy_gate() {
    if [[ ! -f "$POLICY" ]]; then
        echo "✗ PDF/X-4 policy schematron missing: $POLICY" >&2
        return 1
    fi
    echo "→ [PDF/X-4 direct] Running ISO 15930-7 Policy over the feature report"
    "$VERAPDF" --off --format xml -x "$POLICY_FEATURES" \
        --policyfile "$POLICY" "$PDF_PATH" > "$POLICY_REPORT" 2>/dev/null || true
    if ! grep -q "<policyReport" "$POLICY_REPORT"; then
        echo "✗ veraPDF produced no <policyReport> — see $POLICY_REPORT" >&2
        return 1
    fi
    local failed
    failed="$(grep -o 'failedChecks="[0-9]*"' "$POLICY_REPORT" | tail -1 | cut -d'"' -f2)"
    failed="${failed:-0}"
    echo "→ [PDF/X-4 direct] policy failedChecks=$failed (report: $POLICY_REPORT)"
    if [[ "$failed" == "0" ]]; then
        echo "✓ [PDF/X-4 direct] all positive ISO 15930-7 assertions hold."
        return 0
    fi
    echo "✗ [PDF/X-4 direct] $failed policy assertion(s) FAILED:" >&2
    grep -o '<message>[^<]*</message>' "$POLICY_REPORT" \
        | sed -E 's#</?message>##g; s/^/    /' >&2
    echo "  A positive ISO 15930-7 requirement is missing/mangled. Fix the" >&2
    echo "  emitter, or — if the requirement changed — update" >&2
    echo "  xtask/pdfx4.policy.sch + DEVIATIONS Issue 433-A." >&2
    return 1
}

# ---------------------------------------------------------------------------
# Issue 433-B — full custom PDF/X-4 validation PROFILE gate. This is the
# higher-fidelity end state: `verapdf -p xtask/pdfx4-profile.xml` runs a
# native veraPDF validation profile encoding ISO 15930-7 directly over the
# full parsed object model (header, /Info reference, the six Info
# descriptors incl. Trapped, /S /GTS_PDFX OutputIntent + CMYK
# DestOutputProfile, no pdfaid: claim, the page transparency-group blend
# space). It asserts NO PDF/A-only rule, so a conformant PDF/X-4 file is
# `isCompliant="true"` with `failedRules="0"` and NO allow-list. See
# xtask/pdfx4-profile.xml + DEVIATIONS Issue 433-B + docs/verapdf.md,
# and the mirror Rust gate crates/otisk/tests/verapdf_pdfx4_profile.rs.
#
# With `-p`, veraPDF runs ONLY this profile's rules (not the built-in PDF/A
# set), so `failedRules="0"` IS the pass signal. veraPDF still exits 1 on
# non-compliance, so we parse the report rather than trust the exit code.
PROFILE="$REPO_ROOT/xtask/pdfx4-profile.xml"
PROFILE_REPORT="$REPORT_DIR/profile-report.xml"

run_pdfx4_profile_gate() {
    if [[ ! -f "$PROFILE" ]]; then
        echo "✗ PDF/X-4 validation profile missing: $PROFILE" >&2
        return 1
    fi
    echo "→ [PDF/X-4 profile] Running the ISO 15930-7 validation profile (verapdf -p)"
    "$VERAPDF" -p "$PROFILE" --format xml "$PDF_PATH" > "$PROFILE_REPORT" 2>/dev/null || true
    if ! grep -q "<validationReport" "$PROFILE_REPORT"; then
        echo "✗ veraPDF produced no <validationReport> — see $PROFILE_REPORT" >&2
        return 1
    fi
    local failed
    failed="$(grep -o 'failedRules="[0-9]*"' "$PROFILE_REPORT" | head -1 | cut -d'"' -f2)"
    failed="${failed:-0}"
    echo "→ [PDF/X-4 profile] failedRules=$failed (report: $PROFILE_REPORT)"
    if [[ "$failed" == "0" ]]; then
        echo "✓ [PDF/X-4 profile] document is ISO 15930-7-compliant (0 failed rules, no allow-list)."
        return 0
    fi
    echo "✗ [PDF/X-4 profile] $failed validation rule(s) FAILED:" >&2
    grep -o '<errorMessage>[^<]*</errorMessage>' "$PROFILE_REPORT" \
        | sed -E 's#</?errorMessage>##g; s/^/    /' >&2
    echo "  An ISO 15930-7 requirement is missing/mangled. Fix the emitter," >&2
    echo "  or — if the requirement changed — update xtask/pdfx4-profile.xml" >&2
    echo "  + DEVIATIONS Issue 433-B." >&2
    return 1
}

# ---------------------------------------------------------------------------
# Issue 450 — PDF/A-2b lane. Unlike the PDF/X-4 lane below, veraPDF ships a
# NATIVE PDF/A-2b validation profile (`-f 2b`), so this gate has no analogue
# of the Issue 433 allow-list, the 433-A Policy or the 433-B custom profile:
# a conformant file reports `failedRules="0"` / `isCompliant="true"` and
# anything else is a regression. Mirror Rust gate:
# crates/otisk/tests/verapdf_pdfa2b.rs. See DEVIATIONS Issue 450 +
# docs/verapdf.md §"The PDF/A-2b lane".
if [[ "$FLAVOUR" == "2b" ]]; then
    A2B_REPORT="$REPORT_DIR/report-2b.xml"
    echo "→ [PDF/A-2b] Validating $PDF_PATH against PDF/A-2b (verapdf -f 2b, native profile)"
    "$VERAPDF" -f 2b --format xml "$PDF_PATH" > "$A2B_REPORT" 2>&1 || true
    if ! grep -q "<validationReport\|<report" "$A2B_REPORT"; then
        echo "✗ veraPDF produced no report — see $A2B_REPORT" >&2
        exit 1
    fi
    A2B_COMPLIANT="$(grep -o 'isCompliant="[a-z]*"' "$A2B_REPORT" | head -1 | cut -d'"' -f2)"
    A2B_PASSED="$(grep -o 'passedRules="[0-9]*"' "$A2B_REPORT" | head -1 | cut -d'"' -f2)"
    A2B_FAILED="$(grep -o 'failedRules="[0-9]*"' "$A2B_REPORT" | head -1 | cut -d'"' -f2)"
    echo "→ [PDF/A-2b] passedRules=$A2B_PASSED failedRules=$A2B_FAILED isCompliant=$A2B_COMPLIANT"
    echo "→ Full report: $A2B_REPORT"
    if [[ "$A2B_FAILED" == "0" && "$A2B_COMPLIANT" == "true" ]]; then
        echo "✓ [PDF/A-2b] document is ISO 19005-2 level B conformant (0 failed rules, no allow-list)."
        exit 0
    fi
    echo "✗ [PDF/A-2b] ${A2B_FAILED:-?} validation rule(s) FAILED:" >&2
    { grep -o '<rule [^>]*status="failed"[^>]*>' "$A2B_REPORT" \
        | sed -E 's/.*clause="([^"]*)"[^>]*testNumber="([^"]*)".*/    \1 t\2/' \
        | sort -u; } >&2 || true
    { grep -o '<errorMessage>[^<]*</errorMessage>' "$A2B_REPORT" \
        | sed -E 's#</?errorMessage>##g; s/^/    /' | sort -u | head -20; } >&2 || true
    echo "  This lane has NO allow-list by design — every failed rule is a" >&2
    echo "  genuine ISO 19005-2 violation. Fix the emitter." >&2
    exit 1
fi

echo "→ Validating $PDF_PATH against PDF/A-4 (closest structural overlap with PDF/X-4)"
"$VERAPDF" -f 4 --format xml "$PDF_PATH" > "$REPORT" 2>&1 || true

# veraPDF exits 1 on any non-compliance; we evaluate the failures
# semantically below.
COMPLIANT="$(grep -o 'isCompliant="[a-z]*"' "$REPORT" | head -1 | cut -d'"' -f2)"
PASSED_RULES="$(grep -o 'passedRules="[0-9]*"' "$REPORT" | head -1 | cut -d'"' -f2)"
FAILED_RULES="$(grep -o 'failedRules="[0-9]*"' "$REPORT" | head -1 | cut -d'"' -f2)"

echo "→ veraPDF: passedRules=$PASSED_RULES failedRules=$FAILED_RULES isCompliant=$COMPLIANT"
echo "→ Full report: $REPORT"

if [[ "$COMPLIANT" == "true" ]]; then
    echo "✓ veraPDF reports compliant (PDF/A-4 proxy) — green."
    # Still run the positive PDF/X-4 Policy gate (Issue 433-A) and the
    # direct PDF/X-4 validation profile gate (Issue 433-B). ALL must pass.
    run_pdfx4_policy_gate || exit 1
    run_pdfx4_profile_gate || exit 1
    exit 0
fi

# ---------------------------------------------------------------------------
# Issue 433 — allow-list of documented PDF/A-4-vs-PDF/X-4 contradiction
# rules, keyed by "<clause>/<testNumber>". These are the ONLY rules a
# conformant PDF/X-4 file emitted by this engine may fail. Each is
# explained in DEVIATIONS Issue 107 + docs/verapdf.md §"Why
# veraPDF reports 6 failures". Keep in sync with `ALLOW_LIST` in
# crates/otisk/tests/verapdf_preflight.rs.
#
#   6.1.2/1   — "%PDF-2.n" header (PDF/A-4 demands PDF 2.0; PDF/X-4 uses 1.7)
#   6.1.3/4   — Info forbidden without PieceInfo (PDF/X-4 REQUIRES Info)
#   6.1.3/5   — Info shall only contain ModDate (PDF/X-4 mandates Title/Creator/Producer/etc.)
#   6.2.4.2/3 — ICCBased CMYK identical to OutputIntent (PDF/A-4 forbids; PDF/X-4 encourages).
#               Engine output uses /DeviceCMYK and does not trip this rule; a
#               PDF passed in by path may (the Phase 0 pdf-writer prototype did).
#   6.2.4.3/3 — DeviceCMYK requires a PDF/A OutputIntent (subtype GTS_PDFA1).
#               Our OutputIntent is /S /GTS_PDFX, which satisfies PDF/X-4 but is
#               invisible to veraPDF's PDF/A-4 model.
#   6.7.3/1   — XMP must contain the PDF/A Identification schema (we emit the
#               parallel pdfxid: namespace; we are not PDF/A).
ALLOW_LIST=("6.1.2/1" "6.1.3/4" "6.1.3/5" "6.2.4.2/3" "6.2.4.3/3" "6.7.3/1")

is_allowed() {
    local id="$1"
    local a
    for a in "${ALLOW_LIST[@]}"; do
        [[ "$a" == "$id" ]] && return 0
    done
    return 1
}

# Extract the (clause, testNumber) identity of every failed <rule> element.
# veraPDF writes attributes in a stable order:
#   <rule specification="…" clause="6.2.4.3" testNumber="3" status="failed" …>
FAILED_IDS="$(grep -o '<rule [^>]*status="failed"[^>]*>' "$REPORT" \
    | sed -E 's/.*clause="([^"]*)"[^>]*testNumber="([^"]*)".*/\1\/\2/' \
    | sort -u)"

DISALLOWED=()
while IFS= read -r id; do
    [[ -z "$id" ]] && continue
    if is_allowed "$id"; then
        echo "  · allowed contradiction: $id"
    else
        echo "  ✗ UNDOCUMENTED failed rule: $id"
        DISALLOWED+=("$id")
    fi
done <<< "$FAILED_IDS"

if [[ "${#DISALLOWED[@]}" -eq 0 ]]; then
    echo "✓ All failed rules are documented PDF/A-4-vs-PDF/X-4 contradictions."
    echo "  See DEVIATIONS Issue 107 + docs/verapdf.md."
    # The allow-list (negative proxy) gate passed; now run the positive
    # direct PDF/X-4 Policy gate (Issue 433-A) and the direct PDF/X-4
    # validation profile gate (Issue 433-B). ALL THREE must pass.
    run_pdfx4_policy_gate || exit 1
    run_pdfx4_profile_gate || exit 1
    exit 0
fi

echo "✗ ${#DISALLOWED[@]} failed rule(s) outside the allow-list: ${DISALLOWED[*]}"
echo "  Either a genuine PDF/X-4 regression (fix it) or a new contradiction"
echo "  (add the clause/test to ALLOW_LIST here + the ALLOW_LIST in"
echo "  crates/otisk/tests/verapdf_preflight.rs + a rationale in"
echo "  DEVIATIONS Issue 107 / docs/verapdf.md). Review $REPORT."
exit 1
