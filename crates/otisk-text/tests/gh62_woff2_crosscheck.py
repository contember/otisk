"""GH #62 — read this crate's own synthesised WOFF2 containers with fontTools.

Test support for `gh62_woff2_reference.rs`. Invoked as

    python3 gh62_woff2_crosscheck.py <label> <source.ttf> <container.woff2> ...

and exits non-zero, listing what differed, if fontTools cannot read one of
the containers or reconstructs a table that is not the source font's.

Why it exists: an encoder and a decoder written together can agree on a
misreading of the format and round-trip each other perfectly. This is the
independent reader that breaks that loop.

`glyf` and `loca` are exempt: fontTools' reader packs glyphs with its own
padding heuristic, which is a layout choice the transform does not encode
(see `otisk_text::woff2`'s module docs). Every other table must come back
as the source font's bytes.
"""

import sys

from fontTools.ttLib import TTFont

EXEMPT = ("glyf", "loca")


def main(argv):
    bad = []
    for i in range(1, len(argv), 3):
        label, src, container = argv[i], argv[i + 1], argv[i + 2]
        try:
            got = TTFont(container).reader
        except Exception as exc:
            bad.append(f"{label}: fontTools refused the container: {exc}")
            continue
        want = TTFont(src).reader
        if sorted(got.keys()) != sorted(want.keys()):
            bad.append(
                f"{label}: table set differs: {sorted(got.keys())} vs {sorted(want.keys())}"
            )
            continue
        for tag in sorted(want.keys()):
            a, b = got[tag], want[tag]
            if a != b and tag not in EXEMPT:
                bad.append(f"{label}: {tag} differs ({len(a)} vs {len(b)} bytes)")
    for line in bad:
        print(line)
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
