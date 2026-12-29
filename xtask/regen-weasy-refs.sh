#!/usr/bin/env bash
# Issue 94 — regenerate WeasyPrint reference PDFs for the cross-engine
# external-reference visual regression comparator.
#
# This script mirrors `xtask/regen-chrome-refs.sh`. WeasyPrint is a
# print-tuned, free, Python-based renderer; rendering the same fixture
# through both Chrome and WeasyPrint gives the comparator two
# independent oracles. The Issue 94 pass policy in
# `tests/visual_regression.rs` is: a fixture passes the cross-engine
# check if EITHER engine's hamming distance is within tolerance — see
# the module docs there.
#
# What this script does:
#   1. Reads `<fixture>.html` + `<fixture>.css` under
#      `crates/otisk/tests/fixtures/visual/` (or `tests/fixtures/`
#      for the `hello` deliverable).
#   2. Writes them to a temp dir as `index.html` with a `<link>` to
#      the sibling `fixture.css`, plus a small "harness" stylesheet
#      that pins `@page { size: A4; margin: 25mm; }` so WeasyPrint's
#      paginated output shares the engine's page geometry (engine
#      defaults: A4 portrait, 25 mm uniform margins — see
#      `crates/otisk/src/page/geometry.rs::Margins::DEFAULT`).
#   3. Invokes `weasyprint <input.html> <output.pdf>` against the
#      temp-dir input.
#   4. Moves the output to
#      `crates/otisk/tests/fixtures/visual/<fixture>.weasy.pdf`.
#
# IMPORTANT — this is NOT run on the CI hot path. It exists so a
# maintainer can refresh the WeasyPrint reference PDFs whenever:
#   - A fixture's HTML / CSS changes meaningfully.
#   - The local WeasyPrint version bumps (developed against
#     WeasyPrint 68.1; the output is deterministic for a given
#     WeasyPrint version + system font set).
#
# Usage:
#   xtask/regen-weasy-refs.sh <fixture-name>       # one fixture
#   xtask/regen-weasy-refs.sh --all                # all WEASY_REF_FIXTURES
#
# Recognised fixture set (mirrors `WEASY_REF_FIXTURES` in
# `crates/otisk/tests/visual_regression.rs`):
#   Issue 94 (5 fixtures, same subset as the first 5 Chrome refs):
#     hello  text_only  flexbox_row  outline  table_basic
#
# WeasyPrint binary discovery — checked in order:
#   1. `$WEASYPRINT_BIN` environment variable.
#   2. `weasyprint` on `$PATH`.
#   3. `/opt/homebrew/bin/weasyprint` (Homebrew on Apple Silicon).
#   4. `/usr/local/bin/weasyprint` (Homebrew on Intel).
# If none are found the script exits 2 with install hints.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

FIXTURES_DIR="$REPO_ROOT/crates/otisk/tests/fixtures/visual"
HELLO_DIR="$REPO_ROOT/crates/otisk/tests/fixtures"

WEASY_REF_FIXTURES=(
    hello
    text_only
    flexbox_row
    outline
    table_basic
)

usage() {
    cat <<EOF
Usage: $0 <fixture-name> | --all

Regenerates one or all WeasyPrint reference PDFs for the Issue 94
cross-engine comparator.
EOF
    exit 2
}

find_weasyprint() {
    if [[ -n "${WEASYPRINT_BIN:-}" && -x "$WEASYPRINT_BIN" ]]; then
        echo "$WEASYPRINT_BIN"
        return 0
    fi
    if command -v weasyprint >/dev/null 2>&1; then
        command -v weasyprint
        return 0
    fi
    for cand in /opt/homebrew/bin/weasyprint /usr/local/bin/weasyprint; do
        if [[ -x "$cand" ]]; then
            echo "$cand"
            return 0
        fi
    done
    return 1
}

