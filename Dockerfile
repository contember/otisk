# syntax=docker/dockerfile:1
#
# otisk — multi-stage build for the `otisk` CLI (HTML+CSS → PDF/X-4).
#
# The engine is pure Rust: pdfium / Chrome / veraPDF / qpdf are TEST-only and
# are not build or runtime dependencies of `otisk`. A fallback font is embedded
# in the binary, so no font files are needed at runtime for basic rendering;
# mount extra fonts and point `--font-dir` at them (see docs/docker.md).
#
# Dependency-layer caching uses cargo-chef: the dependency graph is "cooked"
# from a recipe in a layer that only invalidates when manifests / Cargo.lock
# change, so editing engine source does not rebuild the whole dep tree.

# `rust:1-slim-bookworm` tracks the latest stable Rust, matching CI (which
# builds with rolling stable). Pin to a concrete minor (e.g. `1.85`) if you
# need build reproducibility, but it must be >= 1.85 — cargo-chef's dep tree
# requires the edition2024 cargo feature (stabilised in Rust 1.85).
ARG RUST_VERSION=1
ARG DEBIAN_RELEASE=bookworm

# ---------------------------------------------------------------------------
# Stage 0: chef — pin cargo-chef on top of the toolchain image.
# ---------------------------------------------------------------------------
FROM rust:${RUST_VERSION}-slim-${DEBIAN_RELEASE} AS chef
WORKDIR /app
# cargo-chef discovers workspace members from the manifests; it does not need
# any C toolchain. `otisk` + the otisk engine crates + the vendored SVG crates are
# pure Rust (verified: no `*-sys` C-linking crate in `cargo tree -p otisk-cli`).
RUN cargo install cargo-chef --locked --version ^0.1

# ---------------------------------------------------------------------------
# Stage 1: planner — compute the dependency recipe.
# ---------------------------------------------------------------------------
FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

# ---------------------------------------------------------------------------
# Stage 2: builder — cook deps (cached), then build the real `otisk` binary.
# ---------------------------------------------------------------------------
FROM chef AS builder
COPY --from=planner /app/recipe.json recipe.json
# Cook ONLY the dependencies needed by `otisk` (-p otisk-cli). This layer is
# cached and only rebuilds when recipe.json changes (i.e. a manifest or
# Cargo.lock edit), so source-only changes skip straight to the final
# `cargo build` below.
# NOTE: no `--locked` here. `chef cook` builds against skeleton manifests
# (empty `src/`) whose trimmed dependency lists make cargo want to rewrite the
# lock file, which `--locked` forbids. The recipe already pins the exact
# dependency versions from the committed Cargo.lock, so the cooked deps are
# still reproducible. The real `cargo build` below restores `--locked`.
# `--profile otisk-release` (NOT `--release`): the workspace `release` profile is
# tuned for the smallest `@otisk/preview` WASM bundle (opt-level = "s"); the
# native `otisk` binary opts into the dedicated `otisk-release` profile instead,
# which inherits release's LTO/strip but restores opt-level = 3 for full runtime
# speed. See the profile rationale in the root Cargo.toml. The cook and build
# steps MUST use the same profile or the cooked dependency layer is a cache miss.
RUN cargo chef cook --profile otisk-release -p otisk-cli --recipe-path recipe.json
# Now bring in the full source and build the binary. Deps are already compiled,
# so this step only recompiles the workspace crates that actually changed.
# `strip = true` is set on the profile, so no manual `strip` step is needed; the
# artefact lands in target/otisk-release/ (cargo names the dir after the profile).
COPY . .
# Issue 486 — stamp the release version + commit into the binary, exactly as
# `Dockerfile.server` has since Issue 467. Without this the image's `otisk
# --version` reports `<cargo-version>+dev` no matter what tag built it, which
# is what every CLI image up to and including v2.0.0 did. Both default to
# empty, in which case the engine reports `+dev` / `unknown` rather than
# claiming a release it is not.
#
# Declared AFTER `chef cook` on purpose: an ARG invalidates every layer below
# it, so putting these above the dependency layer would make each new tag
# rebuild the whole dep tree.
ARG OTISK_RELEASE_VERSION=""
ARG OTISK_BUILD_SHA=""
RUN OTISK_RELEASE_VERSION="${OTISK_RELEASE_VERSION}" OTISK_BUILD_SHA="${OTISK_BUILD_SHA}" \
    cargo build -p otisk-cli --profile otisk-release --locked

# ---------------------------------------------------------------------------
# Stage 3: runtime — slim Debian with just the binary + ca-certificates.
# ---------------------------------------------------------------------------
# debian:bookworm-slim is the safe glibc base. `ca-certificates` is required
# only for the engine's optional HTTP asset fetch (the `http` feature); it is
# tiny and harmless to include. A distroless cc base would be leaner but loses
# a shell for debugging mounted-volume issues, so we keep debian-slim.
FROM debian:${DEBIAN_RELEASE}-slim AS runtime

LABEL org.opencontainers.image.source=https://github.com/contember/otisk
LABEL org.opencontainers.image.title=otisk
LABEL org.opencontainers.image.description="otisk — HTML+CSS to PDF/X-4 rendering engine (otisk CLI)"
LABEL org.opencontainers.image.licenses=Apache-2.0

RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/*

# Non-root user. `/work` is the default WORKDIR for mounted inputs/outputs.
RUN useradd --create-home --uid 10001 otisk \
 && mkdir -p /work \
 && chown otisk:otisk /work
# The image is a binary distribution, so it carries the license and NOTICE
# (Apache-2.0 §4) and the notices its third-party components require, the
# MPL-2.0 source pointer (cssparser, selectors) included.
COPY LICENSE NOTICE THIRD-PARTY-NOTICES.md /usr/share/doc/otisk/
COPY --from=builder /app/target/otisk-release/otisk /usr/local/bin/otisk

USER otisk
WORKDIR /work

# ENTRYPOINT is the bare binary so `docker run <image> render a.html a.css
# --out a.pdf` appends cleanly as `otisk render …`.
ENTRYPOINT ["otisk"]
# No CMD: with `arg_required_else_help`, a bare `docker run <image>` prints
# the CLI help.
