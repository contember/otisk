#!/usr/bin/env bash
# Add `@otisk/preview/slim` to a built package: the entry, its typings and the
# data files, under the names `otisk_asset::data::DataItem` gives them.
#
#   wasm-pack build crates/otisk-wasm --target web --release --out-dir pkg/slim \
#     -- --no-default-features --features raster-preview,document-pdf,external-data
#   crates/otisk-wasm/npm/assemble-slim.sh [package directory]
#
# The directory defaults to crates/otisk-wasm/pkg and has to hold that build
# in `slim/`.
set -euo pipefail

npm="$(cd "$(dirname "$0")" && pwd)"
crates="$(cd "$npm/../.." && pwd)"
pkg="${1:-$crates/otisk-wasm/pkg}"

if [ ! -f "$pkg/slim/otisk_wasm_bg.wasm" ]; then
  echo "no slim build in $pkg/slim" >&2
  exit 1
fi
if ! grep -q "export function supplyData" "$pkg/slim/otisk_wasm.d.ts"; then
  echo "$pkg/slim was built without the external-data feature" >&2
  exit 1
fi

# wasm-pack writes a package of its own; its .gitignore would keep the whole
# directory out of `npm publish`.
rm -f "$pkg/slim/.gitignore" "$pkg/slim/package.json" "$pkg/slim/README.md" "$pkg/slim/LICENSE"
cp "$npm/slim.js" "$npm/slim.d.ts" "$pkg/"

mkdir -p "$pkg/examples" "$pkg/data"
cp "$npm/examples/slim.mjs" "$pkg/examples/"
fonts="$crates/otisk-text/assets"
cp "$fonts/font.ttf" "$pkg/data/noto-sans-regular.ttf"
cp "$fonts/font-bold.ttf" "$pkg/data/noto-sans-bold.ttf"
cp "$fonts/NotoSansHebrew-Regular.ttf" "$pkg/data/noto-sans-hebrew.ttf"
cp "$fonts/NotoSansArabic-Regular.ttf" "$pkg/data/noto-sans-arabic.ttf"
cp "$fonts/NotoSans-VariableFont_wdth_wght.ttf" "$pkg/data/noto-sans-variable.ttf"
cp "$fonts/hyphenation/cs.standard.bincode" "$pkg/data/hyphenation-cs.bincode"
cp "$fonts/hyphenation/de-1996.standard.bincode" "$pkg/data/hyphenation-de.bincode"
cp "$fonts/hyphenation/en-gb.standard.bincode" "$pkg/data/hyphenation-en-gb.bincode"
cp "$fonts/hyphenation/en-us.standard.bincode" "$pkg/data/hyphenation-en-us.bincode"
cp "$fonts/hyphenation/fr.standard.bincode" "$pkg/data/hyphenation-fr.bincode"
cp "$crates/otisk-color/assets/icc/CoatedFOGRA39.icc" "$pkg/data/fogra39.icc"
