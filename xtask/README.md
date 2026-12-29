# xtask — otisk maintainer scripts

Shell helpers that live outside the workspace's `cargo` build graph.
Run them from the repo root.

## `compare-fixture.sh` — visual diff harness

A human-driven visual diff harness for the otisk PDF renderer. It
renders one visual-regression fixture via the engine **and** via a
canonical reference renderer (Chrome headless or WeasyPrint), then
hands you a side-by-side PNG + per-pixel diff so you can spot layout
bugs the pHash visual_regression test misses.

### Why this exists

The pHash-based `visual_regression` test catches *some* visual
breakage but missed several real bugs (column overlap, text
truncation, vertical-table overlap) because its `UPDATE_GOLDEN=1`
regen captured the broken output as the new baseline. This harness
treats Chrome (or WeasyPrint for paged-media features) as the
ground-truth renderer and lets a human compare.

### Usage

```
xtask/compare-fixture.sh <fixture-name>
```

The fixture name is the base name (no extension) of an `.html` + `.css`
pair under `crates/otisk/tests/fixtures/visual/`. The special name
`hello` resolves to `crates/otisk/tests/fixtures/hello.{html,css}`.

Examples:

```
xtask/compare-fixture.sh hello
xtask/compare-fixture.sh float_right_in_column
xtask/compare-fixture.sh writing_mode_nested_vertical_table
```

The script:

1. Detects available tools (Chrome, WeasyPrint, pdftoppm, ImageMagick)
   and prints a one-line summary.
2. Reads an optional `<!-- reference-renderer: chrome|weasyprint|none -->`
   hint from the fixture's HTML. Defaults to `chrome`.
3. Builds a standalone HTML file that inlines the fixture's CSS, pins
   `@font-face` to the engine's bundled Noto Sans
   (`crates/otisk/assets/font.ttf`), and sets `@page { size: A4; margin:
   25mm; }` so the reference renderer matches the engine's page
   geometry.
4. Renders the fixture via `otisk render` (the in-workspace CLI binary).
5. Renders the standalone HTML via Chrome `--headless --print-to-pdf`
   or `weasyprint`, as the hint requests. If the reference renderer
   isn't installed, the script warns and continues with just the
   engine output.
6. Rasterises both PDFs to PNG at 144 DPI (matching the engine's
   `visual_regression` raster setup) via `pdftoppm`, falling back to
   `magick convert`.
7. Composes a side-by-side PNG with `magick montage` and a per-pixel
   diff via `magick compare -metric AE`.
8. Opens the side-by-side image in the system viewer.

### Output

Everything lands under `target/compare/<fixture-name>/`:

| File              | What                                                       |
|-------------------|------------------------------------------------------------|
| `standalone.html` | The wrapped fixture HTML — open this directly in a browser to eyeball without invoking print preview. |
| `engine.pdf`      | The engine's PDF output via `otisk render`.                  |
| `engine-1.png`    | First page of `engine.pdf` rasterised at 144 DPI.          |
| `reference.pdf`   | The reference renderer's PDF (absent if renderer not installed or hint = `none`). |
| `reference-1.png` | First page of `reference.pdf` rasterised at 144 DPI.       |
| `side-by-side.png`| Two-panel composite: engine on the left, reference on the right, with labels. |
| `diff.png`        | Per-pixel diff — pixels that differ between engine and reference are highlighted in red. |

The summary block at the end of the run prints the absolute path of
each output file plus the absolute-error pixel count from `magick
compare -metric AE`.

### Reference-renderer hint

Add a comment anywhere in the fixture's `<head>` (typically at the top)
to choose the reference renderer:

```html
<!-- reference-renderer: chrome -->     <!-- default -->
<!-- reference-renderer: weasyprint --> <!-- for paged-media features (footnotes, endnotes, etc.) -->
<!-- reference-renderer: none -->       <!-- engine-specific (CMYK, PDF/X-4 structure) — skip reference render -->
```

If no tag is present, the harness defaults to Chrome.

