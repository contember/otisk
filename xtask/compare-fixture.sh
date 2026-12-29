#!/usr/bin/env bash
# xtask/compare-fixture.sh <fixture-name>
#
# Visual diff harness for the otisk PDF renderer.
#
# For a fixture named e.g. `float_right_in_column` this script:
#   1. Locates `<name>.html` + `<name>.css` under
#      `crates/otisk/tests/fixtures/visual/` (or `tests/fixtures/` for
#      `hello`).
#   2. Reads an optional `<!-- reference-renderer: chrome|weasyprint|none -->`
#      hint from the HTML to pick the canonical comparison renderer.
#      Defaults to `chrome`.
#   3. Builds a standalone HTML at `target/compare/<name>/standalone.html`
#      that inlines the fixture CSS, points `@font-face` at the engine's
#      bundled Noto Sans, and pins the same `@page { size: A4; margin:
#      25mm; }` page geometry the engine uses.
#   4. Renders the fixture via the in-workspace `otisk` binary to
#      `target/compare/<name>/engine.pdf`.
#   5. Renders the standalone HTML via the reference renderer (Chrome
#      headless or WeasyPrint) to `target/compare/<name>/reference.pdf`,
#      gracefully skipping if the renderer isn't installed.
#   6. Rasterises both PDFs to PNGs via `pdftoppm` (preferred) or `magick`.
#   7. Builds a side-by-side composite and a per-pixel diff via
#      ImageMagick.
#   8. Optionally opens the comparison output via `open` (off by default;
#      pass `--open` or set `OPEN=1` — keeps batch audits from flooding
#      the desktop with Preview windows).
#
# The harness is read-only against the engine — it never touches goldens
# or anything that affects emit.
#
# Usage:
#   xtask/compare-fixture.sh <fixture-name> [--open]
#
# Exit codes:
#   0 — fixture rendered, side-by-side produced (reference may be absent).
#   1 — fixture not found, engine render failed, or rasteriser missing.
#   2 — bad CLI invocation.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

FIXTURES_DIR="$REPO_ROOT/crates/otisk/tests/fixtures/visual"
HELLO_DIR="$REPO_ROOT/crates/otisk/tests/fixtures"
BUNDLED_FONT="$REPO_ROOT/crates/otisk/assets/font.ttf"
BUNDLED_FONT_HEBREW="$REPO_ROOT/crates/otisk/assets/NotoSansHebrew-Regular.ttf"
BUNDLED_FONT_ARABIC="$REPO_ROOT/crates/otisk/assets/NotoSansArabic-Regular.ttf"
BUNDLED_FONT_CJK="$REPO_ROOT/crates/otisk/assets/NotoSansCJKjp-Regular-subset.ttf"
# Issue 155 — bundled variable Noto Sans (wght / wdth axes). The
# reference renderer (Chrome) needs the same face the engine uses so
# the visual diff for `variable_font_weight_stretch` reflects only
# instancing drift, not face mismatch.
BUNDLED_FONT_VARIABLE="$REPO_ROOT/crates/otisk/assets/NotoSans-VariableFont_wdth_wght.ttf"

# ----- argument parsing ----------------------------------------------------

usage() {
    cat <<EOF
Usage: $0 <fixture-name> [--open]
       $0 --list

Renders a visual fixture via both the otisk and a reference renderer
(Chrome headless / WeasyPrint) and writes a side-by-side comparison PNG.

Pass --open (or OPEN=1) to also launch the comparison in Preview / your
default image viewer. Default is quiet so batch audits don't flood the
desktop with windows.

Pass --list (or call with no arguments) to print every available fixture
name discovered under tests/fixtures/visual/.

Example:
  $0 float_right_in_column           # just write files, print paths
  $0 float_right_in_column --open    # also launch Preview
  OPEN=1 $0 float_right_in_column    # same, env-var form
  $0 --list                          # list every available fixture
EOF
    exit 2
}

