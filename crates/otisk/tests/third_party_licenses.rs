//! The third-party licence inventory, and the gate over it.
//!
//! otisk is Apache-2.0, but the components it is built from keep their own
//! licences, and some of those impose obligations on whoever distributes a
//! binary: attribution for MIT/BSD, source availability for MPL-2.0. otisk
//! distributes binaries (`@otisk/preview` on npm, the release tarballs, the
//! ghcr images), so the obligation is live.
//!
//! `THIRD-PARTY-NOTICES.md` is generated from the real dependency graph, never
//! hand-edited:
//!
//! ```text
//! UPDATE_NOTICES=1 cargo test -p otisk --test third_party_licenses
//! ```
//!
//! ## What the gate actually protects
//!
//! Not "the file is current" alone — that would fail on every dependency bump
//! and be routed around within a month. The load-bearing test is
//! [`every_dependency_licence_is_on_the_allowlist`]: a dependency whose licence
//! is **not one we have already decided about** fails, and the failure names it.
//! That is the check that catches a GPL or SSPL crate arriving three levels deep
//! in a transitive bump: it would change the terms everyone who uses otisk gets,
//! and nobody notices it by reading a diff.
//!
//! A dual licence like `Apache-2.0 OR GPL-2.0-only` is on the allowlist because
//! we take the permissive arm. A licence with no permissive arm is not, and
//! adding one is a deliberate act with a note attached.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Licence expressions we have decided are acceptable in an Apache-2.0
/// project, each with the reason.
///
/// Permissive licences need attribution only. The dual expressions are listed
/// because a permissive arm exists and we take it. **MPL-2.0 is here on the
/// strength of `NOTICES_MPL_SOURCE`** — it is file-level copyleft, so it is
/// acceptable *because* we ship a source pointer, not because it is permissive.
const ALLOWED: &[(&str, &str)] = &[
    ("MIT", "permissive; attribution only"),
    ("Apache-2.0", "permissive; attribution + NOTICE propagation"),
    ("MIT OR Apache-2.0", "permissive either way"),
    ("Apache-2.0 OR MIT", "permissive either way"),
    ("MIT/Apache-2.0", "older spelling of the same dual grant"),
    // GH #62 — `brotli-decompressor`'s own spelling of its dual grant.
    // Both arms are permissive and already on this list individually;
    // we take MIT, as everywhere else a dual MIT arm is offered.
    (
        "BSD-3-Clause/MIT",
        "older spelling of a dual grant; we take MIT",
    ),
    ("Apache-2.0/MIT", "older spelling of the same dual grant"),
    ("MIT AND Apache-2.0", "both, both permissive"),
    ("BSD-2-Clause", "permissive; attribution only"),
    ("BSD-3-Clause", "permissive; attribution only"),
    ("ISC", "permissive; attribution only"),
    ("Zlib", "permissive; attribution only"),
    ("Unlicense OR MIT", "we take MIT"),
    ("MIT OR Unlicense", "we take MIT"),
    ("Unicode-3.0", "permissive; attribution only"),
    ("Unicode-DFS-2016", "permissive; attribution only"),
    (
        "(MIT OR Apache-2.0) AND Unicode-3.0",
        "permissive throughout",
    ),
    (
        "MIT OR Apache-2.0 OR Zlib",
        "permissive whichever arm is taken",
    ),
    (
        "Zlib OR Apache-2.0 OR MIT",
        "permissive whichever arm is taken",
    ),
    (
        "Apache-2.0 WITH LLVM-exception",
        "permissive; the exception widens it",
    ),
    (
        "Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT",
        "permissive whichever arm is taken",
    ),
    (
        "Apache-2.0 OR ISC OR MIT",
        "permissive whichever arm is taken",
    ),
    ("ISC AND (Apache-2.0 OR ISC)", "permissive throughout"),
    (
        "0BSD OR MIT OR Apache-2.0",
        "permissive whichever arm is taken",
    ),
    (
        "MIT OR Apache-2.0 OR LGPL-2.1-or-later",
        "we take MIT; the LGPL arm is not exercised",
    ),
    (
        "Apache-2.0 OR GPL-2.0-only",
        "we take Apache-2.0; the GPL arm is not exercised",
    ),
    (
        "GPL-2.0-only OR BSD-3-Clause",
        "we take BSD-3-Clause; the GPL arm is not exercised",
    ),
    (
        "MPL-2.0",
        "file-level copyleft: acceptable ONLY because we publish the source \
         pointer required on binary distribution — see NOTICES_MPL_SOURCE",
    ),
    ("CC0-1.0", "public domain dedication"),
    ("BSL-1.0", "permissive; attribution only"),
    ("Apache-2.0 AND MIT", "both, both permissive"),
    ("Apache-2.0 / MIT", "older spelling of the same dual grant"),
    ("MIT / Apache-2.0", "older spelling of the same dual grant"),
    ("Unlicense/MIT", "older spelling; we take MIT"),
    ("Apache-2.0 AND ISC", "both, both permissive"),
    ("MIT AND BSD-3-Clause", "both, both permissive"),
    (
        "(Apache-2.0 OR MIT) AND BSD-3-Clause",
        "permissive throughout; BSD-3 applies to bundled data",
    ),
    ("Apache-2.0 OR BSL-1.0", "permissive whichever arm is taken"),
    (
        "BSD-2-Clause OR Apache-2.0 OR MIT",
        "permissive whichever arm is taken",
    ),
    (
        "BSD-2-Clause OR MIT OR Apache-2.0",
        "permissive whichever arm is taken",
    ),
    (
        "BSD-3-Clause OR Apache-2.0",
        "permissive whichever arm is taken",
    ),
    (
        "MIT OR Zlib OR Apache-2.0",
        "permissive whichever arm is taken",
    ),
    (
        "CC0-1.0 OR MIT-0 OR Apache-2.0",
        "permissive whichever arm is taken",
    ),
    (
        "CDLA-Permissive-2.0",
        "permissive data licence (webpki-roots ships the Mozilla CA set); \
         attribution only, no share-alike on the software using it",
    ),
];

