//! Issue 350 — nested tables render (Prince 15 parity audit).
//!
//! Pre-350 a `<table>` inside a table cell collapsed to a zero-sized
//! taffy leaf in the cell's block sub-layout (the `table_sizes` map
//! was empty there) AND the cell-subtree painter had no Table arm —
//! the inner table's cells, backgrounds and text silently vanished
//! from the PDF. A table inside an inline-block interior was dropped
//! by the same paint gap.
//!
//! These tests pin the end-to-end surface through `Engine::render`:
//!
//! * the nested table's TEXT reaches the PDF text layer (no silent
//!   content loss — the Issue 350 acceptance bullet);
//! * the documented v1 residual (table inside an inline-block
//!   interior, deferred per Issue 173's inline-only scope) surfaces
//!   the new `W0024` `NestedTableInInlineBlock` warning (EN + CS)
//!   instead of disappearing silently;
//! * fully-rendered nested/page-level tables emit no `W0024`.

use otisk::{DiagCode, Engine, Severity};

/// Issue 350 — the nested table's cell text must survive into the PDF
/// (pre-350 it vanished without a trace).
#[test]
fn nested_table_text_reaches_the_pdf() {
    let html = r#"<body>
        <table class="outer"><tr><td>
            <table class="inner"><tr><td>NESTEDCELLTEXT</td></tr></table>
        </td></tr></table>
    </body>"#;
    let css = r#"
        .outer { width: 200pt; border-collapse: collapse; }
        .inner { width: 100%; border-collapse: collapse; }
    "#;
    let result = Engine::builder()
        .build()
        .expect("engine build")
        .render(html, css)
        .expect("render");
    let text = pdf_extract::extract_text_from_mem(&result.bytes).expect("extract text");
    assert!(
        text.contains("NESTEDCELLTEXT"),
        "Issue 350: the nested table's cell text must render; got {text:?}"
    );
    assert!(
        !result
            .diagnostics
            .iter()
            .any(|d| d.code == DiagCode::NestedTableInInlineBlock),
        "a rendered table-in-cell must not fire W0024; got {:?}",
        result.diagnostics
    );
}

/// Issue 350 — depth-2 nesting end-to-end: the innermost text renders.
#[test]
fn depth2_nested_table_text_reaches_the_pdf() {
    let html = r#"<body>
        <table class="l0"><tr><td>
            <table class="l1"><tr><td>
                <table class="l2"><tr><td>DEEPTEXT</td></tr></table>
            </td></tr></table>
        </td></tr></table>
    </body>"#;
    let css = r#"
        .l0 { width: 200pt; border-collapse: collapse; }
        .l1, .l2 { width: 100%; border-collapse: collapse; }
    "#;
    let result = Engine::builder()
        .build()
        .expect("engine build")
        .render(html, css)
        .expect("render");
    let text = pdf_extract::extract_text_from_mem(&result.bytes).expect("extract text");
    assert!(
        text.contains("DEEPTEXT"),
        "Issue 350: depth-2 nested text must render; got {text:?}"
    );
}

/// Issue 350 — the documented v1 residual: a table inside an
/// inline-block interior surfaces `W0024` through `Engine::render`
/// (count + severity + structured args), replacing the pre-350 silent
/// drop.
#[test]
fn table_in_inline_block_emits_w0024_warning() {
    let html = r#"<body>
        <span class="ib"><table><tr><td>gone</td></tr></table></span>
    </body>"#;
    let css = r#"
        .ib { display: inline-block; width: 150pt; }
        table { width: 100%; border-collapse: collapse; }
    "#;
    let result = Engine::builder()
        .build()
        .expect("engine build")
        .render(html, css)
        .expect("render");
    let warning = result
        .diagnostics
        .iter()
        .find(|d| d.code == DiagCode::NestedTableInInlineBlock)
        .expect("inline-block-hosted table must surface W0024 NestedTableInInlineBlock");
    assert_eq!(warning.severity, Severity::Warning);
    assert_eq!(
        warning.args.get("count").map(String::as_str),
        Some("1"),
        "structured args must carry the dropped-table count"
    );
    assert!(
        warning.message.contains("inline-block"),
        "message must name the inline-block context; got {:?}",
        warning.message
    );
}

/// Issue 350 — the W0024 message localises to Czech.
#[test]
fn w0024_warning_localises_to_czech() {
    let html = r#"<body>
        <span class="ib"><table><tr><td>x</td></tr></table></span>
    </body>"#;
    let css = r#".ib { display: inline-block; width: 100pt; }"#;
    let result = Engine::builder()
        .with_locale("cs")
        .build()
        .expect("engine build")
        .render(html, css)
        .expect("render");
    let warning = result
        .diagnostics
        .iter()
        .find(|d| d.code == DiagCode::NestedTableInInlineBlock)
        .expect("W0024 must surface under the cs locale too");
    assert!(
        warning.message.contains("inline-blocku"),
        "CS message must read in Czech; got {:?}",
        warning.message
    );
}

/// Issue 350 control — a page-level table fires no W0024.
#[test]
fn page_level_table_emits_no_w0024() {
    let html = r#"<body><table><tr><td>plain</td></tr></table></body>"#;
    let css = r#"table { width: 100pt; border-collapse: collapse; }"#;
    let result = Engine::builder()
        .build()
        .expect("engine build")
        .render(html, css)
        .expect("render");
    assert!(
        !result
            .diagnostics
            .iter()
            .any(|d| d.code == DiagCode::NestedTableInInlineBlock),
        "page-level tables must not warn; got {:?}",
        result.diagnostics
    );
}
