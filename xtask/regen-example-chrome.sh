#!/usr/bin/env bash
# Regenerate Chrome reference PDFs for the example gallery.
#
# What this script does:
#   1. Reads `<slug>.html` + `<slug>.css` under `examples/<slug>/`.
#   2. Invokes Chrome `--headless --no-sandbox --disable-gpu
#      --print-to-pdf` directly on the example HTML file. The example
#      HTML carries `<link rel="stylesheet" href="<slug>.css">` (added
#      in the post-Issue-160 examples refactor), so Chrome resolves the
#      CSS via the same file:// URL.
#   3. Writes the output to `examples/<slug>/chrome.pdf`.
#
# Why a parallel script instead of extending `regen-chrome-refs.sh`:
# the visual_regression harness uses a temp dir + harness CSS to pin
# the engine's default A4 + 25 mm margins; the examples gallery's HTML
# is already self-contained (carries its own `@page` declaration, its
# own `<link>` to the sibling CSS), so the indirection isn't needed.
#
# IMPORTANT — this is NOT run on the CI hot path. Maintainers refresh
# the example chrome.pdfs whenever:
#   - An example's HTML / CSS changes meaningfully.
#   - The local Chrome version bumps (current pinned expectation:
#     Chromium ≥ 130; developed against Chrome 148.0.7778.168).
#
# Per-example caveats documented in each example's README:
#   - Multi-page (contract, paper, report-with-notes, business-card,
#     poster, brand-brochure): Chrome may not honor `@page { size: ... }`
#     cleanly across multiple pages. Chrome's --print-to-pdf-no-margins
#     path can collapse to Letter or drift on page size between pages.
#   - brand-brochure: Chrome lacks the engine's CMYK + FOGRA39 pipeline,
#     so the visual comparison is in sRGB space. PDF byte size will
#     differ substantially (Chrome ~150-500 KB vs engine 1.48 MB).
#   - vertical-jp: Chrome uses macOS system Hiragino for CJK glyphs
#     while the engine uses the bundled 2.3 KB Noto Sans CJK JP subset.
#     Punctuation glyph designs differ; the diff is structural, not a
#     bug.
#
# Usage:
#   xtask/regen-example-chrome.sh <slug>           # one example
#   xtask/regen-example-chrome.sh --all            # all examples

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
EXAMPLES_DIR="$REPO_ROOT/examples"

# Slugs mirrored from EXAMPLE_SLUGS in crates/otisk/tests/examples.rs.
# Web-ui is intentionally excluded (it's a static browser bundle, not a
# single-PDF artifact).
EXAMPLE_SLUGS=(
    book
    brand-brochure
    business-card
    contract
    czech-book
    data-table
    invoice
    letterhead
    paper
    poster
    report-with-notes
    vertical-jp
    visacka
)

# macOS Chrome path. Falls back to PATH lookup of chromium / google-chrome
# if Chrome.app isn't present.
CHROME_BIN=""
if [ -x "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" ]; then
    CHROME_BIN="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
elif command -v chromium >/dev/null 2>&1; then
    CHROME_BIN="$(command -v chromium)"
elif command -v google-chrome >/dev/null 2>&1; then
    CHROME_BIN="$(command -v google-chrome)"
else
    echo "error: Chrome / Chromium not found." >&2
    echo "  Install Chrome from https://google.com/chrome or chromium via your" >&2
    echo "  package manager and re-run." >&2
    exit 1
fi

CHROME_PROFILE="$(mktemp -d)"
trap 'rm -rf "$CHROME_PROFILE"' EXIT

render_one() {
    local slug="$1"
    local dir="$EXAMPLES_DIR/$slug"
    local html="$dir/$slug.html"
    local out="$dir/chrome.pdf"

    if [ ! -f "$html" ]; then
        echo "error: $html not found" >&2
        return 1
    fi

    # A throwaway profile, so that a run never touches the maintainer's own.
    "$CHROME_BIN" \
        --headless \
        --user-data-dir="$CHROME_PROFILE" \
        --no-sandbox \
        --disable-gpu \
        --no-pdf-header-footer \
        --print-to-pdf="$out" \
        "file://$html" 2>/dev/null

    local bytes
    bytes=$(wc -c < "$out" | tr -d ' ')
    echo "$slug: $bytes bytes → $out"
}

if [ "${1:-}" = "--all" ] || [ "${1:-}" = "" ]; then
    for slug in "${EXAMPLE_SLUGS[@]}"; do
        render_one "$slug"
    done
elif [ "${1:-}" = "--help" ] || [ "${1:-}" = "-h" ]; then
    sed -n '2,40p' "${BASH_SOURCE[0]}" | sed 's|^# \?||'
    exit 0
else
    render_one "$1"
fi
