//! Issue 145 — CHANGELOG.md format gate.
//!
//! `CHANGELOG.md` follows the [Keep a Changelog 1.1.0](https://keepachangelog.com/en/1.1.0/)
//! convention. The release-notes process is manual today (Phase 7
//! will look at automation per Issue 145's "Out of scope" bullet);
//! this test exists so a manual edit cannot silently produce a
//! mis-shaped entry that breaks downstream tooling — release-notes
//! extractors, GitHub Releases automation, `cargo release` — that
//! all key off the same header shape.
//!
//! The gate is intentionally narrow: it validates the
//! **release-entry headers** at the top of the file and the
//! presence of the `[Unreleased]` placeholder. It does NOT walk
//! every section (`### Added` / `### Changed` / …), because the
//! Keep-a-Changelog spec deliberately leaves the per-entry body
//! free-form; over-fitting the test to the body would punish
//! authors for adding new section kinds.
//!
//! ## Header shape
//!
//! Each release-entry header is one of:
//!
//! ```text
//! ## [Unreleased]
//! ## [<version>] - <date>
//! ## [<version>] - <date> — <free-form trailing context>
//! ```
//!
//! where:
//! - `<version>` is SemVer-shaped (`MAJOR.MINOR.PATCH`, all
//!   numeric, optionally with `-prerelease` and `+build`
//!   suffixes per SemVer 2.0.0 §9–10). The simple
//!   "all dots and digits, plus the optional suffix" rule is
//!   sufficient — `cargo` itself does the strict parse downstream.
//! - `<date>` is `YYYY-MM-DD` (ISO 8601).
//! - The em-dash `—` after the date is optional; some entries
//!   use it to attach a short phase-name caption (e.g.
//!   `## [0.0.0] - 2026-05-17 — Phase 5 close`).
//!
//! At least one `## [<version>] - <date>` entry MUST exist
//! (otherwise the file documents no actual release) and the
//! `## [Unreleased]` section MUST appear above every dated entry
//! (so unreleased work has a stable home — a manual edit that
//! drops `[Unreleased]` after a release tag is the most common
//! Keep-a-Changelog mistake the gate catches).

use std::fs;
use std::path::PathBuf;

/// Returns the absolute path to the workspace `CHANGELOG.md`.
///
/// `CARGO_MANIFEST_DIR` points at `crates/otisk`; the changelog
/// lives two directories up at the workspace root.
fn changelog_path() -> PathBuf {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    PathBuf::from(manifest_dir)
        .parent()
        .and_then(std::path::Path::parent)
        .expect("crates/otisk has a workspace parent")
        .join("CHANGELOG.md")
}

/// Parses one release-entry header line. Returns the captured
/// `(label, optional_date)` pair if the line matches the
/// Keep-a-Changelog shape, `None` otherwise.
///
/// We accept three concrete forms:
/// 1. `## [Unreleased]`
/// 2. `## [<version>] - <date>`
/// 3. `## [<version>] - <date> <free-form trailing text>`
///
/// The version is validated as "digits + dots, with an optional
/// `-prerelease` / `+build` suffix of ASCII-identifier
/// characters" — the looser rule cargo also tolerates at
/// publish-time.
fn parse_header(line: &str) -> Option<(String, Option<String>)> {
    let rest = line.strip_prefix("## ")?;
    let rest = rest.strip_prefix('[')?;
    let end = rest.find(']')?;
    let label = rest[..end].to_string();
    let after_label = &rest[end + 1..];
    if after_label.is_empty() {
        // `## [Unreleased]` form.
        return Some((label, None));
    }
    // `## [<version>] - <date>[ — caption]` form.
    let after_dash = after_label.strip_prefix(" - ")?;
    // The date is the first 10 characters (`YYYY-MM-DD`); accept
    // anything that matches that shape and ignore any trailing
    // caption.
    if after_dash.len() < 10 {
        return None;
    }
    let date = &after_dash[..10];
    if !is_iso_date(date) {
        return None;
    }
    // Optional trailing: either end-of-line or a space-separated
    // caption. Reject anything else (e.g. tab characters).
    let trailing = &after_dash[10..];
    if !(trailing.is_empty() || trailing.starts_with(' ')) {
        return None;
    }
    Some((label, Some(date.to_string())))
}

/// Returns `true` if `s` is exactly `YYYY-MM-DD` with all
/// numeric components in plausible ranges.
fn is_iso_date(s: &str) -> bool {
    if s.len() != 10 {
        return false;
    }
    let bytes = s.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let year: u32 = match s[0..4].parse() {
        Ok(y) => y,
        Err(_) => return false,
    };
    let month: u32 = match s[5..7].parse() {
        Ok(m) => m,
        Err(_) => return false,
    };
    let day: u32 = match s[8..10].parse() {
        Ok(d) => d,
        Err(_) => return false,
    };
    // Permissive plausibility — calendar correctness (Feb 30, leap
    // years) is left to humans; the test only catches typos.
    (2024..=2099).contains(&year) && (1..=12).contains(&month) && (1..=31).contains(&day)
}