# Print every available fixture name (one per line) discovered under
# tests/fixtures/visual/. The `hello` fixture lives at the parent
# tests/fixtures/ path (per the docs in xtask/README.md); list it
# separately so the output is complete.
list_fixtures() {
    if [[ -f "$HELLO_DIR/hello.html" && -f "$HELLO_DIR/hello.css" ]]; then
        echo "hello"
    fi
    if [[ -d "$FIXTURES_DIR" ]]; then
        # One name per `<stem>.html` that has a matching `<stem>.css`;
        # ignore stems that are page-N goldens or chrome.baseline files.
        for html in "$FIXTURES_DIR"/*.html; do
            [[ -e "$html" ]] || continue
            local stem
            stem="$(basename "$html" .html)"
            if [[ -f "$FIXTURES_DIR/$stem.css" ]]; then
                echo "$stem"
            fi
        done | sort -u
    fi
    exit 0
}

if [[ "${1:-}" == "-h" || "${1:-}" == "--help" ]]; then
    usage
fi

NAME=""
OPEN_FLAG=""
LIST_FLAG=""
# No positional argument at all → list every available fixture so the
# common "what can I run?" question is one keystroke away.
if [[ $# -lt 1 ]]; then
    LIST_FLAG=1
fi
for arg in "$@"; do
    case "$arg" in
        --open) OPEN_FLAG=1 ;;
        --list) LIST_FLAG=1 ;;
        --*) echo "ERROR: unknown flag $arg" >&2; usage ;;
        *) if [[ -z "$NAME" ]]; then NAME="$arg"; else echo "ERROR: extra positional arg $arg" >&2; usage; fi ;;
    esac
done

if [[ -n "$LIST_FLAG" && -z "$NAME" ]]; then
    list_fixtures
fi
if [[ -z "$NAME" ]]; then usage; fi

# ----- locate fixture ------------------------------------------------------

if [[ "$NAME" == "hello" ]]; then
    SRC_DIR="$HELLO_DIR"
else
    SRC_DIR="$FIXTURES_DIR"
fi

HTML_SRC="$SRC_DIR/$NAME.html"
CSS_SRC="$SRC_DIR/$NAME.css"

if [[ ! -f "$HTML_SRC" ]]; then
    echo "ERROR: fixture HTML not found: $HTML_SRC" >&2
    echo "  Looked in: $SRC_DIR" >&2
    echo "  (use the base name without .html, e.g. 'float_right_in_column')" >&2
    exit 1
fi
if [[ ! -f "$CSS_SRC" ]]; then
    echo "ERROR: fixture CSS not found: $CSS_SRC" >&2
    exit 1
fi

# ----- tool detection ------------------------------------------------------

# Pretty-print which optional tools we have. Don't fail yet — the harness
# can degrade gracefully if a reference renderer or compositor is missing.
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
    local mac_chromium="/Applications/Chromium.app/Contents/MacOS/Chromium"
    if [[ -x "$mac_chromium" ]]; then
        echo "$mac_chromium"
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

CHROME_BIN_PATH=""
if path=$(find_chrome); then
    CHROME_BIN_PATH="$path"
fi

WEASYPRINT_BIN=""
if command -v weasyprint >/dev/null 2>&1; then
    WEASYPRINT_BIN="$(command -v weasyprint)"
fi

PDFTOPPM_BIN=""
if command -v pdftoppm >/dev/null 2>&1; then
    PDFTOPPM_BIN="$(command -v pdftoppm)"
fi

MAGICK_BIN=""
if command -v magick >/dev/null 2>&1; then
    MAGICK_BIN="$(command -v magick)"
elif command -v convert >/dev/null 2>&1; then
    # Fall back to the legacy ImageMagick 6 `convert` if `magick` isn't
    # there. We call it as a single-binary front-end below.
    MAGICK_BIN="$(command -v convert)"
fi

# ----- reference-renderer hint --------------------------------------------

# Tag format (anywhere in the HTML, but typically at the top):
#   <!-- reference-renderer: chrome -->
#   <!-- reference-renderer: weasyprint -->
#   <!-- reference-renderer: none -->
HINT="$(grep -oE 'reference-renderer:[[:space:]]*[a-zA-Z]+' "$HTML_SRC" | head -1 | sed -E 's/.*:[[:space:]]*//' | tr '[:upper:]' '[:lower:]' || true)"
if [[ -z "$HINT" ]]; then
    HINT="chrome"
fi

case "$HINT" in
    chrome|weasyprint|none) ;;
    *)
        echo "WARN: unrecognised reference-renderer hint '$HINT' — defaulting to chrome." >&2
        HINT="chrome"
        ;;
