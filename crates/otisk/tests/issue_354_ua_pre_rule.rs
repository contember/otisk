//! Issue 354 — UA defaults for `<pre>` + the code-phrase elements.
//!
//! Prince 15 parity audit: a bare `<pre>alpha\nbeta</pre>` rendered
//! as ONE line ("alpha beta") because the UA sheet only gave `pre`
//! `display: block` — the engine's `white-space: pre` machinery itself
//! (newline forced breaks, preserved spaces — Issues 175/214/279) was
//! correct but only reachable through author CSS. Issue 354 adds the
//! HTML Rendering-section defaults
//! `pre { white-space: pre; font-family: monospace }` and
//! `code, kbd, samp, tt { font-family: monospace }`.
//!
//! Geometry pins here run the real pipeline (parse → UA cascade →
//! box tree → page layout) and walk [`Fragment::Glyph`] baselines:
//!
//! 1. bare `<pre>` with two source lines lays out as TWO lines
//!    (distinct baselines, "alpha" above "beta");
//! 2. an author `pre { white-space: normal }` override still wins —
//!    the same content collapses back onto ONE baseline;
//! 3. the generic `monospace` family resolves through the cache
//!    fallback chain to the SAME bundled default face un-styled text
//!    uses (the Issue 354 documented mapping — no fixed-pitch face is
//!    bundled), so adding the UA rules shifts no existing fixture.

use otisk::box_tree::build::build;
use otisk::dom::parse_html;
use otisk::layout::inline::{BundledFontProvider, FontStyle};
use otisk::page::assemble::layout_page;
use otisk::page::fragment::Fragment;
use otisk::page::geometry::{Margins, PageSize};
use otisk::style::atom::AtomString;
use otisk::style::computed::tree::{cascade_with_ua, compute_tree, ComputeOptions};
use otisk::style::css::parse::parse_stylesheet;
use otisk::text::{FontCache, FontCacheProvider, FontProvider, DEFAULT_FAMILY};

// -----------------------------------------------------------------------------
// Helpers
// -----------------------------------------------------------------------------

/// Full pre-emit pipeline from `(html, css)` to a laid-out
/// [`otisk::page::Page`] — same recipe as the Issue 152 integration
/// tests (UA cascade included via [`cascade_with_ua`]).
fn render(html: &str, css: &str) -> otisk::page::Page {
    let doc = parse_html(html);
    let author = parse_stylesheet(css);
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let arena = build(&doc, &styles);
    let provider = BundledFontProvider::new();
    layout_page(&arena, PageSize::A4, Margins::DEFAULT, &provider)
}

/// Group the page's glyphs into lines by baseline `y` (0.5 pt
/// tolerance), returning per line the concatenated codepoints in
/// x-order (whitespace skipped — space glyphs may be advance-only).
fn lines_of(page: &otisk::page::Page) -> Vec<String> {
    let mut glyphs: Vec<(f32, f32, char)> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => {
                let cp = g.glyph.codepoint.and_then(char::from_u32)?;
                Some((g.x, g.y, cp))
            }
            _ => None,
        })
        .collect();
    glyphs.sort_by(|a, b| {
        a.1.partial_cmp(&b.1)
            .unwrap()
            .then(a.0.partial_cmp(&b.0).unwrap())
    });
    let mut lines: Vec<(f32, String)> = Vec::new();
    for (_, y, cp) in glyphs {
        if cp.is_whitespace() {
            continue;
        }
        match lines.last_mut() {
            Some((line_y, text)) if (y - *line_y).abs() < 0.5 => text.push(cp),
            _ => lines.push((y, String::from(cp))),
        }
    }
    lines.into_iter().map(|(_, text)| text).collect()
}

const PRE_HTML: &str = "<!DOCTYPE html><html><body><pre>alpha\nbeta</pre></body></html>";

// -----------------------------------------------------------------------------
// 1. Bare <pre> preserves the source line structure (geometry pin)
// -----------------------------------------------------------------------------

