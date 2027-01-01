# `crates/resvg/`: local modification log

This file tracks engine-local modifications applied on top of the resvg
0.47.0 release, per Apache-2.0 §4(b). Every changed place in `src/` carries
an `otisk local patch` comment. `scripts/vendored-diff.sh resvg` shows the
whole patch: it takes the crate published on crates.io, checks its SHA-256 and
prints the difference.

## Unreleased

Left out: the command line program (`src/main.rs`), its dependencies and the
examples.

**CMYK and YCCK JPEGs have their colours.** `decode_jpeg` (`src/image.rs`)
decodes a four-component JPEG through `otisk-jpeg`. Upstream asks zune-jpeg for
RGBA, and zune-jpeg 0.5.15 fills the RGBA rows of such a file at the width of
RGB ones: the last quarter of a YCCK image is left unconverted and a CMYK one
is scrambled. It also takes a file without an `Adobe` segment for an inverted
one.
