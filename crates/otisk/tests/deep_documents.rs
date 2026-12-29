//! Deeply nested documents render or are refused; they never overflow the
//! stack or outlast the time limit.
//!
//! - GH #193: the engine admits 1024 levels of elements, more than a 2 MiB
//!   thread can recurse over. Test threads have 2 MiB, so an overflow here
//!   aborts the test binary, which is a red run too.
//! - GH #196: laying out nested inline-blocks took three times as long per
//!   level, and the time limit was not checked while it did.
//! - GH #210: the CSS parser recursed as deep as the CSS nested.
//! - Selectors were matched one recursion per combinator, however many.
//! - SVG images were converted however deep they nest, and elements that
//!   refer to each other in a loop nest without end.

use std::collections::HashMap;
use std::sync::mpsc;
use std::time::Duration;

use otisk::asset::{AssetResolver, FetchError};
use otisk::{Engine, LayoutQuery, RenderError, ResourceLimits};

/// Close to the 1024 levels the engine admits; `<html>`, `<body>` and the
/// text's own element count too.
const NEAR_THE_LIMIT: usize = 1020;

/// `depth` nested `<div style="…">` around one `x`.
fn nested(style: &str, depth: usize) -> String {
    format!(
        "<html><body>{}<span id=\"deepest\">x</span>{}</body></html>",
        format!("<div style=\"{style}\">").repeat(depth),
        "</div>".repeat(depth)
    )
}

fn engine_with_time_limit(seconds: u32) -> Engine {
    Engine::builder()
        .with_resource_limits(ResourceLimits {
            max_render_seconds: seconds,
            ..ResourceLimits::default()
        })
        .build()
        .expect("engine")
}

/// The error a render of `html` with `css` ends in.
fn refusal(engine: &Engine, html: &str, css: &str) -> String {
    match engine.render(html, css) {
        Ok(_) => panic!("the document rendered"),
        Err(RenderError::ResourceLimit(message)) => message,
        Err(other) => panic!("expected a resource limit, got {other}"),
    }
}

/// Run `f` on a thread of its own and fail when it takes longer than
/// `seconds`, instead of hanging.
fn within<T: Send + 'static>(seconds: u64, f: impl FnOnce() -> T + Send + 'static) -> T {
    let (done, result) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(f());
    });
    result
        .recv_timeout(Duration::from_secs(seconds))
        .unwrap_or_else(|_| panic!("not finished within {seconds} s"))
}

// ----------------------------------------------------------------- #193

#[test]
fn gh193_every_kind_of_nesting_renders_near_the_depth_limit() {
    let engine = Engine::builder().build().expect("engine");
    for style in [
        "display:block",
        "display:inline",
        "display:inline-block",
        "display:flex",
        "display:table",
        "display:inline-table",
        "display:list-item",
        "float:left",
        "position:absolute",
        "column-count:2",
        "overflow:hidden;transform:rotate(1deg);opacity:0.9",
    ] {
        let result = engine.render(&nested(style, NEAR_THE_LIMIT), "");
        let pdf = result.unwrap_or_else(|e| panic!("{style}: {e}"));
        assert!(pdf.bytes.starts_with(b"%PDF-"), "{style}");
    }
}

#[test]
fn gh193_the_layout_report_reads_a_document_near_the_depth_limit() {
    let engine = Engine::builder().build().expect("engine");
    let query = LayoutQuery::ids(["deepest"]);
    let report = engine
        .layout_report(&nested("display:block", NEAR_THE_LIMIT), "", &query)
        .expect("reports");
    assert_eq!(report.pages.len(), 1);
}

#[cfg(feature = "raster-preview")]
#[test]
fn gh193_the_preview_paints_a_document_near_the_depth_limit() {
    let engine = Engine::builder().build().expect("engine");
    let document = engine
        .raster_document_with_failure_diagnostics(&nested("opacity:0.9", NEAR_THE_LIMIT), "")
        .unwrap_or_else(|failure| panic!("{}", failure.error));
    assert!(document.render_page(0, 0.2, u64::MAX).is_ok());
}

#[test]
fn gh193_past_the_depth_limit_the_document_is_refused() {
    let engine = Engine::builder().build().expect("engine");
    let message = refusal(&engine, &nested("display:block", 1100), "");
    assert!(message.contains("DOM nesting depth"), "{message}");
}

