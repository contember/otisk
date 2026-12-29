# Poster

A wall-mount A2 (420 mm × 594 mm) poster with 5 mm bleed and crop
marks, a single oversized 96 pt headline, a geometric CSS-art panel,
and two press-coloured bands top and bottom. The canonical
graphic-design end of the gallery — minimal copy, maximum visual
weight.

## What it demonstrates

- `@page { size: A2; }` — the largest paper size in the example
  gallery (4× the A4 surface area).
- `@page { bleed: 5mm; marks: crop cross; }` — wider bleed than A4
  print work; TrimBox + crop ticks emitted.
- `cmyk()` colour syntax (Issue 71) for press-bound accent values
  (registration-blue band, plate-red band, headline).
- Large 96 pt headline — stress-tests font hinting + glyph caching
  at a size most documents never reach.
- Geometric CSS art via stacked absolutely-positioned divs (no
  external image asset — the poster is fully self-contained).
- Flexbox vertical column layout for the four poster bands.
- Cream background extending into the bleed area so the paper
  colour survives the trim guillotine.

## How to render

```sh
cargo example poster
# writes examples/poster/output.pdf

# Or regenerate every example in one shot:
cargo example --all
```

The generic runner lives under
[`crates/otisk/examples/render.rs`](../../crates/otisk/examples/render.rs).
It reads the HTML + CSS from this directory, drives
`otisk::Engine::render`, and writes `output.pdf` in place.

A matching smoke test in
[`crates/otisk/tests/examples.rs`](../../crates/otisk/tests/examples.rs)
re-runs the render in CI and asserts the TrimBox + the A2 MediaBox
landmarks survive into the byte stream.

## Differentiation note

Like `letterhead`, this example exercises the bleed + crop-marks
surface — but at A2 (4× the A4 size) and as a graphic-design poster
rather than office correspondence. One oversized headline, one image
panel, two pressed-coloured bands, no header / footer text apparatus.

## Cross-renderer comparison

`chrome.pdf` ships alongside `output.pdf` as a Chrome `--headless
--print-to-pdf` reference. Regenerate via:

```sh
xtask/regen-example-chrome.sh poster
```

**Trim-only reference.** Chrome's `--print-to-pdf` does **not** support CSS `bleed` or `marks` — it renders a trim-sized page and ignores both the bleed area and the crop/registration marks. So `chrome.pdf` shows only the *trimmed* final result; it cannot represent the 5 mm bleed or the crop marks. Preview those in the engine output, or in a print-aware renderer such as Prince / Acrobat.

**Caveats**: A2 (16.5×23.4 in) is larger than Chrome's default letter print size; Chrome may not honour the declared `@page { size: A2 }` cleanly. The engine emits at the declared size + marks; Chrome's output is best treated as a structural sanity check.

## Cross-references

- Tutorial: [`docs/tutorial.md` §3 — page geometry](../../docs/tutorial.md#3-reading-renderoptions-field-by-field)
- Tutorial: [`docs/tutorial.md` §5 — CMYK + output intent](../../docs/tutorial.md#5-cmyk-output--output-intent)
- API reference: [`docs/api-reference.md`](../../docs/api-reference.md)
- Companion: [`examples/letterhead/`](../letterhead/) — A4 bleed +
  crop-marks surface.
- Companion: [`examples/business-card/`](../business-card/) —
  smallest bleed format at the other end of the spectrum.
