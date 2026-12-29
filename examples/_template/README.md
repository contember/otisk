# Example template

This directory is **not a runnable example** — it is the boilerplate every
real example under `examples/` follows. When you (or a future
implementer) want to add a new example to the gallery, copy this
directory into a sibling slug and fill in the placeholders.

The eleven real examples shipped against this template:

- [`examples/invoice/`](../invoice/) — tables, totals, footer band.
- [`examples/brand-brochure/`](../brand-brochure/) — CMYK + output
  intent + multi-page.
- [`examples/paper/`](../paper/) — scientific paper with `float:
  footnote` + `@endnotes`.
- [`examples/letterhead/`](../letterhead/) — print-grade bleed + crop
  marks + header/footer band.
- [`examples/vertical-jp/`](../vertical-jp/) — `writing-mode:
  vertical-rl` + CJK glyphs (Issues 152 + 154).
- [`examples/business-card/`](../business-card/) — smallest custom
  page format (3.5 in × 2 in) with bleed.
- [`examples/data-table/`](../data-table/) — data-dense quarterly
  table with CMYK direction-of-change accents.
- [`examples/contract/`](../contract/) — multi-page legal agreement.
- [`examples/poster/`](../poster/) — A2 wall poster with 5 mm bleed.
- [`examples/report-with-notes/`](../report-with-notes/) — quarterly
  business report with footnotes + endnotes.
- [`examples/book/`](../book/) — facing-pages (`@page :left`/`:right`)
  literary interior with running headers (`string-set`), folios, a
  title page + TOC, and float drop caps.

## What an example must ship

Every example directory under `examples/<slug>/` contains, at minimum:

| File              | Purpose                                                                                |
|-------------------|----------------------------------------------------------------------------------------|
| `README.md`       | What the example demonstrates, the CSS / engine features it exercises, the regenerate command, and a cross-reference to the matching tutorial section. |
| `<slug>.html`     | The source HTML the engine renders. Should carry a `<link rel="stylesheet" href="<slug>.css">` in the `<head>` so browsers + the `xtask/compare-fixture.sh` Chrome reference workflow can view the document standalone (the engine itself takes HTML + CSS as two separate strings; the `<link>` is purely for browser ergonomics). |
| `<slug>.css`      | The source CSS the engine renders.                                                    |
| `output.pdf`      | The committed rendered output. Regenerated via the generic runner (below).            |
| `example.toml`    | **Optional** — per-example knobs (CMYK output intent, bundled ICC profiles). See "Per-example knobs" below. Most examples don't need this. |
| `assets/`         | Per-example asset directory. Holds bundled font copies plus any example-specific binary assets (e.g. `logo.png` on `brand-brochure/`). See "Bundled fonts" below. |

## Bundled fonts

Every example in the gallery ships a copy of the engine's six bundled
font faces under `assets/`, plus an `@font-face` block at the top of
`<slug>.css` that loads them. This is what keeps the side-by-side
comparison against the Chrome reference (`xtask/regen-example-chrome.sh`)
clean — Chrome and the engine both resolve `font-family: "Noto Sans"`
to the same TTF bytes via the `@font-face url("assets/…")` declaration,
so neither renderer falls back to a system face (Helvetica on macOS,
Liberation Sans on Linux, Arial on Windows) whose metrics differ from
Noto Sans.

The six bundled faces, copied verbatim from `crates/otisk/assets/`:

| File in `assets/`                       | Source face                | Used by                          |
|-----------------------------------------|----------------------------|----------------------------------|
| `NotoSans-Regular.ttf`                  | Noto Sans Regular          | default body text, weight 400    |
| `NotoSans-Bold.ttf`                     | Noto Sans Bold             | `font-weight: 700` / `<strong>`  |
| `NotoSans-VariableFont_wdth_wght.ttf`   | Noto Sans Variable         | `font-family: "Noto Sans Variable"` (Issue 155) |
| `NotoSansArabic-Regular.ttf`            | Noto Sans Arabic           | Arabic codepoint fallback        |
| `NotoSansCJKjp-Regular-subset.ttf`      | Noto Sans CJK JP (subset)  | CJK punctuation (Issue 154)      |
| `NotoSansHebrew-Regular.ttf`            | Noto Sans Hebrew           | Hebrew codepoint fallback        |

The canonical `@font-face` block that every example carries declares
all six face URLs under their CSS family names (`"Noto Sans"`,
`"Noto Sans Variable"`, `"Noto Sans Arabic"`, `"Noto Sans CJK JP"`,
`"Noto Sans Hebrew"`). Body / element rules then declare
`font-family: "Noto Sans", sans-serif` (or the specific bundled face
where required, e.g. `"Noto Sans CJK JP"` on `vertical-jp`); the
`sans-serif` keyword is kept as a defensive fallback in case the
`@font-face` fetch fails. The engine resolves the URL via the
`FilesystemResolver` rooted at the example directory; Chrome resolves
the same URL via its `file://` loader. Both renderers end up using the
same font bytes.

