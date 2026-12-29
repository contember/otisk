//! Issue 266 (Phase 9) — integration tests: inline `<svg>`
//! canonical-content-hash dedup.
//!
//! Closes DEVIATIONS 258.G. Pre-Issue-266 every inline `<svg>` element
//! allocated its own `ImageId` and produced one Form XObject in the
//! emitted PDF — an N-icon menu paid N times for the same bytes.
//! Issue 266 adds a SHA-256-keyed side table
//! ([`otisk::box_tree::tree::BoxArena::inline_svg_index_by_hash`]) so
//! identical inline `<svg>` occurrences share one Form XObject.
//!
//! The dedup is *cascade-aware*: two inline `<svg>` elements with
//! identical bytes but different surrounding HTML cascades (e.g.
//! `color: red` vs `color: blue`) hash differently and NON-dedupe —
//! Issue 261 resolves `currentColor` / `font-family` / `font-size` at
//! parse time, so the rendered `usvg::Tree`s differ.
//!
//! Test shape — byte-grep on the emitted PDF for `/Subtype /Form` and
//! `/IM<idx>` page-resource entries. Same primitive as
//! `issue_253_svg_img_form_xobject.rs` / `issue_255_content_url_svg.rs`.

use otisk::Engine;

#[path = "support/pdf_streams.rs"]
mod pdf_streams;

/// Substring count in a byte buffer. Naive linear scan — adequate for
/// the small PDFs the test suite produces. Mirrors the helper in
/// `issue_255_content_url_svg.rs`.
fn count_pattern(haystack: &[u8], needle: &[u8]) -> usize {
    if needle.is_empty() || needle.len() > haystack.len() {
        return 0;
    }
    let mut count = 0;
    let mut i = 0;
    while i + needle.len() <= haystack.len() {
        if &haystack[i..i + needle.len()] == needle {
            count += 1;
            i += needle.len();
        } else {
            i += 1;
        }
    }
    count
}

/// One inline `<svg>` payload reused as the body of every `<li>` icon
/// in the menu fixture. Kept simple (one `<path>`) so the byte-grep is
/// readable; the dedup invariant doesn't depend on glyph complexity.
const ICON_SVG: &str = r##"<svg width="16" height="16" viewBox="0 0 16 16" xmlns="http://www.w3.org/2000/svg"><path d="M 2 8 L 6 12 L 14 4" fill="none" stroke="#1e3a8a" stroke-width="2"/></svg>"##;

/// Acceptance — 4 inline `<svg>` elements with identical bytes inside a
/// single `color` cascade dedup to ONE Form XObject + four `Do`
/// invocations. The page-resource dict carries exactly one inline-SVG
/// XObject name (`/IM0`); `/IM1` MUST be absent.
///
/// The byte-grep walks the emitted PDF directly — we explicitly do NOT
/// crack the PDF dictionary structure because the assertion is the
/// allocation count itself, not any specific dictionary layout.
#[test]
fn issue_266_identical_inline_svgs_dedup_to_one_form_xobject() {
    let html = format!(
        r#"<!DOCTYPE html>
<html><body>
  <ul>
    <li>{icon} Dashboard</li>
    <li>{icon} Reports</li>
    <li>{icon} Settings</li>
    <li>{icon} Profile</li>
  </ul>
</body></html>"#,
        icon = ICON_SVG,
    );
    let css = "body { font-family: serif; color: black; }";
    let engine = Engine::builder()
        .build()
        .expect("default engine builder must succeed");
    // Inflated, so the `Do` operators of the page content stream are
    // visible to the byte scans below.
    let pdf = pdf_streams::inflate_streams(
        &engine
            .render(&html, css)
            .expect("issue_266 identical-cascade fixture must render")
            .bytes,
    );

    // The engine emits a transparency-group Form XObject for every page
    // (independent of the SVG dedup), so the strict count for /Subtype
    // /Form is "page-tg + N inline-svg form xobjects". With dedup, N=1.
    // Without dedup, N=4. We assert the page-resource `/IM<idx>`
    // allocation count instead, which IS the load-bearing invariant —
    // see `image_index_by_url`'s sibling tests in issues 253/255.
    let im0_count = count_pattern(&pdf, b"/IM0");
    assert!(
        im0_count >= 5,
        "issue 266 acceptance: with dedup ON, the inline-SVG Form \
         XObject registers as `/IM0` exactly once in the page resource \
         `/XObject` dict AND is invoked four times from the content \
         stream (one `Do` per `<li>`), giving at least 5 occurrences \
         of the `/IM0` substring; got {im0_count}.",
    );
    // No second Form XObject allocation — the dedup is keyed by hash so
    // four identical inline `<svg>` bodies under one cascade share one
    // ImageId. If dedup were broken we would see `/IM1`, `/IM2`, `/IM3`
    // in the page resource dict.
    let im1_count = count_pattern(&pdf, b"/IM1");
    let im2_count = count_pattern(&pdf, b"/IM2");
    let im3_count = count_pattern(&pdf, b"/IM3");
    assert_eq!(
        (im1_count, im2_count, im3_count),
        (0, 0, 0),
        "issue 266 acceptance: four identical inline `<svg>` payloads \
         under a single cascade must dedup to ONE Form XObject — no \
         `/IM1` / `/IM2` / `/IM3` allocation expected; got {im1_count} \
         / {im2_count} / {im3_count}.",
    );
}

