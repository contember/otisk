#!/bin/sh
# Shows how a vendored crate differs from the one published on crates.io.
#
#     scripts/vendored-diff.sh usvg|resvg [file.crate]
#
# Takes the published crate from `file.crate` or downloads it, checks it
# against the SHA-256 below, and prints the diff of the sources and licences.
# Exits 0 when nothing differs, 1 when something does and 2 on an error.
set -eu

version=0.47.0
name=${1:-}
# The checksums are also in the index of crates.io, and in the Cargo.lock of
# every project that uses the published crates.
case $name in
usvg) sha256=d46cf96c5f498d36b7a9693bc6a7075c0bb9303189d61b2249b0dc3d309c07de ;;
resvg) sha256=9be183ad6a216aa96f33e4c8033b0988b8b3ea6fd2359d19af5bac4643fd8e81 ;;
*)
    echo "usage: $0 usvg|resvg [file.crate]" >&2
    exit 2
    ;;
esac

vendored=$(cd "$(dirname "$0")/../crates/$name" && pwd)
scratch=$(mktemp -d "${TMPDIR:-/tmp}/vendored-diff.XXXXXX") || exit 2
trap 'rm -rf "$scratch"' EXIT

if [ $# -gt 1 ]; then
    cp "$2" "$scratch/published.crate" || exit 2
else
    curl -fsSL -o "$scratch/published.crate" \
        "https://static.crates.io/crates/$name/$name-$version.crate" || exit 2
fi

if command -v sha256sum >/dev/null; then
    actual=$(sha256sum "$scratch/published.crate")
else
    actual=$(shasum -a 256 "$scratch/published.crate")
fi
if [ "${actual%% *}" != "$sha256" ]; then
    echo "$name-$version.crate has the SHA-256 ${actual%% *}, expected $sha256" >&2
    exit 2
fi

release=$name-$version
tar -xzf "$scratch/published.crate" -C "$scratch" \
    "$release/src" "$release/LICENSE-APACHE" "$release/LICENSE-MIT" || exit 2
published=$scratch/$release

# `src/main.rs` is the command line program, which is not vendored.
status=0
diff -ruN -x main.rs "$published/src" "$vendored/src" || status=$?
for licence in LICENSE-APACHE LICENSE-MIT; do
    diff -u "$published/$licence" "$vendored/$licence" || status=$?
done
exit "$status"
