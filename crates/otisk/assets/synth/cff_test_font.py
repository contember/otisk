#!/usr/bin/env python3
"""Synthesize a minimal CFF-outline OpenType (.otf) test font for Issue 348.

Why a synthesized face: Issue 348 needs a committed, redistributable
CFF-outline `.otf` so the engine's `/FontFile3` + `/CIDFontType0` emit
branch has end-to-end test coverage. Rather than vendoring a third-party
OFL family (licence bookkeeping for a ~3 KB test asset), we synthesize
our own face with fontTools — same convention as the Issue 159
`MorxTest-Regular.ttf` (`morx_test_font.py` next to this script). The
generated font is an original work of the otisk contributors and ships
under the repository's own licence, Apache-2.0 (see LICENSE).

The font:

* CFF (Type 2 charstring) outlines — sfnt magic `OTTO`, table `CFF `.
  The CFF is plain/SID-keyed (no ROS), exactly like real-world non-CID
  `.otf` faces (Source Sans, STIX, …); the engine's `subsetter` 0.2.3
  pass converts it to a CID-keyed CFF with an identity charset at
  subset time.
* 55 glyphs: `.notdef`, `space`, `period`, `A`–`Z`, `a`–`z` — enough to
  set a full pangram. Uppercase glyphs are 700-unit-tall bars,
  lowercase are 480-unit (x-height) bars, with a per-glyph notch so
  adjacent letters are visually distinct in a raster smoke test.
* No GSUB/GPOS/kern — the Issue 58/69 layout-table splice is a no-op on
  this face (covered separately by the TrueType fixtures).
* `OS/2.fsType = 0` (installable) so the §3.6 embedding check passes.
* Deterministic: `head.created = head.modified = 0`, fixed glyph order,
  no timestamps — regenerating the asset is byte-identical.

Requires `fonttools` (`pip install fonttools`). Run from anywhere:

    python3 crates/otisk/assets/synth/cff_test_font.py

The output is written next to the other bundled test faces:
    crates/otisk-text/assets/CFFTest-Regular.otf
"""
from __future__ import annotations

from pathlib import Path

from fontTools.fontBuilder import FontBuilder
from fontTools.pens.t2CharStringPen import T2CharStringPen
from fontTools.ttLib import TTFont

# This file lives at <repo>/crates/otisk/assets/synth/cff_test_font.py;
# the bundled OTF goes to <repo>/crates/otisk-text/assets/ (same home
# as MorxTest-Regular.ttf and the Noto faces, see otisk-text cache.rs).
REPO_CRATES_DIR = Path(__file__).resolve().parent.parent.parent.parent
OUT_PATH = REPO_CRATES_DIR / "otisk-text" / "assets" / "CFFTest-Regular.otf"

UPM = 1000
ASCENT = 800
DESCENT = -200

UPPER = [chr(c) for c in range(ord("A"), ord("Z") + 1)]
LOWER = [chr(c) for c in range(ord("a"), ord("z") + 1)]


def bar_glyph(glyph_set, index: int, height: int, width: int):
    """A filled bar with a per-index notch cut out of the right edge.

    The notch position cycles with the glyph index so neighbouring
    letters rasterize visibly differently — enough ink for a pdfium
    "page is not blank" smoke without pretending to be a real typeface.
    """
    pen = T2CharStringPen(width, glyph_set)
    x0, x1 = 60, width - 60
    notch_h = 80
    notch_y = 60 + (index * 97) % max(1, height - notch_h - 120)
    # Outer contour (counter-clockwise rectangle).
    pen.moveTo((x0, 0))
    pen.lineTo((x1, 0))
    pen.lineTo((x1, notch_y))
    pen.lineTo((x0 + (x1 - x0) // 2, notch_y))
    pen.lineTo((x0 + (x1 - x0) // 2, notch_y + notch_h))
    pen.lineTo((x1, notch_y + notch_h))
    pen.lineTo((x1, height))
    pen.lineTo((x0, height))
    pen.closePath()
    return pen.getCharString()


def square_glyph(glyph_set, width: int, size: int):
    pen = T2CharStringPen(width, glyph_set)
    x0 = (width - size) // 2
    pen.moveTo((x0, 0))
    pen.lineTo((x0 + size, 0))
    pen.lineTo((x0 + size, size))
    pen.lineTo((x0, size))
    pen.closePath()
    return pen.getCharString()


def empty_glyph(glyph_set, width: int):
    pen = T2CharStringPen(width, glyph_set)
    return pen.getCharString()


def build() -> TTFont:
    fb = FontBuilder(UPM, isTTF=False)

    glyph_order = [".notdef", "space", "period"] + UPPER + LOWER
    fb.setupGlyphOrder(glyph_order)

    cmap = {0x0020: "space", 0x002E: "period"}
    for ch in UPPER + LOWER:
        cmap[ord(ch)] = ch
    fb.setupCharacterMap(cmap)

    glyph_set = {}
    charstrings = {
        ".notdef": bar_glyph(glyph_set, 0, 700, 500),
        "space": empty_glyph(glyph_set, 250),
        "period": square_glyph(glyph_set, 250, 120),
    }
    widths = {".notdef": 500, "space": 250, "period": 250}
    for i, ch in enumerate(UPPER):
        charstrings[ch] = bar_glyph(glyph_set, i + 1, 700, 520)
        widths[ch] = 520
    for i, ch in enumerate(LOWER):
        charstrings[ch] = bar_glyph(glyph_set, i + 27, 480, 480)
        widths[ch] = 480

    fb.setupCFF(
        "CFFTest-Regular",
        {
            "FullName": "CFF Test Regular",
            "FamilyName": "CFF Test",
            "Weight": "Regular",
            "version": "1.000",
        },
        charstrings,
        {},
    )

    metrics = {}
    for name in glyph_order:
        lsb = 60 if name not in (".notdef", "space", "period") else 0
        metrics[name] = (widths[name], lsb)
    fb.setupHorizontalMetrics(metrics)
    fb.setupHorizontalHeader(ascent=ASCENT, descent=DESCENT)
    fb.setupOS2(
        fsType=0,
        sTypoAscender=ASCENT,
        sTypoDescender=DESCENT,
        usWinAscent=ASCENT,
        usWinDescent=-DESCENT,
        sxHeight=480,
        sCapHeight=700,
    )
    fb.setupNameTable(
        {
            "familyName": "CFF Test",
            "styleName": "Regular",
            "psName": "CFFTest-Regular",
        }
    )
    fb.setupPost()

    font = fb.font

    # Deterministic timestamps so the bundled OTF is byte-identical
    # across regenerations (mirrors morx_test_font.py — the wasm-parity
    # SHA-256 baseline assumes the same bytes on native + WASM).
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
    assert "CFF " in tables, "CFF table missing after save"
    assert "glyf" not in tables, "glyf unexpectedly present"
    with open(OUT_PATH, "rb") as fh:
        magic = fh.read(4)
    assert magic == b"OTTO", f"sfnt magic must be OTTO, got {magic!r}"
    print("glyphs:", len(f.getGlyphOrder()))


if __name__ == "__main__":
    main()
