//! Link settings for the wasm artefact.

/// Size of the wasm module's stack, in bytes.
///
/// The stack is a fixed region at the bottom of linear memory, 1 MiB unless
/// the linker is told otherwise. The engine's recursive passes take about
/// 5.3 KiB of it per nesting level in the release wasm build, so 1 MiB ran
/// out at about 190 nested elements. Running out traps, and a trapped
/// instance fails every later call until it is created again (GH #205).
///
/// The wasm build admits 128 levels (`MAX_DOM_DEPTH` in
/// `otisk/src/pipeline.rs`, which explains why it is lower than native),
/// about 0.7 MiB of this stack for nested blocks. 4 MiB leaves room for
/// layouts that cost several times more per level. The cost is 3 MiB more initial linear
/// memory; pages a render does not recurse into are never written.
///
/// Set here rather than in `.cargo/config.toml`, because an env `RUSTFLAGS`
/// (CI, the wasm test harnesses) replaces that file's flags, while a build
/// script's link argument applies to every build of this crate.
const WASM_STACK_BYTES: u32 = 4 << 20;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("wasm32") {
        println!("cargo:rustc-link-arg-cdylib=-zstack-size={WASM_STACK_BYTES}");
    }
}