/// Acceptance — 4 inline `<svg>` elements with identical bytes but
/// different surrounding cascades (2× `color: red`, 2× `color: blue`)
/// must NON-dedupe along the cascade axis: 2 distinct Form XObjects,
/// matching the 2 distinct `SvgCascade` salts.
///
/// This pins the cascade-aware invariant of `compute_inline_svg_hash`
/// — Issue 261's cascade-fonts plumbing resolves `currentColor` at
/// parse time, so the resulting `usvg::Tree`s differ between the two
/// colour groups. Dedupe-across-cascades would be a correctness bug.
///
/// Within each cascade group the dedup still applies — so the engine
/// emits exactly 2 Form XObjects (one per cascade), each referenced
/// twice from the content stream.
#[test]
fn issue_266_different_cascades_do_not_dedup() {
    // Two pairs of identical-bytes inline `<svg>`. The `color`
    // declaration on the wrapping `<div>` is what `Issue 261`'s
    // `SvgCascade::from_computed_style` projects into the hash salt
    // via `current_color`. usvg's `currentColor` resolution then
    // resolves any `stroke="currentColor"` to the per-cascade RGB
    // triple — different bytes in the rendered tree, distinct Form
    // XObjects.
    let html = format!(
        r#"<!DOCTYPE html>
<html><body>
  <div class="red">{icon}{icon}</div>
  <div class="blue">{icon}{icon}</div>
</body></html>"#,
        icon = ICON_SVG,
    );
    let css = "
        body { font-family: serif; }
        .red  { color: rgb(220, 38, 38); }
        .blue { color: rgb(37, 99, 235); }
    ";
    let engine = Engine::builder()
        .build()
        .expect("default engine builder must succeed");
    let pdf = engine
        .render(&html, css)
        .expect("issue_266 different-cascade fixture must render")
        .bytes;

    // /IM0 + /IM1 must both be present — one Form XObject per cascade
    // group. /IM2 must NOT be present — within each cascade group the
    // hash-dedup still applies (two identical-cascade-identical-bytes
    // SVGs in `.red` share `/IM0`; same in `.blue` with `/IM1`).
    let im0_count = count_pattern(&pdf, b"/IM0");
    let im1_count = count_pattern(&pdf, b"/IM1");
    let im2_count = count_pattern(&pdf, b"/IM2");
    assert!(
        im0_count >= 1,
        "issue 266 cascade-non-dedup: `/IM0` must register the first \
         inline-SVG Form XObject (the `color: red` cascade); got \
         {im0_count} occurrences.",
    );
    assert!(
        im1_count >= 1,
        "issue 266 cascade-non-dedup: `/IM1` must register the second \
         inline-SVG Form XObject (the `color: blue` cascade) — the \
         two cascades hash distinctly and MUST NOT merge into one \
         entry; got {im1_count} occurrences.",
    );
    assert_eq!(
        im2_count, 0,
        "issue 266 cascade-non-dedup: within each cascade group the \
         hash-dedup must still collapse identical-bytes-identical- \
         cascade SVGs to one entry — `/IM2` must NOT be allocated; \
         got {im2_count} occurrences.",
    );
}

/// Acceptance — re-running the same render produces a byte-identical
/// PDF. The dedup table is `BTreeMap<[u8; 32], ImageId>` keyed; key
/// iteration is deterministic and the SHA-256 hash is deterministic,
/// so two renders of the same input MUST produce the same bytes. This
/// is the wasm_parity invariant on the inline-SVG dedup path.
#[test]
fn issue_266_dedup_is_deterministic_across_renders() {
    let html = format!(
        r#"<!DOCTYPE html>
<html><body>
  <ul>
    <li>{icon} A</li>
    <li>{icon} B</li>
    <li>{icon} C</li>
  </ul>
</body></html>"#,
        icon = ICON_SVG,
    );
    let css = "body { font-family: serif; color: black; }";
    let engine_a = Engine::builder().build().expect("engine A builds");
    let engine_b = Engine::builder().build().expect("engine B builds");
    let pdf_a = engine_a
        .render(&html, css)
        .expect("first render must succeed")
        .bytes;
    let pdf_b = engine_b
        .render(&html, css)
        .expect("second render must succeed")
        .bytes;
    assert_eq!(
        pdf_a,
        pdf_b,
        "issue 266 determinism: two renders of the same input must \
         produce byte-identical PDFs (BTreeMap key iteration + SHA-256 \
         are both deterministic); diverged at {} bytes vs {} bytes.",
        pdf_a.len(),
        pdf_b.len(),
    );
}
