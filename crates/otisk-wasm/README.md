# `otisk-wasm` — WASM bindings for otisk

Thin `wasm-bindgen` wrapper around `otisk::Engine`, so browser (and other
`wasm32-unknown-unknown`) hosts can drive the otisk pipeline.

> **Two shapes ship from this crate (Issue 483, Issue 489).** A default
> build exports `render_pdf` (below), which takes any output intent and
> any conformance target. The **published `@otisk/preview` npm package
> does not**: it is built `--no-default-features --features
> raster-preview,document-pdf` and carries the canvas preview plus
> `render_document_pdf` / `OtiskEngine#renderDocumentPdf`, which always
> render sRGB and always claim PDF/A-2b. So the package makes documents
> (screen, email, archive), never CMYK PDF/X-4 print masters; those come
> from `otisk-server` / the `otisk` CLI. The engine is the same pure-Rust
> code on both targets, so this is a split in what is offered, not in
> output quality. See [Size budget](#size-budget) for what each shape
> costs, and `crates/otisk/tests/issue_483_preview_bundle_surface.rs` for
> the gate.

Both shapes also export the layout report (GH #174): `layout_report(html, css,
ids, margin_mm, assets)` and `OtiskEngine#layoutReport(html, css, ids, assets)`
return, as a JSON string, the same `otisk.layout/1` document `otisk-server`
answers for `format: "layout"`. See `docs/api-reference.md`.

```rust
// Issue 30 baseline + Issue 115 widening: an **optional** 4th argument
// crosses a JS-side `AssetResolver` into the engine. The 3-arg call
// `render_pdf(html, css, margin)` remains byte-identical to the
// Issue 31 parity baseline; passing `null` / `undefined` for the 4th
// arg is equivalent. When present, `assets` must be either a bare
// `function(url): Uint8Array` callable or an object with a synchronous
// `fetch(url): Uint8Array` method — every engine-side `@font-face`,
// `<img>`, `background-image`, `@color-profile` lookup is funneled
// through it.
#[wasm_bindgen]
pub fn render_pdf(
    html: &str,
    css: &str,
    margin_mm: f32, // the @otisk/preview exports take null / undefined too
    assets: Option<JsValue>, // bindgen-side: omittable in JS
) -> Result<Vec<u8>, JsValue>;
```

JS call sites:

```js
// 3-arg legacy form — unchanged, empty resolver.
const pdf = render_pdf(html, css, 10);

// 4-arg widened form — supply a resolver. `null` / `undefined` are
// equivalent to omitting the arg.
const pdf = render_pdf(html, css, 10, {
    fetch(url) { /* return Uint8Array */ }
});
```

The published package's PDF export (Issue 489) has no output-intent or
conformance argument, because it has no choice to offer: it is always sRGB
and always PDF/A-2b.

```js
import init, { render_document_pdf, OtiskEngine } from "@otisk/preview";
await init();

const pdf = render_document_pdf(html, css, 10, { fetch(url) { /* Uint8Array */ } });

// Or through the handle, with registered fonts:
const engine = new OtiskEngine(10);
engine.registerFont("Brand", brandWoff2Bytes);
const pdf2 = engine.renderDocumentPdf(html, css, null);
```

`device-cmyk(...)`, `@color-profile` colours and spot inks in the stylesheet
are converted to sRGB, and the file carries no `/DeviceCMYK` at all
(`tests/issue_489_document_pdf.rs`).

See `src/lib.rs` for the details.

## Build (browser bundle)

```sh
# Full surface — PDF export included. What the demo UI uses.
wasm-pack build crates/otisk-wasm --target web --out-dir ../../examples/web-ui/pkg --release

# Preview + sRGB document PDF: exactly what CI publishes as `@otisk/preview`
# (Issue 483, Issue 489).
wasm-pack build crates/otisk-wasm --target web --out-dir pkg --release \
    -- --no-default-features --features raster-preview,document-pdf
```

`--no-default-features` is what drops `pdf-export`; a plain
`--features raster-preview` is *additive* and leaves the PDF exports in.

This produces `examples/web-ui/pkg/otisk_wasm_bg.wasm` plus the
`otisk_wasm.js` glue module. Serve the demo UI with any static server:

```sh
python3 -m http.server 4173 --bind 127.0.0.1 --directory examples/web-ui
```

The `pkg/` output directory is git-ignored.

## Wasm SIMD is required

Every wasm32 build compiles with `-C target-feature=+simd128`, set for the
target in the repository's `.cargo/config.toml`, so the commands above need
no extra flag. The crate refuses to compile for wasm32 without it.

**Why:** the raster preview's scaled image draw (tiny-skia) runs about 2x
faster with SIMD. Measured in Bun on a 2880 x 2160 photo drawn 900 x 900 at
scale 1.1, with the decoded image already cached (GH #83): ~48 ms per render
without SIMD, ~21 ms with it. Cold decode is unaffected (~140 ms either way),
and the gzipped bundle came out ~50 KB smaller.

**Cost:** the bundle no longer instantiates on engines without wasm SIMD.
The floor is Chrome / Edge 91, Firefox 89, Safari 16.4 (iOS 16.4), Node 16.4,
and any current Bun or Deno.

**If you set `RUSTFLAGS` yourself:** an env `RUSTFLAGS` replaces the config
file's list instead of extending it, so include
`-C target-feature=+simd128` in it (CI's `build-wasm` job does).

## Stack and nesting depth

The engine walks the document recursively, so its stack use grows with
nesting. In wasm that recursion uses two stacks, and running out of either
used to leave the instance broken for every later call (GH #205):

- **The module's own stack**, a fixed region of linear memory: about
  5.3 KiB per nesting level in the release build. The default 1 MiB ran out
  at about 190 nested elements. `build.rs` makes it 4 MiB.
- **The host's native stack**, which holds the call frames and which the
  module cannot size. How deep a render gets depends on the layout. In a
  dedicated Chrome worker:

  | Nested | Overflows at |
  |---|---|
  | `inline-block` | 185 to 192 levels |
  | `inline-table` | 201 to 208 |
  | `grid` | 217 to 224 |
  | blocks | 360 to 380 |

  A page's main thread holds blocks to 600 to 800 levels, and Node's
  default about 570.

  All of these were measured on a build with `wasm-opt -O`. At today's `-O1`
  a level of blocks takes about 11 % more native stack, so blocks overflow
  somewhat earlier than the table says; `inline-block`, which sets the
  limit, takes about 2 % less, and `grid` the same.

So the wasm build admits 128 levels, not native's 1024 (`MAX_DOM_DEPTH` in
`crates/otisk/src/pipeline.rs`), about 1.45 times under the inline-block
figure. Print templates seen in practice nest about 20. A deeper document gets the
engine's `ResourceLimit` error before any recursive pass runs, and the
instance stays usable. `crates/otisk/tests/wasm_long_lived_instance.rs`
renders at the limit and checks the refusals on one instance. (Nested
`grid`s are also exponentially slow well below the limit, and here no time
limit stops them: `max_render_seconds` needs a clock, which this target does
not have.)

CSS has its own limit, the same as native: 64 levels of nested parentheses
(`:is()`, `calc()`) or of nested at-rule blocks (`MAX_CSS_NESTING` in
`crates/otisk-style/src/css/nesting.rs`). A stylesheet or `style` attribute
past it gets the `ResourceLimit` error before it is parsed. So does a
selector with more than 256 combinators, before it is matched
(`MAX_SELECTOR_COMBINATORS`, same file).

An SVG may nest 64 levels, native too (`MAX_NESTING` in
`crates/usvg/src/parser/limits.rs`): elements, plus what they refer to through
`use`, masks, clip paths, patterns, markers and filters, plus SVG images
inside. One that nests deeper, refers to itself in a loop the SVG library
does not break, or takes more work than a million plain elements (`MAX_WORK`,
where what is used again counts again), is left out of the page with the
warning `W0020`.

**After a stack overflow the instance is not safe to keep.** A
`WebAssembly.RuntimeError` breaks it at once. A `RangeError` ("Maximum call
stack size exceeded") from a render leaves the module's stack pointer where
the render had pushed it, so the instance works for a call or two and then
traps. Treat both the same: create the instance again.

The stack size is a link argument in `build.rs` rather than a flag in
`.cargo/config.toml`, because an env `RUSTFLAGS` replaces that file's flags.

## Build (raw `.wasm`, no JS glue)

For CI gate parity with the issue spec — no `wasm-pack` required:

```sh
cargo build -p otisk-wasm --target wasm32-unknown-unknown --locked --release
```

Artefact at `target/wasm32-unknown-unknown/release/otisk_wasm.wasm`.

## Size budget

**< 5 MB compressed** (target; < 10 MB acceptable).
gzip is the number that matters — it's what npm reports and what CDNs serve
by default; brotli sits well under it but can't be relied on to be negotiated.

The shipped artefact is the `@otisk/preview` bundle: `wasm-pack build --release
-- --no-default-features --features raster-preview` (the `tiny-skia` raster
backend + the `usvg`/`resvg`/`fontdb` SVG stack, without the PDF emitter).
Measured 2026-08-21 on `wasm-pack` 0.13 / stable, `gzip -9` and `brotli -q 11`:

| build | raw | **gzip** | brotli |
|---|---|---|---|
| default features (`bindgen` + `pdf-export`) | 9.50 MB | 4.64 MB | 2.99 MB |
| default + `raster-preview` (what was published before Issue 483) | 9.53 MB | 4.66 MB | 3.01 MB |
| `--no-default-features --features raster-preview` (pre-GH-#33) | 7.36 MB | 3.44 MB | 2.70 MB |
| `--no-default-features --features raster-preview` (with WebP, pre-GH-#62) | 7.42 MB | 3.46 MB | 2.70 MB |
| `--no-default-features --features raster-preview` (with WOFF2, pre-Issue-489) | 7.69 MB | 3.57 MB | 2.79 MB |
| `--no-default-features --features raster-preview,document-pdf` (**published**, Issue 489) | 9.94 MB | **4.85 MB** ⚠️ | 3.16 MB |
| the same, after GH #174's layout report (2026-11-12) | 10.10 MB | 4.92 MB ⚠️ | 3.20 MB |
| the same, with FOGRA39 embedded once (2026-11-13) | 9.04 MB | 4.13 MB | 3.20 MB |
| the same, before the `wasm-opt` settings below (2026-12-29) | 9.20 MB | 4.20 MB | 3.25 MB |
| the same, with them and one XML parser (2026-12-29) | 9.52 MB | **4.07 MB** | 3.13 MB |

**Where the 4.07 MB goes** (each item compressed with `gzip -9` on its own;
the first row is the module with all of them cut out):

| part | gzip | read when |
|---|---|---|
| program and its tables | 2.42 MB | always (the PDF emitter is 0.39 MB of it) |
| Coated FOGRA39 profile | 0.78 MB | a PDF embeds a CMYK JPEG that carries no profile of its own, also inside an SVG |
| Noto Sans Regular, Bold | 0.46 MB | text falls back to the bundled face |
| Noto Sans Arabic, Hebrew | 0.11 MB | the same, for those scripts |
| Noto Sans Variable | 0.07 MB | `font-family: "Noto Sans Variable"` |
| hyphenation (de, en-US, en-GB, cs, fr) | 0.23 MB | `hyphens: auto` in that language |

The colour conversion itself never reads FOGRA39's tables: CMYK and RGB are
converted by formula, and the document PDF's output intent is sRGB.

**`@otisk/preview/slim` downloads only the parts a document reads.** It is
the same build plus the `external-data` feature, which leaves every row above
but the first out of the module; the package carries them as files, and the
host supplies the ones a render names (`otisk_asset::data` has the rules,
`npm/README.md` the JS side, `npm/assemble-slim.sh` the packaging). Measured
2026-12-29 on the examples in `examples/`, module and data files compressed
one by one, both builds from the same commit:

| document | full, gzip / brotli | slim with its files, gzip / brotli |
|---|---|---|
| any, before its files | 4 073 383 / 3 134 965 B | 2 423 141 / 1 737 643 B |
| `invoice` (Regular, Bold) | the same | 2 886 471 / 2 100 143 B |
| `czech-book` (Czech hyphenation) | the same | 2 452 241 / 1 764 845 B |
| `book` (US English hyphenation) | the same | 2 455 485 / 1 766 870 B |

Each of them takes one extra round. The attempt that finds out what is
missing stops after layout; in Node 26 it takes 10 ms on the invoice and 76 to
80 ms on the two books, once per instance, and renders are as fast as the full
module's from then on. The files add 9.61 MB to the unpacked package.
`crates/otisk/tests/wasm_slim.rs` compares the two builds' PDFs and pixels
over the visual fixtures and the examples.

**Issue 489 puts the PDF emitter back, and it is close to the budget.**
Measured 2026-10-24 on `wasm-pack` 0.15, `gzip -9` / `brotli -q 11`, both
builds from the same commit: preview-only is 7 794 087 B raw / 3 648 212 B
gzip / 2 856 484 B brotli, and preview + `document-pdf` is 9 940 053 B /
**4 850 905 B** / 3 159 239 B. The document export costs **+1.20 MB gzip
(+33 %)**, which is Issue 483's 1.22 MB coming back, and leaves the bundle at
**97 % of the 5 MB target** (still well inside the 10 MB "acceptable"). Every
page that loads the preview pays it, including pages that never export. If
that becomes the problem, the fix is a second artefact that loads the PDF
emitter on demand, not dropping the export.

**Most of Issue 489's cost was a second copy of FOGRA39, now gone.**
`otisk-pdf` and `otisk-color` each embedded the 1 MiB Coated FOGRA39
profile, so every build carried it twice; gzip's 32 KB window cannot share
the copies, brotli's can (which is why brotli did not move). `otisk-pdf`
now reads `otisk-color`'s at run time. Measured 2026-11-13 on `wasm-pack`
0.15, the published shape from `main` (ce249e51) and with the fix:
10 101 652 B raw / 4 920 711 B gzip / 3 200 379 B brotli before, **9 037 769
B / 4 126 341 B** / 3 200 819 B after: **-794 KB gzip (-16 %)**, 83 % of the
5 MB target. The PDF bytes are unchanged, and so is speed.

`opt-level = "z"` would take a further 261 KB off (3.86 MB gzip, 3.05 MB
brotli), but on the gallery examples in Node 24 it makes the preview about
1.5 times slower (layout, page raster and PDF export alike, 1.3 to 2 times
per example), so the bundle stays on "s".

**GH #174 adds the layout report, and it is cheap.** Measured 2026-11-12 on
`wasm-pack` 0.15, `gzip -9` / `brotli -q 11`, the published shape built from
`main` (d546210c) and from the same commit plus `layout_report`: 10 048 887 B
raw / 4 897 592 B gzip / 3 185 766 B brotli without it, 10 096 720 B /
**4 919 253 B** / 3 199 415 B with it. The export costs **+21 KB gzip
(+0.4 %)**: it reuses the layout the preview already carries and writes its
JSON by hand. That left the bundle at 98 % of the 5 MB target (`main` itself
had grown 47 KB gzip since the Issue 489 measurement); the FOGRA39 fix
above brought it to 83 %.

The WOFF2 row was measured 2026-09-10 on `wasm-pack`
0.15 / rustc 1.98.1, with the same flags and the same `gzip -9` /
`brotli -q 11`. Its base was re-measured on that toolchain too (see the
WOFF2 table below), so the delta it reports is like-for-like even though
the rows above it were taken on `wasm-pack` 0.13.

Two things that table says and the previous one could not:

- **The raster backend is nearly free** — 20 KB gzip on top of the default
  build. `tiny-skia` reuses the geometry the layout already computed.
- **The PDF emitter is not** — dropping it takes 2.18 MB raw / **1.22 MB
  gzip** (−26 %) out of the published bundle, which moves `@otisk/preview`
  from 4.66 MB to 3.44 MB against the §4.2 budget. Issue 483 was a
  correctness decision, not a size one, but the size followed it.

**WOFF2 is the biggest single feature cost so far** (GH #62) — the last
row above. Three builds on this recipe, all measured 2026-09-10 on
`wasm-pack` 0.15 / rustc 1.98.1, so the deltas are like-for-like:

| commit | what is in it | gzip | Δ vs base |
|---|---|---|---|
| `eba810a4` | before the decoder | 3 476 780 B | — |
| `4f25c9b4` | decoder present, `to_sfnt` still refuses `wOF2` | 3 477 047 B | +267 B |
| `36965291` | `to_sfnt` + `FontFace::validate` routed at the decoder | 3 573 147 B | **+96 367 B / +94.1 KB** |
| this branch | + the hardening of the adversarial review | 3 576 570 B | +99 790 B / +97.5 KB |

The middle row is the point of the split: an unreachable decoder is dead
code the linker drops, so the format work cost nothing until a door
called it. Wiring the doors is what pays for brotli plus the `glyf` /
`loca` / `hmtx` reconstruction — GH #29 measured **+79 KB** for
`brotli-decompressor` alone, so the reconstruction itself is ~15 KB on
top.

The decoder-side estimate written here before the wiring landed was
**+94.7 KB**; the measured number was **+94.1 KB**, 606 B under it. The
last row is the review hardening — a tighter decompression ceiling and a
`Cow` over the table slices, a `checked_add` on `loca` offsets, a bound
on the `checkSumAdjustment` write, a layout window for a transformed
`glyf`'s declared length, and four refusals for undefined containers —
which costs **+3 423 B gzip (+0.10 %)**, raw 7 690 650 B, brotli
2 786 586 B. The bundle sits at **72 % of the 5 MB
budget** — as GH #29 said when it refused WOFF2 on outline-fidelity
grounds, size was never the decider.

**PDF-as-image costs +27 KB gzip** (GH #79). Reading a source PDF for
`<img src="logo.pdf">` has to happen on **both** backends, not just the
print one: `<img>` sizing, `object-fit` and the aspect ratio are computed
in layout, so a PDF the print path can size and the preview path cannot
is a layout divergence (Issue 297). Measured 2026-09-13 on `wasm-pack`
0.15 / rustc 1.98.1, same recipe, one build immediately before the change
and one immediately after:

| build | raw | gzip | brotli |
|---|---|---|---|
| before `otisk-pdfsrc` | 7 749 614 B | 3 598 096 B | 2 802 748 B |
| with `otisk-pdfsrc` | 7 816 322 B | **3 625 847 B** | 2 822 740 B |
| Δ | +66 708 B (+0.86 %) | **+27 751 B (+0.77 %)** | +19 992 B (+0.71 %) |

That leaves the bundle at **72.5 %** of the 5 MB
budget, up from 72.0 %.

The number is small because the reader is small, and the reader is small
because it is **not `lopdf`**. `lopdf` (0.36 at the time) was already a workspace
dependency (behind `compressed-objstm`), and reaching for it was the
obvious move — but it does not build for this target at all:

```console
$ cargo build -p otisk-pdf --features compressed-objstm \
      --target wasm32-unknown-unknown
error: The wasm32-unknown-unknown targets are not supported by default;
       you may need to enable the "wasm_js" configuration flag.
  --> getrandom-0.3.4/src/backends.rs:194:17
```

`lopdf` → `rand 0.9` → `getrandom 0.3`, which hard-errors without a JS
backend cfg. Enabling that backend would put `js-sys`-shaped randomness
into a renderer whose contract is hermetic determinism, and it would
land on the `cargo build --workspace --exclude otisk-server --target
wasm32-unknown-unknown` gate that runs on every commit. So the reader is
`otisk-pdfsrc`: `thiserror` plus `miniz_oxide` (already linked for the
image tier's ICC recovery), and nothing else. The 27 KB is the parser
itself.

(GH #81 later moved the workspace to `lopdf 0.42`, which does build for
this target once the final artifact picks a `getrandom` backend; this
crate picks `wasm_js` under `bindgen`. The reader stays: lopdf would
still be a whole PDF editor in the preview bundle.)

**WebP costs almost nothing** (GH #33). Enabling the `image` crate's `webp`
codec in `otisk-image` moved the published bundle by **+68 314 B raw /
+12 795 B gzip (+0.37 %) / +863 B brotli** — 3 444 838 → 3 457 633 B gzip,
measured on 2026-09-09 with the same recipe, one build immediately before
the change and one immediately after.

The reason it is that cheap is that the decoder was **already in the
bundle**: `resvg` (pulled by `otisk-page`'s `raster-preview` feature, for
the SVG preview path) depends on `image-webp` directly, so a nested SVG
`<image href="*.webp">` already decoded while a top-level HTML `<img>` did
not. Cargo unifies to one copy of `image-webp`, so what the `webp` feature
adds is the `image` crate's thin `ImageDecoder` shim over it, not a codec.
At the time it was measured the bundle sat at **69 % of the §4.2 5 MB
budget**, unchanged to the percentage point; the WOFF2 row above moved
that to 71 %.

**`wasm-opt` runs at `-O1` and leaves the data whole**, because the stronger
levels shrink the file and grow the download: they rewrite the code into a
shape that compresses worse, and `memory-packing` cuts the embedded fonts and
profiles into segments at runs of zeros. Measured 2026-12-29 on one compiler
output, binaryen 117 (the version `wasm-pack` 0.15 downloads):

| `wasm-opt` | raw | gzip | brotli |
|---|---|---|---|
| `-O` | 9 203 406 B | 4 196 696 B | 3 254 798 B |
| `-Oz`, no `memory-packing` | 9 094 880 B | 4 175 942 B | 3 240 732 B |
| `-O3`, no `memory-packing` | 9 320 025 B | 4 178 767 B | 3 236 094 B |
| none | 9 861 855 B | 4 113 793 B | 3 149 581 B |
| `-O1`, no `memory-packing` (**used**) | 9 558 017 B | **4 081 716 B** | **3 139 187 B** |

All five give the same PDFs and pixels. Warm renders are within 3 % of each
other. The first render of a fresh instance is about a fifth faster at `-O1`
than at `-O` (Node 26). A render of plain nested blocks takes about 11 % more
native stack; `inline-block`, the layout that sets the depth limit, takes 2 %
less.

The larger lever is the workspace `[profile.release]` (root `Cargo.toml`):
`opt-level = "s"`, `lto = true`, `codegen-units = 1`, `strip = true`. Without it
(cargo defaults: no LTO, `codegen-units = 16`, symbols retained) the
raster-preview bundle is ~5.09 MB gzip, over budget. The native `otisk` binary opts out of these size
settings via its own `otisk-release` profile (see the profile rationale in the
root `Cargo.toml`), so shrinking the bundle never costs native throughput.

## Host-target build

The crate is also exposed as an `rlib` so `cargo build -p otisk-wasm`
on the host triple works (useful for `cargo doc`, future host-side
integration tests, and IDE indexing). The `cdylib` artefact only matters
for the `wasm32-unknown-unknown` target.

## `parity_export` feature (Issue 31)

The crate ships a second WASM entry point — a raw C-ABI
`render_pdf_raw` — gated behind the `parity_export` feature. The Phase 2
parity harness (`crates/otisk/tests/wasm_parity.rs`) builds the artefact
with `--no-default-features --features parity_export` and drives it
through `wasmtime` without the `wasm-bindgen` JS glue. This surface is
**internal** — the wire format is not a stability contract, and browser
hosts should always use the default `render_pdf`.

```sh
cargo build -p otisk-wasm --target wasm32-unknown-unknown \
    --no-default-features --features parity_export --release
```
