//! Stand-in for the `http` module on wasm (GH #81).
//!
//! [`HttpResolver`] wraps `ureq`, a blocking socket client. A browser has no
//! sockets, and `ureq`'s TLS stack does not compile for wasm, so `lib.rs`
//! swaps this file in on wasm and the build stops here with a message that
//! names this crate's constraint instead of an error from inside a
//! dependency.

compile_error!(
    "the `http` feature (HttpResolver) is host-only and cannot be built for \
     wasm: it opens TCP sockets. Fetch assets in JS and pass them in through \
     an in-memory resolver instead."
);

/// Never constructed. It only keeps the crate's `pub use http::HttpResolver`
/// resolving, so the `compile_error!` above is the only error reported.
pub enum HttpResolver {}
