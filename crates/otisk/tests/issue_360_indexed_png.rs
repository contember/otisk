//! Issue 360 — end-to-end pins for paletted (`/Indexed`) and low-bit
//! grayscale (`/DeviceGray`) PNG embedding.
//!
//! The decode-side behaviour (palette preservation, packed-plane
//! layout, tRNS / Issue 358 fallbacks, raster identity vs the old
//! EXPAND path) is pinned by unit tests in `otisk-image`; the raster
//! preview by unit tests in `otisk-page`. This file pins the EMITTED
//! PDF through the public `Engine` API:
//!
//! 1. a paletted PNG produces a `/ColorSpace [/Indexed [/ICCBased
//!    <ref>] <hival> (<palette>)]` image XObject at the source
//!    `/BitsPerComponent` — the 4-colour 2-bit synthetic pin;
//! 2. 1-bit / 4-bit grayscale PNGs produce `/DeviceGray` XObjects at
//!    `/BitsPerComponent 1` / `4`;
//! 3. a tRNS-carrying paletted PNG takes the documented RGBA +
//!    `/SMask` fallback (no `/Indexed` in its output);
//! 4. the render is byte-deterministic across two engine runs;
//! 5. the size win is real: the paletted render is measurably smaller
//!    than the same image forced through the RGB expansion (the tRNS
//!    twin acts as the expansion-path control at equal pixel count).
//!
//! Assets are the committed `tests/fixtures/visual/assets/*.png`
//! binaries shared with the `indexed_png` visual fixture; their
//! structure (colour type / depth / palette) is what the pins below
//! assert, so a drifted asset fails loudly.

use otisk::{Engine, InMemoryResolver};

/// Repo-relative path to `tests/fixtures/visual/<rel>`.
fn fixture_path(rel: &str) -> std::path::PathBuf {
    let mut p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.push("tests");
    p.push("fixtures");
    p.push("visual");
    p.push(rel);
    p
}

/// Render a one-`<img>` document over the named committed asset.
fn render_with_asset(asset: &str) -> Vec<u8> {
    let html = format!(
        r#"<!DOCTYPE html><html><head><title>t</title></head>
           <body><img src="{asset}" width="96" height="96"></body></html>"#
    );
    let css = "body { margin: 0; }";
    let bytes = std::fs::read(fixture_path(asset)).expect("read committed asset");
    let mut resolver = InMemoryResolver::new();
    resolver.add(asset, bytes);
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("engine builds");
    engine.render(&html, css).expect("render").bytes
}

/// Byte-grep helper (the PDF is mostly binary; XObject dicts are
/// plain tokens).
fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Acceptance 1 — the synthetic 4-colour pin: 2-bit paletted PNG
/// emits `/Indexed` with an `/ICCBased` base, hival 3, the RGBW
/// palette as a literal string, and `/BitsPerComponent 2`.
#[test]
fn issue_360_paletted_png_emits_indexed_colorspace() {
    let pdf = render_with_asset("assets/indexed_4color_2bit.png");
    assert!(
        contains(&pdf, b"/ColorSpace [/Indexed [/ICCBased"),
        "paletted PNG must emit an /Indexed colour space over the \
         pooled /ICCBased base (PDF {} bytes)",
        pdf.len()
    );
    // hival 3 follows the base array; the palette is RGBW — non-ASCII
    // bytes make pdf-writer emit it as an uppercase hex string, so the
    // full lookup table is pinned byte-for-byte.
    assert!(
        contains(&pdf, b" 3 <FF000000FF000000FFFFFFFF>"),
        "hival 3 + RGBW palette hex string must follow the /Indexed base"
    );
    assert!(
        contains(&pdf, b"/BitsPerComponent 2"),
        "/BitsPerComponent must be the source depth (2)"
    );
    assert!(
        !contains(&pdf, b"/SMask"),
        "opaque paletted PNG must not emit an SMask"
    );
}

