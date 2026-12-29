#!/usr/bin/env bash
# Build the npm package `@otisk/preview` in crates/otisk-wasm/pkg: both wasm
# modules, the manifest, the licences, the README and examples, and the files
# of `@otisk/preview/slim`. The version in the manifest stays a placeholder.
#
# The release (publish.yml) and CI (ci.yml) both run this, then
# test-package.sh. Needs wasm-pack.
set -euo pipefail
cd "$(dirname "$0")/../../.."

# `--out-dir` is a wasm-pack flag, relative to the crate, and has to come
# before the `--`; what follows goes to `cargo build`.
#
# Issue 483: `--no-default-features` is load-bearing, not tidiness. Without it
# the default feature set comes along, `pdf-export` turns on, and the bundle
# hands JS a `render_pdf` that takes a CMYK output intent and claims PDF/X-4: a
# browser-made print master. Print masters come from `otisk-server` / the
# `otisk` CLI.
#
# Issue 489: `document-pdf` is the bundle's PDF export instead: the free sRGB
# PDF/A-2b document, which cannot be asked for CMYK or PDF/X-4.
# `crates/otisk/tests/issue_483_preview_bundle_surface.rs` gates these exact
# command strings, so dropping either flag fails a test rather than silently
# changing the npm surface at the next tag.
wasm-pack build crates/otisk-wasm --target web --release --out-dir pkg -- --no-default-features --features raster-preview,document-pdf
# `@otisk/preview/slim`: the same build without its data files.
wasm-pack build crates/otisk-wasm --target web --release --out-dir pkg/slim -- --no-default-features --features raster-preview,document-pdf,external-data

cp crates/otisk-wasm/npm/package.json crates/otisk-wasm/pkg/package.json
# Apache-2.0 §4 asks for the license text and the NOTICE.
# THIRD-PARTY-NOTICES.md comes along because the bundle contains MPL-2.0
# components whose source pointer must travel with any binary distribution.
cp crates/otisk-wasm/npm/LICENSE crates/otisk-wasm/pkg/LICENSE
cp crates/otisk-wasm/npm/NOTICE crates/otisk-wasm/pkg/NOTICE
cp THIRD-PARTY-NOTICES.md crates/otisk-wasm/pkg/
# The package ships its own README for JS users (the crate's README.md, which
# wasm-pack copies in, is the internal one) and a runnable example.
cp crates/otisk-wasm/npm/README.md crates/otisk-wasm/pkg/README.md
mkdir -p crates/otisk-wasm/pkg/examples
cp crates/otisk-wasm/npm/examples/node.mjs crates/otisk-wasm/pkg/examples/
# The entry, typings and data files of `@otisk/preview/slim`.
crates/otisk-wasm/npm/assemble-slim.sh