/// Two source lines → two layout lines with distinct baselines, in
/// source order, with NO author CSS at all — the UA
/// `pre { white-space: pre }` default alone must carry it.
#[test]
fn issue_354_bare_pre_lays_out_two_source_lines_as_two_baselines() {
    let page = render(PRE_HTML, "");
    let lines = lines_of(&page);
    assert_eq!(
        lines,
        vec!["alpha".to_string(), "beta".to_string()],
        "bare <pre>alpha\\nbeta</pre> must produce exactly two layout \
         lines in source order; got {lines:?}"
    );
}

/// The same content with preserved interior spaces: the UA default
/// must also keep the no-soft-wrap behaviour — a long single source
/// line stays ONE baseline even past the measure (white-space: pre
/// suppresses soft wrapping).
#[test]
fn issue_354_bare_pre_does_not_soft_wrap_a_long_source_line() {
    let word = "wide ".repeat(40); // ~200 chars, far past the A4 measure
    let html = format!("<!DOCTYPE html><html><body><pre>{word}</pre></body></html>");
    let page = render(&html, "");
    let lines = lines_of(&page);
    assert_eq!(
        lines.len(),
        1,
        "white-space: pre suppresses soft wrapping — one source line \
         must stay one baseline; got {} lines",
        lines.len()
    );
}

// -----------------------------------------------------------------------------
// 2. Author override still wins through the normal cascade
// -----------------------------------------------------------------------------

/// `pre { white-space: normal }` from the author origin beats the UA
/// default: the two source lines collapse back onto one baseline.
#[test]
fn issue_354_author_white_space_override_beats_ua_pre_default() {
    let page = render(PRE_HTML, "pre { white-space: normal; }");
    let lines = lines_of(&page);
    assert_eq!(
        lines,
        vec!["alphabeta".to_string()],
        "author white-space: normal must beat the UA pre default and \
         collapse the newline; got {lines:?}"
    );
}

// -----------------------------------------------------------------------------
// 3. The documented `monospace` → bundled-default-face mapping
// -----------------------------------------------------------------------------

/// The generic `monospace` family is NOT registered in the default
/// cache (no fixed-pitch face is bundled); the lookup must resolve
/// through the fallback chain to the SAME face + handle that
/// `DEFAULT_FAMILY` (and un-styled text) resolves to. This is the
/// Issue 354 documented mapping — see `otisk-text/src/cache.rs`
/// (`DEFAULT_FAMILY` docs) — and it is also the byte-identity
/// guarantee: UA `code { font-family: monospace }` cannot shift any
/// existing fixture because the resolved face is unchanged.
#[test]
fn issue_354_monospace_resolves_to_bundled_default_face_documented_mapping() {
    let cache = FontCache::with_default();
    assert!(
        cache
            .lookup(&AtomString::from("monospace"), 400, FontStyle::Normal)
            .is_none(),
        "no face may be registered under the generic name `monospace` — \
         if one ever is, the Issue 354 documented mapping (monospace → \
         bundled default face) no longer holds and its docs must change"
    );

    let provider = FontCacheProvider::new(&cache);
    let mono = provider
        .lookup(&[AtomString::from("monospace")], 400, FontStyle::Normal)
        .expect("monospace chain must resolve via the fallback chain");
    let default = provider
        .lookup(&[AtomString::from(DEFAULT_FAMILY)], 400, FontStyle::Normal)
        .expect("default family must resolve");
    assert_eq!(
        mono, default,
        "generic `monospace` must intern to the SAME handle as the \
         bundled default face (documented mapping, fidelity gap until \
         a fixed-pitch face ships)"
    );
}

/// End-to-end sanity for the `<code>` half: a bare `<code>` span
/// renders glyphs (the monospace request cannot dead-end), inline
/// within its paragraph (one baseline).
#[test]
fn issue_354_bare_code_renders_inline_glyphs() {
    let html = "<!DOCTYPE html><html><body><p>x <code>y0</code> z</p></body></html>";
    let page = render(html, "");
    let lines = lines_of(&page);
    assert_eq!(
        lines,
        vec!["xy0z".to_string()],
        "<code> must stay inline and render real glyphs through the \
         monospace → default-face mapping; got {lines:?}"
    );
}
