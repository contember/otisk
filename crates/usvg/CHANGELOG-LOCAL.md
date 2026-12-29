# `crates/usvg/`: local modification log

This file tracks engine-local modifications applied on top of the usvg
0.47.0 release, per Apache-2.0 §4(b). Every changed place in `src/` carries
an `otisk local patch` comment. `scripts/vendored-diff.sh usvg` shows the
whole patch: it takes the crate published on crates.io, checks its SHA-256 and
prints the difference.

## 0.47.0+otisk.1

Left out: the command line program (`src/main.rs`) and its dependencies.

**An SVG cannot overflow the stack or convert without end.** Upstream
recurses from an element into its children and into what it refers to, breaks
only the shortest loops, and allows 1024 levels, more than a thread's stack
holds.

* `src/parser/limits.rs` (new): the limits and the counter.
* `Cache::nest` counts a level around everything an element converts from
  within itself: children, mask, clip path, filter (`converter.rs`), pattern
  (`paint_server.rs`), marker (`marker.rs`), `feImage` (`filter.rs`), and a
  mask or clip path on another one (`mask.rs`, `clippath.rs`). A new place
  that recurses into another element must go through it too.
* `src/parser/cost.rs` (new): what a converted piece costs whoever uses it.
  Masks, clip paths, patterns and filters are shared behind an `Arc`, but
  every pass over the tree walks them again at every use. Each carries its
  `Cost`, the levels and the units of work of everything in it, and one
  limit for the whole document (`MAX_WORK`) is charged with it at every use:
  `Cache::refer` when a piece is converted, `Cache::reuse` when it comes from
  the cache or from `context-fill`, `Cache::charge` for what is copied. A new
  cache must do the same.
* Charged besides elements: attributes, CSS values and texts, which every
  `use` copies (`svgtree/parse.rs`, `svgtree/text.rs`); path points and ids
  (`converter.rs`); filter primitives with their tables (`filter.rs`); image
  data (`image.rs`); characters, copies of a style and outlines
  (`parser/text.rs`, `text/flatten.rs`); patterns and gradients copied for a
  bounding box (`paint_server.rs`).
* A gzipped SVG unpacks to at most 64 MiB, the outermost one and one inside
  another alike; unpacking stops there (`decompress_svgz` in `mod.rs`,
  `Error::UnpackedLimitReached`). Inside another SVG its bytes are charged.
* Every tspan is a level (`parser/text.rs`).
* `Options::limits` carries the count into the SVG images inside an SVG and
  into glyphs that are SVGs (`text/flatten.rs`); a glyph past the limits
  refuses the document.
* `Tree::from_str` checks how deep the elements nest before `roxmltree`,
  which recurses over them.
* `svgtree/parse.rs`, `svgtree/text.rs`: 128 levels with every `use`
  replaced, instead of 1024, for tspans too; selectors with more than 256
  combinators are refused.
* `svgtree/mod.rs` (`HrefIter`): 256 links at most. Upstream follows a chain
  that enters a loop after its first element forever.
* `Error::NestingLimitReached`, `Error::SelectorLimitReached` and
  `Error::is_limit`; the parser of the tree returns `Error` instead of
  `roxmltree::Error`.

**An SVG reads no files.** The default string resolver of
`ImageHrefResolver` resolves nothing; upstream opens the `href` as a path
(`image.rs`).

## Moving to a new release

1. Save the patch: the output of `scripts/vendored-diff.sh usvg`.
2. Replace `src/` here and in `crates/resvg/` with the sources of the
   release, without `main.rs`, take over the dependencies in both
   `Cargo.toml`, and update both `NOTICE` files and the script. Commit that
   alone, then apply the patch.
3. Search the release for new recursion: calls of `converter::convert_*`,
   and callers of `node_attribute` and `href_iter`.
4. Run the tests of `otisk-usvg` and `crates/otisk/tests/deep_documents.rs`,
   which has a chain and a loop of every kind of reference.

`Cargo.lock` must have `otisk-usvg` and `otisk-resvg` and neither `usvg` nor
`resvg`.
