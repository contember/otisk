//! Issue 463 — custom properties are cascaded, inherited properties and
//! `var()` resolves at computed-value time, per element.
//!
//! Before this issue `var()` was a textual pre-parse substitution against
//! one stylesheet-global `--name → text` map, so a custom property
//! redefined under a second selector overwrote the first **for every
//! element in the document** — valid, plausible, silently wrong output.
//!
//! Two families of test here:
//!
//! * **Byte-level** (`*_pdf_matches_reference`) — render a `var()`
//!   stylesheet and its literal equivalent and compare PDF SHA-256, with a
//!   control proving the comparison discriminates. This is the method that
//!   originally characterised the bug.
//! * **Pixel-level** — count ink through the raster preview, which reads
//!   more directly for the scoping cases.

use otisk::Engine;
use sha2::{Digest, Sha256};

// -----------------------------------------------------------------------------
// Byte-level: var() render must equal its literal equivalent
// -----------------------------------------------------------------------------

const SCOPED_HTML: &str = r#"<!doctype html><html><body>
  <div class="a"><p class="t">alpha</p></div>
  <div class="b"><p class="t">beta</p></div>
</body></html>"#;

fn pdf_hash(html: &str, css: &str) -> String {
    let engine = Engine::builder().build().expect("engine builds");
    let pdf = engine.render(html, css).expect("renders");
    let mut h = Sha256::new();
    h.update(&pdf.bytes);
    format!("{:x}", h.finalize())
}

/// The headline. `.a .t` must be red and `.b .t` green — i.e. the render
/// must be byte-identical to the literal stylesheet that spells that out.
///
/// The control is what makes the assertion meaningful: an all-green
/// reference (the pre-463 output, where the last declaration in source
/// order won globally) must **differ**. Without it, a comparison that
/// always passed would look like a fix.
#[test]
fn issue463_scoped_var_pdf_matches_reference_and_control_differs() {
    let var_css = ".a{--c:#ff0000} .b{--c:#00ff00} .t{color:var(--c)}";
    let reference = ".a .t{color:#ff0000} .b .t{color:#00ff00}";
    let all_green_control = ".t{color:#00ff00}";

    let got = pdf_hash(SCOPED_HTML, var_css);
    assert_eq!(
        got,
        pdf_hash(SCOPED_HTML, reference),
        "per-element var() must render identically to the literal equivalent",
    );
    assert_ne!(
        got,
        pdf_hash(SCOPED_HTML, all_green_control),
        "control: the all-green (pre-463) render must NOT match — otherwise \
         the comparison above proves nothing",
    );
}

/// A custom property redefined on a descendant shadows the ancestor's for
/// that subtree only.
#[test]
fn issue463_descendant_shadows_ancestor_subtree_only() {
    let html = r#"<!doctype html><html><body>
      <div class="outer">
        <p class="t">outer</p>
        <div class="inner"><p class="t">inner</p></div>
      </div>
    </body></html>"#;
    let var_css = ".outer{--c:#ff0000} .inner{--c:#00ff00} .t{color:var(--c)}";
    let reference = ".outer > .t{color:#ff0000} .inner .t{color:#00ff00}";
    let control = ".t{color:#00ff00}";

    let got = pdf_hash(html, var_css);
    assert_eq!(
        got,
        pdf_hash(html, reference),
        "shadowing must scope to the subtree"
    );
    assert_ne!(got, pdf_hash(html, control), "control must discriminate");
}

/// Inline `style=` participates in the same cascade, so an attribute-level
/// `var()` sees a variable inherited from `:root`. Pre-463 the attribute
/// was harvested as its own text buffer and the declaration was dropped.
#[test]
fn issue463_inline_style_resolves_inherited_var() {
    let html = r#"<!doctype html><html><body>
      <p style="color: var(--c)">x</p>
    </body></html>"#;
    let reference_html = r#"<!doctype html><html><body>
      <p style="color: #ff0000">x</p>
    </body></html>"#;
    assert_eq!(
        pdf_hash(html, ":root{--c:#ff0000}"),
        pdf_hash(reference_html, ":root{--c:#ff0000}"),
        "inline var() must resolve against the inherited custom property",
    );
}

/// CSS Variables 1 §3.2 — an unresolvable `var()` makes the declaration
/// invalid at computed-value time, so the property falls to its inherited
/// / initial value. It must NOT reinstate the earlier declaration.
#[test]
fn issue463_undefined_var_is_invalid_at_computed_value_time() {
    let html = r#"<!doctype html><html><body><p class="t">x</p></body></html>"#;
    let got = pdf_hash(html, ".t{color:blue; color:var(--undefined)}");
    assert_eq!(
        got,
        pdf_hash(html, ".t{}"),
        "the property must compute to inherited/initial",
    );
    assert_ne!(
        got,
        pdf_hash(html, ".t{color:blue}"),
        "the earlier `color: blue` must NOT be reinstated",
    );
}