esac

# ----- summary of detected tools ------------------------------------------

echo "== compare-fixture: $NAME =="
echo "  HTML:           $HTML_SRC"
echo "  CSS:            $CSS_SRC"
echo "  reference hint: $HINT"
echo "  chrome:         ${CHROME_BIN_PATH:-NOT FOUND}"
echo "  weasyprint:     ${WEASYPRINT_BIN:-NOT FOUND}"
echo "  pdftoppm:       ${PDFTOPPM_BIN:-NOT FOUND}"
echo "  imagemagick:    ${MAGICK_BIN:-NOT FOUND}"
if [[ ! -f "$BUNDLED_FONT" ]]; then
    echo "  bundled font:   NOT FOUND ($BUNDLED_FONT) — standalone HTML will not pin engine font"
else
    echo "  bundled font:   $BUNDLED_FONT"
fi
echo

# ----- prepare output dir --------------------------------------------------

OUT_DIR="$REPO_ROOT/target/compare/$NAME"
mkdir -p "$OUT_DIR"
# Idempotent: scrub any stale rasterised PNGs from a previous run so the
# `pdftoppm` `-1.png` suffix can't collide with a leftover `-2.png`.
rm -f "$OUT_DIR"/engine-*.png "$OUT_DIR"/reference-*.png \
      "$OUT_DIR"/reference-1.resized.png \
      "$OUT_DIR/side-by-side.png" "$OUT_DIR/diff.png" \
      "$OUT_DIR/standalone.html" \
      "$OUT_DIR/engine.pdf" "$OUT_DIR/reference.pdf"
rm -rf "$OUT_DIR/assets"

# Mirror the fixture's `assets/` subtree alongside the standalone HTML
# so relative `url(...)` references in the fixture CSS resolve for the
# reference renderer. The engine reads its bytes via the in-memory
# AssetResolver wired in `tests/visual_regression.rs`, so it doesn't
# need this; Chrome (reading the standalone HTML from disk) does.
if [[ -d "$SRC_DIR/assets" ]]; then
    cp -R "$SRC_DIR/assets" "$OUT_DIR/assets"
fi

# ----- build standalone HTML ----------------------------------------------

STANDALONE="$OUT_DIR/standalone.html"

# Inline the fixture's <body> by stripping the surrounding `<html>`,
# `<head>`, `<body>` shell — we want a clean known wrapper. Most fixtures
# already have a doctype + <html>/<body>; we discard those and keep only
# the visible content.
#
# The slurp here pulls everything between the first `<body...>` open tag
# (inclusive of attributes — but stripping the tag itself) and the
# matching `</body>`. If those tags are absent we fall back to the entire
# file (some hand-written fixtures omit them).
extract_body() {
    awk '
        BEGIN { in_body = 0; printed = 0 }
        /<body[^>]*>/ {
            in_body = 1
            sub(/^.*<body[^>]*>/, "")
            if (length($0) > 0) { print; printed = 1 }
            next
        }
        in_body && /<\/body>/ {
            sub(/<\/body>.*$/, "")
            if (length($0) > 0) print
            in_body = 0
            exit
        }
        in_body { print; printed = 1 }
        END {
            if (!printed) {
                # No <body> found — emit nothing here; we fallback below.
            }
        }
    ' "$1"
}

BODY_INNER="$(extract_body "$HTML_SRC")"
if [[ -z "$BODY_INNER" ]]; then
    # Fixture has no explicit <body>; treat the whole file as inline.
    BODY_INNER="$(cat "$HTML_SRC")"
fi

