//! Issue 446 — end-to-end `background-image: conic-gradient(...)` →
//! PDF `/ShadingType 1` function-based shading.
//!
//! PDF has no native angular/conic shading type (only axial Type 2 and
//! radial Type 3 map onto a single 1-D parametric ramp), so a declared
//! `conic-gradient()` is emitted as a `/PatternType 2` shading pattern
//! whose `/Shading` is a `/ShadingType 1` *function-based* shading driven
//! by a `/FunctionType 4` PostScript calculator (`atan2(y−cy, x−cx)` →
//! normalised turn → colour). The content stream installs it as the fill
//! (`/Pattern cs /GRAD0 scn`) clipped to the box, exactly like the
//! axial/radial path.
//!
//! The shading + function objects are plain (uncompressed) indirect
//! objects, so a raw byte-grep on the rendered PDF finds them; the
//! `/GRAD0` fill name lives in the FlateDecode'd content stream, so we
//! inflate the page content to assert it.

use otisk::Engine;

const HTML: &str = "<body><div class=\"g\">gradient</div></body>";

fn render(css: &str) -> Vec<u8> {
    let engine = Engine::builder()
        .build()
        .expect("default engine builder must succeed");
    engine
        .render(HTML, css)
        .expect("Issue 446 conic gradient render must succeed")
        .bytes
}

/// Inflate every `/FlateDecode` content stream and concatenate them so
/// a byte-grep on the content operators works. Mirrors the Issue 439/440
/// helper.
fn inflated_content(pdf: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cursor = 0_usize;
    while cursor < pdf.len() {
        let Some(rel) = pdf[cursor..].windows(7).position(|w| w == b"stream\n") else {
            break;
        };
        let start = cursor + rel + 7;
        let Some(rel_end) = pdf[start..].windows(9).position(|w| w == b"endstream") else {
            break;
        };
        let end = start + rel_end;
        let raw = &pdf[start..end];
        if let Ok(inflated) = miniz_oxide::inflate::decompress_to_vec_zlib(raw) {
            out.extend_from_slice(&inflated);
        }
        cursor = end + 9;
    }
    out
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn conic_gradient_emits_function_shading() {
    let css = ".g { width: 200pt; height: 200pt; \
               background-image: conic-gradient(#e23b3b, #2e5bd8, #2eaa5b, #e23b3b); }";
    let pdf = render(css);

    assert!(
        contains(&pdf, b"/PatternType 2"),
        "expected a shading pattern (/PatternType 2)"
    );
    assert!(
        contains(&pdf, b"/ShadingType 1"),
        "expected a Type 1 (function-based) shading"
    );
    assert!(
        contains(&pdf, b"/FunctionType 4"),
        "expected a Type 4 PostScript calculator function for the angle ramp"
    );
    // The angle is computed via `atan` in the PostScript body.
    assert!(
        contains(&pdf, b"atan"),
        "PostScript function must compute the sweep angle via atan"
    );
    assert!(
        contains(&pdf, b"/DeviceRGB"),
        "sRGB output intent → DeviceRGB shading colour space"
    );
    // Type 1 function-based shading carries a 2-D /Domain + /Matrix, NOT
    // the axial/radial /Coords.
    assert!(
        contains(&pdf, b"/Domain"),
        "function-based shading must carry a 2-D /Domain"
    );

    let content = inflated_content(&pdf);
    assert!(
        contains(&content, b"/GRAD0 scn"),
        "content stream must set the /GRAD0 shading pattern as fill (got: {})",
        String::from_utf8_lossy(&content)
    );
}

#[test]
fn conic_from_angle_and_at_position_parse_and_emit() {
    let css = ".g { width: 200pt; height: 200pt; \
               background-image: conic-gradient(from 90deg at 30% 70%, \
               #d8202e, #2e5bd8 50%, #d8202e); }";
    let pdf = render(css);
    assert!(contains(&pdf, b"/ShadingType 1"));
    assert!(contains(&pdf, b"/FunctionType 4"));
    let content = inflated_content(&pdf);
    assert!(contains(&content, b"/GRAD0 scn"));
}

#[test]
fn repeating_conic_gradient_emits_shading() {
    let css = ".g { width: 200pt; height: 200pt; \
               background-image: repeating-conic-gradient(#d8202e 0deg, #2e5bd8 30deg); }";
    let pdf = render(css);
    assert!(contains(&pdf, b"/ShadingType 1"));
    assert!(contains(&pdf, b"/PatternType 2"));
    let content = inflated_content(&pdf);
    assert!(contains(&content, b"/GRAD0 scn"));
}

/// Determinism: two independent renders of the same conic gradient must
/// be byte-identical (the PostScript function body is generated with
/// fixed-precision decimals + stable ordering — Issue 441 determinism
/// invariant).
#[test]
fn conic_gradient_is_byte_deterministic() {
    let css = ".g { width: 200pt; height: 200pt; \
               background-image: conic-gradient(from 45deg, #e23b3b, #2e5bd8 25%, \
               #2eaa5b 75%, #e23b3b); }";
    let a = render(css);
    let b = render(css);
    assert_eq!(a, b, "conic gradient PDF must be byte-deterministic");
}

/// Out-of-range `from <angle>` wraps correctly: the start angle is taken
/// mod a full turn, so `from 450deg` is the same sweep as `from 90deg`
/// (450 − 360). Before the start angle was normalised the single `+360`
/// wrap in the PostScript left `t` negative for part of the sweep on
/// angles ≥ 360°, mis-selecting the stop segment near the seam.
#[test]
fn conic_from_angle_is_normalised_modulo_a_turn() {
    let in_range = render(
        ".g { width: 200pt; height: 200pt; \
         background-image: conic-gradient(from 90deg, #e23b3b, #2e5bd8 50%, #e23b3b); }",
    );
    let wrapped = render(
        ".g { width: 200pt; height: 200pt; \
         background-image: conic-gradient(from 450deg, #e23b3b, #2e5bd8 50%, #e23b3b); }",
    );
    assert_eq!(
        in_range, wrapped,
        "`from 450deg` must render byte-identically to `from 90deg` (mod one turn)"
    );
}

/// A conic layer must paint correctly inside a 441 multi-layer
/// `background-image` stack (conic on top of a solid colour layer).
#[test]
fn conic_layer_in_multi_layer_stack() {
    let css = ".g { width: 200pt; height: 200pt; \
               background-image: conic-gradient(from 0deg, \
               rgba(226,59,59,0.6), rgba(46,91,216,0.6)), \
               linear-gradient(#101010, #303030); }";
    let pdf = render(css);
    assert!(contains(&pdf, b"/ShadingType 1"), "conic layer present");
    assert!(contains(&pdf, b"/ShadingType 2"), "linear layer present");
    let content = inflated_content(&pdf);
    // Two gradient layers → /GRAD0 and /GRAD1 fills in paint order.
    assert!(contains(&content, b"/GRAD0 scn"));
    assert!(contains(&content, b"/GRAD1 scn"));
}