/// `--a: var(--b); --b: var(--a)` must terminate via the recursion cap
/// rather than hanging or overflowing the stack.
#[test]
fn issue463_cycle_terminates() {
    let html = r#"<!doctype html><html><body><p class="t">x</p></body></html>"#;
    let got = pdf_hash(html, ":root{--a:var(--b);--b:var(--a)} .t{color:var(--a)}");
    assert_eq!(
        got,
        pdf_hash(html, ".t{}"),
        "a cyclic reference is invalid at computed-value time",
    );
}

/// The contexts that already worked before Issue 463 are regression tests,
/// not optional: each must still render identically to its literal form.
#[test]
fn issue463_previously_working_contexts_still_resolve() {
    let html = r#"<!doctype html><html><body><p class="t">x</p></body></html>"#;
    for (var_css, literal_css, what) in [
        (
            ".t{color:var(--nope,#ff0000)}",
            ".t{color:#ff0000}",
            "fallback used",
        ),
        (
            ":root{--c:#ff0000} .t{color:var(--c,#00ff00)}",
            ".t{color:#ff0000}",
            "fallback ignored when the variable is declared",
        ),
        (
            ":root{--a:#ff0000;--b:var(--a)} .t{color:var(--b)}",
            ".t{color:#ff0000}",
            "var() -> var() chain",
        ),
        (
            ":root{--s:8pt} .t{font-size:calc(var(--s)*2)}",
            ".t{font-size:16pt}",
            "var() inside calc()",
        ),
        (
            ":root{--w:2pt} .t{border:var(--w) solid red}",
            ".t{border:2pt solid red}",
            "partial value substitution",
        ),
        (
            ":root{--m:4pt} .t{margin:var(--m)}",
            ".t{margin:4pt}",
            "margin shorthand",
        ),
        (
            ":root{--c:cmyk(0.2,0.4,0.6,0)} .t{color:var(--c)}",
            ".t{color:cmyk(0.2,0.4,0.6,0)}",
            "cmyk() arguments",
        ),
        (
            ":root{--f:12pt} .t{font-size:var(--f)}",
            ".t{font-size:12pt}",
            "font-size",
        ),
        (
            ":root{--c:#ff0000;--C:#00ff00} .t{color:var(--C)}",
            ".t{color:#00ff00}",
            "custom property names are case-sensitive",
        ),
    ] {
        assert_eq!(
            pdf_hash(html, var_css),
            pdf_hash(html, literal_css),
            "{what}: `{var_css}` must render identically to `{literal_css}`",
        );
    }
}

/// `@page` has no element to resolve against, so it keeps resolving
/// against the stylesheet-global map — the documented residual in
/// DEVIATIONS. Pinned so the behaviour cannot drift silently.
#[test]
fn issue463_at_page_var_still_resolves_globally() {
    let html = r#"<!doctype html><html><body><p>x</p></body></html>"#;
    assert_eq!(
        pdf_hash(html, ":root{--m:20mm} @page{margin:var(--m)}"),
        pdf_hash(html, "@page{margin:20mm}"),
        "@page margin var() must still resolve",
    );
}

// -----------------------------------------------------------------------------
// Pixel-level: the same scoping, read off the raster preview
// -----------------------------------------------------------------------------

#[cfg(feature = "raster-preview")]
mod raster {
    use super::*;

    fn ink(html: &str, css: &str) -> (usize, usize) {
        let engine = Engine::builder().build().expect("engine builds");
        let page = engine
            .render_page_rgba_bounded_with_failure_diagnostics(html, css, 0, 1.0, u64::MAX)
            .map(|preview| preview.page)
            .expect("renders");
        let red = page
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[0] > 200 && p[1] < 60 && p[2] < 60)
            .count();
        let green = page
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[1] > 120 && p[0] < 60 && p[2] < 60)
            .count();
        (red, green)
    }

    const BOXES: &str = r#"<!doctype html><html><body>
      <div class="a"><div class="t" style="position:absolute;left:0;top:0;width:100px;height:100px">x</div></div>
      <div class="b"><div class="t" style="position:absolute;left:0;top:120px;width:100px;height:100px">x</div></div>
    </body></html>"#;

    /// Both colours must be on the page at once — the pre-463 render had
    /// only one of them, whichever was declared last.
    #[test]
    fn issue463_both_scopes_paint_their_own_colour() {
        let (red, green) = ink(
            BOXES,
            ".a{--c:#ff0000} .b{--c:#00ff00} .t{background-color:var(--c)}",
        );
        assert!(red > 4000, "`.a .t` must paint red (got {red})");
        assert!(green > 4000, "`.b .t` must paint green (got {green})");
    }
}
