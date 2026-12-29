//! Issue 134 — integration test for inline-image emission of
//! `content: url(...)` on a pseudo-element.
//!
//! The matching unit tests under `crates/otisk/src/box_tree/tests.rs`
//! cover the box-tree shape (one `Box::Image` per `::before`
//! instance + the shared `ImageId` dedup invariant); this test pins
//! the end-to-end pipeline by rendering the
//! `content_url_inline_image` fixture through the public engine API
//! and byte-grepping the produced PDF for the image XObject reference
//! every page resource dictionary registers as `IM<idx>` (see
//! `pdf::emit::write_pages` — `pdf.image_xobject` writes
//! `/Subtype /Image`; the per-page resource dict pairs `IM<idx>` to
//! that XObject; the content stream invokes it via `/IM<idx> Do`).
//!
//! Acceptance bullet from the Issue 134 spec:
//! > integration: render the fixture, byte-grep the content stream
//! > for an `XObject /Im<N>` reference.

use otisk::{Engine, InMemoryResolver};

/// Repo-relative path to `tests/fixtures/visual/<name><suffix>`.
fn fixture_path(name: &str, suffix: &str) -> std::path::PathBuf {
    let mut p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.push("tests");
    p.push("fixtures");
    p.push("visual");
    p.push(format!("{name}{suffix}"));
    p
}

/// Acceptance — rendering `content_url_inline_image` through the
/// public `Engine` produces a PDF that:
///   1. Contains at least one `/Subtype /Image` XObject — proof that
///      the asset bytes reached the emitter (vs. silently degrading
///      to the URL-text fallback).
///   2. Registers an `/IM0` (or `/IM<n>`) entry in a page resources
///      `/XObject` dictionary, paired with that image — proof the
///      `::before` rule routed through the same image-allocation
///      path `<img>` and `background-image` use.
///   3. The fixture references the same URL twice; the dedup cache
///      means only **one** `/Subtype /Image` payload XObject appears
///      (the RGBA PNG also emits one `/SMask` companion — both share
///      the `/Subtype /Image` substring per pdf-writer's image dict
///      shape, so the load-bearing count is "exactly two" matches:
///      the image proper + its SMask).
#[test]
fn issue_134_content_url_emits_image_xobject() {
    let html = std::fs::read_to_string(fixture_path("content_url_inline_image", ".html"))
        .expect("read tests/fixtures/visual/content_url_inline_image.html");
    let css = std::fs::read_to_string(fixture_path("content_url_inline_image", ".css"))
        .expect("read tests/fixtures/visual/content_url_inline_image.css");

    // Load the `assets/logo.png` bytes the fixture references — the
    // same path `image_embed` / `background_image` use, so the
    // resolver wiring here mirrors the visual-regression harness.
    let png_bytes = std::fs::read(fixture_path("", "assets/logo.png"))
        .expect("read tests/fixtures/visual/assets/logo.png");
    let mut resolver = InMemoryResolver::new();
    resolver.add("assets/logo.png", png_bytes);

    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("default engine builder must succeed");
    let pdf = engine
        .render(&html, &css)
        .expect("content_url_inline_image must render")
        .bytes;

    // 1. `/Subtype /Image` appears at least once.
    assert!(
        pdf.windows(b"/Subtype /Image".len())
            .any(|w| w == b"/Subtype /Image"),
        "issue 134 acceptance: a resolved `content: url(...)` must \
         embed at least one /Subtype /Image XObject (byte-grep on the \
         raw PDF found no /Subtype /Image; PDF size {} bytes).",
        pdf.len(),
    );

    // 2. `/IM0` is registered as a page-resource `/XObject` name.
    //    PDF emit allocates `IM<idx>` per `BoxArena::images` entry
    //    (one per unique URL), starting from 0.
    assert!(
        pdf.windows(b"/IM0".len()).any(|w| w == b"/IM0"),
        "issue 134 acceptance: the resolved `content: url(...)` image \
         must register as `/IM0` in the page resource `/XObject` \
         dictionary (the same allocator `<img>` / background-image use).",
    );

    // 3. The dedup invariant — two `.marker::before` instances share
    //    one PDF image. RGBA PNG emits the colour XObject + an SMask
    //    companion, both tagged `/Subtype /Image`, so the load-
    //    bearing count is exactly two matches.
    let n_image_subtypes = pdf
        .windows(b"/Subtype /Image".len())
        .filter(|w| *w == b"/Subtype /Image")
        .count();
    assert_eq!(
        n_image_subtypes, 2,
        "issue 134 acceptance: two `::before` rules referencing the \
         same URL must dedup to ONE PDF image XObject (= one /Subtype \
         /Image for the image proper + one for the SMask companion = \
         two total). Found {n_image_subtypes}.",
    );
}