/// The nesting renders on a thread of its own; what fails there must reach
/// the caller as it always has.
#[test]
fn gh193_a_deep_document_keeps_its_diagnostics() {
    let engine = Engine::builder().build().expect("engine");
    let css = "@font-face { font-family: X; src: url(missing.ttf) }";
    let shallow = engine.render(&nested("", 2), css).expect("renders");
    let deep = engine.render(&nested("", 200), css).expect("renders");
    assert!(!shallow.diagnostics.is_empty());
    assert_eq!(shallow.diagnostics.len(), deep.diagnostics.len());
}

// ----------------------------------------------------------------- #196

#[test]
fn gh196_nested_inline_blocks_render_in_time() {
    for style in [
        "display:inline-block",
        "display:inline-block;padding:0 1.3px;border:1px solid",
        "display:inline-block;width:98%",
        "display:inline-block;max-width:98%",
    ] {
        within(60, move || {
            engine_with_time_limit(20)
                .render(&nested(style, 40), "")
                .unwrap_or_else(|e| panic!("{style}: {e}"));
        });
    }
}

/// taffy measures nested grids several times per level, so this one cannot
/// finish. The limit has to stop it from inside the layout.
#[test]
fn gh196_the_time_limit_stops_a_layout_that_cannot_finish() {
    let message = within(60, || {
        refusal(&engine_with_time_limit(1), &nested("display:grid", 60), "")
    });
    assert!(message.contains("max_render_seconds 1"), "{message}");
}

// ----------------------------------------------------------------- #210

fn deep_css() -> Vec<(&'static str, String)> {
    let wrap = |open: &str, inner: &str, close: &str, levels: usize| {
        format!("{}{inner}{}", open.repeat(levels), close.repeat(levels))
    };
    let mut sheets = Vec::new();
    for levels in [65, 20_000] {
        sheets.extend([
            (":is()", wrap(":is(", "p", ")", levels) + " { color: red }"),
            (
                ":not()",
                wrap(":not(", "p", ")", levels) + " { color: red }",
            ),
            (
                "calc()",
                format!("p {{ width: {} }}", wrap("calc(", "1px", ")", levels)),
            ),
            (
                "parentheses",
                format!("p {{ width: calc{} }}", wrap("(", "1px", ")", levels)),
            ),
            (
                "@media",
                wrap("@media print {", "p { color: red }", "}", levels),
            ),
        ]);
    }
    sheets
}

fn assert_refused_for_css(message: &str, name: &str) {
    assert!(message.contains("CSS nesting depth"), "{name}: {message}");
}

#[test]
fn gh210_css_that_nests_too_deep_is_refused_and_the_engine_goes_on() {
    let engine = Engine::builder().build().expect("engine");
    let before = engine.render("<p>x</p>", "").expect("renders").bytes;
    for (name, css) in deep_css() {
        assert_refused_for_css(&refusal(&engine, "<p>x</p>", &css), name);
        let in_the_document = format!("<style>{css}</style><p>x</p>");
        assert_refused_for_css(&refusal(&engine, &in_the_document, ""), name);
    }
    let after = engine.render("<p>x</p>", "").expect("renders").bytes;
    assert!(before == after, "a refusal changed later renders");
}

#[test]
fn gh210_a_style_attribute_that_nests_too_deep_is_refused() {
    let engine = Engine::builder().build().expect("engine");
    let html = format!(
        "<p style=\"width: {}1px{}\">x</p>",
        "calc(".repeat(20_000),
        ")".repeat(20_000)
    );
    let message = refusal(&engine, &html, "");
    assert_refused_for_css(&message, "style attribute");
    assert!(message.contains("style attribute"), "{message}");
}

struct Files(HashMap<&'static str, String>);

impl AssetResolver for Files {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        self.0
            .get(url)
            .map(|text| text.clone().into_bytes())
            .ok_or(FetchError::NotFound)
    }
}

#[test]
fn gh210_an_imported_sheet_that_nests_too_deep_is_refused() {
    for (name, css) in deep_css() {
        let engine = Engine::builder()
            .with_asset_resolver(Box::new(Files(HashMap::from([("deep.css", css)]))))
            .build()
            .expect("engine");
        let message = refusal(&engine, "<p>x</p>", "@import url(deep.css);");
        assert_refused_for_css(&message, name);
    }
}

/// Each variable is within the limit; substituted into each other they are
/// not. That makes the declaration invalid, not the document.
#[test]
fn gh210_variables_cannot_add_up_to_an_overflow() {
    let level = |inner: &str| format!("{}{inner}{}", "calc(".repeat(60), ")".repeat(60));
    let mut css = format!("p {{ --v0: {};", level("50pt"));
    for i in 1..15 {
        css += &format!(" --v{i}: {};", level(&format!("var(--v{})", i - 1)));
    }
    css += " width: var(--v14); }";
    let engine = Engine::builder().build().expect("engine");
    let with_variables = engine.render("<p>x</p>", &css).expect("renders").bytes;
    let without = engine.render("<p>x</p>", "").expect("renders").bytes;
    assert!(with_variables == without);
}

