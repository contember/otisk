//! Architectural guard: the **engine** source tree may reference `fontdb`
//! ONLY through the Issue 252 (Phase 8) integration sites.
//!
//! `fontdb` is pulled in deliberately as the projection target for
//! `otisk_text::FontCache::to_fontdb()` — usvg's font resolver consults a
//! `fontdb::Database` at SVG decode time, and we want SVG `<text>` to use
//! the SAME faces the HTML cascade resolves. Pre-Issue-252 the engine
//! forbade `fontdb` entirely (the §10.1 hermetic-builds risk: "someone
//! adds the dep just to scan system fonts at startup"). This test enforces
//! an allowlist instead of a blanket ban: any new engine file outside the
//! allowlist that imports `fontdb` is a regression.
//!
//! Note: `FontCache::to_fontdb` itself now lives in the `otisk-text` crate
//! (which legitimately owns the `fontdb` dependency), so it is no longer
//! part of the engine source tree this test scans — hence it is absent
//! from the allowlist below.

const ALLOWED: &[&str] = &[
    // The rendering tier (box-tree build, SVG emit/font-dedup, the PDF
    // emitter) moved into the gs-* crates, which legitimately own their
    // fontdb dependency and are outside this engine/src scan. All that
    // remains in the engine source tree is the pipeline, which threads the
    // otisk_text::FontCache::to_fontdb projection through the build calls.
    "pipeline.rs",
];

fn is_allowed(path: &std::path::Path) -> bool {
    let s = path.to_string_lossy().replace('\\', "/");
    ALLOWED.iter().any(|suf| s.ends_with(suf))
}

fn walk_rs_files(dir: &std::path::Path, visit: &mut impl FnMut(&std::path::Path)) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk_rs_files(&path, visit);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            visit(&path);
        }
    }
}

#[test]
fn engine_source_references_fontdb_only_through_allowlist() {
    let crate_root = env!("CARGO_MANIFEST_DIR");
    let src = std::path::Path::new(crate_root).join("src");
    let mut offenders: Vec<String> = Vec::new();
    walk_rs_files(&src, &mut |path| {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        // Skip test modules.
        if name == "tests.rs"
            || name.ends_with("_tests.rs")
            || path
                .components()
                .any(|c| c.as_os_str() == "tests" || c.as_os_str() == "test")
        {
            return;
        }
        if is_allowed(path) {
            return;
        }
        if let Ok(contents) = std::fs::read_to_string(path) {
            if contents.contains("use fontdb")
                || contents.contains("extern crate fontdb")
                || contents.contains("fontdb::")
            {
                offenders.push(path.display().to_string());
            }
        }
    });
    assert!(
        offenders.is_empty(),
        "engine source must not reference `fontdb` outside the Issue 252 allowlist: {offenders:?}"
    );
}
