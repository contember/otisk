# Brand brochure — CMYK + output intent

A two-page A4 brand brochure that exercises every Phase 4
colour-management surface in one document. **Reused verbatim from the
`brand_brochure` visual-regression fixture under
[`crates/otisk/tests/fixtures/visual/`](../../crates/otisk/tests/fixtures/visual/);
the only adaptation is the directory layout this example expects** —
the brochure HTML / CSS files are renamed from
`brand_brochure.{html,css}` to `brand-brochure.{html,css}`, and the
cover-photo logo lives under `assets/logo.png` next to the source.

## What it demonstrates

- `with_color_profile(ColorProfile::Fogra39)` — FOGRA39 PDF/X-4 output
  intent (`/S /GTS_PDFX`, `/OutputConditionIdentifier (FOGRA39)`,
  embedded ICC `DestOutputProfile` stream).
- `cmyk(0% 80% 90% 10%)` + `device-cmyk(0.85 0.10 0.30 0.05)` —
  CMYK-tagged content-stream operators (`c m y k k`).
- `@color-profile --press { src: url("CoatedFOGRA39.icc"); ... }` +
  `color(--press 0 0 0 1 / #000000)` — ICC-managed colour seam.
- `@spot-color --pantone-185 { ink-name: "PANTONE 185 C"; fallback:
  rgb(228, 0, 43); }` + `spot-color(--pantone-185)` —
  `/Separation` colour space + tint transform.
- Pure-black `rgb(0, 0, 0)` headline — Issue 75 true-black bypass:
  the emitted operators carry `0 0 0 1 k` instead of a rich-CMYK
  ghost.
- `-gs-overprint-fill: overprint` — `/ExtGState /op true`.
- `mix-blend-mode: multiply` — transparency-group form XObject.
- `@page { bleed: 3mm; marks: crop cross registration; }` — trim
  crop ticks + cross marks + the `/All_registration` DeviceN
  registration marks (visible just outside the trim corners).
- `break-before: page` — multi-page document.
- Untagged PNG `<img>` — sRGB-fallback DeviceRGB embed.

## How to render

```sh
cargo example brand-brochure
# writes examples/brand-brochure/output.pdf

# Or regenerate every example in one shot:
cargo example --all
```

The generic runner lives under
[`crates/otisk/examples/render.rs`](../../crates/otisk/examples/render.rs).
It reads the per-example knobs from [`example.toml`](./example.toml)
(`color_profile = "fogra39"`, `bundled_icc = ["fogra39"]`), pre-loads
the bundled FOGRA39 ICC profile under its canonical
`CoatedFOGRA39.icc` URL via an in-memory + filesystem layered
resolver, picks up `assets/logo.png` straight off disk through the
filesystem layer, builds the engine with `ColorProfile::Fogra39`, and
writes `output.pdf` in place.

A matching smoke test in
[`crates/otisk/tests/examples.rs`](../../crates/otisk/tests/examples.rs)
re-runs the render in CI and asserts the FOGRA39 output intent is
declared in the byte stream.

## Cross-renderer comparison

`chrome.pdf` ships alongside `output.pdf` as a Chrome `--headless
--print-to-pdf` reference. Regenerate via:

```sh
xtask/regen-example-chrome.sh brand-brochure
```

**Trim-only reference.** Chrome's `--print-to-pdf` does **not** support CSS `bleed` or `marks` — it renders a trim-sized page and ignores both the bleed area and the crop/cross/registration marks. So `chrome.pdf` shows only the *trimmed* final result; it cannot represent the 3 mm bleed or the registration marks. Preview those in the engine output, or in a print-aware renderer such as Prince / Acrobat.

**Caveats**: Chrome has no CMYK / FOGRA39 pipeline, so its render falls back to sRGB throughout. Byte size differs substantially — engine ≈ 1.48 MB (FOGRA39 ICC + spot colour), Chrome ≈ 70 KB (sRGB). The visual layout is still useful as a structural reference, but colour fidelity is not comparable.

## Cross-references

- Tutorial: [`docs/tutorial.md` §5 — CMYK + output intent](../../docs/tutorial.md#5-cmyk-output--output-intent)
- API reference: [`docs/api-reference.md`](../../docs/api-reference.md)
- Original fixture: [`crates/otisk/tests/fixtures/visual/brand_brochure.html`](../../crates/otisk/tests/fixtures/visual/brand_brochure.html)
- Original integration test: [`crates/otisk/tests/cmyk_deliverable.rs`](../../crates/otisk/tests/cmyk_deliverable.rs)