/// Third-party **assets** compiled into the artifacts with `include_bytes!`.
///
/// `cargo metadata` cannot see these: they are bytes in `assets/`, not
/// packages in the graph. They are nonetheless third-party works that ship
/// inside every binary otisk distributes, and two of them carry obligations
/// that bite exactly on distribution — SIL OFL §2 requires the licence and
/// copyright notice to travel **with the font**, embedded or not, and the
/// zlib/libpng licence on the FOGRA39 profile requires its notice retained.
///
/// Each entry is `(path fragment, what it is, licence, notice)`. A fragment,
/// not a prefix: the ICC profiles are in the tree twice (`otisk-color`, and
/// `otisk` for its tests), and an inventory keyed on one location would cover
/// one copy and miss the other.
/// [`every_embedded_asset_is_inventoried`] fails if an `include_bytes!` in a
/// first-party crate names a path no entry covers, which is what stops the
/// next bundled asset from escaping the inventory the way these six did.
const ASSETS: &[(&str, &str, &str, &str)] = &[
    (
        "assets/font",
        "Noto Sans Regular + Bold",
        "SIL OFL 1.1",
        "crates/otisk-text/assets/README.md",
    ),
    (
        "assets/NotoSans",
        "Noto Sans Hebrew / Arabic / CJK JP (subset) / variable",
        "SIL OFL 1.1",
        "crates/otisk-text/assets/README.md",
    ),
    (
        "assets/MorxTest",
        "synthesised AAT `morx` test face — first-party, test-only",
        "Apache-2.0 (otisk)",
        "crates/otisk/assets/synth/",
    ),
    (
        "assets/CFFTest",
        "synthesised CFF test face — first-party, test-only",
        "Apache-2.0 (otisk)",
        "crates/otisk/assets/synth/",
    ),
    (
        "assets/hyphenation/cs",
        "Czech hyphenation patterns of hyph-cs (contember/hyph-cs, \
         a9b15798), built into the `hyphenation` crate's bincode",
        "CC BY 4.0",
        "crates/otisk-text/assets/hyphenation/cs-hyph-cs.NOTICE",
    ),
    (
        "assets/hyphenation/",
        "TeX `hyph-utf8` pattern sets (en-us, en-gb, de-1996, fr), \
         frozen as the bincode the `hyphenation` crate generates",
        "MIT (en-gb, de-1996, fr); permissive notice of its author (en-us)",
        "crates/otisk-text/assets/hyphenation/hyph-utf8.NOTICE",
    ),
    (
        "assets/icc/sRGB",
        "sRGB IEC 61966-2.1 profile by Hewlett-Packard",
        "HP's own: free to use and redistribute, unmodified only",
        "crates/otisk-color/assets/icc/LICENSE-sRGB.txt",
    ),
    (
        "assets/icc/CoatedFOGRA39",
        "Coated FOGRA39 (basICColor ISO Coated v2 300%)",
        "zlib/libpng",
        "crates/otisk-color/assets/icc/LICENSE-CoatedFOGRA39.txt",
    ),
    (
        "assets/icc/USWebCoatedSWOP",
        "U.S. Web Coated SWOP v2 substitute (CGATS001 compact)",
        "CC0 1.0",
        "crates/otisk-color/assets/icc/LICENSE-USWebCoatedSWOP.txt",
    ),
    (
        "svg2pdf/src/icc/",
        "sRGB v4 and sGrey v4 compact profiles, embedded by the vendored svg2pdf",
        "CC0 1.0",
        "crates/svg2pdf/NOTICE",
    ),
];

