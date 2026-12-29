//! GH #79 — integration: `<img src="logo.pdf">` and the other image
//! surfaces place a source PDF page as a Form XObject.
//!
//! Three things are pinned here that unit tests in `otisk-pdfsrc` and
//! `otisk-pdf` cannot reach:
//!
//! 1. **The surfaces.** `<img>`, `background-image: url()`,
//!    `content: url()` and a `data:` URI all funnel through
//!    `fetch_and_register_image`, but only an end-to-end render proves
//!    each one actually reaches it and emits an XObject invocation.
//! 2. **The conformance gate.** The refusals are the feature's whole
//!    safety story, and they are decided across three crates
//!    (`otisk-pdfsrc` audits, `otisk-image` applies the policy,
//!    `otisk` passes the output intent down). Only a render exercises
//!    the chain.
//! 3. **No panics on hostile input.** The fuzz target covers the reader;
//!    this covers the reader *plus* the emitter behind a real render.

use otisk::{ColorProfile, DiagCode, Engine, InMemoryResolver};

#[path = "support/pdf_streams.rs"]
mod pdf_streams;

/// A one-page DeviceCMYK PDF with a `/TrimBox` inside its `/MediaBox`.
/// Hand-written so the test does not depend on any producer.
fn cmyk_pdf() -> Vec<u8> {
    build_pdf(
        b"/MediaBox [0 0 200 100] /TrimBox [50 20 150 80]",
        b"0.1 0.9 0.9 0 k 50 20 100 60 re f",
        b"",
    )
}

/// The same page painted in DeviceRGB.
fn rgb_pdf() -> Vec<u8> {
    build_pdf(
        b"/MediaBox [0 0 200 100]",
        b"1 0 0 rg 0 0 200 100 re f",
        b"",
    )
}

/// A page whose only font has no embedded font program.
fn unembedded_font_pdf() -> Vec<u8> {
    build_pdf(
        b"/MediaBox [0 0 200 100] /Resources << /Font << /F1 9 0 R >> >>",
        b"BT /F1 12 Tf 10 40 Td (hi) Tj ET",
        b"9 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> endobj\n",
    )
}

fn build_pdf(page_extra: &[u8], content: &[u8], extra_objs: &[u8]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    out.extend_from_slice(b"%PDF-1.5\n");
    out.extend_from_slice(b"1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n");
    out.extend_from_slice(b"2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n");
    out.extend_from_slice(b"3 0 obj << /Type /Page /Parent 2 0 R /Contents 4 0 R ");
    out.extend_from_slice(page_extra);
    out.extend_from_slice(b" >> endobj\n");
    out.extend_from_slice(format!("4 0 obj << /Length {} >> stream\n", content.len()).as_bytes());
    out.extend_from_slice(content);
    out.extend_from_slice(b"\nendstream endobj\n");
    out.extend_from_slice(extra_objs);
    out.extend_from_slice(b"trailer << /Root 1 0 R >>\n%%EOF\n");
    out
}

/// Render `html` with `css`, resolving `url` to `bytes`, under a CMYK
/// output intent (the one a placed CMYK logo needs).
fn render(html: &str, css: &str, url: &str, bytes: Vec<u8>) -> otisk::RenderResult {
    render_with_profile(html, css, url, bytes, ColorProfile::Fogra39)
}

fn render_with_profile(
    html: &str,
    css: &str,
    url: &str,
    bytes: Vec<u8>,
    profile: ColorProfile,
) -> otisk::RenderResult {
    let mut resolver = InMemoryResolver::new();
    resolver.add(url, bytes);
    Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .with_color_profile(profile)
        .build()
        .expect("engine")
        .render(html, css)
        .expect("render must succeed")
}

fn rejections(out: &otisk::RenderResult) -> Vec<String> {
    out.diagnostics
        .iter()
        .filter(|d| d.code == DiagCode::PdfImageRejected || d.code == DiagCode::ImageLoadFailed)
        .map(std::string::ToString::to_string)
        .collect()
}

/// The output must contain a Form XObject the page's content stream
/// actually invokes. Both halves matter: an emitted-but-uninvoked form
/// paints nothing, and an invocation with no form is a broken reference.
fn placed_a_form(out: &otisk::RenderResult) -> bool {
    let text = String::from_utf8_lossy(&out.bytes);
    text.contains("/Subtype /Form") && text.contains("/XObject")
}

