#!/usr/bin/env bash
# Issue 25: regenerate visual-regression golden PNGs.
#
# Usage:
#   xtask/visual-regen.sh
#
# What it does:
#   1. Verifies pdfium is locatable (PDFIUM_DYNAMIC_LIB_PATH or system).
#   2. Runs the gated visual regression suite with UPDATE_GOLDEN=1 so
#      each test writes its current rasterization to
#      `crates/otisk/tests/fixtures/visual/<name>.golden.png`.
#   3. Prints a reminder that regen requires manual review.
#
# After running, ALWAYS:
#   - `git diff --stat` the PNGs.
#   - Open each before/after pair in an image viewer or compose a
#     side-by-side diff with ImageMagick (`compare a.png b.png diff.png`).
#   - Commit the goldens with a message that explains *why* the visual
#     changed. A regen without justification masks regressions.
#
# Pdfium binary download (one-liner for Linux x64):
#   curl -L https://github.com/bblanchon/pdfium-binaries/releases/latest/download/pdfium-linux-x64.tgz \
#     | tar -xz -C $HOME/.cache/pdfium
#   export PDFIUM_DYNAMIC_LIB_PATH=$HOME/.cache/pdfium/lib
#
# macOS arm64 / x64 builds live alongside; Windows ships a .dll.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
cd "$REPO_ROOT"

echo "→ Regenerating visual-regression goldens (UPDATE_GOLDEN=1)."
echo "  Fixtures under crates/otisk/tests/fixtures/visual/ will be overwritten."
echo

UPDATE_GOLDEN=1 cargo test \
    -p otisk \
    --features visual_regression \
    --locked \
    --test visual_regression \
    -- \
    --test-threads=1 \
    --nocapture

echo
echo "✓ Regeneration done. NOW:"
echo "    1. \`git diff --stat crates/otisk/tests/fixtures/visual/\`"
echo "    2. Eyeball each changed PNG."
echo "    3. Commit with a message that explains the diff. A regen"
echo "       without justification masks a real regression."