### Required / optional tools

- **`otisk`** binary — built on demand from the workspace via `cargo
  build --release --bin otisk --locked`. Required.
- **Chrome** or **Chromium** — searched at
  `/Applications/Google Chrome.app/...`, `/Applications/Chromium.app/...`,
  and `google-chrome` / `chromium` / `chromium-browser` on PATH. Override
  with `CHROME_BIN=…`. Optional — degrades gracefully.
- **WeasyPrint** — `brew install weasyprint`. Optional.
- **`pdftoppm`** (Poppler) — `brew install poppler`. Preferred
  rasteriser.
- **ImageMagick `magick`** — `brew install imagemagick`. Used for the
  side-by-side composite + per-pixel diff. Without it the harness
  still produces both PNGs and prints their paths.

### Idempotency

Re-running the harness on the same fixture wipes the previous run's
outputs and produces a fresh comparison — safe to invoke repeatedly
while iterating on a fix.

### What this harness will **not** do

- Touch the engine source tree or fixture goldens.
- Re-write any committed `.chrome.pdf` / `.weasy.pdf` reference
  baselines (see `regen-chrome-refs.sh` and `regen-weasy-refs.sh` for
  that).
- Replace the pHash `visual_regression` test — it's complementary,
  meant for human eyeballs catching layout breakage.

## CI integration — `chrome-reference` blocking gate (Issue 156)

The Chrome-reference comparator is **blocking** in CI. Two jobs in
`.github/workflows/ci.yml` consume it:

| Job                | What it gates                                       |
|--------------------|-----------------------------------------------------|
| `visual`           | Engine-vs-engine PNG + Chrome-ref + WeasyPrint, combined. |
| `chrome-reference` | Same `visual_regression` test, isolated so the Chrome-ref failure path is one click in the GitHub Actions UI and the `target/chrome-diffs/` artefact tree uploads on failure. |

### How the gate works

Each fixture listed in
`crates/otisk/tests/visual_regression.rs::CHROME_REF_FIXTURES` has
two committed artefacts under `crates/otisk/tests/fixtures/visual/`:

| File                          | What                                                          |
|-------------------------------|---------------------------------------------------------------|
| `<name>.chrome.pdf`           | The Chrome-rendered reference PDF (regenerated by `regen-chrome-refs.sh`). |
| `<name>.chrome.baseline.txt`  | A single integer — the pHash hamming distance against the reference at the time the baseline was recorded. |

At test time, the comparator (`run_chrome_ref_one` in
`crates/otisk/tests/visual_regression.rs`) rasterises the engine's
PDF + the committed `.chrome.pdf` at 144 DPI via `pdfium`, computes
the pHash hamming distance between page 1 of each, and asserts:

```
current_dist <= baseline + CHROME_REF_BASELINE_TOLERANCE  (= baseline + 5)
```

A failure dumps side-by-side PNGs to
`crates/otisk/target/chrome-diffs/<name>.{engine,chrome}.chrome-diff.png`,
which the `chrome-reference` job uploads as a PR artifact.

### When to regenerate baselines

Three cases:

1. **Engine output legitimately changed and the diff is intentional**
   (e.g. a bug fix narrowed the gap to Chrome). Run from the repo root:

   ```
   UPDATE_CHROME_BASELINE=1 \
     [LD_|DYLD_]LIBRARY_PATH=/path/to/pdfium/lib \
     cargo test -p otisk --features visual_regression \
       --test visual_regression
   ```

   `UPDATE_CHROME_BASELINE=1` writes the **current** hamming distance
   into each fixture's `.chrome.baseline.txt` and skips the regression
   assertion. `git diff` the baseline files and commit the deltas
   alongside whatever engine change moved them.

2. **A new fixture was added to `CHROME_REF_FIXTURES`.** Same flow as
   above — the baseline file is created on the first
   `UPDATE_CHROME_BASELINE=1` run.

