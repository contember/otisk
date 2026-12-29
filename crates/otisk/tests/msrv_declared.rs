//! Issue 482 — the MSRV **declaration** gate.
//!
//! `docs/versioning.md` §1.1 lists the MSRV alongside the public Rust
//! API and the output format as a covered SemVer surface. The other
//! two have gates (`public_api.snapshot`, the byte-identity corpus);
//! until this file existed the MSRV had none, and the consequence was
//! measurable: `[workspace.package] rust-version` said `1.75`, exactly
//! **one** of the 27 workspace members (`otisk-server`) actually
//! inherited it, and the number itself had not been true for many
//! releases.
//!
//! ## The trap this closes
//!
//! `[workspace.package]` is **not** inherited implicitly. Writing
//!
//! ```toml
//! [workspace.package]
//! rust-version = "1.88"
//! ```
//!
//! in the root manifest does nothing for a member crate unless that
//! member's own `[package]` block says
//!
//! ```toml
//! rust-version.workspace = true
//! ```
//!
//! A crate that forgets the opt-in compiles and tests exactly like one
//! that remembers, so nothing about ordinary work reveals the gap. It
//! is invisible in every signal the project already watches — which is
//! why 24 crates could sit in that state indefinitely.
//!
//! Two further things follow from a *declared* MSRV, and both are
//! silent while it is missing:
//!
//! * `clippy::incompatible_msrv` can flag our own use of a `std` API
//!   newer than the floor. With no declaration there is nothing to
//!   compare against, so `parse.rs`'s `usize::is_multiple_of` (Rust
//!   1.87) sat under a declared `1.75` unremarked.
//! * MSRV-gated *suggestion* lints stop proposing APIs the floor does
//!   not have.
//!
//! ## What this test checks, and what it deliberately does not
//!
//! It checks **declaration**, which is answerable in-tree for free:
//! `cargo metadata` reports the resolved `rust_version` per package, so
//! a member that drops the opt-in is named here with the line to add.
//! It also checks that `docs/versioning.md` still quotes the number the
//! manifests actually declare, because a doc that disagrees with the
//! tree is the failure mode this whole issue is about.
//!
//! It does **not** check *compilation* drift — whether the code still
//! builds on the declared floor. That needs a real toolchain at the
//! MSRV, i.e. a CI job; see the Issue 482 ledger for why that job was
//! not added and what covers the gap instead.
//!
//! Both assertions are quiet under ordinary work: adding a crate that
//! inherits, or editing any Rust source, cannot trip them.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The MSRV the workspace declares.
///
/// `otisk` inherits `[workspace.package] rust-version`, so cargo hands
/// the workspace's own number to this test at compile time. Reading it
/// from the environment rather than re-parsing the root manifest means
/// the expected value cannot drift from the declared one.
const WORKSPACE_MSRV: &str = env!("CARGO_PKG_RUST_VERSION");

/// Members allowed to differ from `WORKSPACE_MSRV`, each with the
/// reason and the expected value.
///
/// A deliberate override is legitimate — a crate with a genuinely
/// higher floor should say so rather than quietly falsify the
/// workspace number. Listing it here keeps the exception explicit and
/// reviewable instead of turning the gate into a rubber stamp.
///
/// `None` means "no declaration at all is accepted for this crate".
const EXCEPTIONS: &[(&str, Option<&str>, &str)] = &[(
    "svg2pdf",
    None,
    "vendored verbatim from github.com/typst/svg2pdf @ 6e59bef so upstream \
     cherry-picks apply without conflict; the project forbids edits under \
     `crates/svg2pdf/`. It is `publish = false` and ships inside `otisk`, whose \
     own declaration covers the build.",
)];

/// The workspace root — `CARGO_MANIFEST_DIR` is `crates/otisk`.
fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/otisk has a workspace parent")
        .to_path_buf()
}

/// `cargo metadata --no-deps` for the workspace, as raw JSON.
///
/// `--no-deps` keeps this to the member manifests (no registry
/// resolution, no network) and `--locked` makes a stale `Cargo.lock`
/// an error here rather than a silent re-resolve.
fn workspace_metadata() -> serde_json::Value {
    let out = Command::new(env!("CARGO"))
        .current_dir(workspace_root())
        .args(["metadata", "--format-version", "1", "--no-deps", "--locked"])
        .output()
        .expect("`cargo metadata` failed to launch");
    assert!(
        out.status.success(),
        "`cargo metadata --no-deps --locked` exited {:?}:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr),
    );
    serde_json::from_slice(&out.stdout).expect("`cargo metadata` emitted valid JSON")
}

