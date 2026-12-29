#!/usr/bin/env bash
# Pack an assembled package the way `npm publish` does, unpack it and test
# what came out, so a file npm leaves out fails here and not at a consumer.
#
#   crates/otisk-wasm/npm/test-package.sh [package directory]
#
# The directory defaults to crates/otisk-wasm/pkg.
set -euo pipefail

npm="$(cd "$(dirname "$0")" && pwd)"
pkg="$(cd "${1:-$npm/../pkg}" && pwd)"
out="$(mktemp -d "${TMPDIR:-/tmp}/otisk-preview.XXXXXX")"
trap 'rm -rf "$out"' EXIT

(cd "$pkg" && npm pack --pack-destination "$out")
tar -xzf "$out"/*.tgz -C "$out"
OTISK_PREVIEW_PKG="$out/package" node --test "$npm/test/slim.test.mjs"
