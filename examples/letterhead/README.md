# Print-grade letterhead

A single-page A4 letterhead built for press output: 3 mm symmetric bleed,
crop + cross trim marks, a coloured header band that bleeds into the
trim edge, and a contact-info footer band inside the trimmed area.

## What it demonstrates

- `@page { size: A4; bleed: 3mm; marks: crop cross; }` — the MediaBox
  is expanded by 3 mm on each side relative to the TrimBox; trim
  crop ticks decorate the four corners; cross marks sit at the
  midpoint of each trim edge.
- Bleed-aware header — negative margins on the `.letterhead-header`
  push the coloured strip past the trim into the bleed area, so the
  background survives the trim guillotine.
- Three-column footer band via `display: flex; justify-content:
  space-between`.
- `border-bottom` / `border-top` rules for the subject divider and
  footer rule.

This example renders under the default sRGB output intent (suitable
for screen review or office laser-printer use). For a press-bound
version, change the runner to call
`.with_color_profile(ColorProfile::Fogra39)` — the layout itself is
press-ready already.

## How to render

```sh
cargo example letterhead
# writes examples/letterhead/output.pdf

# Or regenerate every example in one shot:
cargo example --all
```

The generic runner lives under
[`crates/otisk/examples/render.rs`](../../crates/otisk/examples/render.rs).
To produce a press-bound version of this letterhead, add an
`example.toml` next to the source with `color_profile = "fogra39"` +
`bundled_icc = ["fogra39"]` — see
[`examples/brand-brochure/example.toml`](../brand-brochure/example.toml)
for the same shape applied to the brochure.

A matching smoke test in
[`crates/otisk/tests/examples.rs`](../../crates/otisk/tests/examples.rs)
re-runs the render in CI and asserts the trim-box / bleed-aware
geometry is reflected in the byte stream (MediaBox larger than the
A4 TrimBox).

## Cross-renderer comparison

`chrome.pdf` ships alongside `output.pdf` as a Chrome `--headless
--print-to-pdf` reference. Regenerate via:

```sh
xtask/regen-example-chrome.sh letterhead
```

**Trim-only reference.** Chrome's `--print-to-pdf` does **not** support CSS `bleed` or `marks` — it renders a trim-sized page and ignores both the bleed area and the crop/registration marks. So `chrome.pdf` shows only the *trimmed* final result; it cannot represent the 3 mm bleed or the crop marks. Preview those in the engine output, or in a print-aware renderer such as Prince / Acrobat.

## Cross-references

- Tutorial: [`docs/tutorial.md` §3 — page geometry](../../docs/tutorial.md#3-reading-renderoptions-field-by-field)
- Tutorial: [`docs/tutorial.md` §5 — CMYK + output intent](../../docs/tutorial.md#5-cmyk-output--output-intent) (swap in for a press-bound build)
- API reference: [`docs/api-reference.md`](../../docs/api-reference.md)
- Original bleed fixture: [`crates/otisk/tests/fixtures/visual/bleed_crop.html`](../../crates/otisk/tests/fixtures/visual/bleed_crop.html)
