//! One `otisk-wasm` instance, used the way `@otisk/preview` is: many
//! renders, never re-instantiated.
//!
//! - GH #187: rendering again and again must not grow linear memory. Each
//!   render used to keep a copy of every font it parsed, about 2 MB a
//!   render, until the instance ran out of memory.
//! - GH #205: a document nested as deep as the wasm build admits renders,
//!   and a deeper one gets the engine's depth error instead of running the
//!   module out of stack. About 190 nested elements used to trap, and a
//!   trapped instance failed every later call.
//! - GH #210: the same for CSS, which has a nesting limit of its own.
//!
//! Wasm memory never shrinks, so the check is on its size: after a few
//! renders have settled the allocator and the bounded caches, a few
//! hundred more must not grow it at all. `gh187_memory_stays_flat.rs`
//! checks the same on the native heap, with the raster path too.
//!
//! Built and run like `wasm_parity.rs` (same artefact, same feature gate):
//!
//! ```text
//! cargo test -p otisk --features wasm_parity --locked --test wasm_long_lived_instance
//! ```

#![cfg(all(feature = "wasm_parity", any(target_os = "linux", target_os = "macos")))]

#[path = "support/fixture_assets.rs"]
mod fixture_assets;
#[path = "support/wasm_build.rs"]
mod wasm_build;

use std::path::PathBuf;

use wasmtime::{Engine as WasmEngine, Instance, Linker, Memory, Module, Store, TypedFunc};

/// `render_pdf_raw(html, html_len, css, css_len, margin_mm, out, out_cap)`.
type RenderPdfRawFn = TypedFunc<(i32, i32, i32, i32, f32, i32, i32), i32>;
/// `render_pdf_raw_with_assets`: [`RenderPdfRawFn`] plus the asset bundle.
type RenderPdfRawWithAssetsFn = TypedFunc<(i32, i32, i32, i32, f32, i32, i32, i32, i32), i32>;

/// `[status: i32][len: u32]` before the payload in the output buffer.
const HEADER_LEN: usize = 8;
/// Output buffer size; the PDFs here are a few tens of KB.
const OUTPUT_BUF_CAP: usize = 4 << 20;

/// One instance plus a region of its memory the host owns.
///
/// The region starts at `__heap_base` when the module exports it, and at
/// the end of memory as it was when the instance started when it does not
/// (the module built by current stable rustc does not export it; the
/// harness in `wasm_parity.rs` has the same fallback). Either way memory
/// is grown once up front to hold it. The guest's allocator only takes
/// pages it grows itself, so the region stays the host's for as long as
/// the instance lives, which is what lets the same inputs be written once
/// and rendered many times.
struct Guest {
    store: Store<()>,
    instance: Instance,
    memory: Memory,
    region: usize,
    region_len: usize,
}

impl Guest {
    fn new(module: &Module, region_len: usize) -> Self {
        let mut store = Store::new(module.engine(), ());
        let instance = Linker::new(module.engine())
            .instantiate(&mut store, module)
            .expect("instantiate otisk-wasm");
        let memory = instance
            .get_memory(&mut store, "memory")
            .expect("otisk-wasm exports its memory");
        let heap_base = instance
            .get_global(&mut store, "__heap_base")
            .and_then(|g| g.get(&mut store).i32())
            .map(|v| v as usize)
            .unwrap_or_else(|| memory.data_size(&store));
        let region = heap_base.next_multiple_of(16);
        let end = region + region_len;
        let have = memory.data_size(&store);
        if end > have {
            memory
                .grow(&mut store, (end - have).div_ceil(65_536) as u64)
                .expect("grow guest memory for the host region");
        }
        Self {
            store,
            instance,
            memory,
            region,
            region_len,
        }
    }

    /// Linear memory size in bytes.
    fn memory_bytes(&self) -> usize {
        self.memory.data_size(&self.store)
    }

