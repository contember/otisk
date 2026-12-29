# Business card

A double-sided 3.5 in × 2 in business card (front: name + role + brand;
back: contact details) with 3 mm bleed and crop marks — the canonical
small-format print-ready deliverable.

## What it demonstrates

- `@page { size: 3.5in 2in; }` — non-A4 custom page size in inches
  (smallest page in the example gallery).
- `@page { bleed: 3mm; marks: crop cross; }` — print-shop bleed +
  crop ticks; TrimBox vs. MediaBox emitted in the page dict.
- `break-before: page` — two-sided layout via two distinct pages
  (front + back).
- Solid-fill background extending into the bleed area so the navy
  colour survives the trim guillotine on the front.
- Mixed weight typography via the bundled Noto Sans Regular + Bold.
- `text-transform: uppercase` + `letter-spacing` on the brand mark
  and contact-row labels.

## How to render

```sh
cargo example business-card
# writes examples/business-card/output.pdf

# Or regenerate every example in one shot:
cargo example --all
```

The generic runner lives under
[`crates/otisk/examples/render.rs`](../../crates/otisk/examples/render.rs).
It reads the HTML + CSS from this directory, drives
`otisk::Engine::render`, and writes `output.pdf` in place.

A matching smoke test in
[`crates/otisk/tests/examples.rs`](../../crates/otisk/tests/examples.rs)
re-runs the render in CI and asserts the small page size + TrimBox
landmarks survive into the byte stream.

## Differentiation note

Like `letterhead`, this example exercises the bleed + crop-marks
surface — but at the smallest practical page size (3.5 in × 2 in
versus A4) and with a two-page front/back structure rather than
full-page correspondence.

## Cross-renderer comparison

`chrome.pdf` ships alongside `output.pdf` as a Chrome `--headless
--print-to-pdf` reference. Regenerate via:

```sh
xtask/regen-example-chrome.sh business-card
```

**Trim-only reference.** Chrome's `--print-to-pdf` does **not** support CSS `bleed` or `marks` — it renders a trim-sized page and ignores both the bleed area and the crop/registration marks. So `chrome.pdf` shows only the *trimmed* final result; it cannot represent the bleed or the printer's marks (the full-bleed navy front extends past the trim only in `output.pdf`). Preview the bleed + marks in the engine output, or in a print-aware renderer such as Prince / Acrobat.

**Caveats**: Chrome's `--print-to-pdf` doesn't always honour `@page { size: 3.5in 2in }` cleanly across multi-page documents. The engine emits 2 pages (front + back at the declared size); Chrome may collapse to Letter or drift on per-page size.

## Cross-references

- Tutorial: [`docs/tutorial.md` §3 — page geometry](../../docs/tutorial.md#3-reading-renderoptions-field-by-field)
- Tutorial: [`docs/tutorial.md` §8 — multi-page + @page rules](../../docs/tutorial.md#8-multi-page-layout--page-rules)
- API reference: [`docs/api-reference.md`](../../docs/api-reference.md)
- Companion: [`examples/letterhead/`](../letterhead/) — same bleed +
  crop-marks surface at A4.