# Build the @font-face block(s). We base64-embed each bundled TTF into a
# `data:` URI rather than pointing Chrome at `file://…/font.ttf`: Chrome
# headless silently refuses to load `file:`-scheme font resources (security
# policy), and falls back to a system face with different metrics — every
# glyph then shifts ±5–30 px in the diff vs the engine. `data:` URIs are
# respected, so engine and Chrome shape from byte-identical font data and
# the visual diff reflects real layout drift, not font mismatch.
#
# macOS `base64` doesn't have GNU's `-w0`; `base64 -i FILE | tr -d '\n'`
# is portable across macOS and Linux. ~570 KB Latin face → ~760 KB base64;
# the standalone HTML is gitignored diagnostic output under `target/compare/`.
embed_font_face() {
    # $1 = font path  $2 = CSS font-family name
    local font_path="$1"
    local family="$2"
    if [[ ! -f "$font_path" ]]; then
        return 0
    fi
    local b64
    b64="$(base64 -i "$font_path" | tr -d '\n')"
    printf '@font-face { font-family: "%s"; src: url("data:font/ttf;base64,%s") format("truetype"); }\n' \
        "$family" "$b64"
}

FONT_FACE_BLOCK=""
BODY_FONT_RULE=""
if [[ -f "$BUNDLED_FONT" ]]; then
    FONT_FACE_BLOCK="$(
        embed_font_face "$BUNDLED_FONT"        "Noto Sans"
        embed_font_face "$BUNDLED_FONT_HEBREW" "Noto Sans Hebrew"
        embed_font_face "$BUNDLED_FONT_ARABIC" "Noto Sans Arabic"
        embed_font_face "$BUNDLED_FONT_CJK"    "Noto Sans CJK JP"
        # Issue 155 — register the bundled variable face under the
        # same family name the engine sees ("Noto Sans Variable") so
        # Chrome can resolve `font-family: "Noto Sans Variable"` in
        # the variable_font_weight_stretch fixture's CSS verbatim.
        embed_font_face "$BUNDLED_FONT_VARIABLE" "Noto Sans Variable"
    )"
    BODY_FONT_RULE='body { font-family: "Noto Sans", "Noto Sans Hebrew", "Noto Sans Arabic", "Noto Sans CJK JP", sans-serif; }'
fi