    /// Render `html` + `css` to a PDF, with `bundle` (an encoded asset
    /// bundle, see [`encode_asset_bundle`]) as the resolver when it is not
    /// empty. `Err` carries the guest's error message.
    fn render_pdf(&mut self, html: &str, css: &str, bundle: &[u8]) -> Result<Vec<u8>, String> {
        let html_off = self.region;
        let css_off = (html_off + html.len()).next_multiple_of(16);
        let assets_off = (css_off + css.len()).next_multiple_of(16);
        let out_off = (assets_off + bundle.len()).next_multiple_of(16);
        assert!(
            out_off + OUTPUT_BUF_CAP <= self.region + self.region_len,
            "inputs do not fit the host region",
        );
        let memory = self.memory;
        memory
            .write(&mut self.store, html_off, html.as_bytes())
            .unwrap();
        memory
            .write(&mut self.store, css_off, css.as_bytes())
            .unwrap();
        memory.write(&mut self.store, assets_off, bundle).unwrap();
        let i = |n: usize| i32::try_from(n).expect("offset fits i32");
        let written = if bundle.is_empty() {
            let render: RenderPdfRawFn = self
                .instance
                .get_typed_func(&mut self.store, "render_pdf_raw")
                .expect("render_pdf_raw export");
            render.call(
                &mut self.store,
                (
                    i(html_off),
                    i(html.len()),
                    i(css_off),
                    i(css.len()),
                    0.0,
                    i(out_off),
                    i(OUTPUT_BUF_CAP),
                ),
            )
        } else {
            let render: RenderPdfRawWithAssetsFn = self
                .instance
                .get_typed_func(&mut self.store, "render_pdf_raw_with_assets")
                .expect("render_pdf_raw_with_assets export");
            render.call(
                &mut self.store,
                (
                    i(html_off),
                    i(html.len()),
                    i(css_off),
                    i(css.len()),
                    0.0,
                    i(assets_off),
                    i(bundle.len()),
                    i(out_off),
                    i(OUTPUT_BUF_CAP),
                ),
            )
        }
        .map_err(|trap| format!("trap: {trap:#}"))?;
        let written = usize::try_from(written).map_err(|_| format!("status {written}"))?;
        let mut header = [0u8; HEADER_LEN];
        memory.read(&self.store, out_off, &mut header).unwrap();
        let status = i32::from_le_bytes(header[..4].try_into().unwrap());
        let mut payload = vec![0u8; written - HEADER_LEN];
        memory
            .read(&self.store, out_off + HEADER_LEN, &mut payload)
            .unwrap();
        if status == 0 {
            Ok(payload)
        } else {
            Err(String::from_utf8_lossy(&payload).into_owned())
        }
    }
}

