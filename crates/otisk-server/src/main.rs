//! `otisk-server` binary entry point — a thin wrapper that initialises
//! tracing, reads [`otisk_server::config::Config`] from the environment, and
//! hands off to [`otisk_server::serve`]. All the logic lives in the library
//! crate so integration tests can drive the router directly.

use otisk_server::config::Config;

fn main() -> std::process::ExitCode {
    // Issue 471 — `--version` (and `-V`) print the build's identity and exit.
    //
    // The server had no CLI surface at all, so the ONLY way to ask a binary
    // what it was involved starting it, binding a port, and calling
    // `/healthz`. That is a poor answer for an operator holding a tarball, and
    // an impossible one for a release pipeline that wants to verify the
    // version stamp landed in an artifact before publishing it.
    //
    // Hand-rolled rather than pulling `clap` in for two flags: this crate has
    // no other CLI surface, and the whole point is that it takes its
    // configuration from the environment.
    if std::env::args()
        .skip(1)
        .any(|a| a == "--version" || a == "-V")
    {
        println!(
            "otisk-server {} ({})",
            otisk::ENGINE_VERSION,
            otisk::ENGINE_BUILD
        );
        return std::process::ExitCode::SUCCESS;
    }

    init_tracing();
    let config = Config::from_env();

    // A multi-threaded runtime: axum's reactor plus the `spawn_blocking` pool
    // the synchronous, CPU-bound renders run on.
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            tracing::error!(%err, "failed to build tokio runtime");
            return std::process::ExitCode::FAILURE;
        }
    };

    match runtime.block_on(otisk_server::serve(config)) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!(%err, "server exited with error");
            std::process::ExitCode::FAILURE
        }
    }
}

/// Structured logging via `tracing-subscriber`. Verbosity is read from
/// `OTISK_LOG` (falling back to `RUST_LOG`, then a sane `info` default), so
/// operators tune it without a redeploy.
fn init_tracing() {
    use tracing_subscriber::{fmt, EnvFilter};

    let filter = std::env::var("OTISK_LOG")
        .or_else(|_| std::env::var("RUST_LOG"))
        .map(EnvFilter::new)
        .unwrap_or_else(|_| EnvFilter::new("otisk_server=info,tower_http=info,warn"));

    fmt().with_env_filter(filter).with_target(true).init();
}