#[test]
fn gh210_css_at_the_limit_applies() {
    let engine = Engine::builder().build().expect("engine");
    let selector = format!("{}p{}", ":is(".repeat(64), ")".repeat(64));
    let width = format!("{}50pt{}", "calc(".repeat(64), ")".repeat(64));
    let rule = format!("{selector} {{ color: red; width: {width} }}");
    let deep = format!("{}{rule}{}", "@media print {".repeat(64), "}".repeat(64));
    let deep = engine.render("<p>x</p>", &deep).expect("renders").bytes;
    let flat = engine
        .render("<p>x</p>", "p { color: red; width: 50pt }")
        .expect("renders")
        .bytes;
    assert!(deep == flat, "nesting changed the result");
}

/// The tightest fit on the caller's stack: the text sits 32 levels deep, the
/// most that renders without a thread of its own, and the CSS is at its limit.
#[test]
fn gh210_css_at_the_limit_applies_in_the_deepest_document_on_the_callers_stack() {
    let engine = Engine::builder().build().expect("engine");
    let selector = format!("{}span{}", ":is(".repeat(64), ")".repeat(64));
    let size = format!("{}20pt{}", "calc(".repeat(64), ")".repeat(64));
    let css = format!("{selector} {{ color: red; font-size: {size} }}");
    let html = nested("display:inline-block", 28);
    let deep = engine.render(&html, &css).expect("renders").bytes;
    let flat = engine
        .render(&html, "span { color: red; font-size: 20pt }")
        .expect("renders")
        .bytes;
    assert!(deep == flat, "nesting changed the result");
}

// ------------------------------------------------- combinators in selectors

/// `<b>`s side by side in a document 32 levels deep, and a selector that
/// walks all of them, in the innermost of 64 `:is()`.
#[test]
fn a_selector_at_the_combinator_limit_applies_beneath_the_deepest_nesting() {
    let engine = Engine::builder().build().expect("engine");
    let html = nested("display:inline-block", 27).replace(
        "<span id=\"deepest\">x</span>",
        &format!("<div>{}<i>x</i></div>", "<b></b>".repeat(256)),
    );
    for link in ["b + ", "* ~ "] {
        let selector = format!(
            "{}{}i{}",
            ":is(".repeat(64),
            link.repeat(256),
            ")".repeat(64)
        );
        let long = engine
            .render(&html, &format!("{selector} {{ color: red }}"))
            .expect("renders")
            .bytes;
        let short = engine.render(&html, "i { color: red }").expect("renders");
        assert!(long == short.bytes, "{link} did not match");
    }
}

#[test]
fn a_selector_with_too_many_combinators_is_refused_and_the_engine_goes_on() {
    let before = Engine::builder().build().expect("engine");
    let before = before.render("<p>x</p>", "").expect("renders").bytes;
    for link in ["b + ", "b ~ ", "b > ", "b "] {
        for combinators in [257, 30_000] {
            let css = format!("{}i {{ color: red }}", link.repeat(combinators));
            let engine = Engine::builder()
                .with_asset_resolver(Box::new(Files(HashMap::from([("long.css", css.clone())]))))
                .build()
                .expect("engine");
            let html = format!("<p>{}<i>x</i></p>", "<b></b>".repeat(combinators));
            for (html, css) in [
                (html.clone(), css.clone()),
                (format!("<style>{css}</style>{html}"), String::new()),
                (html, "@import url(long.css);".to_owned()),
            ] {
                let message = refusal(&engine, &html, &css);
                assert!(message.contains("256 combinators"), "{message}");
            }
            let after = engine.render("<p>x</p>", "").expect("renders").bytes;
            assert!(before == after, "a refusal changed later renders");
        }
    }
}

// --------------------------------------------------------------------- SVG

fn svg(body: &str) -> String {
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" \
         xmlns:xlink=\"http://www.w3.org/1999/xlink\" width=\"50\" height=\"50\">{body}</svg>"
    )
}

/// How an element of an SVG makes another one part of itself.
struct Reference {
    name: &'static str,
    /// An element with id `ID` that refers to `#NEXT`.
    link: &'static str,
    /// What refers to the first of them.
    user: &'static str,
}