/// The marker that proves the OFL text itself — not a link to it — reached
/// `THIRD-PARTY-NOTICES.md`, which is the only notices file that ships in all
/// three channels.
const OFL_MARKER: &str = "PERMISSION & CONDITIONS";

/// Where an MPL-2.0 component's source can be obtained. This sentence is the
/// entire reason MPL-2.0 is on [`ALLOWED`]; if it stops being true, the licence
/// decision stops being true with it.
const NOTICES_MPL_SOURCE: &str = "https://crates.io/crates/";

const NOTICES_PATH: &str = "THIRD-PARTY-NOTICES.md";

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/otisk has a workspace parent")
        .to_path_buf()
}

/// One third-party package as the graph reports it.
struct Dep {
    name: String,
    version: String,
    license: String,
}

/// Every package in the dependency graph that is **not** part of this
/// workspace, with all features on so an optional dependency cannot hide.
///
/// `--all-features` matters: the `s3`, `http`, `raster-preview` and test-only
/// features each pull crates that a default-feature scan would miss, and a
/// licence problem in a shipped optional feature is still a licence problem.
fn third_party_deps() -> Vec<Dep> {
    let out = Command::new(env!("CARGO"))
        .current_dir(workspace_root())
        // `--locked`: CI builds with it, and without it this child call may
        // re-resolve and rewrite Cargo.lock as a side effect of running the
        // test suite — leaving the gate validating a graph the committed lock
        // does not describe.
        .args([
            "metadata",
            "--format-version",
            "1",
            "--all-features",
            "--locked",
        ])
        .output()
        .expect("`cargo metadata` failed to launch");
    assert!(
        out.status.success(),
        "`cargo metadata` failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).expect("cargo metadata is UTF-8");

    // A hand parse rather than a serde dependency in a test: the shape is
    // three fields off each element of `packages`, and `cargo metadata` is a
    // stable contract.
    let mut deps = Vec::new();
    for chunk in text.split("\"name\":\"").skip(1) {
        let name = chunk[..chunk.find('"').unwrap_or(0)].to_owned();
        let Some(vpos) = chunk.find("\"version\":\"") else {
            continue;
        };
        let vrest = &chunk[vpos + "\"version\":\"".len()..];
        let version = vrest[..vrest.find('"').unwrap_or(0)].to_owned();
        // `source` is null for workspace members and a registry URL otherwise.
        let is_local = chunk
            .find("\"source\":")
            .map(|p| chunk[p..].starts_with("\"source\":null"))
            .unwrap_or(true);
        if is_local {
            continue;
        }
        let license = match chunk.find("\"license\":\"") {
            Some(p) => {
                let rest = &chunk[p + "\"license\":\"".len()..];
                rest[..rest.find('"').unwrap_or(0)].to_owned()
            }
            // A crate that declares only `license-file`. Deliberately NOT a
            // value anyone can put on ALLOWED: a blanket entry would wave
            // through every unlabelled crate forever.
            None => "UNLABELLED — read the crate's own licence file".to_owned(),
        };
        deps.push(Dep {
            name,
            version,
            license,
        });
    }
    deps.sort_by(|a, b| (&a.name, &a.version).cmp(&(&b.name, &b.version)));
    deps.dedup_by(|a, b| a.name == b.name && a.version == b.version);
    assert!(
        deps.len() > 100,
        "only {} third-party packages found — the metadata parse is broken, and a \
         gate that sees nothing passes everything",
        deps.len()
    );
    deps
}

/// The bundled-font notice, read from the file the fonts live next to.
///
/// Read rather than duplicated: the copy beside the fonts is the one a reader
/// of the repository finds, and a second hand-maintained copy in the generator
/// would drift from it silently.
fn font_notice() -> String {
    let path = workspace_root().join("crates/otisk-text/assets/README.md");
    std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "read {}: {e}\nThis file carries the OFL notice and licence text that OFL §2 \
             requires to travel with the embedded fonts. Without it the notices this \
             project ships are incomplete.",
            path.display()
        )
    })
}