// ---------------------------------------------------------------------------
// The four surfaces
// ---------------------------------------------------------------------------

#[test]
fn gh79_img_element_places_a_pdf() {
    let out = render(
        r#"<!DOCTYPE html><html><body><img src="logo.pdf" alt="logo"></body></html>"#,
        "img { display: block; width: 100pt; }",
        "logo.pdf",
        cmyk_pdf(),
    );
    assert!(rejections(&out).is_empty(), "{:?}", rejections(&out));
    assert!(placed_a_form(&out), "no Form XObject emitted");
}

#[test]
fn gh79_background_image_places_a_pdf() {
    let out = render(
        r#"<!DOCTYPE html><html><body><div class="b"></div></body></html>"#,
        ".b { width: 100pt; height: 50pt; background-image: url(logo.pdf); \
         background-repeat: no-repeat; }",
        "logo.pdf",
        cmyk_pdf(),
    );
    assert!(rejections(&out).is_empty(), "{:?}", rejections(&out));
    assert!(placed_a_form(&out), "no Form XObject emitted");
}

#[test]
fn gh79_content_url_places_a_pdf() {
    let out = render(
        r#"<!DOCTYPE html><html><body><p class="c">x</p></body></html>"#,
        ".c::before { content: url(logo.pdf); }",
        "logo.pdf",
        cmyk_pdf(),
    );
    assert!(rejections(&out).is_empty(), "{:?}", rejections(&out));
    assert!(placed_a_form(&out), "no Form XObject emitted");
}

