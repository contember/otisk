#!/usr/bin/env bash
# Issue 63 — regenerate Chrome reference PDFs for the external-reference
# visual regression comparator.
#
# What this script does:
#   1. Reads `<fixture>.html` + `<fixture>.css` under
#      `crates/otisk/tests/fixtures/visual/`.
#   2. Writes them to a temp dir as `index.html` (with a `<link>` to the
#      sibling `style.css`) plus a small "harness" stylesheet that pins
#      `@page { size: A4; margin: 25mm; }` so Chrome's paginated output
#      shares the engine's page geometry (engine defaults: A4 portrait,
#      25 mm uniform margins — see
#      `crates/otisk/src/page/geometry.rs::Margins::DEFAULT`).
#   3. Invokes Chrome `--headless --no-sandbox --disable-gpu
#      --print-to-pdf=<out>` against the `file://` URL.
#   4. Moves the output to
#      `crates/otisk/tests/fixtures/visual/<fixture>.chrome.pdf`.
#
# IMPORTANT — this is NOT run on the CI hot path. It exists so a
# maintainer can refresh the Chrome reference PDFs whenever:
#   - A fixture's HTML / CSS changes meaningfully.
#   - The local Chromium version bumps (current pinned expectation:
#     Chromium ≥ 130; the script was developed against Chrome
#     148.0.7778.168). Re-running against a committed `.chrome.pdf` is
#     deterministic for a given Chromium version.
#
# Usage:
#   xtask/regen-chrome-refs.sh <fixture-name>       # one fixture
#   xtask/regen-chrome-refs.sh --all                # all reference fixtures
#
# The single-fixture form accepts a fixture stem with or without a
# subdirectory prefix; per-property fixtures use the
# `properties/<prop>/<name>` form (e.g.
# `properties/padding/padding_block`).
#
# Recognized fixture set (mirrors `CHROME_REF_FIXTURES` in
# `crates/otisk/tests/visual_regression.rs`):
#   Issue 63 (original 5):
#     flexbox_row  multi_column  table_basic  hello  mixed_content
#   Issue 68 (added 5 — coverage expansion to 10):
#     outline  bidi_mixed  table_collapse  multi_page  border_radius
#   Per-property seed (`padding`):
#     properties/padding/padding_block
#     properties/padding/padding_shorthand_4val
#     properties/padding/padding_inline_block
#     properties/padding/padding_table_cell
#
# Chrome binary discovery — checked in order:
#   1. `$CHROME_BIN` environment variable.
#   2. `/Applications/Google Chrome.app/Contents/MacOS/Google Chrome` (macOS).
#   3. `google-chrome` (Linux).
#   4. `chromium` / `chromium-browser` (Linux).
# If none are found the script exits 2.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

FIXTURES_DIR="$REPO_ROOT/crates/otisk/tests/fixtures/visual"
HELLO_DIR="$REPO_ROOT/crates/otisk/tests/fixtures"

