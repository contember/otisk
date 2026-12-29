//! Issue 357 — percentage margins and padding (Prince 15.4 parity
//! audit).
//!
//! Pre-357 every `margin: 25%` / `padding: 10%` declaration was
//! silently dropped at compute time (`resolve_length_pt` → `Percent =>
//! None`). Now block-level percent edges resolve against the
//! containing block's WIDTH per CSS 2.1 §8.3/§8.4 (taffy receives
//! `LengthPercentage::percent`; the engine-side passes read the
//! harvested used values), and the residual contexts that still read
//! the plain-pt edges (inline, inline-block, table-internal) surface
//! the new `W0025` `PercentEdgeUnsupportedContext` warning instead of
//! dropping silently.

use otisk::{DiagCode, Engine, Severity};

/// Issue 357 — block-level percent margin/padding renders without any
/// W0025 (the supported path) and the page still carries the text.
#[test]
fn block_level_percent_edges_render_without_w0025() {
    let html = r#"<body>
        <div class="wrap"><p class="m">INDENTED</p></div>
    </body>"#;
    let css = r#"
        .wrap { width: 400pt; }
        .m { margin-left: 25%; margin-top: 10%; padding-left: 10%; }
    "#;
    let result = Engine::builder()
        .build()
        .expect("engine build")
        .render(html, css)
        .expect("render");
    let text = pdf_extract::extract_text_from_mem(&result.bytes).expect("extract text");
    assert!(
        text.contains("INDENTED"),
        "Issue 357: percent-edge paragraph must still render; got {text:?}"
    );
    assert!(
        !result
            .diagnostics
            .iter()
            .any(|d| d.code == DiagCode::PercentEdgeUnsupportedContext),
        "block-level percent edges are supported and must not fire W0025; got {:?}",
        result.diagnostics
    );
}

/// Issue 357 — a percent padding on an inline `<span>` is the
/// documented residual: it resolves to 0 and surfaces `W0025` (count +
/// severity + structured args) instead of disappearing silently.
#[test]
fn inline_percent_padding_emits_w0025_warning() {
    let html = r#"<body><p>before <span class="s">word</span> after</p></body>"#;
    let css = r#".s { padding-left: 10%; }"#;
    let result = Engine::builder()
        .build()
        .expect("engine build")
        .render(html, css)
        .expect("render");
    let warning = result
        .diagnostics
        .iter()
        .find(|d| d.code == DiagCode::PercentEdgeUnsupportedContext)
        .expect("inline percent padding must surface W0025 PercentEdgeUnsupportedContext");
    assert_eq!(warning.severity, Severity::Warning);
    assert_eq!(
        warning.args.get("count").map(String::as_str),
        Some("1"),
        "structured args must carry the affected-box count"
    );
}

/// Issue 357 — a percent padding on a table CELL (the custom table
/// pass reads the plain-pt edges) surfaces `W0025`.
#[test]
fn table_cell_percent_padding_emits_w0025_warning() {
    let html = r#"<body><table><tr><td class="c">cell</td></tr></table></body>"#;
    let css = r#"
        table { width: 200pt; border-collapse: collapse; }
        .c { padding: 5%; }
    "#;
    let result = Engine::builder()
        .build()
        .expect("engine build")
        .render(html, css)
        .expect("render");
    assert!(
        result
            .diagnostics
            .iter()
            .any(|d| d.code == DiagCode::PercentEdgeUnsupportedContext),
        "table-cell percent padding must surface W0025; got {:?}",
        result.diagnostics
    );
}

/// Issue 357 — the W0025 message localises to Czech.
#[test]
fn w0025_warning_localises_to_czech() {
    let html = r#"<body><p><span class="s">x</span></p></body>"#;
    let css = r#".s { padding-left: 10%; }"#;
    let result = Engine::builder()
        .with_locale("cs")
        .build()
        .expect("engine build")
        .render(html, css)
        .expect("render");
    let warning = result
        .diagnostics
        .iter()
        .find(|d| d.code == DiagCode::PercentEdgeUnsupportedContext)
        .expect("W0025 must surface under the cs locale too");
    assert!(
        warning.message.contains("procentní"),
        "CS message must read in Czech; got {:?}",
        warning.message
    );
}

/// Issue 357 control — percent-free documents emit no W0025.
#[test]
fn percent_free_document_emits_no_w0025() {
    let html = r#"<body><p>plain</p><table><tr><td>cell</td></tr></table></body>"#;
    let css = r#"p { margin: 10pt; padding: 5pt; }"#;
    let result = Engine::builder()
        .build()
        .expect("engine build")
        .render(html, css)
        .expect("render");
    assert!(
        !result
            .diagnostics
            .iter()
            .any(|d| d.code == DiagCode::PercentEdgeUnsupportedContext),
        "percent-free documents must not warn; got {:?}",
        result.diagnostics
    );
}
