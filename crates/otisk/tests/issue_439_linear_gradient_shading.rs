//! Issue 439 — end-to-end `background-image: linear-gradient(...)` →
//! PDF Type 2 axial shading.
//!
//! Before Issue 439 a gradient `background-image` reached
//! `Property::Unknown` and painted nothing (only the backdrop). This
//! test pins the full parse → compute → paint chain: a declared
//! `linear-gradient()` must emit a `/PatternType 2` shading pattern
//! whose `/Shading` is a `/ShadingType 2` axial shading driven by a
//! `/FunctionType 3` stitching function over `/FunctionType 2`
//! exponential sub-functions, and the content stream must install it as
//! the fill (`/Pattern cs /GRAD0 scn`) clipped to the box.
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
        .expect("Issue 439 gradient render must succeed")
        .bytes
}

/// Inflate every `/FlateDecode` content stream and concatenate them so
/// a byte-grep on the content operators works. Mirrors the helper used
/// by the Issue 124 / 125 CMYK tests.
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
fn linear_gradient_emits_axial_shading_pattern() {
    let css = ".g { width: 200pt; height: 100pt; \
               background-image: linear-gradient(45deg, #e23b3b, #2e5bd8); }";
    let pdf = render(css);

    // Shading + function tree (uncompressed indirect objects).
    assert!(
        contains(&pdf, b"/PatternType 2"),
        "expected a shading pattern (/PatternType 2)"
    );
    assert!(
        contains(&pdf, b"/ShadingType 2"),
        "expected a Type 2 (axial) shading"
    );
    assert!(
        contains(&pdf, b"/FunctionType 3"),
        "expected a Type 3 stitching function over the stops"
    );
    assert!(
        contains(&pdf, b"/FunctionType 2"),
        "expected a Type 2 exponential sub-function per stop pair"
    );
    assert!(
        contains(&pdf, b"/Coords"),
        "axial shading must carry a /Coords gradient line"
    );
    assert!(
        contains(&pdf, b"/DeviceRGB"),
        "sRGB output intent → DeviceRGB shading colour space"
    );

    // Content stream installs the pattern fill.
    let content = inflated_content(&pdf);
    assert!(
        contains(&content, b"/GRAD0 scn"),
        "content stream must set the /GRAD0 shading pattern as fill \
         (got: {})",
        String::from_utf8_lossy(&content)
    );
}

#[test]
fn repeating_linear_gradient_emits_shading() {
    let css = ".g { width: 200pt; height: 120pt; \
               background-image: repeating-linear-gradient(#d8202e 0%, #2e5bd8 20%); }";
    let pdf = render(css);
    assert!(contains(&pdf, b"/ShadingType 2"));
    assert!(contains(&pdf, b"/PatternType 2"));
    let content = inflated_content(&pdf);
    assert!(contains(&content, b"/GRAD0 scn"));
}

#[test]
fn no_gradient_emits_no_shading() {
    // A plain solid background must NOT emit any shading objects, so a
    // gradient-free document stays byte-compatible with the
    // pre-Issue-439 layout.
    let css = ".g { width: 200pt; height: 100pt; background-color: #2e8b57; }";
    let pdf = render(css);
    assert!(
        !contains(&pdf, b"/ShadingType"),
        "solid background must not emit a shading"
    );
    assert!(
        !contains(&pdf, b"/PatternType 2"),
        "solid background must not emit a shading pattern"
    );
}
