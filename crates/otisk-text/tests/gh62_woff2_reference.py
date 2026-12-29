"""GH #62 — build WOFF2 containers and reference reconstructions with fontTools.

Test support for `gh62_woff2_reference.rs`. Invoked as

    python3 gh62_woff2_reference.py <out-dir> <face.ttf> [<face.ttf> ...]

For every face and every transform variant it writes, into <out-dir>:

    <face>__<variant>.woff2          the container under test
    <face>__<variant>.tables/<tag>.bin
                                     each table as fontTools' WOFF2 *reader*
                                     reconstructs it -- the reference bytes
    <face>__<variant>.ref.sfnt       fontTools' whole-file reconstruction
    <face>__<variant>.transformed    one line per transformed table tag
    <face>__<variant>.origlen        "<hex tag>\t<origLength>" per table

The per-table bytes come off `TTFont(woff2).reader[tag]`, NOT off a saved
file: `save()` re-lays the file out and rewrites `head.checkSumAdjustment`,
so it is a statement about fontTools' *writer*, while the reader's output
is the reconstruction itself and is what a decoder has to match.

No binary fixture is committed: every container here is a pure function of
a font the repo already carries and licenses.
"""

import io
import os
import sys

from fontTools.ttLib import TTFont
from fontTools.ttLib.woff2 import WOFF2FlavorData

# name -> the set of tables the encoder is asked to transform.
#   transformed  glyf/loca under the -5.1 transform, hmtx untouched
#   null         nothing transformed: every table is stored bytes-as-is,
#                which is the transform version 3 path for glyf/loca
#   hmtx         glyf/loca transformed AND the -5.3 hmtx transform
#   hmtxnull     hmtx transformed over an *untransformed* glyf, which is
#                the only variant where the side bearings have to be
#                re-derived from a glyf the decoder did not rebuild
VARIANTS = {
    "transformed": {"glyf", "loca"},
    "null": set(),
    "hmtx": {"glyf", "loca", "hmtx"},
    "hmtxnull": {"hmtx"},
}


def tag_hex(tag):
    return tag.encode("latin-1")[:4].ljust(4, b" ").hex()


def main(argv):
    out = argv[1]
    os.makedirs(out, exist_ok=True)
    for src in argv[2:]:
        face = os.path.basename(src)
        for variant, tables in VARIANTS.items():
            stem = os.path.join(out, f"{face}__{variant}")
            font = TTFont(src, recalcBBoxes=False, recalcTimestamp=False)
            font.flavor = "woff2"
            font.flavorData = WOFF2FlavorData(transformedTables=tables)
            buf = io.BytesIO()
            try:
                font.save(buf)
            except Exception as exc:  # a variant the face cannot express
                sys.stderr.write(f"skip {face} {variant}: {exc}\n")
                continue
            woff2 = buf.getvalue()
            with open(stem + ".woff2", "wb") as fh:
                fh.write(woff2)

            reader = TTFont(io.BytesIO(woff2))
            tdir = stem + ".tables"
            os.makedirs(tdir, exist_ok=True)
            transformed = []
            for tag in reader.reader.keys():
                with open(os.path.join(tdir, tag_hex(tag) + ".bin"), "wb") as fh:
                    fh.write(reader.reader[tag])
                if reader.reader.tables[tag].transformed:
                    transformed.append(tag)
            with open(stem + ".transformed", "w") as fh:
                fh.write("\n".join(sorted(transformed)))
            # The directory's own `origLength` per table: what the
            # container says the original table's length was, which a
            # reconstruction can be checked against independently of
            # what any decoder chose to produce.
            with open(stem + ".origlen", "w") as fh:
                fh.write(
                    "\n".join(
                        f"{tag_hex(tag)}\t{entry.origLength}"
                        for tag, entry in reader.reader.tables.items()
                    )
                )

            rebuilt = TTFont(io.BytesIO(woff2))
            rebuilt.flavor = None
            b2 = io.BytesIO()
            rebuilt.save(b2)
            with open(stem + ".ref.sfnt", "wb") as fh:
                fh.write(b2.getvalue())
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