/// Acceptance 2 — low-bit grayscale embeds as /DeviceGray at the
/// source bit depth.
#[test]
fn issue_360_low_bit_gray_emits_devicegray_at_source_depth() {
    let pdf1 = render_with_asset("assets/gray_1bit_scan.png");
    assert!(
        contains(&pdf1, b"/ColorSpace /DeviceGray"),
        "1-bit gray must tag /DeviceGray"
    );
    assert!(
        contains(&pdf1, b"/BitsPerComponent 1"),
        "1-bit gray must keep /BitsPerComponent 1"
    );
    let pdf4 = render_with_asset("assets/gray_4bit_ramp.png");
    assert!(
        contains(&pdf4, b"/ColorSpace /DeviceGray"),
        "4-bit gray must tag /DeviceGray"
    );
    assert!(
        contains(&pdf4, b"/BitsPerComponent 4"),
        "4-bit gray must keep /BitsPerComponent 4"
    );
}

/// Acceptance 3 — the documented tRNS choice: transparency falls back
/// to the RGBA expansion (8-bit /ICCBased RGB plane + /SMask), never
/// /Indexed.
#[test]
fn issue_360_trns_paletted_png_falls_back_to_smask() {
    let pdf = render_with_asset("assets/indexed_trns.png");
    assert!(
        contains(&pdf, b"/SMask"),
        "tRNS paletted PNG must emit the SMask fallback"
    );
    assert!(
        !contains(&pdf, b"/Indexed"),
        "tRNS paletted PNG must NOT emit /Indexed (documented v1 choice)"
    );
}

/// Acceptance 4 — determinism: two engine runs over the paletted
/// asset produce byte-identical PDFs (palette indexing is
/// integer-only; the wasm_parity argument rests on this plus the
/// all-integer `png`-crate decode).
#[test]
fn issue_360_indexed_render_is_byte_deterministic() {
    let a = render_with_asset("assets/indexed_logo.png");
    let b = render_with_asset("assets/indexed_logo.png");
    assert_eq!(a, b, "indexed PNG render must be byte-deterministic");
}

/// Acceptance 5 — the size win is real at equal pixel count: the
/// 48×48 paletted-with-tRNS twin (forced through the RGB expansion)
/// vs a 48×48 crop-equivalent indexed render can't be compared
/// directly (different pixels), so the size pin compares the SAME
/// indexed logo against its own RGB expansion: the embedded
/// `/Indexed` image stream (1 byte/pixel pre-flate + 24-byte
/// palette) must come in strictly smaller than an RGB-expanded
/// render of identical content. We measure by rendering the logo
/// (indexed path) and a PNG re-encoded as plain RGB from the same
/// pixels (expansion path) — the RGB twin is generated in-test via
/// the `image` crate from the decoded pixels of the committed asset.
#[test]
fn issue_360_indexed_render_smaller_than_rgb_expansion() {
    let indexed_png = std::fs::read(fixture_path("assets/indexed_logo.png")).unwrap();
    // Build the RGB twin: same pixels, colour type 2 — takes the
    // pre-360 expansion path by construction.
    let rgb = image::load_from_memory(&indexed_png).unwrap().to_rgb8();
    let mut rgb_png = Vec::new();
    image::DynamicImage::ImageRgb8(rgb)
        .write_to(
            &mut std::io::Cursor::new(&mut rgb_png),
            image::ImageFormat::Png,
        )
        .unwrap();
    let render = |name: &str, bytes: Vec<u8>| -> usize {
        let html = format!(
            r#"<!DOCTYPE html><html><head><title>t</title></head>
               <body><img src="{name}" width="96" height="96"></body></html>"#
        );
        let mut resolver = InMemoryResolver::new();
        resolver.add(name, bytes);
        let engine = Engine::builder()
            .with_asset_resolver(Box::new(resolver))
            .build()
            .unwrap();
        engine
            .render(&html, "body { margin: 0; }")
            .unwrap()
            .bytes
            .len()
    };
    let indexed_size = render("assets/a.png", indexed_png);
    let expanded_size = render("assets/a.png", rgb_png);
    assert!(
        indexed_size < expanded_size,
        "the /Indexed embed must be smaller than the RGB expansion of \
         the same pixels: indexed {indexed_size} B vs expanded {expanded_size} B"
    );
}
