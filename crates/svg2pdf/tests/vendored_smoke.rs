//! Vendored-build smoke test for `crates/svg2pdf/`.
//!
//! Issue 251 (Phase 8) vendors `github.com/typst/svg2pdf` at commit
//! `6e59bef` into this workspace. The upstream test crate
//! (`svg2pdf-tests`) is excluded from the vendor — see
//! `CHANGELOG-LOCAL.md` for the rationale — so this single integration
//! test stands in as the proof that:
//!
//! 1. The vendored sources compile against the workspace's pinned
//!    `pdf-writer 0.14` / `usvg 0.47` / `resvg 0.47` / `fontdb 0.23`.
//! 2. The default features `image + filters + text` link through to a
//!    runnable binary on the host target.
//! 3. The public API (`svg2pdf::to_chunk` plus `ConversionOptions`) is
//!    reachable from outside the crate — the engine integration in
//!    Issue 252+ will rely on exactly this entry point.
//!
//! The fixture SVG is deliberately trivial (a single solid-red rect on
//! a 10×10 viewBox). Anything more would either require fontdb /
//! external font files (we do not load system fonts in tests; that
//! pulls non-determinism) or exercise upstream features that Issue 257
//! will pin with proper visual-regression fixtures.

use svg2pdf::{usvg, ConversionOptions};

/// Trivial inline SVG used by [`smoke_to_chunk_produces_nonempty_xobject`].
///
/// Pure shape, no `<text>` (avoids the fontdb-required-or-text-is-dropped
/// usvg behaviour the Phase 8 audit pinned down). Pure RGB fill.
const TRIVIAL_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="red"/></svg>"#;

#[test]
fn smoke_to_chunk_produces_nonempty_xobject() {
    // Parse the SVG into a usvg tree with default Options — no fontdb
    // is needed because the fixture contains no `<text>`. `usvg::Tree`
    // is re-exported by svg2pdf, so the engine integration can use a
    // single import surface.
    let options = usvg::Options::default();
    let tree = usvg::Tree::from_str(TRIVIAL_SVG, &options)
        .expect("trivial SVG must parse via usvg");

    // The default `ConversionOptions` is what the engine will use as
    // a baseline (`compress = true`, `embed_text = true`, `pdfa =
    // false`). `to_chunk` is the Form-XObject entry point — exactly
    // what Issue 253 will splice into the engine's PDF emit pass.
    let (chunk, x_ref) = svg2pdf::to_chunk(&tree, ConversionOptions::default())
        .expect("to_chunk must succeed on a trivial SVG");

    // A non-empty chunk proves svg2pdf wrote PDF objects. A trivial
    // <rect> still produces at least the XObject stream plus the
    // resource dictionary, so the byte length is comfortably > 0; the
    // assert guards against a future refactor that returns an empty
    // chunk on malformed input.
    let chunk_bytes = chunk.as_bytes();
    assert!(
        !chunk_bytes.is_empty(),
        "svg2pdf::to_chunk returned an empty Chunk for a non-empty SVG"
    );

    // pdf-writer's `Ref::new` rejects 0; the only way to get a Ref
    // back from svg2pdf is via the internal allocator that starts at
    // 1, so this also acts as a sanity check on the upstream
    // allocator invariant.
    assert!(x_ref.get() > 0, "svg2pdf::to_chunk returned an invalid Ref (got 0)");

    // Form XObject chunks must contain the PDF `/XObject` resource
    // entry — without it the chunk is unembeddable. A bytes-level
    // contains is sufficient (we are not parsing the PDF; that is
    // Issue 257's visual-regression suite's job).
    let chunk_str = std::str::from_utf8(chunk_bytes)
        .or_else(|_| -> Result<&str, ()> {
            // Compressed streams are not valid UTF-8; in that case
            // fall back to a byte scan for the `/Subtype /Form`
            // marker which lives outside the compressed stream
            // payload.
            assert!(
                chunk_bytes.windows(b"/Subtype /Form".len()).any(|w| w == b"/Subtype /Form")
                    || chunk_bytes.windows(b"/Subtype/Form".len()).any(|w| w == b"/Subtype/Form"),
                "compressed chunk should still contain the /Subtype /Form marker outside the stream"
            );
            Ok("")
        })
        .unwrap_or("");

    if !chunk_str.is_empty() {
        assert!(
            chunk_str.contains("/Subtype /Form") || chunk_str.contains("/Subtype/Form"),
            "expected the emitted chunk to declare a Form XObject; got chunk = {chunk_str:?}"
        );
    }
}