const REFERENCES: [Reference; 12] = [
    Reference {
        name: "use",
        link: "<g id='ID'><use xlink:href='#NEXT'/><rect width='9' height='9'/></g>",
        user: "<use xlink:href='#k0'/>",
    },
    Reference {
        name: "use, plain href",
        link: "<g id='ID'><use href='#NEXT'/><rect width='9' height='9'/></g>",
        user: "<use href='#k0'/>",
    },
    Reference {
        name: "mask",
        link: "<mask id='ID'><rect width='50' height='50' fill='red' mask='url(#NEXT)'/></mask>",
        user: "<rect width='50' height='50' mask='url(#k0)'/>",
    },
    Reference {
        name: "mask in a style attribute",
        link:
            "<mask id='ID'><rect width='50' height='50' style='fill:red;mask:url(#NEXT)'/></mask>",
        user: "<rect width='50' height='50' style='mask:url(#k0)'/>",
    },
    Reference {
        name: "mask in a style element",
        link: "<style>.ID { mask: url(#NEXT) }</style>\
               <mask id='ID'><rect class='ID' width='50' height='50' fill='red'/></mask>",
        user: "<style>.user { mask: url(#k0) }</style><rect class='user' width='50' height='50'/>",
    },
    Reference {
        name: "mask on a mask",
        link: "<mask id='ID' mask='url(#NEXT)'><rect width='50' height='50' fill='red'/></mask>",
        user: "<rect width='50' height='50' mask='url(#k0)'/>",
    },
    Reference {
        name: "clipPath",
        link: "<clipPath id='ID'><rect width='50' height='50' clip-path='url(#NEXT)'/></clipPath>",
        user: "<rect width='50' height='50' clip-path='url(#k0)'/>",
    },
    Reference {
        name: "pattern as fill",
        link: "<pattern id='ID' width='9' height='9' patternUnits='userSpaceOnUse'>\
               <rect width='9' height='9' fill='url(#NEXT)'/></pattern>",
        user: "<rect width='50' height='50' fill='url(#k0)'/>",
    },
    Reference {
        name: "pattern as stroke",
        link: "<pattern id='ID' width='9' height='9' patternUnits='userSpaceOnUse'>\
               <path d='M0 0L9 9' stroke='url(#NEXT)'/></pattern>",
        user: "<path d='M0 0L50 50' stroke='url(#k0)'/>",
    },
    Reference {
        name: "marker",
        link:
            "<marker id='ID'><path d='M0 0L9 9' stroke='red' marker-start='url(#NEXT)'/></marker>",
        user: "<path d='M0 0L9 9' stroke='red' marker-start='url(#k0)'/>",
    },
    Reference {
        name: "filter with feImage",
        link: "<filter id='ID'><feImage xlink:href='#rID'/></filter>\
               <rect id='rID' width='9' height='9' filter='url(#NEXT)'/>",
        user: "<rect width='50' height='50' filter='url(#k0)'/>",
    },
    Reference {
        name: "mask, then pattern",
        link: "<mask id='ID'><rect width='50' height='50' fill='url(#pID)'/></mask>\
               <pattern id='pID' width='9' height='9' patternUnits='userSpaceOnUse'>\
               <rect width='9' height='9' mask='url(#NEXT)'/></pattern>",
        user: "<rect width='50' height='50' mask='url(#k0)'/>",
    },
];

impl Reference {
    /// `links` elements, each referring to the next one and the last to
    /// `last`, and a user of the first.
    fn chain(&self, links: usize, last: &str) -> String {
        let mut body = String::new();
        for i in 0..links {
            let next = if i + 1 == links {
                last.to_owned()
            } else {
                format!("k{}", i + 1)
            };
            body += &self
                .link
                .replace("ID", &format!("k{i}"))
                .replace("NEXT", &next);
        }
        svg(&(body + self.user))
    }
}

/// `inner` with `levels` plain tags around it.
fn tags(open: &str, inner: &str, close: &str, levels: usize) -> String {
    svg(&format!(
        "{}{inner}{}",
        open.repeat(levels),
        close.repeat(levels)
    ))
}

/// A text in `levels` tspans.
fn tspans(levels: usize) -> String {
    svg(&format!(
        "<text y='20'>{}x{}</text>",
        "<tspan>".repeat(levels),
        "</tspan>".repeat(levels)
    ))
}

/// A text in `levels` tspans behind 20 `use` elements that show each other.
fn tspans_behind_uses(levels: usize) -> String {
    let mut body = format!(
        "<text id='t' y='20'>{}x{}</text>",
        "<tspan>".repeat(levels),
        "</tspan>".repeat(levels)
    );
    let mut next = "t".to_owned();
    for i in 0..20 {
        body += &format!("<g id='k{i}'><use href='#{next}'/></g>");
        next = format!("k{i}");
    }
    svg(&format!("{body}<use href='#{next}'/>"))
}