/// Every workspace member declares an MSRV, and it is the workspace's
/// unless the crate is a listed, justified override.
#[test]
fn every_workspace_member_declares_the_msrv() {
    let metadata = workspace_metadata();
    let packages = metadata["packages"]
        .as_array()
        .expect("`packages` is an array");
    // `members = ["crates/*"]`, so every crate directory is a member.
    let members = std::fs::read_dir(workspace_root().join("crates"))
        .expect("crates/ is readable")
        .filter(|entry| {
            entry
                .as_ref()
                .is_ok_and(|e| e.path().join("Cargo.toml").is_file())
        })
        .count();
    assert_eq!(
        packages.len(),
        members,
        "`cargo metadata --no-deps` returned {} packages but crates/ holds {members} \
         member manifests, so this run did not see the whole workspace",
        packages.len(),
    );

    let mut failures: Vec<String> = Vec::new();

    for package in packages {
        let name = package["name"].as_str().expect("package has a name");
        let declared = package["rust_version"].as_str();
        let exception = EXCEPTIONS
            .iter()
            .find(|(crate_name, _, _)| *crate_name == name);

        let (expected, why) = match exception {
            Some((_, expected, why)) => (*expected, Some(*why)),
            None => (Some(WORKSPACE_MSRV), None),
        };

        if declared == expected {
            continue;
        }

        failures.push(if let Some(why) = why {
            // A listed exception that no longer matches its entry.
            format!(
                "`{name}` is a listed MSRV exception expecting {expected:?} but declares \
                 {declared:?}. Update the `EXCEPTIONS` entry in {this_file} (or drop it, \
                 if the crate now matches the workspace) — the recorded reason is: {why}",
                this_file = file!(),
            )
        } else if let Some(got) = declared {
            format!(
                "`{name}` declares rust-version = \"{got}\", but the workspace declares \
                 \"{WORKSPACE_MSRV}\". Either replace the literal with \
                 `rust-version.workspace = true` in `crates/{name}/Cargo.toml`, or — if \
                 the crate genuinely has a higher floor — add it to `EXCEPTIONS` in \
                 {this_file} with the reason.",
                this_file = file!(),
            )
        } else {
            // The common case: a member forgot to opt in.
            format!(
                "`{name}` declares no MSRV. `[workspace.package]` is NOT inherited \
                 implicitly — add this line to the `[package]` block of \
                 `crates/{name}/Cargo.toml`:\n\
                 \n    rust-version.workspace = true\n\
                 \n(the workspace declares rust-version = \"{WORKSPACE_MSRV}\")",
            )
        });
    }

    assert!(
        failures.is_empty(),
        "MSRV declaration gate (Issue 482) — {} crate(s) are wrong:\n\n{}\n\n\
         The MSRV is a covered SemVer surface (docs/versioning.md §1.1); a member \
         that declares nothing is a hole in it, and it is invisible in every other \
         signal the project watches. Re-run:\n\
         \n    cargo test -p otisk --test msrv_declared\n",
        failures.len(),
        failures.join("\n\n"),
    );
}

/// `docs/versioning.md` quotes the MSRV the manifests actually declare.
///
/// §1.1 puts the MSRV under the SemVer contract and §4 states the
/// number. Before Issue 482 the doc said `1.75` while the tree could
/// not build below `1.88` — the exact shape of drift this file exists
/// to prevent, so the doc is checked with the manifests.
#[test]
fn versioning_doc_quotes_the_declared_msrv() {
    let path = workspace_root().join("docs").join("versioning.md");
    let doc = std::fs::read_to_string(&path).expect("docs/versioning.md is readable");
    let expected = format!("The current MSRV is **Rust {WORKSPACE_MSRV}**");

    assert!(
        doc.contains(&expected),
        "docs/versioning.md §4 does not say `{expected}`.\n\
         The workspace declares rust-version = \"{WORKSPACE_MSRV}\" \
         (root Cargo.toml, `[workspace.package]`), so §4's opening sentence must \
         quote that number verbatim (the number is what is matched, not the \
         sentence's prose). Fix the doc — or, if the MSRV moved deliberately, fix \
         it AND record the move per §4's own bump policy.",
    );
}
