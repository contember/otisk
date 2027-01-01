# Docker

The `otisk` CLI ships as a container image built from the multi-stage
[`Dockerfile`](../Dockerfile) at the repo root. The entrypoint is `otisk`, so any
arguments you pass to `docker run` are forwarded straight to the CLI.

## Build

```bash
docker build -t otisk .
```

The build uses [cargo-chef](https://github.com/LukeMathWalker/cargo-chef) to
cache the dependency graph in its own layer: editing engine source recompiles
only the changed workspace crates, not the whole dependency tree. The first
build compiles all dependencies and takes a few minutes; later builds are fast.

The engine is pure Rust — there is no Chrome, pdfium, veraPDF, qpdf, libpng,
liblcms, or harfbuzz in the image (those are test-only tools in this repo). The
runtime stage is `debian:bookworm-slim` plus `ca-certificates` (needed only for
the engine's optional HTTP asset fetch).

## Run

The container's working directory is `/work`. Mount the directory that holds
your inputs there, and refer to files by their in-container path:

```bash
docker run --rm -v "$PWD:/work" otisk \
  render /work/page.html /work/page.css --out /work/page.pdf
```

A bare `docker run --rm otisk` prints the CLI help.

### Extra fonts (`--font-dir`)

The binary embeds a fallback font, so basic rendering needs no font files. To
use your own fonts (resolved from `@font-face src: url(...)`), mount a font
directory and point `--font-dir` at it:

```bash
docker run --rm \
  -v "$PWD:/work" \
  -v "$PWD/fonts:/fonts:ro" \
  otisk \
  render /work/page.html /work/page.css --out /work/page.pdf --font-dir /fonts
```

Other flags pass through identically: `--locale <BCP47>`, `--margins <mm>`.

### File ownership

The container runs as a non-root user (`uid 10001`), so files it writes into a
bind mount are owned by that uid on the host. On Linux, add `--user "$(id -u):$(id -g)"`
if you need the output owned by your host user.

## Published images

CI publishes to the GitHub Container Registry:

```
ghcr.io/contember/otisk          # the CLI
ghcr.io/contember/otisk-server   # the HTTP service
```

Tags produced by the `docker` and `docker-server` jobs in
[`.github/workflows/publish.yml`](../.github/workflows/publish.yml):

| Trigger                | Tags                                                        |
|------------------------|------------------------------------------------------------|
| push to `main`         | `latest`, `sha-<short>`                                     |
| push of a `vX.Y.Z` tag | `X.Y.Z`, `X.Y`, `latest`, `sha-<short>`                     |
| `workflow_dispatch`    | `sha-<short>`; from `main` also `latest`                    |

`latest` is whatever was built last, a release or a commit on `main`. Pin a
version for anything that has to stay the same:

```bash
docker run --rm -v "$PWD:/work" ghcr.io/contember/otisk:3.8.1 \
  render page.html page.css --out page.pdf
```

### Visibility

The images are meant to be pulled without a login. The workflow does not set
the visibility of a package: it is managed under the repo's **Packages → otisk
→ Package settings**, once per package. The `org.opencontainers.image.source`
label in the `Dockerfile` is what links the package to the repo.

## Static binaries

Every `v*` tag also builds standalone, statically linked Linux binaries for
`otisk` and `otisk-server` — no container, no glibc floor, no runtime
dependencies beyond `ca-certificates` (which `rustls-native-certs` reads at
runtime for the `s3` backend).

| Artifact | Arches |
|---|---|
| `otisk-vX.Y.Z-<arch>-linux-musl.tar.gz` | `x86_64`, `aarch64` |
| `otisk-server-vX.Y.Z-<arch>-linux-musl.tar.gz` | `x86_64`, `aarch64` |

Each ships a matching `.sha256`. They are attached to the GitHub Release for
the tag, and the same files are uploaded as workflow artifacts on a manual
dispatch run (named by short SHA instead of tag).

`aarch64` is cross-compiled with [`cross`](https://github.com/cross-rs/cross),
which compiles **natively for the target inside a toolchain container** — it
does not emulate — so the arm leg costs roughly what the x86 leg does. The
`Cross.toml` at the repo root passes the version-stamp variables into that
container; without it they arrive empty and the binary silently reports
`+dev` (see below).

> **The Docker images are still `amd64` only.** Multi-arch images are the
> harder half: the image builds Rust *inside* the Dockerfile, so a `linux/arm64`
> image under buildx+QEMU emulates the whole compile — on the order of an hour.
> Doing it properly means restructuring the image to consume the prebuilt
> binaries above instead of compiling in-image, which changes what the
> Dockerfile *is*. On Apple Silicon, the `aarch64` tarball is the fast path
> today; the emulated image is correct but slow (the engine is deterministic,
> so an emulated render is slow, never wrong).

### Both binaries say what they are

```console
$ otisk --version
otisk 3.8.1
$ otisk-server --version
otisk-server 3.8.1 (9f3c1ab…)
```

Both report `ENGINE_VERSION`, the same constant `/healthz` and the WASM
`engine_version()` export read, so the three cannot drift.

### The version stamp is asserted, not assumed

v1.6.1 shipped tarballs that reported `1.1.0+dev` because the build args never
reached the binaries job — a completely green pipeline next to an artifact
that could not say what version it was. On every tag the workflow now **runs
each built binary and compares what it reports**, failing the job if the
release version is missing. aarch64 runs under `qemu-user`; both binaries are
static musl, so that needs no sysroot.

Executing rather than grepping the file is deliberate. A grep proves the bytes
exist *somewhere*, not that the constant carries them — and rustc embeds
dependency paths like `.../clap_lex-1.1.0/src/lib.rs`, so tagging a version
that any dependency also carries would pass a grep on a completely unstamped
binary. That is a false pass on precisely the bug the check exists to catch.

This matters because the failure mode is invisible otherwise:
`ENGINE_VERSION` is an `option_env!` resolved at compile time, and an empty
value counts as absent — so a lost variable produces a wrong answer, not an
error. A dispatch (non-tag) build is left deliberately unstamped and reports
`<cargo-version>+dev`, which is the honest label for it.

### Downloading a binary

Release assets need no login. `VER` is a tag from the
[releases page](https://github.com/contember/otisk/releases):

```bash
VER=vX.Y.Z
BASE="https://github.com/contember/otisk/releases/download/$VER"
curl -fsSLO "$BASE/otisk-server-$VER-aarch64-linux-musl.tar.gz"
curl -fsSLO "$BASE/otisk-server-$VER-aarch64-linux-musl.tar.gz.sha256"
sha256sum -c "otisk-server-$VER-aarch64-linux-musl.tar.gz.sha256"
tar xzf "otisk-server-$VER-aarch64-linux-musl.tar.gz"
```

## Releases

[`.github/workflows/publish.yml`](../.github/workflows/publish.yml) is the single
coordinated release workflow. A `v*` git tag publishes everything together, at
the same version:

- the two Docker images to ghcr (`docker` and `docker-server` jobs),
- the raster-preview WASM bundle to public npm as
  [`@otisk/preview`](https://www.npmjs.com/package/@otisk/preview) (`wasm` job),
- the Linux binaries to the GitHub Release (`binaries` job).

Cut a release:

```bash
git tag v1.2.3 && git push origin v1.2.3
```

This produces `ghcr.io/contember/otisk:1.2.3` and
`ghcr.io/contember/otisk-server:1.2.3` (plus `1.2`, `latest` and
`sha-<short>`), `@otisk/preview@1.2.3` on npm, and the binaries on the
releases page.

### The jobs

| Job             | Runs on                            | Publishes                                                                    |
|-----------------|------------------------------------|------------------------------------------------------------------------------|
| `docker`        | `main` push · `v*` tag · dispatch  | `ghcr.io/contember/otisk` (tags per the table above)                           |
| `docker-server` | `main` push · `v*` tag · dispatch  | `ghcr.io/contember/otisk-server`, same tagging                                 |
| `wasm`          | **`v*` tag only** (`if:` job gate) | `@otisk/preview@X.Y.Z` to npmjs.com (preview + sRGB document PDF build, with `/slim`, see below)           |
| `binaries`      | **`v*` tag · dispatch**            | musl tarballs for `x86_64` + `aarch64` → the GitHub Release (see above)        |

`binaries` skips plain `main` pushes on purpose: the docker jobs already smoke
the same `--profile otisk-release --locked` build on every push, so a per-push
binary build would mostly duplicate that signal at real Actions cost.

The `wasm` job is tag-gated because npm versions are immutable — it must not run
on every `main` push. It

1. builds the package with `crates/otisk-wasm/npm/build-package.sh`: two
   `wasm-pack` builds, `--no-default-features --features raster-preview,document-pdf`
   for `@otisk/preview` and the same plus `external-data` for
   `@otisk/preview/slim`, then the committed `npm/package.json` manifest (the
   `@otisk/preview` identity, since wasm-pack regenerates the manifest from the
   `otisk-wasm` crate name), the licences, and the slim entry and data files;
2. stamps the version from the tag (`vX.Y.Z` → `X.Y.Z`);
3. packs it, unpacks it and tests the result in Node with
   `crates/otisk-wasm/npm/test-package.sh`;
4. runs `npm publish --access public`.

The `npm-package` job in `ci.yml` runs steps 1 and 3 nightly, on dispatch and
on a PR labelled `ci:heavy`.

`--no-default-features` is load-bearing (Issue 483). Without it the default
feature set comes along, `pdf-export` turns on, and the published package
exports `render_pdf`, which takes a CMYK output intent and claims PDF/X-4: a
browser-made print master. The bundle's PDF export is `document-pdf` instead
(Issue 489), always sRGB and always PDF/A-2b. Print masters come from
`otisk-server`. `crates/otisk/tests/issue_483_preview_bundle_surface.rs` fails
if a build loses either flag.

Every job runs only in `contember/otisk`, so a fork's tags and pushes publish
nothing.

### Credentials: none stored

**No release secret is configured, and none is needed.** Both publishes
authenticate without a long-lived credential:

| Publish | How it authenticates |
|---|---|
| ghcr Docker images | the built-in `GITHUB_TOKEN` (`packages: write`) |
| `@otisk/preview` on npm | **OIDC trusted publishing** — no token at rest |

The `wasm` job requests a GitHub OIDC token (`id-token: write`), which npm
exchanges for a short-lived, single-publish credential and uses to attach build
provenance automatically.

**One-time setup on npmjs.com** (recorded here because it lives outside this
repo and is invisible from the code): the `@otisk/preview`
package → Settings → Trusted Publisher → GitHub Actions, naming the repo
`contember/otisk` and workflow `.github/workflows/publish.yml`, with
**no environment**. If that configuration is removed or the workflow path
changes, the publish fails with an auth error and the fix is here, not in a
secret.

Trusted publishing needs **npm ≥ 11.5.1**, which the job installs explicitly
rather than relying on whatever the Node image ships.
