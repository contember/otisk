//! The one recursive `cargo build` of `otisk-wasm` that the wasm test
//! harnesses (`wasm_parity`, `issue_139_wasm_perf`) instantiate in wasmtime.
//!
//! Shared because the build has to match the bundle that ships, and two
//! hand-copied versions drifted: `+simd128` (see `.cargo/config.toml`) was
//! added to one and not the other, and `otisk-wasm`'s guard failed the
//! Linux-only perf harness on main.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Compile `otisk-wasm` to `wasm32-unknown-unknown` with the
/// `parity_export` feature on, into a dedicated `target-dir` so the
/// recursive cargo never contends with the outer test's lock.
///
/// We always rebuild rather than mtime-check. The build is `--release`
/// which is slow on a cold cache (~25 s on a 2024 M-class laptop), but
/// every subsequent run on the same checkout is near-instant because
/// the recursive cargo's own incremental cache lives at
/// `target/otisk-wasm-parity/`.
#[allow(dead_code)] // `wasm_slim` names its features itself.
pub fn build_parity_wasm(workspace_root: &Path) -> PathBuf {
    build_wasm(workspace_root, "parity_export")
}

/// [`build_parity_wasm`] with other features. The next build puts its module
/// at the same path, so read one before asking for another.
pub fn build_wasm(workspace_root: &Path, features: &str) -> PathBuf {
    let target_dir = workspace_root.join("target").join("otisk-wasm-parity");
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let mut command = Command::new(&cargo);
    // `.cargo/config.toml` gives every wasm32 build `+simd128`, the flag the
    // published bundle ships with, but an inherited env `RUSTFLAGS` (CI sets
    // `-D warnings`) replaces that list. Re-append it so these harnesses
    // measure the bundle that ships; `otisk-wasm` refuses to build without it.
    if let Ok(flags) = std::env::var("RUSTFLAGS") {
        command.env("RUSTFLAGS", format!("{flags} -C target-feature=+simd128"));
    }
    let status = command
        .arg("build")
        .arg("--target")
        .arg("wasm32-unknown-unknown")
        .arg("--release")
        .arg("--locked")
        .arg("-p")
        .arg("otisk-wasm")
        // `--no-default-features` strips the `bindgen` default feature so the
        // resulting artefact does NOT carry the wasm-bindgen JS glue
        // (`__wbindgen_describe*` imports). With both features off we get
        // exactly one entry point: the raw C-ABI `render_pdf_raw`.
        .arg("--no-default-features")
        .arg("--features")
        .arg(features)
        .arg("--target-dir")
        .arg(&target_dir)
        .current_dir(workspace_root)
        .status()
        .expect("failed to invoke cargo for WASM build");
    assert!(
        status.success(),
        "cargo build (wasm32) for otisk-wasm --features {features} failed",
    );
    target_dir
        .join("wasm32-unknown-unknown")
        .join("release")
        .join("otisk_wasm.wasm")
}