CHROME_REF_FIXTURES=(
    # Issue 63 — original 5.
    flexbox_row
    # Issue 361 — flex-wrap card grid across a page boundary.
    flex_wrap
    multi_column
    table_basic
    hello
    mixed_content
    # Issue 68 — coverage expansion to 10.
    outline
    bidi_mixed
    table_collapse
    multi_page
    border_radius
    # Per-property coverage seed (`properties/<prop>/<name>`). Names
    # are forward-slash-joined paths under `tests/fixtures/visual/`;
    # `regen_one` joins them verbatim so nested fixtures need no
    # special handling.
    properties/padding/padding_block
    properties/padding/padding_shorthand_4val
    properties/padding/padding_inline_block
    properties/padding/padding_table_cell
    properties/margin/margin_block
    properties/margin/margin_shorthand_4val
    properties/margin/margin_auto
    properties/margin/margin_inline_block
    properties/position/position_relative_offset
    properties/position/position_absolute_inset
    properties/position/position_absolute_inside_relative
    properties/position/position_absolute_in_td
    properties/border/border_shorthand
    properties/border/border_per_side
    properties/border/border_inline
    properties/border/border_inline_block
    properties/width/width_block_fixed
    properties/width/width_percentage
    properties/width/width_inline_block
    properties/width/width_absolute_shrink_to_fit
    # Issue 369 — z-index stacking (CSS 2.1 §9.9).
    z_index_layers
    # Issue 161-I — flex fixtures.
    properties/flexgrid/flex_direction_row
    properties/flexgrid/flex_direction_row_reverse
    properties/flexgrid/flex_direction_column
    properties/flexgrid/flex_direction_column_reverse
    properties/flexgrid/flex_justify_flex_start
    properties/flexgrid/flex_justify_flex_end
    properties/flexgrid/flex_justify_center
    properties/flexgrid/flex_justify_space_between
    properties/flexgrid/flex_justify_space_around
    properties/flexgrid/flex_justify_space_evenly
    properties/flexgrid/flex_align_items_stretch
    properties/flexgrid/flex_align_items_flex_start
    properties/flexgrid/flex_align_items_center
    properties/flexgrid/flex_align_items_flex_end
    properties/flexgrid/flex_align_items_baseline
    properties/flexgrid/flex_align_content_center
    properties/flexgrid/flex_wrap_basic
    properties/flexgrid/flex_grow
    properties/flexgrid/flex_shrink
    properties/flexgrid/flex_basis
    properties/flexgrid/flex_gap_row_column
    properties/flexgrid/flex_order
    properties/flexgrid/flex_whitespace_anon
    properties/flexgrid/flex_replaced_single
    # Issue 438 — CSS Grid fixtures, now Chrome-cross-checked (real grid
    # layout via the taffy-grid bridge; the engine-reference block-flow
    # fallback is gone).
    properties/flexgrid/grid_template_columns_fr
    properties/flexgrid/grid_template_columns_repeat
    properties/flexgrid/grid_template_rows_auto
    properties/flexgrid/grid_placement
    properties/flexgrid/grid_auto_flow_column
    properties/flexgrid/grid_nested
    # Issue 161-J — misc/edge Chrome-cross-checked fixtures (the
    # engine-reference misc fixtures have no twin and are omitted).
    properties/misc/transform_translate
    properties/misc/transform_translatex_center
    properties/misc/transform_rotate
    properties/misc/transform_scale
    properties/misc/transform_matrix
    properties/misc/transform_origin
    properties/misc/visibility_hidden
    properties/misc/opacity_group_overlap
    properties/misc/word_break_all
    properties/misc/overflow_wrap_anywhere
    properties/misc/long_token_overflow
    properties/misc/deeply_nested
    properties/misc/empty_and_zero_boxes
    properties/misc/percent_height_indefinite
    # Issue 439 — linear-gradient backgrounds (PDF Type 2 axial shading).
    properties/background/bg_linear_gradient_angle
    properties/background/bg_linear_gradient_to_side
    properties/background/bg_linear_gradient_multistop
    properties/background/bg_linear_gradient_hint
    properties/background/bg_repeating_linear
    # Issue 440 — radial-gradient backgrounds (PDF Type 3 radial shading).
    properties/background/bg_radial_circle
    properties/background/bg_radial_ellipse
    properties/background/bg_radial_at_position
    properties/background/bg_radial_farthest_corner
    properties/background/bg_repeating_radial
    # Issue 441 — multiple comma-list background layers.
    properties/background/bg_multi_image_stack
    properties/background/bg_multi_gradient_over_image
    properties/background/bg_multi_gradient_over_color
    properties/background/bg_multi_paint_order
    # Issue 446 — conic-gradient backgrounds (PDF /ShadingType 1
    # function-based shading + /FunctionType 4 PostScript calculator).
    properties/background/bg_conic_basic
    properties/background/bg_conic_from_angle
    properties/background/bg_conic_at_position
    properties/background/bg_repeating_conic
    properties/background/bg_multi_conic_over_color
)

usage() {
    cat <<EOF
Usage: $0 <fixture-name> | --all

Regenerates one or all Chrome reference PDFs for the Issue 63 comparator.
EOF
    exit 2
}

find_chrome() {
    if [[ -n "${CHROME_BIN:-}" && -x "$CHROME_BIN" ]]; then
        echo "$CHROME_BIN"
        return 0
    fi
    local mac="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
    if [[ -x "$mac" ]]; then
        echo "$mac"
        return 0
    fi
    for cand in google-chrome chromium chromium-browser; do
        if command -v "$cand" >/dev/null 2>&1; then
            command -v "$cand"
            return 0
        fi
    done
    return 1
}

