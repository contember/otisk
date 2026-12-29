//! Issue 486 — the published images must report the release they are.
//!
//! `otisk::ENGINE_VERSION` reads `option_env!("OTISK_RELEASE_VERSION")` and
//! falls back to `<cargo-version>+dev`. The fallback is deliberate — a build
//! that is not a release must not claim to be one — but it means an image
//! whose build never received the value is **indistinguishable from a
//! development build**, and says so quietly rather than failing.
//!
//! That is exactly what happened. `Dockerfile.server` took the stamp in Issue
//! 467; the CLI `Dockerfile` never did, and the `docker` job passed no
//! `build-args` at all. Every CLI image from the first one through **v2.0.0**
//! reports `1.1.0+dev`, including the ones built from `v*` tags. Nothing was
//! red: the workflow succeeded, the image worked, and the only symptom was a
//! version string nobody diffs.
//!
//! The `binaries` job already learned this in Issue 471 and guards by
//! **running** each binary and reading back what it says. This file is the
//! cheap half of the same guard — it fails in a PR, before a tag exists —
//! and asserts three things that must all hold or the stamp silently stops
//! arriving:
//!
//! 1. each Dockerfile **declares** both ARGs,
//! 2. each Dockerfile **passes them to the compiler** (declaring an ARG and
//!    not forwarding it is the failure mode with no visible difference), and
//! 3. each docker job **passes both build-args** and **runs the pushed image**
//!    to read the version back.
//!
//! It cannot prove the stamp arrives — only executing the artefact can, which
//! is what the workflow step in (3) is for. It proves the wiring that makes
//! arrival possible is still present.

use std::path::{Path, PathBuf};

/// The two images this repo publishes, as (Dockerfile, workflow job, package).
const IMAGES: [(&str, &str, &str); 2] = [
    ("Dockerfile", "docker", "otisk-cli"),
    ("Dockerfile.server", "docker-server", "otisk-server"),
];

const RELEASE_ARG: &str = "OTISK_RELEASE_VERSION";
const SHA_ARG: &str = "OTISK_BUILD_SHA";

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/otisk has a workspace parent")
        .to_path_buf()
}

fn read(rel: &str) -> String {
    let path = workspace_root().join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()))
}

/// The body of one top-level job in `publish.yml`.
///
/// Jobs are the only two-space-indented keys under `jobs:`, so the body runs
/// from `  <name>:` to the next line at that indentation.
fn publish_job(name: &str) -> String {
    let workflow = read(".github/workflows/publish.yml");
    let header = format!("  {name}:");
    let start = workflow
        .find(&header)
        .unwrap_or_else(|| panic!("publish.yml has no `{header}` job"));
    let rest = &workflow[start + header.len()..];
    let end = rest
        .lines()
        .scan(0usize, |offset, line| {
            let here = *offset;
            *offset += line.len() + 1;
            Some((here, line))
        })
        .find(|(_, line)| {
            line.starts_with("  ")
                && !line.starts_with("   ")
                && line.trim_start().starts_with(|c: char| c.is_alphanumeric())
        })
        .map(|(offset, _)| offset)
        .unwrap_or(rest.len());
    rest[..end].to_string()
}

/// A Dockerfile must declare both ARGs — an undeclared `${VAR}` in a `RUN`
/// expands to nothing, with no warning.
#[test]
fn each_dockerfile_declares_the_stamp_args() {
    for (dockerfile, _, _) in IMAGES {
        let text = read(dockerfile);
        for arg in [RELEASE_ARG, SHA_ARG] {
            assert!(
                text.lines()
                    .map(str::trim)
                    .any(|l| l.starts_with(&format!("ARG {arg}"))),
                "{dockerfile} does not declare `ARG {arg}`.\n\
                 Without the declaration, `${{{arg}}}` in the build `RUN` expands to the empty \
                 string and `option_env!` treats empty as absent — the image builds, runs, and \
                 reports `<cargo-version>+dev` while carrying a release. That was the state of \
                 the CLI image through v2.0.0 (Issue 486).",
            );
        }
    }
}

/// Declaring the ARGs is half of it: the build command must forward them into
/// the compiler's environment, or `option_env!` still sees nothing.
#[test]
fn each_dockerfile_forwards_the_stamp_to_cargo() {
    for (dockerfile, _, package) in IMAGES {
        let text = read(dockerfile);
        let build_line = text
            .replace("\\\n", " ")
            .lines()
            .map(str::trim)
            .find(|l| l.contains("cargo build") && l.contains(package))
            .map(str::to_owned)
            .unwrap_or_else(|| panic!("{dockerfile} has no `cargo build` line naming `{package}`"));

        for arg in [RELEASE_ARG, SHA_ARG] {
            assert!(
                build_line.contains(&format!("{arg}=\"${{{arg}}}\"")),
                "{dockerfile}'s build command does not forward `{arg}` to cargo:\n  {build_line}\n\
                 A declared-but-unforwarded ARG looks correct in review and stamps nothing. \
                 Forward it on the `RUN` line itself, as `Dockerfile.server` does.",
            );
        }
    }
}

/// The workflow must pass both build-args, on both images.
#[test]
fn each_docker_job_passes_the_build_args() {
    for (_, job_name, _) in IMAGES {
        let job = publish_job(job_name);
        assert!(
            job.contains("build-args:"),
            "publish.yml's `{job_name}` job passes no `build-args:` at all. That is the Issue \
             486 defect verbatim: the Dockerfile can declare and forward the ARGs perfectly and \
             still receive nothing, because the workflow never sends them.",
        );
        for arg in [RELEASE_ARG, SHA_ARG] {
            assert!(
                job.contains(&format!("{arg}=")),
                "publish.yml's `{job_name}` job does not pass `{arg}` as a build-arg.",
            );
        }
        assert!(
            job.contains("startsWith(github.ref, 'refs/tags/v')"),
            "publish.yml's `{job_name}` job must gate the version stamp on a `v*` tag — a \
             `main` build is not a release and must keep reporting `+dev`.",
        );
    }
}

/// Wiring can be right and the value still not arrive (Issue 471's `cross`
/// env-var whitelist did exactly that). Each job must read the version back
/// out of the artefact it just pushed.
#[test]
fn each_docker_job_reads_the_version_back_from_the_pushed_image() {
    for (_, job_name, _) in IMAGES {
        let job = publish_job(job_name);
        assert!(
            job.contains("docker run --rm") && job.contains("--version"),
            "publish.yml's `{job_name}` job never runs the image it pushed.\n\
             Issue 471 established the rule for the release binaries and Issue 486 applied it \
             here: build args that do not reach the compiler produce a GREEN pipeline next to an \
             unstamped artefact, and nothing upstream of the artefact can see it. Grepping the \
             image for the version string does not substitute — rustc embeds dependency paths \
             carrying version numbers, so a grep can pass on a completely unstamped binary.",
        );
    }
}