{
    cat <<HEAD
<!doctype html>
<html>
<head>
<meta charset="utf-8">
<title>compare: $NAME</title>
<style>
/* --- Engine page geometry: A4 with 25 mm uniform margins. Matches
       crates/otisk/src/page/geometry.rs::Margins::DEFAULT. */
@page { size: A4; margin: 25mm; }

/* Cancel the user-agent body margin so the printed content starts at
   the @page content-box origin (same place the engine places it). All
   on-screen-only chrome (gray background, padding, etc.) lives inside
   @media screen further down so the print path stays clean. */
body { margin: 0; }

/* Disable synthesised bold / italic / small-caps in the reference
   renderer (CSS Fonts 4 §13.2). When the fixture only registers a
   Regular face but the cascade resolves \`font-weight: bold\` (or
   \`font-style: italic\`) on something, Chrome by default fakes the
   missing face via a stroke offset / oblique skew. The engine doesn't
   — it falls back to the nearest registered weight per CSS Fonts §6.
   Disabling synthesis on the reference side keeps the engine-vs-Chrome
   diff focused on real rendering deltas instead of fake-bold artefacts
   that would otherwise dominate the visible difference. */
*, *::before, *::after { font-synthesis: none; }
HEAD
    if [[ -n "$FONT_FACE_BLOCK" ]]; then
        printf '%s\n' "$FONT_FACE_BLOCK"
    fi
    cat <<MID

/* --- Fixture CSS, inlined verbatim from $CSS_SRC. ----------------- */
MID
    cat "$CSS_SRC"
    cat <<TAIL

/* --- After-fixture overrides: pin the engine font so the browser
       uses the same face the engine uses (this rule comes AFTER the
       fixture CSS so it wins on the cascade for body-text runs that
       don't set their own font-family). */
TAIL
    if [[ -n "$BODY_FONT_RULE" ]]; then
        printf '%s\n' "$BODY_FONT_RULE"
    fi
    cat <<BODY1

/* On-screen wrapper: when the standalone HTML is opened directly
   (e.g. via \`open standalone.html\`) the page width becomes the
   browser window. Constrain it to the engine's content box so the
   on-screen rendering matches the printed PDF as closely as
   possible. \`@page\` margins still control the actual PDF output. */
@media screen {
    html { max-width: calc(210mm); margin: 0 auto; background: #ddd; }
    body { background: white; padding: 25mm; box-sizing: border-box; min-height: 297mm; }
}
</style>
</head>
<body>
BODY1
    printf '%s\n' "$BODY_INNER"
    cat <<TAILHTML
</body>
</html>
TAILHTML
} > "$STANDALONE"

echo "[1/5] standalone HTML written: $STANDALONE"

# ----- render via engine (otisk) --------------------------------------------

ENGINE_PDF="$OUT_DIR/engine.pdf"
echo "[2/5] rendering engine PDF via otisk…"

# Build the otisk release binary quietly (stderr only carries failures).
# `--locked` keeps `Cargo.lock` immutable per project policy.
(
    cd "$REPO_ROOT"
    cargo build --release --bin otisk --locked >/dev/null
)
OTISK_BIN="$REPO_ROOT/target/release/otisk"
if [[ ! -x "$OTISK_BIN" ]]; then
    echo "ERROR: otisk binary not found after build at $OTISK_BIN" >&2
    exit 1
fi

"$OTISK_BIN" render "$HTML_SRC" "$CSS_SRC" --font-dir "$SRC_DIR" --out "$ENGINE_PDF"
if [[ ! -s "$ENGINE_PDF" ]]; then
    echo "ERROR: engine produced empty / missing PDF: $ENGINE_PDF" >&2
    exit 1
fi
echo "       engine PDF: $ENGINE_PDF ($(wc -c <"$ENGINE_PDF" | tr -d ' ') bytes)"

# ----- render via reference -----------------------------------------------

REFERENCE_PDF="$OUT_DIR/reference.pdf"
REFERENCE_USED=""

if [[ "$HINT" == "none" ]]; then
    echo "[3/5] reference render skipped (hint: none)"
elif [[ "$HINT" == "chrome" ]]; then
    if [[ -n "$CHROME_BIN_PATH" ]]; then
        echo "[3/5] rendering reference via Chrome headless…"
        # `--no-pdf-header-footer` is the canonical flag on modern
        # Chrome; `--print-to-pdf-no-header` is the legacy spelling.
        # Pass both so we work across versions.
        # `--allow-file-access-from-files` is load-bearing for any fixture
        # whose CSS references an asset from a *mask* (Issue 234) or any
        # other CORS-checked consumer. Chrome gives every `file://`
        # document its own opaque origin, and a cross-origin mask image is
        # not treated as `mask-image: none` — it taints the mask, which
        # renders as fully transparent and hides the element outright. The
        # engine reads the same bytes through its AssetResolver, so without
        # this flag the side-by-side shows the engine painting a masked
        # element and Chrome painting nothing, and the harness looks like
        # it found an engine bug. `<img src>` is unaffected, which is why
        # every earlier fixture was fine.
        "$CHROME_BIN_PATH" \
            --headless \
            --no-sandbox \
            --disable-gpu \
            --allow-file-access-from-files \
            --no-pdf-header-footer \
            --print-to-pdf-no-header \
            --print-to-pdf="$REFERENCE_PDF" \
            "file://$STANDALONE" >/dev/null 2>&1 || true
        if [[ -s "$REFERENCE_PDF" ]]; then
            REFERENCE_USED="chrome"
            echo "       reference PDF: $REFERENCE_PDF ($(wc -c <"$REFERENCE_PDF" | tr -d ' ') bytes)"
        else
            echo "       WARN: Chrome produced empty / missing PDF — skipping reference." >&2
            rm -f "$REFERENCE_PDF"
        fi
    else
        echo "[3/5] WARN: Chrome not found — skipping reference render." >&2
        echo "       install: brew install --cask google-chrome" >&2
    fi
elif [[ "$HINT" == "weasyprint" ]]; then
    if [[ -n "$WEASYPRINT_BIN" ]]; then
        echo "[3/5] rendering reference via WeasyPrint…"
        "$WEASYPRINT_BIN" "$STANDALONE" "$REFERENCE_PDF" >/dev/null 2>&1 || true
        if [[ -s "$REFERENCE_PDF" ]]; then
            REFERENCE_USED="weasyprint"
            echo "       reference PDF: $REFERENCE_PDF ($(wc -c <"$REFERENCE_PDF" | tr -d ' ') bytes)"
        else
            echo "       WARN: WeasyPrint produced empty / missing PDF — skipping reference." >&2
            rm -f "$REFERENCE_PDF"
        fi
    else
        echo "[3/5] WARN: WeasyPrint not found — skipping reference render." >&2
        echo "       install: brew install weasyprint" >&2
    fi
fi

# ----- rasterise PDFs to PNG ----------------------------------------------

rasterise_pdf() {
    # $1 = pdf path, $2 = png prefix (no extension, no -N suffix)
    local pdf="$1"
    local prefix="$2"
    if [[ -n "$PDFTOPPM_BIN" ]]; then
        # `pdftoppm` writes `<prefix>-N.png` for each page (N starts at 1).
        "$PDFTOPPM_BIN" -png -r 144 "$pdf" "$prefix" >/dev/null
    elif [[ -n "$MAGICK_BIN" ]]; then
        # ImageMagick fallback. `%d` expands per-page index (0-based);
        # we shift to 1-based by emitting `-%d` and renaming below to
        # stay consistent with pdftoppm.
        "$MAGICK_BIN" -density 144 "$pdf" "$prefix-%d.png" >/dev/null
        # Re-number 0-based → 1-based to match pdftoppm.
        local i=0
        while [[ -f "$prefix-$i.png" ]]; do
            mv "$prefix-$i.png" "$prefix-$((i+1)).png.tmp"
            i=$((i+1))
        done
        local j=1
        while [[ -f "$prefix-$j.png.tmp" ]]; do
            mv "$prefix-$j.png.tmp" "$prefix-$j.png"
            j=$((j+1))
        done
    else
        echo "ERROR: neither pdftoppm nor magick available — cannot rasterise PDFs." >&2
        echo "  install: brew install poppler  (or)  brew install imagemagick" >&2
        return 1
    fi
}

echo "[4/5] rasterising PDFs to PNG @ 144 DPI…"
rasterise_pdf "$ENGINE_PDF" "$OUT_DIR/engine"
ENGINE_PNG="$OUT_DIR/engine-1.png"
if [[ ! -f "$ENGINE_PNG" ]]; then
    echo "ERROR: engine PNG not produced ($ENGINE_PNG)" >&2
    exit 1
fi

REFERENCE_PNG=""
if [[ -s "$REFERENCE_PDF" ]]; then
    rasterise_pdf "$REFERENCE_PDF" "$OUT_DIR/reference"
    if [[ -f "$OUT_DIR/reference-1.png" ]]; then
        REFERENCE_PNG="$OUT_DIR/reference-1.png"
    fi
fi

# ----- side-by-side + diff -------------------------------------------------

SIDE_BY_SIDE=""
DIFF_PNG=""
DIFF_PIXELS=""

if [[ -n "$REFERENCE_PNG" ]]; then
    if [[ -n "$MAGICK_BIN" ]]; then
        echo "[5/5] composing side-by-side + diff via ImageMagick…"
        SIDE_BY_SIDE="$OUT_DIR/side-by-side.png"
        DIFF_PNG="$OUT_DIR/diff.png"

        # `magick montage` keeps both panels at the same height and adds
        # a label per panel ("engine" / "reference"). We use `-label`
        # with explicit per-input labelling by stacking with `(`…`)`.
        if [[ "$(basename "$MAGICK_BIN")" == "magick" ]]; then
            "$MAGICK_BIN" montage \
                -label 'engine' "$ENGINE_PNG" \
                -label "reference ($REFERENCE_USED)" "$REFERENCE_PNG" \
                -tile 2x1 -geometry +4+4 -background '#222' -fill white \
                "$SIDE_BY_SIDE" >/dev/null 2>&1 || true
        else
            # Legacy ImageMagick 6 — `montage` is a separate binary.
            if command -v montage >/dev/null 2>&1; then
                montage \
                    -label 'engine' "$ENGINE_PNG" \
                    -label "reference ($REFERENCE_USED)" "$REFERENCE_PNG" \
                    -tile 2x1 -geometry +4+4 -background '#222' -fill white \
                    "$SIDE_BY_SIDE" >/dev/null 2>&1 || true
            fi
        fi

        # Normalise the reference PNG to the engine PNG's dimensions so
        # `compare -metric AE` doesn't blame an entire pixel column on a
        # rounding difference between pdftoppm and Chrome's print path
        # (engine PDFs often render to e.g. 1191×1684 while Chrome
        # produces 1190×1684 at the same DPI). The resized reference
        # also lets `magick compare` produce a meaningful diff PNG.
        ENGINE_DIMS="$("$MAGICK_BIN" identify -format '%wx%h' "$ENGINE_PNG" 2>/dev/null || echo '')"
        REFERENCE_FOR_COMPARE="$REFERENCE_PNG"
        if [[ -n "$ENGINE_DIMS" ]]; then
            RESIZED="$OUT_DIR/reference-1.resized.png"
            "$MAGICK_BIN" "$REFERENCE_PNG" -resize "${ENGINE_DIMS}!" "$RESIZED" >/dev/null 2>&1 || true
            if [[ -s "$RESIZED" ]]; then
                REFERENCE_FOR_COMPARE="$RESIZED"
            fi
        fi

        # `magick compare -metric AE` prints the absolute-error pixel
        # count to stderr; the PNG output highlights diffs in red. With
        # both images normalised to the same dimensions the count
        # reflects actual layout drift, not rasteriser rounding.
        if [[ "$(basename "$MAGICK_BIN")" == "magick" ]]; then
            DIFF_PIXELS=$("$MAGICK_BIN" compare -metric AE \
                "$ENGINE_PNG" "$REFERENCE_FOR_COMPARE" "$DIFF_PNG" 2>&1 || true)
        else
            if command -v compare >/dev/null 2>&1; then
                DIFF_PIXELS=$(compare -metric AE \
                    "$ENGINE_PNG" "$REFERENCE_FOR_COMPARE" "$DIFF_PNG" 2>&1 || true)
            fi
        fi
        # Normalise: `magick compare -metric AE` prints something like
        # "1.27504e+06 (0.635724)" — the first whitespace-separated token
        # is the absolute-error pixel count (may be in scientific
        # notation; that's fine for display). On size mismatch it warns
        # to stderr; we tolerate that.
        if [[ -n "$DIFF_PIXELS" ]]; then
            DIFF_PIXELS="$(printf '%s\n' "$DIFF_PIXELS" | tail -1 | awk '{print $1}')"
        fi

        # Issue 157 — also compute SSIM via ImageMagick's `-metric SSIM`.
        # This mirrors the metric the visual_regression Chrome-ref gate
        # uses (image-compare's MSSIMSimple kernel). ImageMagick's SSIM
        # implementation isn't byte-identical to image-compare's
        # (different window sizes / luminance treatment) but the order
        # of magnitude matches and lets a local triage cross-check the
        # CI gate's outcome without compiling the engine.
        #
        # IM's `-metric SSIM` actually reports DSSIM (1 - SSIM) — for
        # identical images it prints `0 (0)`; higher = more divergent.
        # The output shape is `<absolute> (<normalised>)` where the
        # parenthesised value is the per-pixel mean DSSIM. We extract
        # that and convert to SSIM = 1 - DSSIM for human readability,
        # so the printed `SSIM:` line is directly comparable to the
        # Chrome-ref baseline files (`.chrome.baseline.txt`).
        DIFF_SSIM_RAW=""
        if [[ "$(basename "$MAGICK_BIN")" == "magick" ]]; then
            DIFF_SSIM_RAW=$("$MAGICK_BIN" compare -metric SSIM \
                "$ENGINE_PNG" "$REFERENCE_FOR_COMPARE" null: 2>&1 || true)
        else
            if command -v compare >/dev/null 2>&1; then
                DIFF_SSIM_RAW=$(compare -metric SSIM \
                    "$ENGINE_PNG" "$REFERENCE_FOR_COMPARE" null: 2>&1 || true)
            fi
        fi
        # Parse `<absolute> (<normalised>)`. We want the parenthesised
        # value. On stderr noise we take the last line first.
        DIFF_SSIM=""
        if [[ -n "$DIFF_SSIM_RAW" ]]; then
            DIFF_DSSIM_NORM="$(printf '%s\n' "$DIFF_SSIM_RAW" \
                | tail -1 | grep -oE '\([^)]+\)' \
                | tr -d '()' || true)"
            if [[ -n "$DIFF_DSSIM_NORM" ]]; then
                # Convert DSSIM → SSIM: SSIM = 1 - DSSIM. `awk` keeps
                # us portable across macOS and Linux without depending
                # on `bc`.
                DIFF_SSIM="$(awk -v d="$DIFF_DSSIM_NORM" 'BEGIN { printf "%.6f", 1.0 - d }')"
            fi
        fi

        [[ ! -s "$SIDE_BY_SIDE" ]] && SIDE_BY_SIDE=""
        [[ ! -s "$DIFF_PNG" ]] && DIFF_PNG=""
    else
        echo "[5/5] WARN: ImageMagick not available — skipping side-by-side + diff." >&2
        echo "       open the PNGs manually:"
        echo "         engine:    $ENGINE_PNG"
        echo "         reference: $REFERENCE_PNG"
    fi
else
    echo "[5/5] reference PNG absent — skipping side-by-side + diff."
fi

# ----- summary -------------------------------------------------------------

echo
echo "================================================================"
echo "Fixture:       $NAME"
echo "Engine PDF:    $ENGINE_PDF"
echo "Engine PNG:    $ENGINE_PNG"
if [[ -n "$REFERENCE_PNG" ]]; then
    echo "Reference PDF: $REFERENCE_PDF  (rendered by $REFERENCE_USED)"
    echo "Reference PNG: $REFERENCE_PNG"
else
    if [[ "$HINT" == "none" ]]; then
        echo "Reference:     skipped (reference-renderer: none)"
    else
        echo "Reference:     UNAVAILABLE (requested: $HINT)"
    fi
fi
if [[ -n "$SIDE_BY_SIDE" ]]; then
    echo "Side-by-side:  $SIDE_BY_SIDE"
fi
if [[ -n "$DIFF_PNG" ]]; then
    if [[ -n "$DIFF_PIXELS" ]]; then
        echo "Diff:          $DIFF_PNG  ($DIFF_PIXELS different pixels)"
    else
        echo "Diff:          $DIFF_PNG"
    fi
fi
# Issue 157 — SSIM score alongside the AE pixel count. This mirrors
# the metric the visual_regression Chrome-ref gate uses (image-compare
# MSSIMSimple). >= 0.95 ≡ "essentially the same"; < 0.90 ≡ "real
# divergence". Only printed when ImageMagick produced a value (the
# comparator is gated on the same prerequisites as the AE diff above).
if [[ -n "${DIFF_SSIM:-}" ]]; then
    echo "SSIM:          $DIFF_SSIM"
fi
echo "Standalone:    $STANDALONE"
echo "================================================================"

# ----- open in finder / preview -------------------------------------------

# Opt-in only: pass --open or set OPEN=1 to launch the preview. Default is
# quiet (path is printed above; open it manually). Avoids batch-audit
# scripts flooding the desktop with N Preview windows.
OPEN_TARGET="${SIDE_BY_SIDE:-$ENGINE_PNG}"
if [[ "${OPEN:-}" == "1" || "${OPEN_AFTER:-}" == "1" || "$OPEN_FLAG" == "1" ]]; then
    if command -v open >/dev/null 2>&1; then
        open "$OPEN_TARGET" || true
    elif command -v xdg-open >/dev/null 2>&1; then
        xdg-open "$OPEN_TARGET" >/dev/null 2>&1 || true
    fi
fi
