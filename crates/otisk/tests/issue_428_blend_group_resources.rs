//! Issue 428 — blend-group form XObjects carry the page's FULL
//! resource registration in their explicit `/Resources` dict.
//!
//! PDF/A-4 §6.2.2 (testNumber 2) forbids a form XObject from
//! inheriting named resources from the page: every name the form's
//! content stream uses must resolve through the form's OWN
//! `/Resources`. The Issue-105 fix only mirrored `F<n>` fonts and the
//! `GS_<n>`/`BM_<mode>` ExtGState entries — but a `mix-blend-mode`
//! group's content stream is built by the same fragment emitters as
//! the page and can also reference `/IM<n>` images, `/SX<n>`
//! blurred-shadow bitmaps, nested `/BG<j>` blend-group forms, and
//! `/CS_<name>` Separation colour spaces. Pre-Issue-428, an `<img>`
//! inside a blended element produced an undefined `/IM0` name under
//! the no-inheritance rule (lenient readers fall back to page
//! inheritance; strict readers blank the content, veraPDF flags it).
//!
//! Issue 428 makes the mirror structural: the form-XObject writer
//! calls the page's own `register_resources` helper, so the resource
//! families and the encounter-order numbering can never drift from
//! the page dict. These tests pin the object-level outcome: the
//! blend-group form's `/Resources` maps each resource name to the
//! SAME indirect ref the page's `/Resources` maps it to.

use otisk::{ColorProfile, Engine, InMemoryResolver};

/// 1×1 RGBA PNG (8-bit, non-interlaced) — the same minimal raster
/// image `issue_270_img_in_td.rs` uses. Decodes via the `image`
/// crate; the engine registers it as `/IM0`.
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0xF8, 0xCF, 0xC0, 0xF0,
    0x1F, 0x00, 0x05, 0x00, 0x01, 0xFF, 0x89, 0x99, 0x3D, 0x1D, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
];

/// Find `needle` in `haystack` starting at `from`.
fn find_from(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if from > haystack.len() {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| p + from)
}

/// Extract every indirect-object **dict** slice whose body contains
/// `marker`. An object's dict is the bytes between its `N 0 obj`
/// header and the first `stream` keyword (for stream objects) or
/// `endobj` (for plain dicts). pdf-writer's output is uncompressed at
/// the dict level — only stream *bodies* are FlateDecode-compressed —
/// so the locator dicts are directly greppable.
fn object_dicts_containing<'a>(pdf: &'a [u8], marker: &[u8]) -> Vec<&'a [u8]> {
    let mut out = Vec::new();
    let mut cursor = 0_usize;
    while let Some(obj_at) = find_from(pdf, b" obj", cursor) {
        let body_start = obj_at + b" obj".len();
        let end = find_from(pdf, b"endobj", body_start).unwrap_or(pdf.len());
        // Stream objects: the dict ends at the `stream` keyword.
        let dict_end = find_from(pdf, b"stream", body_start)
            .filter(|&s| s < end)
            .unwrap_or(end);
        let dict = &pdf[body_start..dict_end];
        if dict.windows(marker.len()).any(|w| w == marker) {
            out.push(dict);
        }
        cursor = end + b"endobj".len();
    }
    out
}

/// The dict of indirect object `num` (`num 0 obj` at the start of a line).
fn object_dict(pdf: &[u8], num: u32) -> Option<&[u8]> {
    let header = format!("{num} 0 obj");
    let mut cursor = 0_usize;
    while let Some(at) = find_from(pdf, header.as_bytes(), cursor) {
        if at == 0 || pdf[at - 1] == b'\n' {
            let body_start = at + header.len();
            let end = find_from(pdf, b"endobj", body_start).unwrap_or(pdf.len());
            let dict_end = find_from(pdf, b"stream", body_start)
                .filter(|&s| s < end)
                .unwrap_or(end);
            return Some(&pdf[body_start..dict_end]);
        }
        cursor = at + 1;
    }
    None
}

/// The `/Resources` of each blend-group form XObject: `/Subtype /Form`
/// objects that also carry a `/Group` transparency dict (distinguishes
/// them from any svg2pdf-spliced form, which the fixtures here never
/// produce). The forms on a page share one indirect `/Resources`
/// dictionary, which is followed here; an inline one is the form's dict.
fn blend_group_form_dicts(pdf: &[u8]) -> Vec<&[u8]> {
    object_dicts_containing(pdf, b"/Subtype /Form")
        .into_iter()
        .filter(|d| contains(d, b"/Group") && contains(d, b"/Transparency"))
        .map(|d| {
            ref_for_name(d, b"/Resources")
                .and_then(|n| object_dict(pdf, n))
                .unwrap_or(d)
        })
        .collect()
}