/// The Czech hyphenation patterns' attribution, as CC BY 4.0 §3(a) asks: the
/// `.pat` header (creator, licence, the corpus it inherits), the pinned source,
/// the modification, the upstream NOTICE verbatim, and where the licence text
/// and its warranty disclaimer are. All read from the vendored files so the
/// notice cannot drift from the bytes it covers; the patterns are compiled into
/// every artifact.
fn cs_hyphenation_notice() -> String {
    let dir = workspace_root().join("crates/otisk-text/assets/hyphenation");
    let read = |name: &str| {
        let path = dir.join(name);
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
    };
    let pat = read("cs-hyph-cs.pat");
    let upstream_notice = read("cs-hyph-cs.NOTICE");
    let licence = read("cs-hyph-cs.LICENSE");
    assert!(
        licence.contains("Creative Commons Attribution 4.0 International Public License"),
        "cs-hyph-cs.LICENSE is no longer the CC BY 4.0 text"
    );

    let mut notice = String::new();
    for line in pat
        .lines()
        .take_while(|l| l.starts_with('%'))
        .map(|l| l.trim_start_matches('%').trim())
        .filter(|l| !l.is_empty())
    {
        notice.push_str(line);
        notice.push('\n');
    }
    notice.push_str(
        "Source: https://github.com/contember/hyph-cs, dist/hyph-cs.pat.txt at commit\n\
         a9b157980698b8f555ddaa5124761b5cccdb2b38, vendored unchanged as cs-hyph-cs.pat.\n\
         Modification: compiled into the `hyphenation` crate's bincode dictionary format\n\
         (Czech minima 2, 3; no exceptions).\n\
         Licence text: crates/otisk-text/assets/hyphenation/cs-hyph-cs.LICENSE and\n\
         https://creativecommons.org/licenses/by/4.0/legalcode. The patterns are provided\n\
         as-is, without warranties; see Section 5 of the licence.\n\n",
    );
    notice.push_str(&upstream_notice);
    if !notice.ends_with('\n') {
        notice.push('\n');
    }
    notice
}

/// A notice file quoted in full, read from beside the bytes it covers.
fn quoted_notice(path: &str) -> String {
    let mut text = std::fs::read_to_string(workspace_root().join(path))
        .unwrap_or_else(|e| panic!("read {path}: {e}"))
        .replace("\r\n", "\n")
        .trim()
        .to_owned();
    text.push('\n');
    text
}

