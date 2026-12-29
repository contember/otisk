#!/usr/bin/env python3
"""Synthesize a minimal morx-only test font for Issue 159.

The font has 4 glyphs:
    0: .notdef
    1: A   (mapped from U+0041)
    2: B   (mapped from U+0042)
    3: C   (mapped from U+0043)

Plus an AAT `morx` table containing a Noncontextual subtable that maps
glyph `A` (gid 1) -> glyph `C` (gid 3). The font deliberately has NO
GSUB table, so only a shaper that understands `morx` will perform the
substitution.

Expected shaping of "A":
    With morx applied:    [gid 3]   (C)
    Without morx applied: [gid 1]   (A)

Requires `fonttools` (`pip install fonttools`). Run from anywhere:

    python3 crates/otisk/assets/synth/morx_test_font.py

The output is written next to this script's parent directory:
    crates/otisk/assets/MorxTest-Regular.ttf
"""
from __future__ import annotations

from pathlib import Path

from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib import TTFont, newTable
from fontTools.ttLib.tables import otTables as ot


# This file lives at <repo>/crates/otisk/assets/synth/morx_test_font.py
# — the bundled TTF goes one directory up.
ASSETS_DIR = Path(__file__).resolve().parent.parent
OUT_PATH = ASSETS_DIR / "MorxTest-Regular.ttf"


def build_glyph(pen_factory, x0, y0, x1, y1):
    pen = pen_factory()
    pen.moveTo((x0, y0))
    pen.lineTo((x1, y0))
    pen.lineTo((x1, y1))
    pen.lineTo((x0, y1))
    pen.closePath()
    return pen.glyph()


def build() -> TTFont:
    upm = 1000
    fb = FontBuilder(upm, isTTF=True)

    glyph_order = [".notdef", "A", "B", "C"]
    fb.setupGlyphOrder(glyph_order)
    fb.setupCharacterMap({0x0041: "A", 0x0042: "B", 0x0043: "C"})

    # Distinct rectangles so a renderer can tell them apart by eye.
    pen_factory = TTGlyphPen
    glyphs = {
        ".notdef": build_glyph(pen_factory, 50, 0, 450, 700),
        "A": build_glyph(pen_factory, 50, 0, 450, 700),
        "B": build_glyph(pen_factory, 60, 0, 460, 700),
        "C": build_glyph(pen_factory, 70, 0, 470, 700),
    }
    fb.setupGlyf(glyphs)

    metrics = {name: (500, 0) for name in glyph_order}
    fb.setupHorizontalMetrics(metrics)
    fb.setupHorizontalHeader(ascent=800, descent=-200)
    fb.setupOS2(sTypoAscender=800, sTypoDescender=-200, usWinAscent=800, usWinDescent=200)
    fb.setupNameTable(
        {
            "familyName": "Morx Test",
            "styleName": "Regular",
            "psName": "MorxTest-Regular",
        }
    )
    fb.setupPost()

    font = fb.font

    # Build the morx table by hand: one chain with one Noncontextual
    # subtable that maps gid 1 (A) -> gid 3 (C).
    morx = newTable("morx")
    morx.table = ot.morx()
    morx.table.Version = 2
    morx.table.Reserved = 0
    morx.table.MorphChainCount = 1

    chain = ot.MorxChain()
    chain.DefaultFlags = 0x00000001  # subFeatureFlags this subtable enables
    chain.MorphFeatureCount = 0
    chain.MorphFeature = []

    subtable = ot.MorxSubtable()
    subtable.MorphType = 4  # Noncontextual
    subtable.SubFeatureFlags = 0x00000001
    subtable.Reserved = 0
    subtable.TextDirection = "Horizontal"
    subtable.ProcessingOrder = "LayoutOrder"

    nc = ot.NoncontextualMorph()
    nc.Substitution = {"A": "C"}
    subtable.SubStruct = nc

    chain.MorphSubtableCount = 1
    chain.MorphSubtable = [subtable]

    morx.table.MorphChain = [chain]
    font["morx"] = morx

    # Deterministic timestamps so the bundled TTF is byte-identical
    # across regenerations (the wasm-parity baseline assumes the same
    # bytes on native + WASM, and any re-roll of this asset must
    # produce the exact same bytes for the SHA-256 baseline to hold).
    head = font["head"]
    head.created = 0
    head.modified = 0

    return font


def main() -> None:
    font = build()
    OUT_PATH.parent.mkdir(parents=True, exist_ok=True)
    font.save(str(OUT_PATH))
    print(f"wrote {OUT_PATH} ({OUT_PATH.stat().st_size} bytes)")

    # Sanity reload + dump.
    f = TTFont(str(OUT_PATH))
    tables = sorted(f.reader.tables.keys())
    print("tables:", tables)
    assert "morx" in tables, "morx table missing after save"
    assert "GSUB" not in tables, "GSUB unexpectedly present"
    print("glyphOrder:", f.getGlyphOrder())
    print("morx chains:", f["morx"].table.MorphChainCount)


if __name__ == "__main__":
    main()
