//! Issue 455 — a justified paragraph that falls off the optimal
//! Knuth–Plass path must say so.
//!
//! Pre-455 `measure_inline_block_per_line` silently swapped line-breaking
//! algorithm the moment K-P's active set emptied, and the greedy
//! replacement bounded nothing: justified word spaces reached 9.12×
//! natural on ordinary Czech prose at an A5 book measure. The engine now
//! retries K-P with a bounded `\emergencystretch` (TeX's model), falls
//! back to greedy only for a genuinely unsettable paragraph, and clamps
//! every justified line's inter-word glue into the ⅔× … 2× band — so an
//! affected line stops SHORT of the measure instead of over-stretching.
//!
//! That is a visible typographic compromise, so it is reported: `W0033`
//! `JustificationFallback`, one per affected paragraph, naming it by a
//! short excerpt. These tests pin the end-to-end surface through
//! `Engine::render` (the channel Issue 454 wired to the CLI).

use otisk::{DiagCode, Engine, Severity};

/// The exposing case: ordinary Czech prose, justified, hyphenated,
/// first-line indent, at a tight book measure. `W0033` must surface with
/// structured args naming the paragraph and how it was rescued.
#[test]
fn infeasible_czech_paragraph_surfaces_w0033() {
    let html = r#"<html lang="cs"><body><p>Když se o typografii mluví v úzkém sloupci,
        ukáže se, že sazba není jen otázkou vkusu, ale i přesného měření. Řádek, který
        končí jednopísmennou předložkou, působí v české knize nepatřičně a čtenář o něj
        zakopne dřív, než si stačí uvědomit proč.</p></body></html>"#;
    let css = r"
        @page { size: 148mm 210mm; margin: 20mm 45mm; }
        p { text-align: justify; hyphens: auto; text-indent: 1.4em; font-size: 10pt; }
    ";
    let result = Engine::builder()
        .build()
        .expect("engine build")
        .render(html, css)
        .expect("render");

    let warning = result
        .diagnostics
        .iter()
        .find(|d| d.code == DiagCode::JustificationFallback)
        .unwrap_or_else(|| {
            panic!(
                "an infeasible justified paragraph must surface W0033 \
                 JustificationFallback; got {:?}",
                result.diagnostics
            )
        });
    assert_eq!(warning.severity, Severity::Warning);
    assert_eq!(
        warning.to_string().split(']').next(),
        Some("[W0033 Warning"),
        "the rendered slug must be W0033; got {}",
        warning
    );
    let excerpt = warning
        .args
        .get("excerpt")
        .expect("structured args must name the paragraph");
    assert!(
        excerpt.starts_with("Když se o typografii"),
        "the excerpt must name the affected paragraph; got {excerpt:?}"
    );
    let mode = warning
        .args
        .get("mode")
        .expect("structured args must record how the paragraph was rescued");
    assert!(
        mode.contains("emergency stretch"),
        "this paragraph is rescued by the bounded emergency-stretch retry, \
         not by the greedy last resort; got {mode:?}"
    );
    assert!(
        warning.message.contains("Když se o typografii"),
        "the localised message must carry the excerpt; got {:?}",
        warning.message
    );
}

/// The same finding localises to Czech (the primary locale for this
/// engine's users — the diagnostic is about Czech book typography).
#[test]
fn w0033_localises_to_czech() {
    let html = r#"<html lang="cs"><body><p>Když se o typografii mluví v úzkém sloupci,
        ukáže se, že sazba není jen otázkou vkusu, ale i přesného měření. Řádek, který
        končí jednopísmennou předložkou, působí v české knize nepatřičně a čtenář o něj
        zakopne dřív, než si stačí uvědomit proč.</p></body></html>"#;
    let css = r"
        @page { size: 148mm 210mm; margin: 20mm 45mm; }
        p { text-align: justify; hyphens: auto; text-indent: 1.4em; font-size: 10pt; }
    ";
    let result = Engine::builder()
        .with_locale("cs")
        .build()
        .expect("engine build")
        .render(html, css)
        .expect("render");
    let warning = result
        .diagnostics
        .iter()
        .find(|d| d.code == DiagCode::JustificationFallback)
        .expect("W0033 must surface under the cs locale too");
    assert!(
        warning.message.starts_with("Odstavec"),
        "CS message must read in Czech; got {:?}",
        warning.message
    );
}

/// A paragraph the ordinary K-P pass settles — the overwhelming majority
/// — must stay silent. `W0033` is not a "this document is justified"
/// notice; it means the breaker left the optimal path.
#[test]
fn feasible_paragraph_emits_no_w0033() {
    let html = "<body><p>The quick brown fox jumps over the lazy dog while the sun \
                sets slowly behind the distant rolling hills and the river runs on.</p></body>";
    let css = "@page { margin: 20mm; } p { text-align: justify; }";
    let result = Engine::builder()
        .build()
        .expect("engine build")
        .render(html, css)
        .expect("render");
    assert!(
        !result
            .diagnostics
            .iter()
            .any(|d| d.code == DiagCode::JustificationFallback),
        "a paragraph the ordinary K-P pass settles must emit no W0033; got {:?}",
        result.diagnostics
    );
}
