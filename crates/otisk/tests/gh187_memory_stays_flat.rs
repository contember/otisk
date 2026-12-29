//! GH #187: rendering the same document again and again keeps the heap
//! flat.
//!
//! Every render used to keep a copy of each font it parsed: the bundled
//! fallback set, every `@font-face` font and every font registered on the
//! engine. A long-lived engine (`@otisk/preview` in an editor, a server
//! process) grew by 2 to 5 MB a render until it ran out of memory.
//!
//! This binary counts live heap bytes with its own global allocator, renders
//! each case a few times so one-time state settles (the bundled faces, the
//! hyphenation dictionaries, the bounded image caches), then renders it a
//! few hundred times more and asserts the heap did not grow. Wasm has the
//! same check on a real instance in `wasm_long_lived_instance.rs`.
//!
//! One `#[test]` on purpose: tests in a binary run on parallel threads and
//! share the allocator, so a second test would show up in the count.

// The counting allocator is the one place this file needs `unsafe`: a
// `GlobalAlloc` impl that forwards to `System`.
#![allow(unsafe_code)]

#[path = "support/fixture_assets.rs"]
mod fixture_assets;

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, Ordering};

use otisk::Engine;

/// Bytes currently allocated through the global allocator.
static LIVE: AtomicIsize = AtomicIsize::new(0);

struct Counting;

// SAFETY: every method forwards to `System` with the caller's arguments
// unchanged, so `System`'s guarantees carry over; the counter is a side
// effect only.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded unchanged (see the impl).
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            LIVE.fetch_add(layout.size() as isize, Ordering::Relaxed);
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded unchanged (see the impl).
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            LIVE.fetch_add(layout.size() as isize, Ordering::Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: forwarded unchanged (see the impl).
        unsafe { System.dealloc(ptr, layout) };
        LIVE.fetch_sub(layout.size() as isize, Ordering::Relaxed);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: forwarded unchanged (see the impl).
        let new = unsafe { System.realloc(ptr, layout, new_size) };
        if !new.is_null() {
            LIVE.fetch_add(
                new_size as isize - layout.size() as isize,
                Ordering::Relaxed,
            );
        }
        new
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Renders before the baseline is taken.
const WARM_UP: usize = 5;
/// Renders measured against the baseline.
const RENDERS: usize = 200;
/// Allowed growth over [`RENDERS`]. Before the fix the smallest case kept
/// about 2 MB a render, so any per-render leak of a font is far above this.
const SLACK_BYTES: isize = 256 << 10;

/// Heap growth across [`RENDERS`] calls of `render`, after [`WARM_UP`].
fn growth(render: &mut dyn FnMut()) -> isize {
    for _ in 0..WARM_UP {
        render();
    }
    let before = LIVE.load(Ordering::Relaxed);
    for _ in 0..RENDERS {
        render();
    }
    LIVE.load(Ordering::Relaxed) - before
}

/// A named render to repeat.
type Case<'a> = (&'static str, Box<dyn FnMut() + 'a>);

const HELLO: &str = "<p>Hello, Příliš žluťoučký kůň</p>";

/// Two of the static Noto Sans instances, through `@font-face`.
const FONT_FACE_CSS: &str = r#"
@font-face { font-family: "Ladder"; font-weight: 400; src: url("assets/noto-weights/NotoSans-Regular.ttf"); }
@font-face { font-family: "Ladder"; font-weight: 700; src: url("assets/noto-weights/NotoSans-Bold.ttf"); }
p { font-family: "Ladder"; }
"#;
const FONT_FACE_HTML: &str = "<p>Regular</p><p><b>Bold</b></p>";

#[test]
fn repeated_renders_keep_the_heap_flat() {
    let plain = Engine::builder().build().expect("engine builds");

    let ladder = fixture_assets::font_weight_ladder();
    let with_font_face = Engine::builder()
        .with_asset_resolver(Box::new(fixture_assets::resolver(&ladder)))
        .build()
        .expect("engine builds");

    let black = ladder
        .iter()
        .find(|(url, _)| url.ends_with("NotoSans-Black.ttf"))
        .expect("the ladder has a Black instance")
        .1
        .clone();
    let with_registered = Engine::builder()
        .with_font("Registered", black)
        .build()
        .expect("engine builds");
    let registered_css = "p { font-family: Registered; }";

    // Without `raster-preview` nothing is added after the PDF cases.
    #[cfg_attr(not(feature = "raster-preview"), allow(unused_mut))]
    let mut cases: Vec<Case<'_>> = vec![
        (
            "pdf, bundled fonts",
            Box::new(|| {
                plain.render(HELLO, "").expect("renders");
            }),
        ),
        (
            "pdf, @font-face",
            Box::new(|| {
                with_font_face
                    .render(FONT_FACE_HTML, FONT_FACE_CSS)
                    .expect("renders");
            }),
        ),
        (
            "pdf, registered font",
            Box::new(|| {
                with_registered
                    .render(HELLO, registered_css)
                    .expect("renders");
            }),
        ),
    ];
    #[cfg(feature = "raster-preview")]
    cases.extend([
        (
            "raster, bundled fonts",
            Box::new(|| {
                plain
                    .render_page_rgba_bounded_with_failure_diagnostics(HELLO, "", 0, 0.5, u64::MAX)
                    .expect("rasterises");
            }) as Box<dyn FnMut()>,
        ),
        (
            "raster, @font-face",
            Box::new(|| {
                with_font_face
                    .render_page_rgba_bounded_with_failure_diagnostics(
                        FONT_FACE_HTML,
                        FONT_FACE_CSS,
                        0,
                        0.5,
                        u64::MAX,
                    )
                    .expect("rasterises");
            }),
        ),
        (
            "raster, registered font",
            Box::new(|| {
                with_registered
                    .render_page_rgba_bounded_with_failure_diagnostics(
                        HELLO,
                        registered_css,
                        0,
                        0.5,
                        u64::MAX,
                    )
                    .expect("rasterises");
            }),
        ),
        (
            "page count, @font-face",
            Box::new(|| {
                with_font_face
                    .page_count(FONT_FACE_HTML, FONT_FACE_CSS)
                    .expect("lays out");
            }),
        ),
    ]);

    let mut failures = Vec::new();
    for (name, render) in &mut cases {
        let grew = growth(render.as_mut());
        eprintln!("{name}: {grew} B over {RENDERS} renders");
        if grew > SLACK_BYTES {
            failures.push(format!(
                "{name}: the heap grew by {grew} B over {RENDERS} renders, {} B a render",
                grew / RENDERS as isize
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