/// Returns `true` if `version` looks SemVer-shaped: a
/// dot-separated chain of one or more numeric components,
/// optionally followed by `-<prerelease>` and/or `+<build>` made
/// of ASCII identifier characters (`A-Z`, `a-z`, `0-9`, `-`,
/// `.`). The exact spec is more elaborate (SemVer 2.0.0 §9–10);
/// this looser test is enough to catch obvious typos.
fn is_semver_shaped(version: &str) -> bool {
    let (core, _suffix) = split_suffix(version);
    if core.is_empty() {
        return false;
    }
    let mut numeric_segments = 0;
    for segment in core.split('.') {
        if segment.is_empty() || !segment.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        numeric_segments += 1;
    }
    // SemVer requires exactly three numeric components — `MAJOR.MINOR.PATCH`.
    // We accept two-or-more so a future "0.99" or "1.0" shorthand in
    // an entry header is not rejected; the canonical form remains
    // three components.
    numeric_segments >= 2
}

/// Strip a SemVer-2.0.0 `-<prerelease>+<build>` suffix off
/// `version`, returning `(core, suffix)`. Either part can be
/// empty.
fn split_suffix(version: &str) -> (&str, &str) {
    if let Some(idx) = version.find(['-', '+']) {
        (&version[..idx], &version[idx..])
    } else {
        (version, "")
    }
}

/// Test 1: every release-entry header in `CHANGELOG.md` parses,
/// the dates are ISO-8601, and the versions are SemVer-shaped.
///
/// This is the load-bearing gate. A manual edit that misshapes
/// a header (`## [1.0.0] 2026-06-01` without the ` - `,
/// `## [v1.0]` with a `v` prefix, `## [1.0.0] - 06-01-2026` in
/// US date order) fails this test with a precise line number.
#[test]
fn changelog_entry_headers_have_date_and_version() {
    let path = changelog_path();
    let src = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let mut dated_entries = 0;
    let mut saw_unreleased = false;
    let mut errors: Vec<String> = Vec::new();
    for (i, line) in src.lines().enumerate() {
        if !line.starts_with("## [") {
            continue;
        }
        let line_no = i + 1;
        match parse_header(line) {
            Some((label, None)) => {
                if label == "Unreleased" {
                    saw_unreleased = true;
                } else {
                    errors.push(format!(
                        "line {line_no}: header `{line}` parses as a date-less entry but the \
                         label is `{label}` (expected `Unreleased`)"
                    ));
                }
            }
            Some((label, Some(_date))) => {
                if label == "Unreleased" {
                    errors.push(format!(
                        "line {line_no}: `[Unreleased]` should NOT carry a date \
                         (Keep-a-Changelog convention)"
                    ));
                    continue;
                }
                if !is_semver_shaped(&label) {
                    errors.push(format!(
                        "line {line_no}: version `{label}` in `{line}` is not SemVer-shaped \
                         (`MAJOR.MINOR.PATCH` with optional `-prerelease+build` suffix)"
                    ));
                    continue;
                }
                dated_entries += 1;
            }
            None => {
                errors.push(format!(
                    "line {line_no}: header `{line}` does not match \
                     `## [<version>] - <YYYY-MM-DD>[ <caption>]` or `## [Unreleased]`"
                ));
            }
        }
    }
    assert!(
        errors.is_empty(),
        "CHANGELOG.md has malformed entry headers:\n{}",
        errors.join("\n"),
    );
    assert!(
        saw_unreleased,
        "CHANGELOG.md must contain a `## [Unreleased]` section so unreleased work has a \
         stable home above the most recent dated entry (Keep-a-Changelog convention).",
    );
    assert!(
        dated_entries >= 1,
        "CHANGELOG.md must contain at least one dated release entry; found {dated_entries}",
    );
}

/// Test 2: the `[Unreleased]` section appears before the first
/// dated entry. This catches the common Keep-a-Changelog mistake
/// of moving the `[Unreleased]` placeholder to the bottom of the
/// file after a release tag instead of leaving it at the top.
#[test]
fn changelog_unreleased_section_precedes_dated_entries() {
    let path = changelog_path();
    let src = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let mut unreleased_line: Option<usize> = None;
    let mut first_dated_line: Option<usize> = None;
    for (i, line) in src.lines().enumerate() {
        if !line.starts_with("## [") {
            continue;
        }
        match parse_header(line) {
            Some((label, None)) if label == "Unreleased" && unreleased_line.is_none() => {
                unreleased_line = Some(i + 1);
            }
            Some((label, Some(_))) if label != "Unreleased" && first_dated_line.is_none() => {
                first_dated_line = Some(i + 1);
            }
            _ => {}
        }
    }
    let u = unreleased_line.expect(
        "`changelog_entry_headers_have_date_and_version` should have asserted the \
         `[Unreleased]` section already",
    );
    let d = first_dated_line.expect(
        "`changelog_entry_headers_have_date_and_version` should have asserted at least one \
         dated entry already",
    );
    assert!(
        u < d,
        "CHANGELOG.md: `[Unreleased]` section (line {u}) must precede the first dated entry \
         (line {d}). After cutting a release, leave a fresh empty `[Unreleased]` at the top \
         instead of moving the placeholder down.",
    );
}