/// The page dict (`/Type /Page`, not `/Pages`). Exactly one in every
/// fixture below (single-page documents).
fn page_dict(pdf: &[u8]) -> &[u8] {
    let pages: Vec<&[u8]> = object_dicts_containing(pdf, b"/Type /Page")
        .into_iter()
        .filter(|d| !contains(d, b"/Type /Pages") && !contains(d, b"/Kids"))
        .collect();
    assert_eq!(
        pages.len(),
        1,
        "fixtures are single-page; found {} /Type /Page dicts",
        pages.len()
    );
    pages[0]
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Parse the indirect ref number following `/Name ` in `dict`, i.e.
/// match `/Name <digits> 0 R` and return `<digits>`. Returns `None`
/// when the name is absent or not followed by an indirect ref.
fn ref_for_name(dict: &[u8], name: &[u8]) -> Option<u32> {
    let mut probe = Vec::with_capacity(name.len() + 1);
    probe.extend_from_slice(name);
    probe.push(b' ');
    let at = find_from(dict, &probe, 0)?;
    let mut i = at + probe.len();
    let start = i;
    while i < dict.len() && dict[i].is_ascii_digit() {
        i += 1;
    }
    if i == start || !dict[i..].starts_with(b" 0 R") {
        return None;
    }
    std::str::from_utf8(&dict[start..i]).ok()?.parse().ok()
}

fn render(html: &str, css: &str) -> Vec<u8> {
    let mut resolver = InMemoryResolver::new();
    resolver.add("tiny.png", TINY_PNG.to_vec());
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("default engine builder must succeed");
    engine
        .render(html, css)
        .expect("issue-428 fixture must render")
        .bytes
}

fn render_fogra39(html: &str, css: &str) -> Vec<u8> {
    let engine = Engine::builder()
        .with_color_profile(ColorProfile::Fogra39)
        .build()
        .expect("FOGRA39 engine builder must succeed");
    engine
        .render(html, css)
        .expect("issue-428 fixture must render under FOGRA39")
        .bytes
}

/// (a) `<img>` inside a `mix-blend-mode` element → the blend-group
/// form XObject's `/Resources /XObject` carries `/IM0` mapped to the
/// SAME indirect ref the page's `/Resources /XObject` maps it to.
/// Pre-Issue-428 the form dict had no `/XObject` entry at all and the
/// `/IM0 Do` inside the group's stream was an undefined name under
/// PDF/A-4 §6.2.2.
#[test]
fn issue_428_img_inside_blend_group_registers_im0_on_form_resources() {
    let html = "<!DOCTYPE html><html><body>\
         <div class=\"backdrop\"><div class=\"blend\">\
         <img src=\"tiny.png\" width=\"40\" height=\"40\"/>\
         </div></div></body></html>";
    let css = ".backdrop { background-color: rgb(240, 200, 80); padding: 10pt; }\
               .blend { mix-blend-mode: multiply; }";
    let pdf = render(html, css);

    let page_im0 = ref_for_name(page_dict(&pdf), b"/IM0")
        .expect("page /Resources must register /IM0 as an indirect ref");

    let forms = blend_group_form_dicts(&pdf);
    assert_eq!(
        forms.len(),
        1,
        "fixture declares exactly one mix-blend-mode element; found {} \
         transparency-group form dicts",
        forms.len()
    );
    let form_im0 = ref_for_name(forms[0], b"/IM0").expect(
        "Issue 428: blend-group form /Resources must register /IM0 — \
         PDF/A-4 §6.2.2 forbids inheriting it from the page",
    );
    assert_eq!(
        form_im0, page_im0,
        "form /IM0 must reference the same indirect image XObject as \
         the page dict (shared object, mirrored locator)"
    );
}

/// (b) spot colour inside a blended element → the form's `/Resources
/// /ColorSpace` carries the `/CS_<name>` Separation entry. The
/// Separation array is written inline (a direct object) in both
/// dicts, so the assertion is name-presence on the form plus
/// name-presence on the page (same registration logic, Issue 428
/// shares the actual writer function).
#[test]
fn issue_428_spot_color_inside_blend_group_registers_separation_on_form() {
    let html = "<!DOCTYPE html><html><body>\
         <div class=\"backdrop\"><div class=\"blend\">spot panel</div></div>\
         </body></html>";
    let css = "@spot-color --pantone-185 {\
                 ink-name: \"PANTONE 185 C\";\
                 tint: 1;\
                 fallback: rgb(228, 0, 43);\
               }\
               .backdrop { background-color: cmyk(0, 0.2, 0.8, 0); padding: 10pt; }\
               .blend { mix-blend-mode: multiply;\
                        background-color: spot-color(--pantone-185);\
                        width: 120pt; height: 40pt; }";
    let pdf = render_fogra39(html, css);

    assert!(
        contains(page_dict(&pdf), b"/CS_pantone-185 "),
        "page /Resources must register the /CS_pantone-185 Separation"
    );

    let forms = blend_group_form_dicts(&pdf);
    assert_eq!(forms.len(), 1, "exactly one blend group expected");
    assert!(
        contains(forms[0], b"/CS_pantone-185 "),
        "Issue 428: blend-group form /Resources must register \
         /CS_pantone-185 — the group's content stream selects it via \
         `/CS_pantone-185 cs` and PDF/A-4 §6.2.2 forbids inheriting it"
    );
    assert!(
        contains(forms[0], b"/Separation"),
        "the form's /CS_pantone-185 entry must be a /Separation array"
    );
}

/// Blurred box-shadow inside a blended element → the form's
/// `/Resources /XObject` carries `/SX0` mapped to the same indirect
/// shadow-bitmap ref as the page dict.
#[test]
fn issue_428_blurred_shadow_inside_blend_group_registers_sx0_on_form() {
    let html = "<!DOCTYPE html><html><body>\
         <div class=\"backdrop\"><div class=\"blend\">shadowed</div></div>\
         </body></html>";
    let css = ".backdrop { background-color: rgb(220, 220, 250); padding: 16pt; }\
               .blend { mix-blend-mode: multiply;\
                        background-color: rgb(200, 60, 60);\
                        box-shadow: 4pt 4pt 6pt rgba(0, 0, 0, 0.5);\
                        width: 100pt; height: 40pt; }";
    let pdf = render(html, css);

    let page_sx0 = ref_for_name(page_dict(&pdf), b"/SX0")
        .expect("page /Resources must register the /SX0 blurred-shadow bitmap");

    let forms = blend_group_form_dicts(&pdf);
    assert_eq!(forms.len(), 1, "exactly one blend group expected");
    let form_sx0 = ref_for_name(forms[0], b"/SX0").expect(
        "Issue 428: blend-group form /Resources must register /SX0 — \
         the group's content stream invokes it via `/SX0 Do`",
    );
    assert_eq!(
        form_sx0, page_sx0,
        "form /SX0 must reference the same indirect shadow XObject as \
         the page dict"
    );
}

/// Nested blend-in-blend: the assembler records `parent` on the inner
/// group and the content builder emits the child's `q /BM_<mode> gs
/// /BG1 Do Q` invocation into the PARENT GROUP's stream — so the
/// parent form's `/Resources /XObject` must resolve `/BG1` itself.
/// Issue 428 registers every page-level `/BG<j>` ref on every form
/// (the same set the page dict registers), which covers the nested
/// case structurally.
#[test]
fn issue_428_nested_blend_groups_register_sibling_bg_refs_on_forms() {
    let html = "<!DOCTYPE html><html><body>\
         <div class=\"backdrop\"><div class=\"outer\">\
         <div class=\"inner\">nested</div>\
         </div></div></body></html>";
    let css = ".backdrop { background-color: rgb(240, 200, 80); padding: 10pt; }\
               .outer { mix-blend-mode: multiply;\
                        background-color: rgb(80, 160, 220);\
                        padding: 8pt; }\
               .inner { mix-blend-mode: screen;\
                        background-color: rgb(200, 60, 60);\
                        width: 60pt; height: 24pt; }";
    let pdf = render(html, css);

    let page = page_dict(&pdf);
    let page_bg0 = ref_for_name(page, b"/BG0").expect("page must register /BG0");
    let page_bg1 = ref_for_name(page, b"/BG1").expect("page must register /BG1");

    let forms = blend_group_form_dicts(&pdf);
    assert_eq!(
        forms.len(),
        2,
        "two mix-blend-mode elements → two transparency-group forms; got {}",
        forms.len()
    );
    for (i, form) in forms.iter().enumerate() {
        let form_bg0 = ref_for_name(form, b"/BG0")
            .unwrap_or_else(|| panic!("Issue 428: form #{i} /Resources must register /BG0"));
        let form_bg1 = ref_for_name(form, b"/BG1")
            .unwrap_or_else(|| panic!("Issue 428: form #{i} /Resources must register /BG1"));
        assert_eq!(
            form_bg0, page_bg0,
            "form #{i} /BG0 ref must match the page's"
        );
        assert_eq!(
            form_bg1, page_bg1,
            "form #{i} /BG1 ref must match the page's"
        );
    }
}

/// Regression guard for the Issue-105 families: the full-mirror form
/// `/Resources` still carries the fonts + blend-mode ExtGState
/// entries it carried pre-Issue-428 (the structural rewrite must not
/// drop the previously-mirrored families).
#[test]
fn issue_428_form_resources_still_carry_fonts_and_blend_extgstate() {
    let html = "<!DOCTYPE html><html><body>\
         <div class=\"backdrop\"><div class=\"blend\">text in group</div></div>\
         </body></html>";
    let css = ".backdrop { background-color: rgb(240, 200, 80); padding: 10pt; }\
               .blend { mix-blend-mode: multiply; }";
    let pdf = render(html, css);

    let page = page_dict(&pdf);
    let page_f0 = ref_for_name(page, b"/F0").expect("page must register /F0");

    let forms = blend_group_form_dicts(&pdf);
    assert_eq!(forms.len(), 1, "exactly one blend group expected");
    let form_f0 =
        ref_for_name(forms[0], b"/F0").expect("form /Resources must register /F0 (Issue 105)");
    assert_eq!(form_f0, page_f0, "form /F0 ref must match the page's");
    assert!(
        contains(forms[0], b"/BM_Multiply"),
        "form /Resources must carry the /BM_Multiply ExtGState (Issue 105)"
    );
}
