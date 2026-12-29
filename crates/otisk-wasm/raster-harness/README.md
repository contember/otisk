# `otisk-wasm/raster-harness` — Issue 297 raster preview demo

A tiny, framework-free, zero-build browser harness that loads the
`otisk-wasm` bundle's `render_page_rgba` export, rasterises one page of
an example to RGBA, draws it on a `<canvas>` via `ImageData`, and reports
**cold** + **warm** wall-clock ms/page.

It mirrors the Issue 139 `perf-harness/` pattern: an `index.html`, an
ES-module `harness.js`, a fixture manifest, and per-fixture HTML / CSS /
asset payloads. No bundler, no toolchain beyond `wasm-pack`.

## Setup

### 1. Build the wasm-pack bundle (with the preview feature)

The harness expects a `--target web` build at `./pkg/`, built with the
`raster-preview` feature on:

```sh
# From the repo root.
wasm-pack build crates/otisk-wasm \
    --target web \
    --out-dir raster-harness/pkg \
    --release \
    -- --features raster-preview
```

(`pkg/` is git-ignored. Re-run after any `engine` / `otisk-wasm`
source change.)

### 2. Populate the fixture corpus

`fixtures/manifest.json` references the `paper` example by relative path.
Copy the example's HTML / CSS / font assets into `fixtures/paper/`:

```sh
# From this directory (crates/otisk-wasm/raster-harness/).
mkdir -p fixtures/paper/assets
cp ../../../examples/paper/paper.html fixtures/paper/paper.html
cp ../../../examples/paper/paper.css  fixtures/paper/paper.css
cp ../../../examples/paper/assets/*.ttf fixtures/paper/assets/
```

(`fixtures/paper/` is git-ignored — only the manifest is committed.)

### 3. Serve + open

```sh
python3 -m http.server 8080   # or any static server
# open http://localhost:8080/
```

Pick the example + a DPI (96 is screen-typical), set the warm-iteration
count, and click **Render + time**. The page reports:

- **cold** — the first render's wall-clock, including the one-time wasm
  module + font warm-up;
- **warm median / min / max** — the median (and range) of N repeated
  renders, i.e. steady-state ms/page.

The rendered page is drawn on the canvas (checkerboard backing shows
through any transparent pixels).

## Notes

- `render_page_rgba(html, css, margin_mm, assets, output_intent,
  page_index, scale)` returns `{ width, height, rgba, diagnostics }`;
  `scale = dpi / 72`. `page_count(html, css, margin_mm, assets,
  output_intent)` reports the page count for navigation.
- `diagnostics` (GH #35) is what the render dropped — each entry a
  `{ code, severity, message, line, column }`, with `code` the stable
  `W0011` / `W0004` slug. The documented degradations below announce
  themselves there rather than only by eye.
- The preview is a CMYK→sRGB software proof: it reuses the engine's
  sRGB rasteriser-preview colour, so colours match a print proof, not
  the exact press output.
- Documented degradations (foundation slice): SVG `<img>` paints
  nothing; CSS `transform` / `opacity` / blend envelopes paint at
  identity; polygon clips approximate to their bounding box. See
  `docs/raster-preview.md`.