fixture_source_dir() {
    # `hello` lives at `tests/fixtures/`; every other fixture lives at
    # `tests/fixtures/visual/`. The WeasyPrint reference PDFs are
    # stored alongside the visual goldens regardless (single fixture
    # root keeps the regen script simple, same convention as
    # regen-chrome-refs.sh).
    if [[ "$1" == "hello" ]]; then
        echo "$HELLO_DIR"
    else
        echo "$FIXTURES_DIR"
    fi
}

regen_one() {
    local fixture="$1"
    local weasy="$2"

    local src_dir
    src_dir="$(fixture_source_dir "$fixture")"
    local html_src="$src_dir/$fixture.html"
    local css_src="$src_dir/$fixture.css"

    if [[ ! -f "$html_src" ]]; then
        echo "ERROR: $html_src not found" >&2
        return 1
    fi
    if [[ ! -f "$css_src" ]]; then
        echo "ERROR: $css_src not found" >&2
        return 1
    fi

    local tmp
    tmp="$(mktemp -d -t otisk-weasyref.XXXXXX)"
    # shellcheck disable=SC2064
    trap "rm -rf '$tmp'" RETURN

    # Copy the fixture CSS verbatim.
    cp "$css_src" "$tmp/fixture.css"

    # Wrap the fixture body in a tiny HTML harness that links the
    # fixture's CSS and pins the page geometry to the engine's default
    # (A4 / 25 mm uniform margins). Same harness as
    # regen-chrome-refs.sh so the two reference PDFs share page
    # geometry — any divergence between them isolates renderer
    # behaviour, not page-setup mismatch.
    cat > "$tmp/index.html" <<EOF
<!doctype html>
<html>
<head>
<meta charset="utf-8">
<style>
@page { size: A4; margin: 25mm; }
body { margin: 0; }
/* CSS Fonts 4 §13.2 — mirror the engine's "no synthesis" font-
   matching contract on the reference side. See xtask/regen-chrome-
   refs.sh for the full rationale. */
*, *::before, *::after { font-synthesis: none; }
</style>
<link rel="stylesheet" href="fixture.css">
</head>
<body>
EOF
    cat "$html_src" >> "$tmp/index.html"
    echo "</body></html>" >> "$tmp/index.html"

    local out="$FIXTURES_DIR/$fixture.weasy.pdf"
    echo "-> Rendering $fixture via WeasyPrint -> $out"
    # WeasyPrint flags we care about:
    #   * Positional args:  <input.html> <output.pdf>
    #   * `--quiet` keeps the regen script's stdout uncluttered.
    # We intentionally do NOT pass `-s` (extra stylesheet) — the
    # harness inlines the @page rule via a <style> block in
    # index.html so the harness matches Chrome's exactly.
    "$weasy" --quiet "$tmp/index.html" "$out" >/dev/null 2>&1 || {
        echo "ERROR: WeasyPrint failed to render $fixture" >&2
        # Re-run noisily so the maintainer sees what broke.
        "$weasy" "$tmp/index.html" "$out" || true
        return 1
    }
    if [[ ! -s "$out" ]]; then
        echo "ERROR: WeasyPrint produced an empty / missing PDF for $fixture" >&2
        return 1
    fi
    local bytes
    bytes="$(wc -c < "$out" | tr -d ' ')"
    echo "  ok ($bytes bytes)"
}

main() {
    if [[ $# -lt 1 ]]; then
        usage
    fi

    local weasy
    if ! weasy="$(find_weasyprint)"; then
        echo "ERROR: no WeasyPrint binary found." >&2
        echo "  Set WEASYPRINT_BIN or install WeasyPrint." >&2
        echo "  macOS: brew install weasyprint" >&2
        echo "  Linux / pip: pip install weasyprint" >&2
        exit 2
    fi
    echo "Using WeasyPrint: $weasy"
    "$weasy" --version || true

    if [[ "$1" == "--all" ]]; then
        for fx in "${WEASY_REF_FIXTURES[@]}"; do
            regen_one "$fx" "$weasy"
        done
    else
        regen_one "$1" "$weasy"
    fi

    echo
    echo "Done. Inspect with:"
    echo "    git diff --stat $FIXTURES_DIR/"
}

main "$@"