fn data_url(svg: &str) -> String {
    let mut url = "data:image/svg+xml,".to_owned();
    for c in svg.chars() {
        match c {
            '%' | '"' | '\'' | '<' | '>' | '#' | '&' | ' ' => {
                url += &format!("%{:02X}", u32::from(c));
            }
            c => url.push(c),
        }
    }
    url
}

/// `images` SVG images inside each other, each of `levels` levels.
fn images_in_images(images: usize, levels: usize) -> String {
    let mut image = svg("<rect width='50' height='50' fill='red'/>");
    for _ in 1..images {
        let element = format!(
            "<image width='50' height='50' href='{}'/>",
            data_url(&image)
        );
        image = tags("<g>", &element, "</g>", levels - 2);
    }
    image
}

fn svg_engine(svg: &str) -> Engine {
    Engine::builder()
        .with_asset_resolver(Box::new(Files(HashMap::from([(
            "image.svg",
            svg.to_owned(),
        )]))))
        .build()
        .expect("engine")
}

/// Render an SVG image in the deepest document that uses the caller's
/// stack, as a PDF and as a preview, and return the warnings about it.
fn svg_warnings(svg: &str) -> Vec<String> {
    let engine = svg_engine(svg);
    let html = nested("display:inline-block", 28).replace(
        "<span id=\"deepest\">x</span>",
        "x<img src=\"image.svg\" width=\"50\" height=\"50\">",
    );
    #[cfg(feature = "raster-preview")]
    {
        let document = engine
            .raster_document_with_failure_diagnostics(&html, "")
            .unwrap_or_else(|failure| panic!("{}", failure.error));
        assert!(document.render_page(0, 0.2, u64::MAX).is_ok());
    }
    let output = engine.render(&html, "").expect("the document renders");
    let again = engine.render("<p>x</p>", "").expect("the engine goes on");
    assert!(again.diagnostics.is_empty());
    output
        .diagnostics
        .iter()
        .map(|diagnostic| format!("{diagnostic:?}"))
        .collect()
}

fn assert_svg_refused(svg: &str, name: &str, reason: &str) {
    let warnings = svg_warnings(svg);
    assert!(
        warnings.iter().any(|w| w.contains(reason)),
        "{name}: {warnings:?}"
    );
}

#[test]
fn an_svg_at_the_nesting_limit_renders_on_the_callers_stack() {
    // The `<svg>` and the innermost shape are two of the 64 levels.
    let rect = "<rect width='9' height='9' fill='red'/>";
    for (name, image) in [
        ("groups", tags("<g opacity='0.9'>", rect, "</g>", 62)),
        ("tspans", tspans(62)),
        ("tspans behind uses", tspans_behind_uses(10)),
        ("images", images_in_images(10, 6)),
        ("images only", images_in_images(32, 2)),
    ] {
        assert_eq!(svg_warnings(&image), Vec::<String>::new(), "{name}");
    }
    for reference in &REFERENCES {
        // A link takes one level or more. Halve the way to the longest chain
        // that renders, which is the tightest fit on the stack.
        let (mut renders, mut refused) = (1, 65);
        while refused - renders > 1 {
            let links = (renders + refused) / 2;
            if svg_warnings(&reference.chain(links, "none")).is_empty() {
                renders = links;
            } else {
                refused = links;
            }
        }
        assert!(renders >= 14, "{}: only {renders} links", reference.name);
    }
}

#[test]
fn an_svg_past_the_nesting_limit_is_left_out() {
    let rect = "<rect width='9' height='9' fill='red'/>";
    let mut images = vec![("tspans behind uses", tspans_behind_uses(60))];
    for levels in [63, 1000, 50_000] {
        images.push(("groups", tags("<g>", rect, "</g>", levels)));
        images.push(("nested svg", tags("<svg>", rect, "</svg>", levels)));
        images.push(("tspans", tspans(levels)));
    }
    for reference in &REFERENCES {
        for links in [65, 600] {
            images.push((reference.name, reference.chain(links, "none")));
        }
    }
    for (name, image) in images {
        assert_svg_refused(&image, name, "nests more than 64 levels");
    }
    // Here the innermost image is left out, and the ones around it stay.
    for image in [images_in_images(12, 6), images_in_images(40, 2)] {
        assert_eq!(svg_warnings(&image).len(), 1);
    }
}

