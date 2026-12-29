//! Issue 270 — `<img>` inside `<td>` renders as nothing.
//!
//! Issue 259's block-bearing-cell sub-layout dispatch (commit `c619b25`)
//! widened the cell layout path to a fresh taffy block sub-tree for
//! cells with block children. The page-assembler's
//! `emit_cell_block_subtree` walked the sub-layout and emitted block
//! backgrounds, borders, and inline glyphs — but did NOT emit
//! `Fragment::Image` for `Box::Image` descendants. Effect: an `<img>`
//! inside a `<td>` rendered as nothing.
//!
//! Pre-Issue-270, a `<td>` with `[<img>]` had `cell_has_block_child`
//! return `true` (Image is block-shaped per the Issue 42 reduction),
//! so the cell was tagged as block-bearing and routed through the new
//! sub-layout. The sub-layout's `LayoutTree` correctly carried a
//! `Rect` for the Image's BoxId, but the page-assembler's
//! `emit_cell_block_subtree` only had arms for background / border /
//! inline-glyph emission. The Image was iterated past and silently
//! dropped.
//!
//! For a `<td>` with `[<img>, <p>]`, the box-tree builder's
//! `wrap_inline_runs` collapses the `<img>` into an anonymous
//! `Box::Block` (because `is_block` returns `false` for `Box::Image`),
//! so the cell's children become `[anon Block([Image]), Block(<p>)]`.
//! The sub-layout walks both blocks; the inner Image still landed in
//! `subtree.boxes` with the same drop bug.
//!
//! Acceptance: every test renders a minimal PDF, asserts the image
//! XObject reference (`/IM0`) reaches the page's content stream. The
//! engine subsets every font and remaps glyphs to opaque CIDs, so we
//! intentionally do NOT byte-grep for the literal `before` / `after`
//! payload — Issue 259's regression suite covers sibling-text emission
//! for block-bearing cells; this fixture is scoped to the image-emit
//! half of the Issue 270 fix.

use otisk::{Engine, InMemoryResolver};

/// 1×1 RGBA PNG (8-bit, non-interlaced — the smallest valid form the
/// `image` crate's PNG decoder accepts; `IHDR` colour type `0x06` is
/// `truecolor + alpha`). Decodes via the `image` crate's PNG decoder;
/// the engine then registers it as `/IM0` in the page's resource
/// dictionary.
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0xF8, 0xCF, 0xC0, 0xF0,
    0x1F, 0x00, 0x05, 0x00, 0x01, 0xFF, 0x89, 0x99, 0x3D, 0x1D, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
];

/// Render `html` with the tiny PNG registered as `tiny.png` and return
/// the produced PDF bytes.
fn render(html: &str) -> Vec<u8> {
    let mut resolver = InMemoryResolver::new();
    resolver.add("tiny.png", TINY_PNG.to_vec());
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("default engine builder must succeed");
    engine
        .render(html, "")
        .expect("issue-270 fixture must render")
        .bytes
}

/// Acceptance #1 — `<img>` alone in a `<td>` emits an image XObject
/// reference in the page's content stream. Pre-Issue-270 the
/// `emit_cell_block_subtree` walker dropped the image; no `/IM0` Do
/// reached the PDF.
#[test]
fn issue_270_image_only_cell_emits_image_xobject() {
    let html = "<!doctype html><html><body><table><tr><td>\
        <img src=\"tiny.png\" width=\"10\" height=\"10\">\
    </td></tr></table></body></html>";
    let pdf = render(html);
    assert!(
        pdf.windows(4).any(|w| w == b"/IM0"),
        "Issue 270: expected image XObject reference (`/IM0`) in PDF; \
         pre-Issue-270 `<img>` inside `<td>` rendered as nothing"
    );
}

/// Acceptance #2 — propagation: an `<img>` followed by a `<p>` block
/// sibling inside the same `<td>` must STILL produce the image
/// XObject reference. The cell's children list after the box-tree's
/// `wrap_inline_runs` becomes `[anon Block([Image]), Block(<p>)]`;
/// the block-bearing-cell sub-tree walker iterated both blocks
/// without an `Image` arm pre-Issue-270 and dropped the image.
///
/// Background-fill / glyph emission for the sibling `<p>` text is
/// exercised by Issue 259's regression suite; we deliberately scope
/// this test to the image-emit half of the fix.
#[test]
fn issue_270_image_then_block_sibling_emits_image_xobject() {
    let html = "<!doctype html><html><body><table><tr><td>\
        <img src=\"tiny.png\" width=\"10\" height=\"10\">\
        <p>after</p>\
    </td></tr></table></body></html>";
    let pdf = render(html);
    assert!(
        pdf.windows(4).any(|w| w == b"/IM0"),
        "Issue 270: image XObject must reach the PDF when followed by a `<p>` block \
         sibling inside the same `<td>` (pre-Issue-270 `<img>` rendered as nothing)"
    );
}

/// Acceptance #3 — reverse ordering: a `<div>` block followed by an
/// `<img>` inside the same `<td>`. The block was already painted
/// correctly post-Issue-259; the `<img>` is the new arm. The image
/// XObject must land regardless of whether a block precedes or
/// follows it.
#[test]
fn issue_270_block_then_image_in_cell_emits_image_xobject() {
    let html = "<!doctype html><html><body><table><tr><td>\
        <div>before</div>\
        <img src=\"tiny.png\" width=\"10\" height=\"10\">\
    </td></tr></table></body></html>";
    let pdf = render(html);
    assert!(
        pdf.windows(4).any(|w| w == b"/IM0"),
        "Issue 270: image XObject must reach the PDF when preceded by a block sibling \
         inside the same `<td>` (pre-Issue-270 the sub-tree walker dropped both)"
    );
}
