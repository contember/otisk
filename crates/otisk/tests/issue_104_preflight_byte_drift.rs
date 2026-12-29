//! Issue 104 — `RenderOptions::preflight` is observation-only.
//!
//! Drives the full `otisk::Engine` to assert that running the preflight
//! pass at `PreflightLevel::Warn` produces byte-identical output to the
//! default `None` path. Lived in `pdf/preflight.rs` while pdf was an engine
//! module; relocated here because it uses `otisk::Engine` (the pdf
//! emitter is now the `otisk-pdf` crate, below the engine).

use otisk::{ColorProfile, Engine, PreflightLevel, RenderOptions};

#[test]
fn issue_104_preflight_observation_only_no_byte_drift() {
    // Build an Engine with default options (preflight = None).
    let html = "<html><body><p>hi</p></body></html>";
    let css = "";
    let engine_default = Engine::builder().build().expect("build");
    let baseline = engine_default
        .render(html, css)
        .expect("render baseline")
        .bytes;
    // A fresh Engine with preflight = Warn must produce byte-identical
    // output; preflight is a pure observation pass that never mutates the
    // emit path. Round-trip the level through a `RenderOptions` value to
    // pin the public field.
    let opts = RenderOptions {
        preflight: PreflightLevel::Warn,
        ..RenderOptions::default()
    };
    assert_eq!(opts.preflight, PreflightLevel::Warn);
    assert_eq!(opts.color_profile, ColorProfile::SrgbOnly);
    let engine_warn = Engine::builder()
        .with_preflight(PreflightLevel::Warn)
        .build()
        .expect("build with preflight=Warn");
    let warn_bytes = engine_warn
        .render(html, css)
        .expect("render with preflight=Warn")
        .bytes;
    assert_eq!(
        baseline.len(),
        warn_bytes.len(),
        "preflight=Warn must not change byte length"
    );
    assert_eq!(
        baseline, warn_bytes,
        "preflight=Warn must produce byte-identical output to preflight=None"
    );
}

/// `render_with_preflight` is deprecated since 3.2 in favour of `render`,
/// whose result carries the failed rules (W0032 at `Warn`,
/// `RenderError::Preflight` at `Fail`). Until it goes, it must keep
/// returning what it always did: the bytes and diagnostics `render`
/// returns, plus the report, which is the empty default at `None`.
#[test]
#[allow(deprecated)]
fn render_with_preflight_matches_render_and_keeps_the_report() {
    let html = "<html><body><p>hi</p></body></html>";
    for level in [
        PreflightLevel::None,
        PreflightLevel::Warn,
        PreflightLevel::Fail,
    ] {
        let engine = Engine::builder()
            .with_preflight(level)
            .build()
            .expect("build");
        let plain = engine.render(html, "").expect("render");
        let (result, report) = engine
            .render_with_preflight(html, "")
            .expect("render_with_preflight");
        assert_eq!(result.bytes, plain.bytes, "{level:?}: bytes");
        assert_eq!(
            result.diagnostics, plain.diagnostics,
            "{level:?}: diagnostics"
        );
        assert!(
            report.failed_rules.is_empty(),
            "{level:?}: a clean document fails no rule"
        );
        let json = report.to_json();
        assert!(
            json.starts_with('{') && json.ends_with('}'),
            "{level:?}: {json}"
        );
        if level == PreflightLevel::None {
            assert_eq!(
                report,
                otisk::PreflightReport::default(),
                "the pass does not run"
            );
        }
    }
}