/// usvg breaks loops of one and two references of most kinds and renders
/// the rest of the picture; the others are nesting without an end.
#[test]
fn an_svg_that_refers_to_itself_does_not_overflow_the_stack() {
    for reference in &REFERENCES {
        for links in [1, 2] {
            svg_warnings(&reference.chain(links, "k0"));
        }
        for links in [3, 7, 40] {
            let image = reference.chain(links, "k0");
            if reference.name == "marker" {
                svg_warnings(&image);
            } else {
                assert_svg_refused(&image, reference.name, "refers to itself in a loop");
            }
        }
    }
}

/// Gradients and patterns also take over each other's attributes through
/// `href`, which nests nothing.
#[test]
fn chains_and_loops_of_inherited_paint_servers_render() {
    for link in [
        "<linearGradient id='ID' xlink:href='#NEXT'/>",
        "<radialGradient id='ID' href='#NEXT'/>",
        "<pattern id='ID' width='9' height='9' xlink:href='#NEXT'/>",
    ] {
        let reference = Reference {
            name: "href",
            link,
            user: "<rect width='50' height='50' fill='url(#k0)'/>",
        };
        for image in [
            reference.chain(1, "k0"),
            reference.chain(3, "k0"),
            reference.chain(40, "none"),
        ] {
            assert_eq!(svg_warnings(&image), Vec::<String>::new(), "{link}");
        }
    }
}

/// Thousands of elements that refer to the same few are a wide drawing,
/// not a deep one.
#[test]
fn shared_references_in_an_svg_are_not_depth() {
    let body = format!(
        "<defs><linearGradient id='g'><stop stop-color='red'/></linearGradient>\
         <clipPath id='c'><rect width='40' height='40'/></clipPath>\
         <pattern id='p' width='9' height='9' patternUnits='userSpaceOnUse'>\
         <rect width='5' height='5' fill='url(#g)'/></pattern>\
         <g id='icon'><path d='M0 0H9V9' fill='url(#p)' clip-path='url(#c)'/></g></defs>{}",
        "<g clip-path='url(#c)'><use xlink:href='#icon'/><use xlink:href='#icon' x='9'/></g>"
            .repeat(200)
    );
    assert_eq!(svg_warnings(&svg(&body)), Vec::<String>::new());
}

/// Only what really nests counts: neither the depth of a neighbour nor a
/// reference that another declaration overrides.
#[test]
fn depth_counts_along_the_way_taken() {
    let deep = |inner: &str| format!("{}{inner}{}", "<g>".repeat(58), "</g>".repeat(58));
    let rect = "<rect width='9' height='9' fill='red'/>";
    let pattern = |id: &str, fill: &str| {
        format!(
            "<pattern id='{id}' width='9' height='9' patternUnits='userSpaceOnUse'>\
             <rect width='9' height='9' fill='{fill}'/></pattern>"
        )
    };
    for (name, body) in [
        (
            "a deep group beside a used shape with a pattern",
            deep(rect)
                + &pattern("p", "red")
                + "<g id='s'><rect width='9' height='9' fill='url(#p)'/></g><use href='#s'/>",
        ),
        (
            "patterns in patterns, reached in two ways",
            (0..20)
                .map(|i| pattern(&format!("p{i}"), &format!("url(#p{})", i + 1)))
                .collect::<String>()
                + &pattern("p20", "red")
                + "<rect id='s' width='9' height='9' fill='url(#p0)'/><use href='#s'/>",
        ),
        (
            "a deep group beside an image",
            deep(rect)
                + &format!(
                    "<image width='9' height='9' href='{}'/>",
                    data_url(&svg(rect))
                ),
        ),
        (
            "a pattern its own content would inherit",
            format!(
                "<style>pattern rect {{ fill: red }}</style><g fill='url(#p)'>{}\
                 <rect width='9' height='9'/></g>",
                "<pattern id='p' width='9' height='9' patternUnits='userSpaceOnUse'>\
                 <rect width='9' height='9'/></pattern>"
            ),
        ),
        (
            "a paint inherited twice on every level",
            pattern("p", "red")
                + &format!(
                    "<g fill='url(#p)'>{}<rect width='9' height='9'/>{}</g>",
                    "<g fill='inherit' style='fill:inherit'>".repeat(50),
                    "</g>".repeat(50)
                ),
        ),
        (
            "many patterns of one id, named many times by many shapes",
            pattern("p", "red").repeat(1000)
                + &format!(
                    "<g fill='{}'>{}</g>",
                    "url(#p) ".repeat(1000),
                    rect.replace(" fill='red'", "").repeat(100)
                ),
        ),
        (
            "a loop of filters that a style overrides",
            "<filter id='a'><feImage href='#b'/></filter><filter id='c'><feFlood/></filter>\
             <rect id='b' width='9' height='9' filter='url(#a)' style='filter:url(#c)'/>"
                .to_owned(),
        ),
    ] {
        assert_eq!(svg_warnings(&svg(&body)), Vec::<String>::new(), "{name}");
    }
}