/// The generated notices file.
fn render_notices(deps: &[Dep]) -> String {
    let mut by_license: BTreeMap<&str, Vec<&Dep>> = BTreeMap::new();
    for d in deps {
        by_license.entry(d.license.as_str()).or_default().push(d);
    }

    let mut out = String::new();
    out.push_str(
        "# Third-party notices\n\n\
         otisk itself is licensed under Apache-2.0, see [`LICENSE`](./LICENSE) and\n\
         [`NOTICE`](./NOTICE). The components and data listed here come from others and\n\
         keep their own terms.\n\n\
         This file is **generated** from the dependency graph with all features enabled.\n\
         Do not hand-edit it:\n\n\
         ```text\n\
         UPDATE_NOTICES=1 cargo test -p otisk --test third_party_licenses\n\
         ```\n\n",
    );
    out.push_str(
        "## Mozilla Public License 2.0 — source availability\n\n\
         The components listed under MPL-2.0 below are file-level copyleft. When you\n\
         receive an otisk binary (the `@otisk/preview` npm package, a release tarball, a\n\
         container image), you are entitled to the source of those components, including\n\
         any modifications otisk has made to their files.\n\n\
         otisk uses them **unmodified**, at the versions named below. Their\n\
         source is published by their authors and is obtainable at\n\
         `",
    );
    out.push_str(NOTICES_MPL_SOURCE);
    out.push_str(
        "<crate>` for each. Should a future release modify any of those files,\n\
         the modified source must be published and this section updated to say where.\n\n\
         ## Embedded assets\n\n\
         These are not packages — they are third-party *bytes* compiled into every\n\
         artifact with `include_bytes!`, so `cargo metadata` cannot see them and they\n\
         are inventoried by hand in `crates/otisk/tests/third_party_licenses.rs`.\n\n\
         | asset | licence | notice |\n|---|---|---|\n",
    );
    for (path, what, licence, notice) in ASSETS {
        out.push_str(&format!(
            "| `crates/{path}…` — {what} | {licence} | {notice} |\n"
        ));
    }
    out.push_str("\n### Czech hyphenation patterns: CC BY 4.0\n\n```text\n");
    out.push_str(&cs_hyphenation_notice());
    out.push_str("```\n\n### English, German and French hyphenation patterns\n\n```text\n");
    out.push_str(&quoted_notice(
        "crates/otisk-text/assets/hyphenation/hyph-utf8.NOTICE",
    ));
    out.push_str("```\n\n### sRGB ICC profile\n\n```text\n");
    out.push_str(&quoted_notice(
        "crates/otisk-color/assets/icc/LICENSE-sRGB.txt",
    ));
    out.push_str("```\n\n### Coated FOGRA39 ICC profile: zlib/libpng license\n\n```text\n");
    out.push_str(&quoted_notice(
        "crates/otisk-color/assets/icc/LICENSE-CoatedFOGRA39.txt",
    ));
    out.push_str(
        "```\n\n\
         ### Fonts — SIL Open Font License 1.1, in full\n\n\
         OFL §2 requires this notice and the licence text to travel **with the font\n\
         bytes**, embedded or not, which is why it is reproduced here rather than\n\
         linked: this file is what ships in the npm package, the container images and\n\
         the release tarballs.\n\n```text\n",
    );
    out.push_str(&font_notice());
    out.push_str(
        "```\n\n\
         `crates/svg2pdf/` is a vendored copy of the Typst project's `svg2pdf`, MIT or\n\
         Apache-2.0, **with local modifications**. See `crates/svg2pdf/LICENSE-MIT`,\n\
         `crates/svg2pdf/LICENSE-APACHE`, `crates/svg2pdf/NOTICE` and\n\
         `crates/svg2pdf/CHANGELOG-LOCAL.md`, which lists every local patch.\n\n\
         `crates/usvg/` is a vendored copy of the Resvg Authors' `usvg`, MIT or\n\
         Apache-2.0, **with local modifications**. See `crates/usvg/LICENSE-MIT`,\n\
         `crates/usvg/LICENSE-APACHE`, `crates/usvg/NOTICE` and\n\
         `crates/usvg/CHANGELOG-LOCAL.md`, which lists every local patch.\n\n\
         `crates/resvg/` is a vendored copy of the Resvg Authors' `resvg`, MIT or\n\
         Apache-2.0, **with local modifications**. See `crates/resvg/LICENSE-MIT`,\n\
         `crates/resvg/LICENSE-APACHE`, `crates/resvg/NOTICE` and\n\
         `crates/resvg/CHANGELOG-LOCAL.md`, which lists every local patch.\n\n\
         ## Components\n\n",
    );

    for (license, pkgs) in &by_license {
        out.push_str(&format!("### {license}\n\n"));
        for p in pkgs {
            out.push_str(&format!("- {} {}\n", p.name, p.version));
        }
        out.push('\n');
    }
    out
}