Per-example footprint: ~1.3 MB across the six TTFs. Multiplied across
the eleven examples, the gallery commits ~14 MB of duplicated font data —
the per-example layout was chosen over a shared `_fonts/` directory so
each example stays self-contained (matching the pre-existing
`brand-brochure/assets/logo.png` pattern) and the
`FilesystemResolver` rooted at the example directory keeps the asset
URLs simple (`assets/...`) without a `../` escape.

When copying this template to bootstrap a new example, copy the
`assets/` font directory from any existing example and keep the
canonical `@font-face` block at the top of `<slug>.css`.

## How to render

A single generic runner at
[`crates/otisk/examples/render.rs`](../../crates/otisk/examples/render.rs)
handles every slug in the gallery:

```sh
cargo example <slug>      # render one example
cargo example --all       # regenerate every example
cargo example --help      # print the runner usage
```

The runner reads `<slug>.html` + `<slug>.css` from
`<repo-root>/examples/<slug>/`, wires a
[`FilesystemResolver`](../../crates/otisk-asset/src/lib.rs) rooted
at that directory so relative URLs (`assets/logo.png`,
`fonts/*.ttf`, …) read straight off disk, applies any per-example
knobs from `example.toml`, drives `otisk::Engine::render`, and
writes `output.pdf` next to the source.

A data-driven test in
[`crates/otisk/tests/examples.rs`](../../crates/otisk/tests/examples.rs)
walks the same slug set in CI and asserts every PDF emerges with the
`%PDF-` header + a non-trivial byte count. Two feature-specific arms
cover the load-bearing surfaces that survived the collapse: the
brand-brochure must declare the FOGRA39 PDF/X-4 output intent, and
the letterhead must emit a `/TrimBox` page-dict entry.

**Examples are visually gated for overlap (Issue 299).** The same test
file re-derives each example's per-page display list and runs a
dependency-free geometric overlap check (no pdfium, no golden PNGs):
it fails the build if any page paints **text over text** (two line
boxes stacked beyond a small leading tolerance) or **body text over an
image** (a glyph sitting squarely inside an `<img>` / `background-image`
rect rather than in a wrapped float's gutter). Tolerances are
conservative — descenders, tight leading and a glyph tucking under a
float edge are fine; gross stacking and a caption painted on top of an
image fail. When adding an example, render it and confirm
`cargo test -p otisk --test examples` stays green; if a legitimate
tight layout trips the gate, tune the tolerance constants in that file
(don't silently whitelist).

## Per-example knobs (`example.toml`)

When an example needs non-default engine settings, drop an
`example.toml` next to the HTML / CSS. The runner picks it up
automatically. Schema:

```toml
# Output colour profile / output intent. Default: engine default (sRGB).
# Known values: "srgb", "fogra39", "swop_v2".
color_profile = "fogra39"

# Names of bundled ICC profiles to pre-load into the asset resolver
# under their canonical URLs. Currently the only supported name is
# "fogra39", which loads `otisk::color::IccProfile::fogra39()` under
# URL `CoatedFOGRA39.icc` (the canonical name CMYK examples reach for
# via `@color-profile --press { src: url("CoatedFOGRA39.icc"); }`).
bundled_icc = ["fogra39"]
```

The only example that ships an `example.toml` today is
[`examples/brand-brochure/`](../brand-brochure/) — see
[`examples/brand-brochure/example.toml`](../brand-brochure/example.toml).

## How to copy this template

```sh
cp -r examples/_template examples/my-new-example
# 1. Rename the source files to match the slug:
mv examples/my-new-example/example.html examples/my-new-example/my-new-example.html
mv examples/my-new-example/example.css  examples/my-new-example/my-new-example.css
# 2. Update the <link rel="stylesheet"> href to "my-new-example.css".
# 3. Replace the placeholder HTML / CSS / README.
# 4. If you need a non-default colour profile or bundled ICC, drop an
#    `example.toml` in the directory.
# 5. Add the slug to the EXAMPLE_SLUGS list in
#    `crates/otisk/tests/examples.rs` so CI exercises the new render.
# 6. Regenerate output.pdf:
cargo example my-new-example
```

No Cargo.toml edit is needed — the single `[[example]] name = "render"`
declaration covers every slug.

## Cross-references

- The tutorial: [`docs/tutorial.md`](../../docs/tutorial.md)
- The reference: [`docs/api-reference.md`](../../docs/api-reference.md)
- The diagnostic catalogue:
  [`docs/diagnostic-codes.md`](../../docs/diagnostic-codes.md)
- The PDF/X-4 conformance checklist:
  [`docs/acrobat-preflight-checklist.md`](../../docs/acrobat-preflight-checklist.md)
