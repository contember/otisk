# Vertical-RL writing mode — Japanese-style document

A single-page document laid out with `writing-mode: vertical-rl`: lines
stack right-to-left and each line flows top-to-bottom (the canonical
Japanese book direction). Latin letters rotate with the body axis, and
the four CJK punctuation glyphs the engine bundles
(`「`, `」`, `、`, `。`) paint **upright** via the engine's per-glyph
counter-rotation envelope.

## What it demonstrates

- `writing-mode: vertical-rl` — axis swap (Issue 152): the inline axis
  is top-to-bottom; the block axis is right-to-left.
- CJK upright-punctuation handling in vertical text (Issue 131) —
  the engine paints `「」、。` upright rather than sideways via a
  per-glyph counter-rotation envelope.
- The bundled `Noto Sans CJK JP` subset (Issue 154) — a 2.3 KB face
  appended to the default fallback chain covering the 11 upright-
  punctuation codepoints.
- `font-family: "Noto Sans CJK JP", sans-serif` — explicit CJK
  family routing.
- Block / inline axis-aware margins (`margin-right` is the leading
  edge in vertical-rl).

## Glyph-coverage caveat

The engine bundles only a **2.3 KB CJK subset** — exactly the
upright-punctuation set (`「`, `」`, `「`, `」`, `『`, `』`, `、`, `。`,
`，`, `．`, `・` and friends). Real CJK text (kanji / hiragana /
katakana) needs a full CJK face supplied at render time. The recipe
for that:

```rust
use otisk::{Engine, InMemoryResolver};

let mut resolver = InMemoryResolver::new();
resolver.add("NotoSansJP-Regular.ttf", std::fs::read("path/to/face.ttf")?);
let engine = Engine::builder()
    .with_asset_resolver(Box::new(resolver))
    .build()?;

let html = "...";
let css = r#"
  @font-face {
    font-family: 'Noto Sans JP';
    src: url('NotoSansJP-Regular.ttf');
  }
  body {
    writing-mode: vertical-rl;
    font-family: 'Noto Sans JP', "Noto Sans CJK JP", sans-serif;
  }
"#;
engine.render(html, css)?;
```

This example deliberately stays within the bundled-subset coverage so
it works out of the box without any external font asset.

## How to render

```sh
cargo example vertical-jp
# writes examples/vertical-jp/output.pdf

# Or regenerate every example in one shot:
cargo example --all
```

The generic runner lives under
[`crates/otisk/examples/render.rs`](../../crates/otisk/examples/render.rs).

A matching smoke test in
[`crates/otisk/tests/examples.rs`](../../crates/otisk/tests/examples.rs)
re-runs the render in CI and asserts the document's content stream
carries the page-level rotation prefix the vertical-rl emit path
relies on.

## Cross-renderer comparison

`chrome.pdf` ships alongside `output.pdf` as a Chrome `--headless
--print-to-pdf` reference. Regenerate via:

```sh
xtask/regen-example-chrome.sh vertical-jp
```

**Caveats**: Chrome uses macOS system Hiragino (or whatever the system has bundled) for CJK glyphs, while the engine uses the bundled 2.3 KB Noto Sans CJK JP subset. The punctuation glyph designs (「」、。) differ noticeably between the two renderers. This is a font-coverage difference, not a layout bug.

## Cross-references

- Tutorial: [`docs/tutorial.md` §3 — page geometry](../../docs/tutorial.md#3-reading-renderoptions-field-by-field)
- API reference: [`docs/api-reference.md`](../../docs/api-reference.md)
- Original vertical-RL fixture: [`crates/otisk/tests/fixtures/visual/writing_mode_vertical_rl.html`](../../crates/otisk/tests/fixtures/visual/writing_mode_vertical_rl.html)
- CJK upright-punctuation fixture: [`crates/otisk/tests/fixtures/visual/writing_mode_vertical_cjk_punct.html`](../../crates/otisk/tests/fixtures/visual/writing_mode_vertical_cjk_punct.html)
- Bundled CJK family constant: `otisk::text::CJK_FAMILY` (`"Noto Sans CJK JP"`)
