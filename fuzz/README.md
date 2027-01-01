# otisk fuzz targets

Coverage-guided fuzzing for the engine's untrusted-input parsers. The bar: no panic in
10M+ iterations.

## Targets

| Target        | Subject                                              |
| ------------- | ---------------------------------------------------- |
| `html_parser` | `otisk::dom::parse_html` (html5ever + custom sink)  |
| `css_parser`  | `otisk::style::parse_stylesheet` (cssparser-backed) |
| `font_parser` | `ttf_parser::Face::parse` (matches engine's pin)     |
| `image_icc`   | `otisk::image::icc_detect::sniff_{png,jpeg,webp}`, `otisk_jpeg::cmyk_samples` |
| `woff2_decode`| `otisk::text::woff2::decode_woff2` (WOFF2 container) |
| `pdfsrc_place`| `otisk_pdfsrc::PdfSource::{parse, place}` (source-PDF reader) |

## Prerequisites

cargo-fuzz requires a nightly toolchain (libFuzzer is wired via unstable
`-Z` flags). Install once:

```sh
rustup install nightly
cargo install cargo-fuzz
```

The `fuzz/` crate is intentionally outside the top-level workspace — see
the comment block at the top of `fuzz/Cargo.toml`. Run all commands from
inside `fuzz/`.

## Running a target locally

```sh
cd fuzz
cargo +nightly fuzz run html_parser -- -runs=10000
cargo +nightly fuzz run css_parser  -- -runs=10000
cargo +nightly fuzz run font_parser -- -runs=10000
cargo +nightly fuzz run image_icc   -- -runs=10000
cargo +nightly fuzz run woff2_decode -- -runs=10000
cargo +nightly fuzz run pdfsrc_place -- -runs=10000
```

`cargo fuzz build` works on stable (just compiles the harness binaries),
but `cargo fuzz run` strictly requires nightly.

## Long-run procedure (TODO — Issue 28+)

The §11.1 "10M+ iterations" acceptance threshold is the project-lifetime
total, not per-PR. Phase 1 ships the scaffolding only; the iteration
count accumulates through:

1. **`fuzz-short` CI job** (already wired in `.github/workflows/ci.yml`):
   runs each target for 60 seconds on Linux, nightly when `main` moved, on
   `workflow_dispatch`, and on a PR labelled `ci:heavy`. Conservative: the
   goal is catching obvious regressions, not exhausting the corpus.
2. **Nightly long-run job** (TODO, post-Phase-1): a scheduled GitHub
   Actions job runs each target for ~1 hour and uploads the resulting
   corpus + crashes as artefacts. Tracked against a follow-up issue.
3. **OSS-Fuzz integration** (v2, deferred per §9.10): once the engine is
   stable enough to commit to upstream fuzzing infrastructure, we file
   the OSS-Fuzz project request. Not Phase 1 scope.

## Corpus seeds

`fuzz/corpus/<target>/` starts empty — libFuzzer accumulates a coverage-
maximising corpus over time. Seeds harvested from real-world inputs (CSS
test suite fragments, public HTML smoke fixtures, the bundled font in
`crates/otisk/assets/`) are TODO; until then libFuzzer mutates from
scratch, which is fine for the 60-second-per-target CI budget but
suboptimal for the long-run job.

If a crash is found, it is written to `fuzz/artifacts/<target>/crash-*`
along with the input that triggered it. Reproduce with:

```sh
cargo +nightly fuzz run <target> fuzz/artifacts/<target>/crash-XXXX
```

## Acceptance gate

`cargo +nightly fuzz run <target> -- -runs=10000` exiting 0 is the
per-target sanity gate that ships with this scaffolding. The 10M-
iteration threshold is the *project lifetime* target — it is NOT a
per-PR gate, by design.
