//! The seed assets the fixture tables of `visual_regression` and
//! `wasm_parity` hand to the engine through an [`InMemoryResolver`].
//!
//! One copy, so the two harnesses register the same URLs with the same
//! bytes. Each loader returns `(url, bytes)` pairs: the native side turns
//! them into a resolver with [`resolver`], the wasm side serialises the
//! same pairs across the guest boundary.
//!
//! On-disk assets live under `tests/fixtures/visual/` and are keyed by
//! their path relative to it, which is also the verbatim `url()` spelling
//! the fixture uses (the in-memory resolver does exact-key lookup).

// Each harness uses a different subset of the loaders.
#![allow(dead_code)]

use std::path::PathBuf;

use otisk::InMemoryResolver;

/// One fixture's seed assets, as `(url, bytes)` pairs.
pub type AssetBundle = Vec<(&'static str, Vec<u8>)>;

/// A zero-capture loader, so fixture tables stay `const`.
pub type AssetBundleLoader = fn() -> AssetBundle;

/// An [`InMemoryResolver`] holding every entry of `bundle`.
pub fn resolver(bundle: &[(&'static str, Vec<u8>)]) -> InMemoryResolver {
    let mut resolver = InMemoryResolver::new();
    for (url, bytes) in bundle {
        resolver.add(*url, bytes.clone());
    }
    resolver
}

/// Read each `url` from `tests/fixtures/visual/` and pair it with its bytes.
fn read(urls: &[&'static str]) -> AssetBundle {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/visual");
    urls.iter()
        .map(|&url| {
            let path = dir.join(url);
            let bytes = std::fs::read(&path)
                .unwrap_or_else(|e| panic!("read fixture asset {}: {e}", path.display()));
            (url, bytes)
        })
        .collect()
}

/// `font_face_load`: the engine's bundled fallback font under the URL its
/// `@font-face` names. Same face as the default, so the fixture locks the
/// loader path rather than a different typeface.
pub fn seed_font() -> AssetBundle {
    vec![("seed-font.ttf", otisk::text::DEFAULT_FONT_BYTES.to_vec())]
}

/// The synthetic `Morx Test` face `aat_morx_substitutions` declares.
pub fn morx_test_font() -> AssetBundle {
    read(&["assets/MorxTest-Regular.ttf"])
}

/// Six static Noto Sans instances (Thin to Black) for `font_weight_ladder`.
pub fn font_weight_ladder() -> AssetBundle {
    read(&[
        "assets/noto-weights/NotoSans-Thin.ttf",
        "assets/noto-weights/NotoSans-Light.ttf",
        "assets/noto-weights/NotoSans-Regular.ttf",
        "assets/noto-weights/NotoSans-Medium.ttf",
        "assets/noto-weights/NotoSans-Bold.ttf",
        "assets/noto-weights/NotoSans-Black.ttf",
    ])
}

/// The bundled CoatedFOGRA39 ICC profile under the URL
/// `at_color_profile.css` registers with `@color-profile`.
pub fn fogra39_profile() -> AssetBundle {
    vec![(
        "CoatedFOGRA39.icc",
        otisk::color::IccProfile::fogra39().bytes().to_vec(),
    )]
}

/// `brand_brochure`: the FOGRA39 profile plus the untagged-PNG cover.
pub fn brand_brochure() -> AssetBundle {
    let mut bundle = fogra39_profile();
    bundle.extend(read(&["assets/logo.png"]));
    bundle
}

/// A 32x32 PNG and a 32x16 JPEG (`/DCTDecode` passthrough), for
/// `image_embed`, `background_image` and the fixtures built on them.
pub fn image_embed() -> AssetBundle {
    read(&["assets/logo.png", "assets/photo.jpg"])
}

/// The `properties/background/*` fixtures: the two rasters of
/// [`image_embed`] plus the vector logo.
pub fn background() -> AssetBundle {
    read(&["assets/logo.png", "assets/photo.jpg", "assets/logo.svg"])
}

/// A JPEG stored landscape (100x60) with EXIF Orientation 6, for
/// `exif_orientation`: the engine must place it upright.
pub fn exif_orientation() -> AssetBundle {
    read(&["assets/exif_orientation6.jpg"])
}

/// A 2:1 and a 1:1 PNG, each with a centred circle so a broken aspect
/// ratio shows as an ellipse (`flex_replaced_img`).
pub fn flex_replaced_img() -> AssetBundle {
    read(&["assets/ar_wide.png", "assets/ar_square.png"])
}

/// The 1:1 probe of [`flex_replaced_img`] alone (`table_cell_bfc_img`).
pub fn ar_square() -> AssetBundle {
    read(&["assets/ar_square.png"])
}

/// Paletted and low-bit-gray PNGs for `indexed_png`. Their colour types,
/// depths and palettes are pinned by `tests/issue_360_indexed_png.rs`.
pub fn indexed_png() -> AssetBundle {
    read(&[
        "assets/indexed_logo.png",
        "assets/gray_1bit_scan.png",
        "assets/gray_4bit_ramp.png",
        "assets/indexed_trns.png",
    ])
}

/// The masked banner of `mask_image_png`: artwork plus a 128x64 RGB
/// black-to-white ramp. No alpha channel, so an alpha reading would mask
/// nothing, which is the mistake the fixture catches.
pub fn mask_image_png() -> AssetBundle {
    read(&["assets/photo.jpg", "assets/mask_ramp.png"])
}

/// The ramp of [`mask_image_png`] alone, for `mask_clip_boxes`.
pub fn mask_ramp() -> AssetBundle {
    read(&["assets/mask_ramp.png"])
}

/// `mask_image_alpha`: artwork plus a 128x64 RGBA mask whose colour ramps
/// vertically and whose alpha ramps horizontally, so the golden shows
/// which channel the engine read (`match-source` means alpha for a raster).
pub fn mask_image_alpha() -> AssetBundle {
    read(&["assets/photo.jpg", "assets/mask_keyed.png"])
}

/// Two overlapping-disc RGB masks (no alpha) that
/// `mask_composite_stack` composites under `mask-mode: luminance`.
pub fn mask_composite_stack() -> AssetBundle {
    read(&["assets/mask_stack_left.png", "assets/mask_stack_right.png"])
}

/// The vector logo behind every SVG `<img>`, background and `content:` fixture.
pub fn svg_logo() -> AssetBundle {
    read(&["assets/logo.svg"])
}

/// The vector chart of `img_svg_chart`.
pub fn svg_chart() -> AssetBundle {
    read(&["assets/chart.svg"])
}

/// An SVG with `<text>`, for `img_svg_with_text` (svg2pdf's `embed_text`).
pub fn svg_with_text() -> AssetBundle {
    read(&["assets/text-svg.svg"])
}

/// An SVG with `width` and `viewBox` but no `height`, for
/// `img_svg_intrinsic_ar`: the height comes from the viewBox ratio.
pub fn svg_intrinsic_ar() -> AssetBundle {
    read(&["assets/ar-band.svg"])
}

/// The lossy, lossless-with-alpha and animated WebP probes of
/// `webp_photo`. Provenance is in `tests/gh33_webp_image.rs`.
pub fn webp_photo() -> AssetBundle {
    read(&[
        "assets/webp_quadrants.webp",
        "assets/webp_alpha.webp",
        "assets/webp_animated.webp",
    ])
}