/// The load-bearing gate: no dependency may carry a licence nobody decided
/// about.
#[test]
fn every_dependency_licence_is_on_the_allowlist() {
    let allowed: BTreeSet<&str> = ALLOWED.iter().map(|(l, _)| *l).collect();
    let deps = third_party_deps();

    let mut unknown: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for d in &deps {
        if !allowed.contains(d.license.as_str()) {
            unknown
                .entry(d.license.as_str())
                .or_default()
                .push(format!("{} {}", d.name, d.version));
        }
    }

    assert!(
        unknown.is_empty(),
        "dependencies carry licences this project has not decided about:\n{}\n\
         otisk is Apache-2.0 and is used in closed products, so an unreviewed licence is \
         a real risk rather than paperwork: a copyleft crate arriving three levels deep \
         in a transitive bump is exactly what this test exists to catch.\n\n\
         If the licence is acceptable, add it to `ALLOWED` **with the reason** (a dual \
         licence: say which arm we take; a copyleft licence: say what discharges the \
         obligation). If it is not, replace the dependency.\n\n\
         An `UNLABELLED` entry is different: that crate ships no SPDX expression, so \
         read its own licence file and record the finding per-crate. Do NOT add \
         `UNLABELLED` to the allowlist — that would wave through every unlabelled \
         crate from now on.",
        unknown
            .iter()
            .map(|(lic, pkgs)| format!(
                "  {lic}\n{}",
                pkgs.iter()
                    .map(|p| format!("    - {p}\n"))
                    .collect::<String>()
            ))
            .collect::<String>(),
    );
}

/// MPL-2.0 is allowed *conditionally*. This pins the condition.
#[test]
fn the_mpl_allowance_states_where_the_source_is() {
    // `UPDATE_NOTICES=1` runs these in parallel with the regenerating test,
    // which truncates and rewrites the file underneath this read. Reading a
    // half-written file would fail with a message about missing notices — a lie
    // about the tree, produced by the tooling.
    if std::env::var("UPDATE_NOTICES").is_ok() {
        return;
    }
    let reason = ALLOWED
        .iter()
        .find(|(l, _)| *l == "MPL-2.0")
        .map(|(_, r)| *r)
        .expect("MPL-2.0 is on the allowlist");
    assert!(
        reason.contains("NOTICES_MPL_SOURCE"),
        "MPL-2.0's allowlist entry must point at the thing that discharges it",
    );

    let notices = std::fs::read_to_string(workspace_root().join(NOTICES_PATH))
        .unwrap_or_else(|e| panic!("read {NOTICES_PATH}: {e}"));
    assert!(
        notices.contains(NOTICES_MPL_SOURCE),
        "{NOTICES_PATH} must say where MPL-2.0 source can be obtained — that sentence \
         is the entire reason MPL-2.0 is on the allowlist",
    );
    assert!(
        notices.contains("unmodified"),
        "{NOTICES_PATH} must state whether we modified the MPL-2.0 files: unmodified \
         means a pointer upstream suffices, modified means we owe the patched source",
    );

    // And the claim must still describe the tree.
    let deps = third_party_deps();
    let mpl: Vec<&Dep> = deps.iter().filter(|d| d.license == "MPL-2.0").collect();
    for d in &mpl {
        assert!(
            notices.contains(&format!("- {} {}", d.name, d.version)),
            "{} {} is MPL-2.0 but is not listed in {NOTICES_PATH}; regenerate it",
            d.name,
            d.version,
        );
    }
}

/// The inventory matches the graph. Regenerate with `UPDATE_NOTICES=1`.
#[test]
fn the_notices_file_matches_the_dependency_graph() {
    let rendered = render_notices(&third_party_deps());
    let path = workspace_root().join(NOTICES_PATH);

    if std::env::var("UPDATE_NOTICES").is_ok() {
        std::fs::write(&path, &rendered).expect("write notices");
        return;
    }

    let committed = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("read {NOTICES_PATH}: {e}"))
        .replace("\r\n", "\n");
    assert_eq!(
        committed, rendered,
        "{NOTICES_PATH} is out of date with the dependency graph.\n\
         Regenerate: UPDATE_NOTICES=1 cargo test -p otisk --test third_party_licenses",
    );
}