3. **Chrome itself changed** (CI image rotation bumped Chrome, the
   maintainer ran `xtask/regen-chrome-refs.sh` after upgrading
   Chrome locally, etc.). Regen the references first
   (`xtask/regen-chrome-refs.sh`), then regen the baselines as above.

### Expected per-fixture diff floor

Per-fixture pHash distances sit in the 0–25 bit range for the seed
corpus (`flexbox_row`, `table_basic`, `hello`, `multi_column`,
`mixed_content`) with the larger end occupied by fixtures whose
fonts Chrome substitutes against (`bidi_mixed` for Arabic). The
absolute ceiling for any baseline is `BASELINE_CEILING = 30`; a
baseline above that means the fixture is mis-calibrated (the
engine has a latent bug or the fixture is a poor Chrome-ref target
and should be dropped from `CHROME_REF_FIXTURES`).

`CHROME_REF_BASELINE_TOLERANCE = 5` matches the cross-host
anti-aliasing noise floor observed during the Phase 2 FU5 audit;
real regressions shift hamming by ≥ 10 bits on every affected
fixture, so a 5-bit buffer admits noise but flags drift.

### Local triage flow when CI fires

1. Download the `chrome-reference-diffs` artifact from the failing
   GitHub Actions run; it contains the side-by-side PNGs for every
   fixture that diverged.
2. Open the artefact PNGs (`<name>.engine.chrome-diff.png` vs
   `<name>.chrome.chrome-diff.png`) and eyeball the divergence.
3. If the divergence is a real regression, fix the engine code; the
   gate will pass on the next push.
4. If the divergence is an intentional visual change (a deliberate
   improvement bringing the engine closer to Chrome, or a feature
   change that breaks the baseline by design), regenerate the
   baseline locally via `UPDATE_CHROME_BASELINE=1` (see above), then
   run `xtask/compare-fixture.sh <name>` to confirm the new render
   matches Chrome visually before committing.

## Other xtask scripts

- `regen-chrome-refs.sh` — refresh the committed `.chrome.pdf`
  reference PDFs consumed by the external-reference visual
  regression comparator.
- `regen-weasy-refs.sh` — same for WeasyPrint references.
- `visual-regen.sh` — refresh the pHash golden PNGs.
- `verapdf.sh` — wrap a veraPDF conformance check against the PDF/X-4
  bundle.

## Pre-commit hook: `xtask/git-hooks/pre-commit`

Phase 6 surfaced a structural failure mode of the autonomous loop:
`UPDATE_GOLDEN=1` regenerates a fixture's golden PNG against whatever
the engine currently produces. If the engine produces broken output,
the regen captures broken output as the expected baseline; the pHash
`visual_regression` test then matches the broken golden against the
broken render and reports green. Four such bugs (Issues 128 / 129 /
131 / 136) shipped against green gates and were only caught by manual
PNG inspection AFTER Phase 6 closed.

The pre-commit hook at `xtask/git-hooks/pre-commit` is the structural
defence: any commit that stages a `*.golden.png` is **blocked** until
the developer has run `compare-fixture.sh <name>` for the affected
fixture, visually verified the render against the Chrome / WeasyPrint
reference, and re-run the commit with `GOLDEN_APPROVED=1` in the
environment.

### How to enable (one-time per clone)

```
git config core.hooksPath xtask/git-hooks
```

This is opt-in per clone — the hook is committed in-tree but not
auto-installed. The opt-in keeps the hook off CI / other tools that
expect `.git/hooks/pre-commit` to be unmodified, while making it
trivial for human contributors to enable.

### How to commit a regenerated golden after the hook is enabled

```
./xtask/compare-fixture.sh <fixture-name>
open target/compare/<fixture-name>/side-by-side.png
# Visually verify the engine's render (LEFT) matches the reference (RIGHT).
GOLDEN_APPROVED=1 git commit -m "..."
```

### Escape hatch

`git commit --no-verify` skips the hook. Per project policy, this is
banned except for explicit user-authorised exceptions — if you find
yourself using `--no-verify` to ship a broken golden, that's exactly
the kind of regression this hook exists to catch.