/// Loops that take an unusual way: whether the SVG is refused or usvg reads
/// it otherwise and renders it, the render ends.
#[test]
fn loops_that_are_hard_to_see_end() {
    // Three masks, each on the shape in the one before.
    let masks = |id: &str, mask: [&str; 3]| {
        let mut body = "<rect width='9' height='9' mask='url(#a)'/>".to_owned();
        for (name, mask) in ["a", "b", "c"].iter().zip(mask) {
            body += &format!(
                "<mask {}><rect width='9' height='9' {mask}/></mask>",
                id.replace("ID", name)
            );
        }
        body
    };
    let inherited = |groups: usize| {
        format!(
            "<g fill='url(#p)'><pattern id='p' width='9' height='9'>{}\
             <rect width='9' height='9' fill='inherit'/>{}</pattern>\
             <rect width='9' height='9'/></g>",
            "<g fill='inherit'>".repeat(groups),
            "</g>".repeat(groups)
        )
    };
    let style = ["b", "c", "a"].map(|to| format!("xmlns:x='urn:x' x:style='mask:url(#{to})'"));
    let bodies = vec![
        inherited(0),
        inherited(1),
        inherited(40),
        masks(
            "xml:id='ID'",
            ["mask='url(#b)'", "mask='url(#c)'", "mask='url(#a)'"],
        ),
        masks("id='ID'", [&style[0], &style[1], &style[2]]),
        masks(
            "id='ID)'",
            [
                "mask='url(\"#b)\")'",
                "mask='url(\"#c)\")'",
                "mask='url(\"#a)\")'",
            ],
        )
        .replace("mask='url(#a)'", "mask='url(\"#a)\")'"),
        "<filter id='a' href='#b'/><filter id='b'><feImage href='#g'/></filter>\
         <g id='g'><rect width='9' height='9' filter='url(#a)'/></g>"
            .to_owned(),
        "<pattern id='o' fill='url(#a)'>\
         <pattern id='a' width='9' height='9' patternUnits='userSpaceOnUse'>\
         <rect width='9' height='9'/></pattern></pattern>\
         <rect width='50' height='50' fill='url(#a)'/>"
            .to_owned(),
        "<filter id='f'><feImage href='#r'/><feImage href='#u'/></filter>\
         <rect id='r' width='9' height='9' filter='url(#f)'/><use id='u' href='#r'/>"
            .to_owned(),
        // The attribute names a filter that shows its own element, which usvg
        // breaks, but the style overrides it with two that show each other.
        "<filter id='f'><feImage href='#r'/></filter>\
         <filter id='g'><feImage href='#s'/></filter>\
         <filter id='h'><feImage href='#r'/></filter>\
         <rect id='r' width='9' height='9' filter='url(#f)' style='filter:url(#g)'/>\
         <rect id='s' width='9' height='9' filter='url(#h)'/>"
            .to_owned(),
    ];
    within(60, move || {
        for body in bodies {
            svg_warnings(&svg(&body));
        }
    });
}

/// A chain of `href` that enters a loop after its first element.
#[test]
fn a_loop_of_inherited_attributes_that_begins_later_ends() {
    let images = [
        ("pattern", "fill", "width='9' height='9'"),
        ("linearGradient", "fill", ""),
        ("radialGradient", "stroke", ""),
        ("filter", "filter", ""),
    ]
    .map(|(element, property, attributes)| {
        svg(&format!(
            "<{element} id='a' {attributes} href='#b'/><{element} id='b' href='#c'/>\
             <{element} id='c' href='#b'/>\
             <rect width='50' height='50' {property}='url(#a)'/>"
        ))
    });
    within(60, move || {
        for image in images {
            assert_eq!(svg_warnings(&image), Vec::<String>::new());
        }
    });
}