/// Every channel that distributes a binary (the npm package, the container
/// images, the release tarballs) ships the Apache-2.0 text, the NOTICE and the
/// third-party notices. Apache-2.0 §4 asks for the first two; the MPL-2.0
/// source pointer in the third is owed by anyone distributing the binary.
#[test]
fn every_channel_ships_the_licence_and_the_notices() {
    let root = workspace_root();
    let licence = std::fs::read_to_string(root.join("LICENSE")).expect("read LICENSE");
    assert!(
        licence.contains("Apache License") && licence.contains("Version 2.0"),
        "LICENSE must be the Apache-2.0 text the manifests declare",
    );
    assert!(
        root.join("NOTICE").exists(),
        "Apache-2.0 §4(d): NOTICE is missing"
    );
    let manifest = std::fs::read_to_string(root.join("crates/otisk-wasm/npm/package.json"))
        .expect("read npm/package.json");
    let workflow = std::fs::read_to_string(root.join(".github/workflows/publish.yml"))
        .expect("read publish.yml");

    // --- the npm bundle: Apache-2.0, with its own licence text -------------
    assert!(
        manifest.contains("\"license\": \"Apache-2.0\""),
        "npm/package.json must declare Apache-2.0: the published bundle is licensed to \
         everyone, and the registry's licence field is where a consumer looks first",
    );
    let apache = std::fs::read_to_string(root.join("crates/otisk-wasm/npm/LICENSE"))
        .expect("crates/otisk-wasm/npm/LICENSE — the Apache-2.0 text the package ships");
    assert!(
        apache.contains("Apache License") && apache.contains("Version 2.0"),
        "crates/otisk-wasm/npm/LICENSE must be the Apache-2.0 text — a package declaring \
         Apache-2.0 while shipping different terms is the worst of both",
    );
    assert!(
        root.join("crates/otisk-wasm/npm/NOTICE").exists(),
        "Apache-2.0 §4(d) obliges a NOTICE to travel with the distribution",
    );
    for named in ["LICENSE", "NOTICE", "THIRD-PARTY-NOTICES.md"] {
        assert!(
            manifest.contains(&format!("\"{named}\"")),
            "npm/package.json's `files` must name {named}",
        );
    }
    // The SPECIFIC copies, not merely a mention of the file names: the script
    // names them in comments too.
    let build = std::fs::read_to_string(root.join("crates/otisk-wasm/npm/build-package.sh"))
        .expect("read npm/build-package.sh");
    assert!(
        build.contains("\ncp crates/otisk-wasm/npm/LICENSE crates/otisk-wasm/pkg/LICENSE\n"),
        "build-package.sh must copy the Apache-2.0 text into the published package",
    );
    assert!(
        build.contains("\ncp crates/otisk-wasm/npm/NOTICE crates/otisk-wasm/pkg/NOTICE\n"),
        "build-package.sh must copy the NOTICE into the published package (Apache-2.0 §4(d))",
    );
    assert!(
        build.contains("\ncp THIRD-PARTY-NOTICES.md crates/otisk-wasm/pkg/\n"),
        "build-package.sh must copy the third-party notices into the published package: the \
         bundle contains MPL-2.0 components and the source pointer is owed to whoever \
         receives the binary",
    );

    // --- the container images ----------------------------------------------
    for dockerfile in ["Dockerfile", "Dockerfile.server"] {
        let text = std::fs::read_to_string(root.join(dockerfile))
            .unwrap_or_else(|e| panic!("read {dockerfile}: {e}"));
        assert!(
            text.contains("COPY LICENSE NOTICE THIRD-PARTY-NOTICES.md"),
            "{dockerfile} must copy the licence and the notices into the image: it is a \
             binary distribution containing MPL-2.0 components, and a recipient with only \
             the image has no other way to read them",
        );
        assert!(
            text.contains("org.opencontainers.image.licenses=Apache-2.0"),
            "{dockerfile}'s OCI licence label must match LICENSE",
        );
    }

    // The release tarballs.
    assert!(
        workflow.contains("cp LICENSE NOTICE THIRD-PARTY-NOTICES.md \"$stage/\""),
        "publish.yml must stage the licence and the notices into each release tarball",
    );
}

