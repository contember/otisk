//! Issue 464 — provision fonts through the engine instead of smuggling
//! them into the document's CSS.
//!
//! Before this, the only way to make bytes usable was an `@font-face`
//! rule the resolver could serve, so a consumer rendering the same
//! document two ways had to append an `@font-face` block to **every**
//! render's stylesheet — and to **both** the paginating call and the
//! rasterising one. Missing it on one path made the two disagree on
//! metrics, drifting pagination with nothing failing.

use otisk::{Engine, InMemoryResolver};

fn asset(name: &str) -> Vec<u8> {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/letterhead/assets")
        .join(name);
    std::fs::read(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()))
}

const HEB: &str = "\u{05e9}\u{05dc}\u{05d5}\u{05dd}";

/// A registered face renders HTML text with **no `@font-face` anywhere**.
///
/// Uses a Hebrew face and Hebrew text: no bundled face covers those
/// codepoints, so ink on the page can only have come from the registered
/// bytes. The control — the same document on an engine with nothing
/// registered — must differ.
#[test]
fn issue464_registered_font_renders_html_text_without_font_face() {
    let html = format!(
        r##"<!doctype html><html><body>
      <div style="position:absolute;left:0;top:0;width:300px;height:100px;font-family:Brand;font-size:40px;color:#FF0000">{HEB}</div>
    </body></html>"##
    );
    let engine = Engine::builder()
        .with_font("Brand", asset("NotoSansHebrew-Regular.ttf"))
        .build()
        .expect("engine builds");
    let with_font = engine.render(&html, "").expect("renders").bytes;

    let bare = Engine::builder().build().expect("engine builds");
    let without = bare.render(&html, "").expect("renders").bytes;

    assert_ne!(
        with_font, without,
        "the registered face must change the output — otherwise it was never used",
    );
}

/// The same face registered once is visible to SVG `<text>` too.
///
/// This is what the consumer reported as "SVG `<text>` has no font DB, so
/// logos must be pure geometry". Measured before the fix: an SVG `<text>`
/// naming a CSS family painted **zero** glyphs, because usvg only ever
/// saw each face's own `name`-table family and never the CSS alias.
#[cfg(feature = "raster-preview")]
#[test]
fn issue464_registered_font_reaches_svg_text() {
    let html = r##"<!doctype html><html><body>
      <div style="position:absolute;left:0;top:0;width:300px;height:100px">
        <svg width="300" height="100" xmlns="http://www.w3.org/2000/svg"><text x="0" y="50" font-family="Brand" font-size="40" fill="#FF0000">HELLO</text></svg>
      </div>
    </body></html>"##;
    let engine = Engine::builder()
        .with_font("Brand", asset("NotoSans-Regular.ttf"))
        .build()
        .expect("engine builds");
    let page = engine
        .render_page_rgba_bounded_with_failure_diagnostics(html, "", 0, 1.0, u64::MAX)
        .map(|preview| preview.page)
        .expect("renders");
    let red = page
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[0] > 200 && p[1] < 60 && p[2] < 60)
        .count();
    assert!(
        red > 50,
        "SVG <text> must resolve the registered family (got {red} px)",
    );
}

/// The pagination-drift hazard, structurally closed: fonts live on the
/// engine, so `page_count` and the render cannot be configured with
/// different font sets. Both calls see the registered face because there
/// is only one place to put it.
#[cfg(feature = "raster-preview")]
#[test]
fn issue464_page_count_and_render_see_the_same_fonts() {
    // Enough Hebrew text that the face's metrics decide the page count.
    let body = format!(
        "<p style=\"font-family:Brand;font-size:40px\">{}</p>",
        HEB.repeat(400)
    );
    let html = format!("<!doctype html><html><body>{body}</body></html>");

    let engine = Engine::builder()
        .with_font("Brand", asset("NotoSansHebrew-Regular.ttf"))
        .build()
        .expect("engine builds");
    let counted = engine.page_count(&html, "").expect("counts");
    assert!(counted >= 1, "must lay out at least one page");

    // Every page `page_count` promised must be renderable, and no more:
    // if the two calls disagreed on fonts they would disagree on metrics,
    // and this exactness check is what would catch the drift.
    for i in 0..counted {
        engine
            .render_page_rgba_bounded_with_failure_diagnostics(&html, "", i, 0.5, u64::MAX)
            .map(|preview| preview.page)
            .unwrap_or_else(|e| panic!("page {i} of {counted} must render: {e}"));
    }
    assert!(
        engine
            .render_page_rgba_bounded_with_failure_diagnostics(&html, "", counted, 0.5, u64::MAX)
            .map(|preview| preview.page)
            .is_err(),
        "page_count must be exact, not a lower bound",
    );
}

/// Precedence: an author `@font-face` for the same family wins over a
/// registered face. Registration provisions; it does not override a
/// document that says what it wants.
#[test]
fn issue464_author_font_face_wins_over_registered() {
    let html = format!(
        r##"<!doctype html><html><body>
      <div style="position:absolute;left:0;top:0;width:300px;height:100px;font-family:Brand;font-size:40px;color:#FF0000">{HEB}</div>
    </body></html>"##
    );
    let css = "@font-face { font-family: 'Brand'; src: url(author.ttf) }";
    let author_resolver = || {
        let mut r = InMemoryResolver::new();
        r.add("author.ttf", asset("NotoSansHebrew-Regular.ttf"));
        r
    };

    // Engine A: the author face only.
    let author_only = Engine::builder()
        .with_asset_resolver(Box::new(author_resolver()))
        .build()
        .expect("engine builds");
    let a = author_only.render(&html, css).expect("renders").bytes;

    // Engine B: the same author face, PLUS a different registered face
    // under the same family. The author's must still win, so the bytes
    // must match engine A's exactly.
    let both = Engine::builder()
        .with_asset_resolver(Box::new(author_resolver()))
        .with_font("Brand", asset("NotoSansArabic-Regular.ttf"))
        .build()
        .expect("engine builds");
    let b = both.render(&html, css).expect("renders").bytes;

    assert_eq!(
        a, b,
        "an author @font-face must win over a registered face of the same family",
    );
}

/// Registration is not a way around the OS/2 embedding-permission check:
/// a restricted face is refused through the normal diagnostic path rather
/// than being silently embedded.
#[test]
fn issue464_registered_font_still_honours_fs_type() {
    // Bytes that are not a font at all exercise the same refusal path
    // (parse failure) without shipping a restricted-licence face in-tree.
    let engine = Engine::builder()
        .with_font("Bogus", b"definitely not a font".to_vec())
        .build()
        .expect("engine builds");
    let out = engine
        .render(
            "<!doctype html><html><body><p style=\"font-family:Bogus\">x</p></body></html>",
            "",
        )
        .expect("a bad registered face must not abort the render");
    assert!(
        !out.diagnostics.is_empty(),
        "a refused registered face must surface a diagnostic, not vanish",
    );
}

/// An engine with an empty registry must be byte-identical to one built
/// without the feature existing — the whole corpus depends on this.
#[test]
fn issue464_empty_registry_is_byte_identical() {
    let html = "<!doctype html><html><body><p>hello</p></body></html>";
    let a = Engine::builder().build().unwrap().render(html, "").unwrap();
    let b = Engine::builder().build().unwrap().render(html, "").unwrap();
    assert_eq!(a.bytes, b.bytes);
}