fixture_source_dir() {
    # `hello` lives at `tests/fixtures/`; every other fixture lives at
    # `tests/fixtures/visual/`. The Chrome reference PDFs are stored
    # alongside the visual goldens regardless.
    if [[ "$1" == "hello" ]]; then
        echo "$HELLO_DIR"
    else
        echo "$FIXTURES_DIR"
    fi
}

regen_one() {
    local fixture="$1"
    local chrome="$2"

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
    tmp="$(mktemp -d -t otisk-chromeref.XXXXXX)"
    # Clean up on return — the `RETURN` trap runs when this function
    # exits regardless of success / failure. Declare it locally with
    # the temp dir captured by value so the outer scope doesn't see
    # the variable.
    # shellcheck disable=SC2064
    trap "rm -rf '$tmp'" RETURN

    # Copy the fixture CSS verbatim.
    cp "$css_src" "$tmp/fixture.css"

    # Issue 365 — image-bearing fixtures (e.g. `flex_replaced_img`)
    # reference `assets/<file>` relative to the fixture dir. Copy the
    # whole `assets/` tree alongside so Chrome resolves the same bytes the
    # engine side loads through its resolver. No-op for asset-free
    # fixtures.
    if [[ -d "$src_dir/assets" ]]; then
        cp -R "$src_dir/assets" "$tmp/assets"
    fi

    # Wrap the fixture body in a tiny HTML harness that links the
    # fixture's CSS and pins the page geometry to the engine's default
    # (A4 / 25 mm uniform margins). The `body { margin: 0 }` rule
    # cancels Chrome's user-agent 8 px body margin so the painted area
    # starts at the page's content origin in the same place the engine
    # places it.
    cat > "$tmp/index.html" <<EOF
<!doctype html>
<html>
<head>
<meta charset="utf-8">
<style>
@page { size: A4; margin: 25mm; }
body { margin: 0; }
/* CSS Fonts 4 §13.2 — Chrome by default fakes a missing bold (or
   italic, or small-caps) face by stroking / skewing the nearest
   available face. The engine deliberately doesn't: it follows
   CSS Fonts §6 font-matching and falls back to the nearest *real*
   registered weight. Pin synthesis off on the reference renderer so
   the committed \`.chrome.pdf\` baselines reflect the same font-
   matching contract the engine implements; otherwise a fixture that
   resolves to a synthesised face in Chrome but a Regular fallback in
   the engine drives the chrome-ref pHash distance high for purely
   cosmetic stroking that isn't a real layout deviation. */
*, *::before, *::after { font-synthesis: none; }
</style>
<link rel="stylesheet" href="fixture.css">
</head>
<body>
EOF
    # Append the fixture HTML's <body> contents. We're not strict about
    # parsing — the fixtures are hand-written and small. The shell here
    # just appends the file verbatim; duplicate <body> tags don't break
    # Chrome's HTML parser.
    cat "$html_src" >> "$tmp/index.html"
    echo "</body></html>" >> "$tmp/index.html"

    local out="$FIXTURES_DIR/$fixture.chrome.pdf"
    echo "→ Rendering $fixture via Chrome → $out"
    "$chrome" \
        --headless \
        --no-sandbox \
        --disable-gpu \
        --print-to-pdf="$out" \
        --print-to-pdf-no-header \
        "file://$tmp/index.html" >/dev/null 2>&1
    if [[ ! -s "$out" ]]; then
        echo "ERROR: Chrome produced an empty / missing PDF for $fixture" >&2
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

    local chrome
    if ! chrome="$(find_chrome)"; then
        echo "ERROR: no Chrome / Chromium binary found." >&2
        echo "  Set CHROME_BIN or install Google Chrome / Chromium." >&2
        echo "  macOS: brew install --cask google-chrome" >&2
        echo "  Linux: sudo apt install -y chromium-browser" >&2
        exit 2
    fi
    echo "Using Chrome: $chrome"
    "$chrome" --version || true

    if [[ "$1" == "--all" ]]; then
        for fx in "${CHROME_REF_FIXTURES[@]}"; do
            regen_one "$fx" "$chrome"
        done
    else
        regen_one "$1" "$chrome"
    fi

    echo
    echo "✓ Done. Inspect with:"
    echo "    git diff --stat $FIXTURES_DIR/"
}

main "$@"