/// The wire format `render_pdf_raw_with_assets` reads; the same encoder as
/// `wasm_parity.rs`.
fn encode_asset_bundle(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for (url, payload) in entries {
        out.extend_from_slice(&(url.len() as u32).to_le_bytes());
        out.extend_from_slice(url.as_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
    }
    out
}

fn module() -> Module {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let path = wasm_build::build_parity_wasm(&root);
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    // The call frames of a wasm render live on the host's native stack,
    // which the module cannot size. wasmtime's default allowance (512 KiB)
    // is smaller than a browser's; V8's is 984 KB. Give it about V8's so the
    // depth test measures the module (its own stack and its depth limit),
    // not wasmtime's default.
    let mut config = wasmtime::Config::new();
    config.max_wasm_stack(1 << 20);
    let engine = WasmEngine::new(&config).expect("wasmtime engine");
    Module::from_binary(&engine, &bytes).expect("wasmtime accepts otisk-wasm")
}

/// Renders before the baseline is taken.
const WARM_UP: usize = 5;
/// Renders measured against the baseline.
const RENDERS: usize = 300;

#[test]
fn gh187_repeated_renders_do_not_grow_linear_memory() {
    let module = module();
    let ladder = fixture_assets::font_weight_ladder();
    let bundle = encode_asset_bundle(&ladder);
    let font_face_css = r#"
        @font-face { font-family: "Ladder"; font-weight: 400; src: url("assets/noto-weights/NotoSans-Regular.ttf"); }
        @font-face { font-family: "Ladder"; font-weight: 700; src: url("assets/noto-weights/NotoSans-Bold.ttf"); }
        p { font-family: "Ladder"; }
    "#;
    let cases: [(&str, &str, &str, &[u8]); 2] = [
        (
            "bundled fonts",
            "<p>Hello, Příliš žluťoučký kůň</p>",
            "",
            &[],
        ),
        (
            "@font-face",
            "<p>Regular</p><p><b>Bold</b></p>",
            font_face_css,
            &bundle,
        ),
    ];
    let mut failures = Vec::new();
    for (name, html, css, bundle) in cases {
        let mut guest = Guest::new(&module, bundle.len() + OUTPUT_BUF_CAP + (64 << 10));
        for _ in 0..WARM_UP {
            guest.render_pdf(html, css, bundle).expect("renders");
        }
        let before = guest.memory_bytes();
        for _ in 0..RENDERS {
            guest.render_pdf(html, css, bundle).expect("renders");
        }
        let after = guest.memory_bytes();
        eprintln!("{name}: {before} B after warm-up, {after} B after {RENDERS} more renders");
        if after > before {
            failures.push(format!(
                "{name}: linear memory grew from {before} B to {after} B over {RENDERS} renders",
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// `depth` nested `<div>`s inside `<html><body>`, around one `<span>`.
fn nested(depth: usize) -> String {
    format!(
        "<html><body>{}<span>x</span>{}</body></html>",
        "<div>".repeat(depth),
        "</div>".repeat(depth)
    )
}

/// The deepest `<div>` nesting the wasm build admits: its limit is 128
/// levels, and `<html>`, `<body>` and the `<span>` count too.
const AT_THE_WASM_LIMIT: usize = 124;

/// Layouts rendered at the limit. `inline-block` costs the host stack the
/// most per level. Nested `grid`s are exponentially slow at this depth
/// (GH #196), so they cannot be rendered here.
const AT_THE_LIMIT_CSS: [&str; 4] = [
    "",
    "div { display: inline-block }",
    "div { display: inline-table }",
    "div { display: flex; columns: 2 }",
];

/// A stylesheet nested `levels` deep in each way the engine parses
/// recursively.
fn nested_css(levels: usize) -> [String; 4] {
    let nest = |open: &str, inner: &str, close: &str| {
        format!("{}{inner}{}", open.repeat(levels), close.repeat(levels))
    };
    [
        nest(":is(", "p", ")") + " { color: red }",
        nest(":not(", "p", ")") + " { color: red }",
        format!("p {{ width: {} }}", nest("calc(", "50pt", ")")),
        nest("@media print {", "p { color: red }", "}"),
    ]
}

/// CSS nesting the engine admits, on wasm as natively.
const CSS_NESTING_LIMIT: usize = 64;

#[test]
fn gh210_deep_css_renders_or_is_refused_and_the_instance_survives() {
    let module = module();
    let mut guest = Guest::new(&module, OUTPUT_BUF_CAP + (1 << 20));
    for round in 0..3 {
        for css in nested_css(CSS_NESTING_LIMIT) {
            let pdf = guest
                .render_pdf("<p>Hello</p>", &css, &[])
                .unwrap_or_else(|e| panic!("round {round}: at the limit, {css:.20}: {e}"));
            assert!(pdf.starts_with(b"%PDF-"), "round {round}: at the limit");
        }

        for levels in [CSS_NESTING_LIMIT + 1, 2000, 20_000] {
            for css in nested_css(levels) {
                let refused = guest
                    .render_pdf("<p>Hello</p>", &css, &[])
                    .expect_err("deeper than the limit is refused");
                assert!(
                    refused.contains("CSS nesting depth") && refused.contains("64 limit"),
                    "round {round}, {levels} levels of {css:.20}: {refused}",
                );
            }
        }

        let pdf = guest
            .render_pdf("<p>Hello</p>", "p { color: red }", &[])
            .unwrap_or_else(|e| panic!("round {round}: after the refusals: {e}"));
        assert!(
            pdf.starts_with(b"%PDF-"),
            "round {round}: after the refusals"
        );
    }
}

/// An inline SVG with `links` elements of one kind that refer to the next
/// one, and the last of them to `last`.
fn svg_chain(link: &str, user: &str, links: usize, last: &str) -> String {
    let chain: String = (0..links)
        .map(|i| {
            let next = if i + 1 == links {
                last.to_owned()
            } else {
                format!("k{}", i + 1)
            };
            link.replace("ID", &format!("k{i}")).replace("NEXT", &next)
        })
        .collect();
    format!("<svg width='50' height='50'>{chain}{user}</svg>")
}

/// A link of a chain, what refers to the first one, and the levels of a link.
const SVG_LINKS: [(&str, &str, usize); 7] = [
    (
        "<g id='ID'><use href='#NEXT'/></g>",
        "<use href='#k0'/>",
        2,
    ),
    (
        "<mask id='ID'><rect width='9' height='9' mask='url(#NEXT)'/></mask>",
        "<rect width='9' height='9' mask='url(#k0)'/>",
        1,
    ),
    (
        "<clipPath id='ID'><rect width='9' height='9' clip-path='url(#NEXT)'/></clipPath>",
        "<rect width='9' height='9' clip-path='url(#k0)'/>",
        1,
    ),
    (
        "<pattern id='ID' width='9' height='9'><rect width='9' height='9' fill='url(#NEXT)'/></pattern>",
        "<rect width='9' height='9' fill='url(#k0)'/>",
        2,
    ),
    (
        "<marker id='ID'><path d='M0 0L9 9' marker-start='url(#NEXT)'/></marker>",
        "<path d='M0 0L9 9' marker-start='url(#k0)'/>",
        2,
    ),
    (
        "<filter id='ID'><feImage href='#rID'/></filter>\
         <rect id='rID' width='9' height='9' filter='url(#NEXT)'/>",
        "<rect width='9' height='9' filter='url(#k0)'/>",
        2,
    ),
    (
        "<mask id='ID'><rect width='9' height='9' fill='url(#pID)'/></mask>\
         <pattern id='pID' width='9' height='9'><rect width='9' height='9' mask='url(#NEXT)'/></pattern>",
        "<rect width='9' height='9' mask='url(#k0)'/>",
        3,
    ),
];

/// Levels of an SVG the engine admits, on wasm as natively.
const SVG_NESTING_LIMIT: usize = 64;

#[test]
fn deep_svgs_and_long_selectors_leave_the_instance_usable() {
    let module = module();
    let mut guest = Guest::new(&module, OUTPUT_BUF_CAP + (1 << 20));
    let groups = |levels: usize| {
        format!(
            "<svg width='50' height='50'>{}<rect width='9' height='9'/>{}</svg>",
            "<g opacity='0.9'>".repeat(levels - 2),
            "</g>".repeat(levels - 2)
        )
    };
    let siblings = |combinators: usize| {
        (
            format!("{}<i>x</i>", "<b></b>".repeat(combinators)),
            format!("{}i {{ color: red }}", "b + ".repeat(combinators)),
        )
    };
    // An SVG that is refused is left out of the document, which renders.
    let mut documents = vec![
        groups(SVG_NESTING_LIMIT),
        groups(SVG_NESTING_LIMIT + 1),
        // Inline, its elements count toward the document's 128 levels too.
        groups(120),
    ];
    for (link, user, levels) in SVG_LINKS {
        let at_the_limit = (SVG_NESTING_LIMIT - 2) / levels;
        for (links, last) in [(at_the_limit, "none"), (300, "none"), (1, "k0"), (3, "k0")] {
            documents.push(svg_chain(link, user, links, last));
        }
    }
    for round in 0..3 {
        for html in &documents {
            let pdf = guest
                .render_pdf(html, "", &[])
                .unwrap_or_else(|e| panic!("round {round}: {html:.200}: {e}"));
            assert!(pdf.starts_with(b"%PDF-"), "round {round}: {html:.200}");
        }
        let (html, css) = siblings(256);
        guest
            .render_pdf(&html, &css, &[])
            .unwrap_or_else(|e| panic!("round {round}: a selector at the limit: {e}"));
        for combinators in [257, 30_000] {
            let (html, css) = siblings(combinators);
            let refused = guest
                .render_pdf(&html, &css, &[])
                .expect_err("a longer selector is refused");
            assert!(
                refused.contains("256 combinators"),
                "round {round}: {refused}"
            );
        }
        guest
            .render_pdf("<p>Hello</p>", "", &[])
            .unwrap_or_else(|e| panic!("round {round}: after the refusals: {e}"));
    }
}

#[test]
fn gh205_deep_documents_render_or_are_refused_and_the_instance_survives() {
    let module = module();
    let mut guest = Guest::new(&module, OUTPUT_BUF_CAP + (256 << 10));
    // Several rounds on one instance: a stack that leaked or a state that
    // broke would show up in a later round.
    for round in 0..3 {
        for css in AT_THE_LIMIT_CSS {
            let pdf = guest
                .render_pdf(&nested(AT_THE_WASM_LIMIT), css, &[])
                .unwrap_or_else(|e| panic!("round {round}: at the limit, {css:?}: {e}"));
            assert!(
                pdf.starts_with(b"%PDF-"),
                "round {round}: at the limit, {css:?}"
            );
        }

        for depth in [AT_THE_WASM_LIMIT + 1, 200, 1000, 5000] {
            let refused = guest
                .render_pdf(&nested(depth), "", &[])
                .expect_err("deeper than the limit is refused");
            assert!(
                refused.contains("nesting depth") && refused.contains("128 limit"),
                "round {round}, depth {depth}: {refused}",
            );
        }

        let pdf = guest
            .render_pdf("<p>Hello</p>", "", &[])
            .unwrap_or_else(|e| panic!("round {round}: after the refusals: {e}"));
        assert!(
            pdf.starts_with(b"%PDF-"),
            "round {round}: after the refusals"
        );
    }
}
