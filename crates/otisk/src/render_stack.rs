//! The stack a render recurses on.
//!
//! The cascade, the box-tree build and layout recurse once or more per level
//! of element nesting. What a level costs is known within bounds (see
//! [`LEVEL_BYTES`]); what stack the caller's thread has is not: 2 MiB on a
//! spawned thread, 8 MiB on most main threads. So a document nested deeper
//! than any thread is sure to hold renders on a thread of its own, with a
//! stack sized from the document's depth.

/// Stack one level of element nesting is given.
///
/// The most expensive nestings measured, `inline-block` and `grid`, take
/// about 24 KiB per level in an unoptimised build on arm64; blocks, flex,
/// tables, floats and the rest about 15 KiB. The allowance leaves room for
/// other targets and for layout paths that grow.
#[cfg(not(target_arch = "wasm32"))]
const LEVEL_BYTES: usize = if cfg!(debug_assertions) {
    128 << 10
} else {
    64 << 10
};

/// Stack given to everything that does not grow with the nesting.
#[cfg(not(target_arch = "wasm32"))]
const BASE_BYTES: usize = 4 << 20;

/// Documents nested at most this deep render on the caller's thread. Real
/// documents do: they nest a couple of dozen levels.
#[cfg(not(target_arch = "wasm32"))]
const CALLER_THREAD_DEPTH: usize = 32;

/// Run `f`, which recurses over a document nested `depth` levels deep, on a
/// stack that holds it: the caller's, or for a deeper document a new
/// thread's. The thread is scoped, so `f` may borrow, and a panic in it
/// resumes on the caller's thread as if `f` had run there.
///
/// The stack is address space, not memory: the system backs only the pages
/// the recursion reaches.
///
/// # Errors
///
/// The system's error when it refuses the thread.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn with_stack_for<T: Send>(
    depth: usize,
    f: impl FnOnce() -> T + Send,
) -> std::io::Result<T> {
    if depth <= CALLER_THREAD_DEPTH {
        return Ok(f());
    }
    std::thread::scope(|scope| {
        let thread = std::thread::Builder::new()
            .name("otisk-deep-render".to_owned())
            .stack_size(BASE_BYTES + depth * LEVEL_BYTES)
            .spawn_scoped(scope, f)?;
        match thread.join() {
            Ok(value) => Ok(value),
            Err(payload) => std::panic::resume_unwind(payload),
        }
    })
}

/// There are no threads to choose from in wasm: the depth limit there is set
/// for the stack the module has.
#[cfg(target_arch = "wasm32")]
pub(crate) fn with_stack_for<T>(_depth: usize, f: impl FnOnce() -> T) -> std::io::Result<T> {
    Ok(f())
}