/// No `include_bytes!` in a first-party crate may name an asset the inventory
/// does not cover.
///
/// The notices used to be generated purely from `cargo metadata`, which sees
/// packages and not bytes — so six third-party assets compiled into every
/// artifact (five Noto faces, three ICC profiles, five hyphenation pattern
/// sets) were missing from it, including OFL-licensed fonts whose licence is
/// required to travel with them. The inventory fixes the omission; this test
/// fixes the *class*, by failing when the next embedded asset is added without
/// an entry.
#[test]
fn every_embedded_asset_is_inventoried() {
    let root = workspace_root();
    let crates = root.join("crates");
    let mut uncovered: Vec<String> = Vec::new();

    for entry in walk_rs(&crates) {
        let path = entry.to_string_lossy().to_string();
        // The vendored crate carries its own licences; not ours to inventory.
        // Everything else, including test-only code inside a shipped crate,
        // is in scope, because a test fixture in a shipped crate is one
        // `include_bytes!` away from being shipped.
        if path.contains("svg2pdf") {
            continue;
        }
        let text = std::fs::read_to_string(&entry).unwrap_or_default();
        for chunk in text.split("include_bytes!(\"").skip(1) {
            let Some(end) = chunk.find('"') else { continue };
            let rel = &chunk[..end];
            // Resolve `../assets/x` against the file's crate, into a
            // `crates/`-relative path the inventory can be matched on.
            let Some(dir) = entry.parent() else { continue };
            let Ok(joined) = dir.join(rel).canonicalize() else {
                continue;
            };
            let Ok(under) = joined.strip_prefix(&crates) else {
                continue;
            };
            let under = under.to_string_lossy().replace('\\', "/");
            if !ASSETS.iter().any(|(fragment, ..)| under.contains(fragment)) {
                uncovered.push(format!("{under}  (from {})", entry.display()));
            }
        }
    }
    uncovered.sort();
    uncovered.dedup();

    assert!(
        uncovered.is_empty(),
        "these assets are compiled into shipped artifacts but are not in the \
         third-party inventory:\n{}\n\
         `cargo metadata` cannot see them — they are bytes, not packages — so the \
         generated component list will never mention them and a recipient of a binary \
         gets the asset with no notice at all. If the asset is third-party, add it to \
         `ASSETS` with its licence and where its notice lives (and, if the licence \
         requires the text to travel — OFL does — make sure that text reaches \
         THIRD-PARTY-NOTICES.md). If it is first-party, add it anyway and say so.",
        uncovered
            .iter()
            .map(|u| format!("  - {u}\n"))
            .collect::<String>(),
    );
}

/// Every `.rs` file under `dir`.
fn walk_rs(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            if p.file_name().is_some_and(|n| n == "target") {
                continue;
            }
            out.extend(walk_rs(&p));
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
    out
}

/// The OFL text itself must reach the file that ships.
#[test]
fn the_notices_carry_the_font_licence_text() {
    // `UPDATE_NOTICES=1` runs these in parallel with the regenerating test,
    // which truncates and rewrites the file underneath this read. Reading a
    // half-written file would fail with a message about missing notices — a lie
    // about the tree, produced by the tooling.
    if std::env::var("UPDATE_NOTICES").is_ok() {
        return;
    }
    let notices = std::fs::read_to_string(workspace_root().join(NOTICES_PATH))
        .unwrap_or_else(|e| panic!("read {NOTICES_PATH}: {e}"));
    assert!(
        notices.contains(OFL_MARKER),
        "{NOTICES_PATH} must contain the SIL OFL text in full, not a link to it: OFL §2 \
         requires the licence to travel with the font bytes, and this file is the only \
         notice that ships in all three channels",
    );
    assert!(
        notices.contains("Copyright 2015-2021 Google LLC"),
        "{NOTICES_PATH} must carry the fonts' copyright notice — OFL §2 requires the \
         notice as well as the licence",
    );
}
