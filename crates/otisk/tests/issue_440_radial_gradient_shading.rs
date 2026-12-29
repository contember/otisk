//! Issue 440 — end-to-end `background-image: radial-gradient(...)` →
//! PDF Type 3 radial shading.
//!
//! Building on Issue 439's linear (axial / Type 2) pipeline, a declared
//! `radial-gradient()` must emit a `/PatternType 2` shading pattern
//! whose `/Shading` is a `/ShadingType 3` radial shading driven by the
//! SAME `/FunctionType 3` stitching function over `/FunctionType 2`
//! exponential sub-functions, and the content stream must install it as
//! the fill (`/Pattern cs /GRAD0 scn`) clipped to the box. An `ellipse`
//! ending shape additionally carries a pattern `/Matrix` that scales the
//! circular shading onto the box aspect ratio.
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
        .expect("Issue 440 radial gradient render must succeed")
        .bytes
}

/// Inflate every `/FlateDecode` content stream and concatenate them so
/// a byte-grep on the content operators works. Mirrors the Issue 439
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
fn radial_gradient_emits_radial_shading_pattern() {
    let css = ".g { width: 200pt; height: 200pt; \
               background-image: radial-gradient(circle, #e23b3b, #2e5bd8); }";
    let pdf = render(css);

    assert!(
        contains(&pdf, b"/PatternType 2"),
        "expected a shading pattern (/PatternType 2)"
    );
    assert!(
        contains(&pdf, b"/ShadingType 3"),
        "expected a Type 3 (radial) shading"
    );
    assert!(
        contains(&pdf, b"/FunctionType 3"),
        "expected the reused Type 3 stitching function over the stops"
    );
    assert!(
        contains(&pdf, b"/FunctionType 2"),
        "expected a Type 2 exponential sub-function per stop pair"
    );
    assert!(
        contains(&pdf, b"/Coords"),
        "radial shading must carry a /Coords two-circle definition"
    );
    assert!(
        contains(&pdf, b"/DeviceRGB"),
        "sRGB output intent → DeviceRGB shading colour space"
    );

    let content = inflated_content(&pdf);
    assert!(
        contains(&content, b"/GRAD0 scn"),
        "content stream must set the /GRAD0 shading pattern as fill (got: {})",
        String::from_utf8_lossy(&content)
    );
}

#[test]
fn radial_ellipse_carries_pattern_matrix() {
    // A non-square `ellipse` must scale the circular shading onto the
    // box aspect ratio via a pattern /Matrix (the ry/rx CTM scale).
    let css = ".g { width: 280pt; height: 140pt; \
               background-image: radial-gradient(ellipse, #f0c020, #1f8f3a); }";
    let pdf = render(css);
    assert!(contains(&pdf, b"/ShadingType 3"));
    assert!(
        contains(&pdf, b"/Matrix"),
        "ellipse radial shading must carry a pattern /Matrix scale"
    );
}

#[test]
fn repeating_radial_gradient_emits_shading() {
    let css = ".g { width: 200pt; height: 200pt; \
               background-image: repeating-radial-gradient(circle, #d8202e 0%, #2e5bd8 15%); }";
    let pdf = render(css);
    assert!(contains(&pdf, b"/ShadingType 3"));
    assert!(contains(&pdf, b"/PatternType 2"));
    let content = inflated_content(&pdf);
    assert!(contains(&content, b"/GRAD0 scn"));
}