/// Pieces that each use the next one twice, 20 deep. usvg converts those in
/// user space once and shares them, but a renderer paints every use.
#[test]
fn an_svg_whose_references_multiply_is_refused_in_time() {
    let user_space = "width='50' height='50'";
    for (name, element, property, attributes) in [
        ("clip path", "clipPath", "clip-path", ""),
        (
            "clip path of the bounding box",
            "clipPath",
            "clip-path",
            "clipPathUnits='objectBoundingBox'",
        ),
        ("mask", "mask", "mask", "maskUnits='userSpaceOnUse'"),
        ("mask of the bounding box", "mask", "mask", ""),
        (
            "pattern",
            "pattern",
            "fill",
            "patternUnits='userSpaceOnUse'",
        ),
        ("pattern of the bounding box", "pattern", "fill", ""),
        ("filter", "filter", "filter", "filterUnits='userSpaceOnUse'"),
    ] {
        // From the innermost one, so that most uses find a converted piece.
        for inner_first in [false, true] {
            let mut pieces = vec![format!(
                "<{element} id='k0' {attributes} {user_space}>{}</{element}>",
                if element == "filter" {
                    "<feOffset dx='1'/>"
                } else {
                    "<rect width='50' height='50' fill='red'/>"
                }
            )];
            for i in 1..=20 {
                let shape = format!("<rect {user_space} {property}='url(#k{})'", i - 1);
                let content = if element == "filter" {
                    format!("{shape} id='s{i}'/>")
                } else {
                    String::new()
                };
                let uses = if element == "filter" {
                    format!("<feImage href='#s{i}'/>")
                } else {
                    format!("{shape}/>")
                };
                pieces.push(format!(
                    "{content}<{element} id='k{i}' {attributes} {user_space}>{}</{element}>",
                    uses.repeat(2)
                ));
            }
            let mut body = pieces.concat();
            if inner_first {
                for i in 0..20 {
                    body += &format!("<rect {user_space} {property}='url(#k{i})'/>");
                }
            }
            body += &format!("<rect {user_space} {property}='url(#k20)'/>");
            let warnings = within(60, move || svg_warnings(&svg(&body)));
            assert_eq!(warnings.len(), 1, "{name}: {warnings:?}");
        }
    }
}

/// A long text shown by many `use` elements.
#[test]
fn an_svg_whose_text_multiplies_is_refused_in_time() {
    let body = format!(
        "<text id='t' y='20'>{}</text>{}",
        "x".repeat(50_000),
        "<use href='#t'/>".repeat(1_000)
    );
    let warnings = within(60, move || svg_warnings(&svg(&body)));
    assert_eq!(warnings.len(), 1, "{warnings:?}");
}

/// Without a resolver an SVG shows no file, whether it exists or not.
#[test]
fn an_svg_reads_no_file_from_the_disk() {
    let file = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/deep_documents/pixel.svg"
    );
    assert!(std::path::Path::new(file).exists());
    let engine = Engine::builder().build().expect("engine");
    let render = |file: &str| {
        let image = svg(&format!("<image width='50' height='50' href='{file}'/>"));
        [image.clone(), format!("<img src=\"{}\">", data_url(&image))]
            .map(|html| engine.render(&html, "").expect("renders").bytes)
    };
    assert!(render(file) == render(&file.replace("pixel", "p1xel")));
}

#[test]
fn a_long_selector_in_an_svg_is_refused() {
    let image = |combinators: usize| {
        svg(&format!(
            "<style>{}rect {{ fill: blue }}</style>{}",
            "rect + ".repeat(combinators),
            "<rect width='9' height='9'/>".repeat(combinators + 1)
        ))
    };
    assert_eq!(svg_warnings(&image(256)), Vec::<String>::new());
    for combinators in [257, 30_000] {
        assert_svg_refused(&image(combinators), "selector", "256 combinators");
    }
}

/// An SVG file that shows itself, directly or through a second one.
#[test]
fn svg_files_that_include_each_other_end() {
    let show = |file: &str| {
        svg(&format!(
            "<rect width='9' height='9'/><image width='50' height='50' href='{file}'/>"
        ))
    };
    for (a, b) in [("a.svg", "a.svg"), ("b.svg", "a.svg")] {
        let files = HashMap::from([("a.svg", show(a)), ("b.svg", show(b))]);
        let engine = Engine::builder()
            .with_asset_resolver(Box::new(Files(files)))
            .build()
            .expect("engine");
        let output = engine
            .render("<p>x</p><img src=\"a.svg\">", "")
            .expect("renders");
        assert_eq!(output.diagnostics.len(), 1, "{:?}", output.diagnostics);
    }
}

/// The same without any file: inline in the HTML and as a `data:` URL.
#[test]
fn an_svg_within_the_html_is_checked_too() {
    let engine = Engine::builder().build().expect("engine");
    let looping = REFERENCES[2].chain(3, "k0");
    let deep = tags("<g>", "<rect width='9' height='9'/>", "</g>", 63);
    for image in [&looping, &deep] {
        for html in [
            format!("<p>x</p>{image}"),
            format!("<p>x</p><img src=\"{}\">", data_url(image)),
        ] {
            let output = engine.render(&html, "").expect("the document renders");
            assert_eq!(output.diagnostics.len(), 1, "{:?}", output.diagnostics);
        }
    }
}