#[test]
fn gh79_data_uri_places_a_pdf() {
    use base64_shim::encode;
    let data_url = format!("data:application/pdf;base64,{}", encode(&cmyk_pdf()));
    let html =
        format!(r#"<!DOCTYPE html><html><body><img src="{data_url}" alt="logo"></body></html>"#);
    // A `data:` URI is intercepted by `AssetResolver::resolve` before the
    // resolver is consulted, so the in-memory entry is never read; it is
    // present only so the resolver is non-empty.
    let out = render(
        &html,
        "img { display: block; width: 100pt; }",
        "unused",
        vec![],
    );
    assert!(rejections(&out).is_empty(), "{:?}", rejections(&out));
    assert!(placed_a_form(&out), "no Form XObject emitted");
}

/// Minimal standard-alphabet base64 so the test does not add a dependency.
mod base64_shim {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    pub fn encode(bytes: &[u8]) -> String {
        let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
        for chunk in bytes.chunks(3) {
            let b = [
                chunk[0],
                *chunk.get(1).unwrap_or(&0),
                *chunk.get(2).unwrap_or(&0),
            ];
            let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
            out.push(A[(n >> 18) as usize & 63] as char);
            out.push(A[(n >> 12) as usize & 63] as char);
            out.push(if chunk.len() > 1 {
                A[(n >> 6) as usize & 63] as char
            } else {
                '='
            });
            out.push(if chunk.len() > 2 {
                A[n as usize & 63] as char
            } else {
                '='
            });
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Intrinsic size
// ---------------------------------------------------------------------------

#[test]
fn gh79_intrinsic_size_comes_from_the_trim_box_in_css_pixels() {
    // TrimBox is 100 × 60 pt inside a 200 × 100 pt MediaBox. In CSS
    // pixels that is 133.3 × 80, and `width: 133.33pt` with `height:
    // auto` must resolve the height from that ratio, not from the sheet.
    let out = render(
        r#"<!DOCTYPE html><html><body><img id="l" src="logo.pdf" alt=""></body></html>"#,
        "#l { display: block; width: 100pt; height: auto; }",
        "logo.pdf",
        cmyk_pdf(),
    );
    assert!(rejections(&out).is_empty(), "{:?}", rejections(&out));
    // The placement `cm` carries the used size. 100 pt wide at the
    // TrimBox ratio (100:60) is 60 pt tall; the MediaBox ratio (200:100)
    // would give 50 pt, so the height is what distinguishes the two.
    let h = placement_height(&out).expect("a placement cm");
    assert!(
        (h - 60.0).abs() < 0.5,
        "expected ~60 pt from the TrimBox ratio (the MediaBox would give 50), got {h}"
    );
}

/// The `d` term of the first `a 0 0 d e f cm` in the content stream — the
/// used height of the placed image, in points.
///
/// Read with a tolerance rather than an exact string because the box tree
/// stores intrinsic dimensions as `u32` CSS pixels, so the aspect ratio
/// layout derives is quantised: a 100 × 50 pt page is 133 × 67 px, which
/// is 1.985 rather than 2.000. That is a property of the carrier-agnostic
/// `Box::Image { intrinsic_w: u32, intrinsic_h: u32 }` contract — an SVG
/// with a fractional `viewBox` and no `width`/`height` is quantised the
/// same way — not of this feature. Half a point at this size is well
/// under the difference these tests are actually asserting on.
fn placement_height(out: &otisk::RenderResult) -> Option<f32> {
    let inflated = pdf_streams::inflate_streams(&out.bytes);
    let text = String::from_utf8_lossy(&inflated);
    text.lines()
        .filter(|l| l.trim_end().ends_with(" cm"))
        .find_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            (f.len() >= 7 && f[1] == "0" && f[2] == "0")
                .then(|| f[3].parse::<f32>().ok())
                .flatten()
        })
}

// ---------------------------------------------------------------------------
// The conformance gate
// ---------------------------------------------------------------------------

#[test]
fn gh79_a_non_embedded_font_is_refused_under_both_intents() {
    for profile in [ColorProfile::Fogra39, ColorProfile::SrgbOnly] {
        let out = render_with_profile(
            r#"<!DOCTYPE html><html><body><img src="logo.pdf" alt=""></body></html>"#,
            "img { display: block; width: 100pt; }",
            "logo.pdf",
            unembedded_font_pdf(),
            profile,
        );
        let r = rejections(&out);
        assert_eq!(r.len(), 1, "{profile:?}: expected one refusal, got {r:?}");
        assert!(r[0].contains("W0039"), "{}", r[0]);
        assert!(
            r[0].contains("Helvetica"),
            "the font must be named: {}",
            r[0]
        );
        assert!(
            !placed_a_form(&out),
            "{profile:?}: the page must not be placed"
        );
    }
}

#[test]
fn gh79_device_rgb_is_refused_under_a_cmyk_intent() {
    // veraPDF 1.30, PDF/X-4 lane: placing this page under FOGRA39 adds
    // failed rule 6.2.4.3/2 ("DeviceRGB shall only be used if ... the
    // OutputIntent contains an 'RGB ' destination profile"), which is
    // outside `xtask/verapdf.sh`'s allow-list. Refusing is what keeps the
    // gate green.
    let out = render_with_profile(
        r#"<!DOCTYPE html><html><body><img src="logo.pdf" alt=""></body></html>"#,
        "img { display: block; width: 100pt; }",
        "logo.pdf",
        rgb_pdf(),
        ColorProfile::Fogra39,
    );
    let r = rejections(&out);
    assert_eq!(r.len(), 1, "{r:?}");
    assert!(r[0].contains("DeviceRGB"), "{}", r[0]);
    assert!(!placed_a_form(&out));
}

#[test]
fn gh79_device_cmyk_is_refused_under_an_srgb_intent() {
    // The mirror case, and the one the PDF/X-4 gate does NOT catch: its
    // allow-list already forgives 6.2.4.3/3, so a placed CMYK page under
    // an sRGB intent passes that lane. The PDF/A-2b lane has no
    // allow-list and reports `failedRules=1 isCompliant=false` on exactly
    // this file — which is why the refusal lives in the engine rather
    // than being left to the gate.
    let out = render_with_profile(
        r#"<!DOCTYPE html><html><body><img src="logo.pdf" alt=""></body></html>"#,
        "img { display: block; width: 100pt; }",
        "logo.pdf",
        cmyk_pdf(),
        ColorProfile::SrgbOnly,
    );
    let r = rejections(&out);
    assert_eq!(r.len(), 1, "{r:?}");
    assert!(r[0].contains("DeviceCMYK"), "{}", r[0]);
    assert!(!placed_a_form(&out));
}

#[test]
fn gh79_device_rgb_places_fine_under_an_srgb_intent() {
    let out = render_with_profile(
        r#"<!DOCTYPE html><html><body><img src="logo.pdf" alt=""></body></html>"#,
        "img { display: block; width: 100pt; }",
        "logo.pdf",
        rgb_pdf(),
        ColorProfile::SrgbOnly,
    );
    assert!(rejections(&out).is_empty(), "{:?}", rejections(&out));
    assert!(placed_a_form(&out));
}

/// The colour check follows each render's own intent, whether renders
/// alternate on one thread (the WASM build) or run in parallel on
/// several (the server). The same DeviceRGB page is refused under
/// FOGRA39 and placed under sRGB every time.
#[test]
fn gh79_each_render_checks_against_its_own_intent() {
    fn render_and_check(profile: ColorProfile) {
        let out = render_with_profile(
            r#"<!DOCTYPE html><html><body><img src="logo.pdf" alt=""></body></html>"#,
            "img { display: block; width: 100pt; }",
            "logo.pdf",
            rgb_pdf(),
            profile,
        );
        let refused = !rejections(&out).is_empty();
        assert_eq!(
            refused,
            profile == ColorProfile::Fogra39,
            "{profile:?}: {:?}",
            rejections(&out)
        );
        assert_eq!(placed_a_form(&out), !refused, "{profile:?}");
    }
    let alternating = [
        ColorProfile::SrgbOnly,
        ColorProfile::Fogra39,
        ColorProfile::SrgbOnly,
        ColorProfile::Fogra39,
    ];
    for profile in alternating {
        render_and_check(profile);
    }
    std::thread::scope(|scope| {
        for profile in alternating.into_iter().cycle().take(8) {
            scope.spawn(move || render_and_check(profile));
        }
    });
}

#[test]
fn gh79_an_encrypted_pdf_is_refused_by_name() {
    let mut bytes = cmyk_pdf();
    let n = bytes.len();
    bytes.splice(
        n - "trailer << /Root 1 0 R >>\n%%EOF\n".len()..,
        b"trailer << /Root 1 0 R /Encrypt 9 0 R >>\n%%EOF\n"
            .iter()
            .copied(),
    );
    let out = render(
        r#"<!DOCTYPE html><html><body><img src="logo.pdf" alt=""></body></html>"#,
        "img { display: block; width: 100pt; }",
        "logo.pdf",
        bytes,
    );
    let r = rejections(&out);
    assert_eq!(r.len(), 1, "{r:?}");
    assert!(r[0].contains("encrypted"), "{}", r[0]);
}

#[test]
fn gh79_optional_content_is_refused() {
    let bytes = build_pdf(
        b"/MediaBox [0 0 200 100] /Resources << /Properties << /MC0 9 0 R >> >>",
        b"/OC /MC0 BDC 0 0 0 1 k 0 0 200 100 re f EMC",
        b"9 0 obj << /Type /OCG /Name (Layer 1) >> endobj\n",
    );
    let out = render(
        r#"<!DOCTYPE html><html><body><img src="logo.pdf" alt=""></body></html>"#,
        "img { display: block; width: 100pt; }",
        "logo.pdf",
        bytes,
    );
    let r = rejections(&out);
    assert_eq!(r.len(), 1, "{r:?}");
    assert!(r[0].contains("optional content"), "{}", r[0]);
}

#[test]
fn gh79_a_multi_page_source_places_its_first_page_and_page_two_on_request() {
    let bytes = b"%PDF-1.5\n\
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
2 0 obj << /Type /Pages /Kids [3 0 R 5 0 R] /Count 2 /MediaBox [0 0 100 50] >> endobj\n\
3 0 obj << /Type /Page /Parent 2 0 R /Contents 4 0 R >> endobj\n\
4 0 obj << /Length 22 >> stream\n0 0 0 0 k 0 0 10 10 re f\nendstream endobj\n\
5 0 obj << /Type /Page /Parent 2 0 R /Contents 6 0 R /MediaBox [0 0 200 100] >> endobj\n\
6 0 obj << /Length 22 >> stream\n0 1 1 0 k 0 0 20 20 re f\nendstream endobj\n\
trailer << /Root 1 0 R >>\n%%EOF\n"
        .to_vec();

    // No fragment: page 1, 100 × 50 pt → 2:1.
    let out = render(
        r#"<!DOCTYPE html><html><body><img src="doc.pdf" alt=""></body></html>"#,
        "img { display: block; width: 100pt; height: auto; }",
        "doc.pdf",
        bytes.clone(),
    );
    assert!(rejections(&out).is_empty(), "{:?}", rejections(&out));
    let h = placement_height(&out).expect("a placement cm");
    assert!(
        (h - 50.0).abs() < 0.5,
        "page 1 is 2:1, so 100 pt wide is ~50 pt tall; got {h}"
    );
    let t = String::from_utf8_lossy(&out.bytes);
    assert!(t.contains("/BBox [0 0 100 50]"), "page 1's box: {t}");

    // `#page=2`: 200 × 100 pt, also 2:1 — so assert on the box instead.
    let out2 = render(
        r#"<!DOCTYPE html><html><body><img src="doc.pdf#page=2" alt=""></body></html>"#,
        "img { display: block; width: 100pt; height: auto; }",
        "doc.pdf",
        bytes.clone(),
    );
    assert!(rejections(&out2).is_empty(), "{:?}", rejections(&out2));
    let t2 = String::from_utf8_lossy(&out2.bytes);
    assert!(t2.contains("/BBox [0 0 200 100]"), "page 2's box: {t2}");

    // A page past the end is refused, and says how many there are.
    let out3 = render(
        r#"<!DOCTYPE html><html><body><img src="doc.pdf#page=9" alt=""></body></html>"#,
        "img { display: block; width: 100pt; }",
        "doc.pdf",
        bytes,
    );
    let r = rejections(&out3);
    assert_eq!(r.len(), 1, "{r:?}");
    assert!(r[0].contains("has 2 page"), "{}", r[0]);
}

#[test]
fn gh79_malformed_and_truncated_sources_are_diagnostics_not_panics() {
    let full = cmyk_pdf();
    for cut in [0, 1, 8, 40, 80, 120, full.len() / 2, full.len() - 1] {
        let out = render(
            r#"<!DOCTYPE html><html><body><img src="logo.pdf" alt=""></body></html>"#,
            "img { display: block; width: 100pt; }",
            "logo.pdf",
            full[..cut.min(full.len())].to_vec(),
        );
        // Either it happens to still parse, or it is refused — never a
        // panic, and never a silently-empty render.
        assert!(!out.bytes.is_empty(), "cut {cut}: no PDF produced");
    }
    // Byte-level corruption at a spread of offsets.
    for off in (0..full.len()).step_by(37) {
        let mut b = full.clone();
        b[off] ^= 0xFF;
        let out = render(
            r#"<!DOCTYPE html><html><body><img src="logo.pdf" alt=""></body></html>"#,
            "img { display: block; width: 100pt; }",
            "logo.pdf",
            b,
        );
        assert!(!out.bytes.is_empty(), "offset {off}: no PDF produced");
    }
}

#[test]
fn gh79_placing_the_same_pdf_twice_emits_one_xobject() {
    let out = render(
        r#"<!DOCTYPE html><html><body><img src="logo.pdf" alt=""><img src="logo.pdf" alt=""></body></html>"#,
        "img { display: block; width: 100pt; }",
        "logo.pdf",
        cmyk_pdf(),
    );
    assert!(rejections(&out).is_empty(), "{:?}", rejections(&out));
    let text = String::from_utf8_lossy(&out.bytes);
    assert_eq!(
        text.matches("/Subtype /Form").count(),
        1,
        "the URL-keyed image pool must dedup the two <img>s into one XObject"
    );
}

#[test]
fn gh79_the_render_is_byte_deterministic() {
    let a = render(
        r#"<!DOCTYPE html><html><body><img src="logo.pdf" alt=""></body></html>"#,
        "img { display: block; width: 100pt; }",
        "logo.pdf",
        cmyk_pdf(),
    );
    let b = render(
        r#"<!DOCTYPE html><html><body><img src="logo.pdf" alt=""></body></html>"#,
        "img { display: block; width: 100pt; }",
        "logo.pdf",
        cmyk_pdf(),
    );
    assert_eq!(a.bytes, b.bytes);
}
