//! Issue 275 — `rgba(...)` background alpha drives a constant-alpha
//! ExtGState in the emitted content stream.
//!
//! This case renders a page and then runs `pdf::build_content_stream`
//! over it, asserting on the emitted PDF tokens — a page + pdf
//! integration test. It lived in `page/tests.rs` while page was an engine
//! module, but page is now the `otisk-page`-bound layer *below* pdf, so a
//! page unit test cannot reach `otisk::pdf`. It belongs here, where both
//! `otisk::page` and `otisk::pdf` are visible.

use otisk::box_tree::build;
use otisk::dom::parse_html;
use otisk::layout::fragment::Fragment;
use otisk::layout::inline::BundledFontProvider;
use otisk::page::assemble::layout_page;
use otisk::page::geometry::{Margins, PageSize};
use otisk::pdf::{build_content_stream, ContentStreamOptions};
use otisk::style::computed::tree::{cascade_with_ua, compute_tree, ComputeOptions};
use otisk::style::css::parse::parse_stylesheet;

/// Render a single page from raw HTML + author CSS via the public engine
/// pipeline (mirrors the old `page/tests.rs::render` helper).
fn render(html: &str, css: &str, margins: Margins) -> otisk::page::Page {
    let doc = parse_html(html);
    let author = parse_stylesheet(css);
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let arena = build(&doc, &styles);
    let provider = BundledFontProvider::new();
    layout_page(&arena, PageSize::A4, margins, &provider)
}

/// Issue 275 — a semi-transparent `background-color` carries its alpha to
/// both the fragment fill and a `/GS_<n> gs` ExtGState wrapping the fill in
/// the content stream.
///
/// The byte-identity guard: every fixture in the WASM-parity baseline uses
/// opaque colours (`a == 255`), which short-circuit inside
/// `pdf::content::opacity_gs_for_alpha`, so those fixtures produce no new
/// bytes and the SHA-256 baseline is preserved.
#[test]
fn rgba_background_emits_constant_alpha() {
    // Render a single semi-transparent black box with explicit width/height
    // so the rect fragment is non-zero-area and lands on the page.
    let css = "div { background-color: rgba(0, 0, 0, 0.5); width: 100pt; height: 50pt; }";
    let page = render("<div></div>", css, Margins::DEFAULT);

    // ---- (1) Fragment level — the rect's fill carries the alpha. ----
    let rect = page
        .fragments
        .iter()
        .find_map(|f| match f {
            Fragment::Rect(r) => Some(r),
            _ => None,
        })
        .expect("expected a Fragment::Rect for the semi-transparent div");
    let fill = rect
        .fill
        .as_ref()
        .expect("rect.fill must be Some for a `background-color`-bearing box");
    assert_eq!(
        fill.alpha_u8(),
        128,
        "rgba(0, 0, 0, 0.5) -> alpha must be 128 (0.5 * 255 rounded), got {} \
         — Issue 275 parser / cascade / emit path",
        fill.alpha_u8()
    );

    // ---- (2) Content-stream level — `/GS_<n> gs` wraps the rect. ----
    //
    // The page has no glyph fragments (the `<div>` has no text), so an empty
    // font slice drives `build_content_stream` through the rect-emit path.
    // With one alpha-bearing fragment the pool index is `0`, so the
    // ExtGState resource name is `GS_0`.
    let stream = build_content_stream(&page, &[], &[], &ContentStreamOptions::default()).bytes;
    let stream_str = String::from_utf8_lossy(&stream);
    assert!(
        stream_str.contains("/GS_0 gs"),
        "expected `/GS_0 gs` (ExtGState reference for the rgba background) \
         in the content stream — Issue 275 fill-alpha emit path. Stream =\n{}",
        stream_str
    );

    // The `gs` operator must sit before the fill — otherwise the ExtGState
    // change applies AFTER the paint and the rect paints opaque.
    let gs_off = stream_str
        .find("/GS_0 gs")
        .expect("checked above that /GS_0 gs is present");
    let after_gs = &stream_str[gs_off..];
    assert!(
        after_gs.contains(" re\n"),
        "expected a rectangle path (` re`) AFTER `/GS_0 gs`; \
         stream after gs =\n{after_gs}"
    );
    assert!(
        after_gs.contains("\nf\n"),
        "expected a fill operator (`f`) AFTER `/GS_0 gs`; \
         stream after gs =\n{after_gs}"
    );
}

