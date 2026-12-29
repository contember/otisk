# Bundled fonts: maintenance notes

Where each bundled face comes from, how it is wired into
`FontCache::with_default()`, and how to regenerate or update it. The
licence and copyright notices are in [`README.md`](./README.md).

## Noto Sans Regular and Bold

`font.ttf` and `font-bold.ttf` are **Noto Sans Regular** and **Bold** from
[`googlefonts/noto-fonts`](https://github.com/googlefonts/noto-fonts)
(`hinted/ttf/NotoSans/`). `font.ttf` is the default face every
`FontCache::with_default()` starts its `fallback_chain` with.

## CFF test font

`CFFTest-Regular.otf` is synthesised by
`crates/otisk/assets/synth/cff_test_font.py`, which writes it straight
into this directory. It gives the `/FontFile3` + `/CIDFontType0` emit
path end-to-end coverage, and is registered as `"CFF Test"` in test
builds only, like the `morx` face below.

## RTL fallback faces

`NotoSansHebrew-Regular.ttf` and `NotoSansArabic-Regular.ttf` are the
upstream regular weights of Noto Sans Hebrew and Noto Sans Arabic,
fetched from the [notofonts.github.io](https://github.com/notofonts/notofonts.github.io)
mirror:

- Hebrew:
  `https://github.com/notofonts/notofonts.github.io/raw/main/fonts/NotoSansHebrew/hinted/ttf/NotoSansHebrew-Regular.ttf`
  (~27 KB; covers the Hebrew block U+0590–U+05FF plus presentation
  forms in U+FB1D–U+FB4F).
- Arabic:
  `https://github.com/notofonts/notofonts.github.io/raw/main/fonts/NotoSansArabic/hinted/ttf/NotoSansArabic-Regular.ttf`
  (~230 KB; covers the Arabic block U+0600–U+06FF + supplement, extended-A,
  presentation forms).

Both are SIL Open Font License 1.1, same redistribution terms as the
bundled Latin face. Together they add about 260 KB to the binary.

The faces are registered automatically by `text::FontCache::with_default()`
under the family names `"Noto Sans Hebrew"` and `"Noto Sans Arabic"`, and
threaded into the cache's `fallback_chain` so a Latin paragraph that
mixes in Hebrew / Arabic codepoints picks up real glyphs via the inline
shaping pass's per-cluster `.notdef` re-shape (see
`shape_with_fallback_chain` in `crates/otisk-layout/src/inline.rs`). No
author CSS is required to opt into the fallback.

### Updating the RTL faces

```bash
cd crates/otisk-text/assets
curl -fL -o NotoSansHebrew-Regular.ttf \
  https://github.com/notofonts/notofonts.github.io/raw/main/fonts/NotoSansHebrew/hinted/ttf/NotoSansHebrew-Regular.ttf
curl -fL -o NotoSansArabic-Regular.ttf \
  https://github.com/notofonts/notofonts.github.io/raw/main/fonts/NotoSansArabic/hinted/ttf/NotoSansArabic-Regular.ttf
```

After replacing either file:

1. Run `UPDATE_GOLDEN=1 DYLD_LIBRARY_PATH=$HOME/.cache/pdfium/lib cargo test -p
   otisk --features visual_regression --locked --test visual_regression`
   so the `bidi_mixed` and `font_fallback` goldens absorb any glyph
   metric drift from the new face version.
2. Confirm `cargo test -p otisk --features wasm_parity --locked --test
   wasm_parity` still passes: the bundled bytes ship to both native and
   WASM, so an asset change must keep both sides byte-identical.

## CJK punctuation fallback

`NotoSansCJKjp-Regular-subset.ttf` is a ~2.3 KB hand-subsetted derivation
of upstream **Noto Sans CJK JP Regular** (SIL OFL), covering only the
11 codepoints in `otisk_text::vertical::is_upright_in_vertical_codepoint`:
the ideographic / fullwidth / halfwidth punctuation that is painted
upright inside a `writing-mode: vertical-*` paragraph:

```
U+300C 「  U+300D 」  U+300E 『  U+300F 』
U+3001 、  U+3002 。  U+30FB ・
U+FF0C ，  U+FF0E ．  U+FF61 ｡  U+FF64 ､
```

The face is registered automatically by `text::FontCache::with_default()`
under the family name `"Noto Sans CJK JP"` and is the fourth (after the
default Latin / Hebrew / Arabic faces) entry on the cache's
`fallback_chain`, so a CSS chain that misses every author-supplied
family (or whose chosen face has no glyph for one of these
codepoints) still recovers real CJK punctuation glyphs via the inline
shaping pass's per-cluster `.notdef` re-shape.

The subset is bundled on **both** native and WASM targets, so the
`wasm_parity` byte-identity gate holds.

### Regenerating the CJK subset

```bash
# 1. Fetch upstream Noto Sans CJK JP Regular (~16 MB OTF, CFF outlines).
curl -fL -o /tmp/NotoSansCJKjp-Regular.otf \
  https://github.com/notofonts/noto-cjk/raw/main/Sans/OTF/Japanese/NotoSansCJKjp-Regular.otf

# 2. Subset to the 11 upright-punctuation codepoints (requires fontTools).
python3 -m pip install --user --break-system-packages fonttools brotli
pyftsubset /tmp/NotoSansCJKjp-Regular.otf \
  --unicodes="U+300C,U+300D,U+300E,U+300F,U+3001,U+3002,U+30FB,U+FF0C,U+FF0E,U+FF61,U+FF64" \
  --output-file=/tmp/NotoSansCJKjp-Regular-subset.otf \
  --no-hinting --desubroutinize --no-recommended-glyphs --notdef-outline

# 3. Convert CFF outlines to TrueType (cu2qu quadratic approximation).
#    The committed subset is a TrueType `glyf`/`loca` face, embedded as
#    `/FontFile2` like the other bundled faces; this step reproduces it.
python3 <<'PY'
from fontTools import ttLib
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.pens.cu2quPen import Cu2QuPen

font = ttLib.TTFont('/tmp/NotoSansCJKjp-Regular-subset.otf')
assert font.sfntVersion == 'OTTO'
glyphSet = font.getGlyphSet()
ttf_glyphs = {}
for name in font.getGlyphOrder():
    pen = TTGlyphPen(None)
    glyphSet[name].draw(Cu2QuPen(pen, 1.0, reverse_direction=True))
    ttf_glyphs[name] = pen.glyph()

for tag in ['CFF ', 'CFF2', 'VORG', 'BASE', 'GPOS', 'GSUB', 'vhea', 'vmtx']:
    if tag in font: del font[tag]
font.sfntVersion = '\x00\x01\x00\x00'
glyf = ttLib.newTable('glyf')
glyf.glyphOrder = font.getGlyphOrder()
glyf.glyphs = ttf_glyphs
font['glyf'] = glyf
loca = ttLib.newTable('loca')
loca.locations = [0] * (len(font.getGlyphOrder()) + 1)
font['loca'] = loca

maxp = font['maxp']
maxp.tableVersion = 0x00010000
for attr in ('maxZones',): setattr(maxp, attr, 1)
for attr in ('maxTwilightPoints', 'maxStorage', 'maxFunctionDefs',
             'maxInstructionDefs', 'maxStackElements',
             'maxSizeOfInstructions', 'maxComponentElements',
             'maxComponentDepth', 'maxCompositePoints',
             'maxCompositeContours'):
    setattr(maxp, attr, 0)
mp = mc = 0
for g in glyf.glyphs.values():
    if hasattr(g, 'numberOfContours') and g.numberOfContours >= 0:
        mc = max(mc, g.numberOfContours)
        if hasattr(g, 'coordinates'):
            mp = max(mp, len(g.coordinates))
maxp.maxPoints = mp
maxp.maxContours = mc
font['head'].indexToLocFormat = 0
font.save('crates/otisk-text/assets/NotoSansCJKjp-Regular-subset.ttf')
PY
```

After regenerating:

1. Re-run `UPDATE_GOLDEN=1 DYLD_LIBRARY_PATH=$HOME/.cache/pdfium/lib cargo test
   -p otisk --features visual_regression --locked --test
   visual_regression` so the `writing_mode_vertical_cjk_punct` golden
   absorbs any glyph metric drift.
2. Confirm `cargo test -p otisk --features wasm_parity --locked --test
   wasm_parity` still passes (native and WASM byte-identical).

## Variable Noto Sans

`NotoSans-VariableFont_wdth_wght.ttf` is a ~106 KB Latin-subsetted
derivation of upstream **Noto Sans Variable** (SIL OFL), preserving
two OpenType variation axes:

- `wght`: weight, range `100..900`, default `400`
- `wdth`: width, range `62.5..100`, default `100`

The face carries `fvar` / `gvar` / `HVAR` / `MVAR` tables so the
engine can request arbitrary axis tuples at shape and emit time via:

- **Shape time**: `rustybuzz::Face::set_variations(...)` against the
  consolidated tuple from `ComputedStyle::font_variation_axes`
  (otisk-style).
- **Emit time**: `subsetter::subset_with_variations(...)` (skrifa
  path, in `crates/otisk-pdf/src/pdf/subset.rs`) bakes the interpolated `glyf` outlines into the emitted
  `FontFile2` stream, one PDF font dict per (face, axis tuple) pair.

Registered under the family name `"Noto Sans Variable"`. Authors opt
in explicitly via `font-family: "Noto Sans Variable"`. The face is
**NOT** threaded into `FontCache::fallback_chain`, so a document that
does not name the family never renders with it.

### Regenerating the variable subset

```bash
# 1. Fetch upstream Noto Sans Variable (wdth, wght axes only).
curl -fL -o /tmp/notosans-vf.ttf \
  "https://raw.githubusercontent.com/notofonts/notofonts.github.io/main/fonts/NotoSans/full/variable-ttf/NotoSans%5Bwdth%2Cwght%5D.ttf"

# 2. Subset to ASCII + Latin-1 + common punctuation. Keep fvar / gvar /
#    HVAR / MVAR (the default subsetter behaviour preserves them).
pyftsubset /tmp/notosans-vf.ttf \
  --unicodes="U+0020-007E,U+00A0-00FF,U+2010-2027,U+2030-205E" \
  --output-file=crates/otisk-text/assets/NotoSans-VariableFont_wdth_wght.ttf
```

After regenerating:

1. Re-run `UPDATE_GOLDEN=1 DYLD_LIBRARY_PATH=$HOME/.cache/pdfium/lib cargo
   test -p otisk --features visual_regression --locked --test
   visual_regression` so the `variable_font_weight_stretch` golden
   absorbs any glyph metric drift.
2. Confirm `cargo test -p otisk --features wasm_parity --locked
   --test wasm_parity` still passes (native and WASM byte-identical).
3. Confirm `cargo test -p otisk --test issue_155_variable_fonts
   --locked` still pins the BaseFont naming + render envelope.

## AAT-`morx` test font

`MorxTest-Regular.ttf` is a ~850 B **synthesised** test font built from
scratch by the deterministic Python script at
`crates/otisk/assets/synth/morx_test_font.py` (requires
`fonttools`). It exists for one purpose only: prove that the engine's
`rustybuzz`-based shape pipeline applies AAT-`morx` substitutions on
fonts that lack a `GSUB` table.

The font has exactly four glyphs:

```
0  .notdef
1  A   (cmap U+0041 -> gid 1)
2  B   (cmap U+0042 -> gid 2)
3  C   (cmap U+0043 -> gid 3)
```

and one `morx` chain carrying a Noncontextual (format-4) subtable that
maps gid 1 -> gid 3. There is **no** `GSUB` table, so a shaper that
ignores `morx` returns the input untouched; one that applies `morx`
substitutes `A` -> `C`.

Since the font is generated from a deterministic script, no upstream
license applies: the asset is part of otisk's own source under the
workspace license. The synthesis script and the resulting bytes are
both committed. Regenerate with:

```bash
python3 -m pip install --user --break-system-packages fonttools
python3 crates/otisk/assets/synth/morx_test_font.py
```

The script writes `crates/otisk/assets/MorxTest-Regular.ttf`; the
committed copies are `crates/otisk-text/assets/MorxTest-Regular.ttf`
and `crates/otisk/tests/fixtures/visual/assets/MorxTest-Regular.ttf`.
The script zeros the `head.created` / `head.modified` timestamps so a
re-roll produces byte-identical output.

Test builds only (`otisk-text`'s `test-support` feature, enabled from
`[dev-dependencies]`) register it under the family name `"Morx Test"`
(constant `otisk::text::cache::MORX_TEST_FAMILY`), so a test can write
`font-family: "Morx Test"`; the face is **NOT** appended to
`FontCache::fallback_chain`. Release builds and the wasm bundle do not
carry it. The `aat_morx_substitutions` visual fixture therefore
declares it with `@font-face` from its own copy at
`crates/otisk/tests/fixtures/visual/assets/MorxTest-Regular.ttf`;
`issue_159_aat_morx.rs` fails if the two copies differ.

The shape-time application is verified by the integration test at
`crates/otisk/tests/issue_159_aat_morx.rs`; see that file's docstring for the pin rationale and rustybuzz's automatic-morx
activation contract.