/// CSS `opacity` is a transparency group: the page stream invokes one form
/// XObject through an ExtGState that carries the alpha (`/ca` + `/CA`),
/// and the element's own fill and its child's fill both live in the form,
/// painted opaque there. Before, each fill got its own `/ca`, so the child
/// showed the parent through it.
#[test]
fn opacity_is_one_group_invoked_with_its_alpha() {
    let css = ".op { opacity: 0.5; background-color: rgb(255, 0, 0); width: 100pt; height: 50pt; }
               .child { background-color: rgb(0, 0, 255); width: 50pt; height: 25pt; }";
    let page = render(
        r#"<div class="op"><div class="child"></div></div>"#,
        css,
        Margins::DEFAULT,
    );
    assert_eq!(page.blend_groups.len(), 1, "one group for the element");
    let content = build_content_stream(&page, &[], &[], &ContentStreamOptions::default());
    let outer = String::from_utf8_lossy(&content.bytes);
    assert!(
        outer.contains("/GS_0 gs\n/BG0 Do"),
        "the page invokes the group through the alpha ExtGState:\n{outer}"
    );
    assert!(
        !outer.contains(" re\n"),
        "no fill on the page itself:\n{outer}"
    );
    let key = content.overprint_pool[0];
    assert_eq!(key.alpha_u8, Some(128), "the ExtGState carries opacity 0.5");
    assert_eq!(key.blend, None);
    assert_eq!(key.smask, None);
    let form = String::from_utf8_lossy(&content.blend_groups[0].bytes);
    assert_eq!(
        form.matches(" re\n").count(),
        2,
        "both fills paint in the group:\n{form}"
    );
    assert!(!form.contains(" gs"), "opaque inside the group:\n{form}");
}

/// A `Normal` group with no alpha and no mask (the assembler never builds
/// one, a host might) is invoked with a bare `Do`: there is no
/// `/BM_Normal` ExtGState to name.
#[test]
fn a_plain_normal_group_names_no_extgstate() {
    let mut page = render(
        r#"<div class="m"></div>"#,
        ".m { mix-blend-mode: multiply; width: 50pt; height: 50pt; background-color: rgb(255, 0, 0); }",
        Margins::DEFAULT,
    );
    assert_eq!(page.blend_groups.len(), 1);
    page.blend_groups[0].mode = otisk::style::css::property::BlendMode::Normal;
    let content = build_content_stream(&page, &[], &[], &ContentStreamOptions::default());
    let outer = String::from_utf8_lossy(&content.bytes);
    assert!(outer.contains("/BG0 Do"), "the group is invoked:\n{outer}");
    assert!(!outer.contains(" gs"), "with no ExtGState:\n{outer}");
}

/// The group forms on a page share one indirect `/Resources` dictionary.
/// Each used to carry its own copy of the page registration, which lists
/// every `/BG<n>` on the page, so 300 sibling `opacity` blocks wrote 2 MB.
#[test]
fn many_opacity_groups_share_one_resources_dictionary() {
    let html: String = (0..300).map(|_| r#"<div class="o"></div>"#).collect();
    let css = ".o { opacity: 0.5; width: 20pt; height: 1pt; background-color: rgb(255, 0, 0); }";
    let engine = otisk::Engine::builder().build().expect("engine");
    let pdf = engine.render(&html, css).expect("renders").bytes;
    assert!(
        pdf.len() < 200_000,
        "{} bytes for 300 opacity groups",
        pdf.len()
    );
}
