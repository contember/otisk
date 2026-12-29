//! Issue 234 — a CSS Masking 1 declaration must never be dropped in
//! silence.
//!
//! The whole longhand family parses into `Property::Mask*` with real
//! value types and computes onto `ComputedStyle.mask_*`, and **nothing
//! downstream reads any of it**: `mask_image` appears in no file of
//! `otisk-box-tree`, `otisk-layout`, `otisk-page`, `otisk-pdf` or
//! `otisk`. Measured through the shipped CLI, a `<div>` with
//! `mask-image: url(mask.svg); mask-mode: alpha` rendered
//! **byte-identically** to the same `<div>` without it, at `exit=0` —
//! with every part of the artwork the mask was supposed to cut away
//! still on the press sheet.
//!
//! And the output was worse than silent. The only thing the engine said
//! about masking was
//!
//! ```text
//! otisk: [W0003 Warning] Unknown CSS property "-webkit-mask-image" — declaration ignored.
//! ```
//!
//! which an author correctly reads as *the standard property was
//! honoured and the prefixed one was redundant*. They delete the
//! prefixed line and ship.
//!
//! What this file pins:
//!
//! * **Every member of the family that parses today raises `W0037`** —
//!   `mask`, `mask-image`, `mask-mode`, `mask-position`, `mask-repeat`,
//!   `mask-clip`, `mask-origin`, `mask-size`, `mask-composite`,
//!   `mask-type` — on the **PDF path and the raster preview path**, from
//!   the one collector both front-ends share (Issue 297's preview-vs-print
//!   diagnostic drift is a documented hazard; this does not reintroduce
//!   it).
//! * **One diagnostic per element**, not per longhand: a `mask` shorthand
//!   expands to eight declarations and yields exactly one warning.
//! * **Silence when the mask would change nothing**: `mask-image: none`
//!   is the initial value, a `url(...)` a later declaration overrode back
//!   to `none` masks nothing either, and a longhand with no reference to
//!   act on (`mask-mode: alpha` alone) paints identically in a conforming
//!   UA.
//! * **`-webkit-mask-*` is known, not unknown.** The aliases raise this
//!   code and **not** `W0003`, so the two messages cannot contradict each
//!   other again.
//! * **The rendered bytes did not move.** A masked document still renders
//!   byte-identically to the unmasked one — the diagnostic is a
//!   diagnostic. That equality is the bug being reported, and it is
//!   asserted here so this change cannot be mistaken for the fix: when
//!   masking is actually implemented, `mask_render_is_still_byte_identical_to_unmasked`
//!   is the test that must fail, and `W0037` must stop firing for a mask
//!   that is painted.
//!
//! **Issue 234 (M3 / M4) update.** Masking is now implemented for one
//! shape — a single layer over a raster `url(...)` source, under **any**
//! `mask-mode` once M4 resolved `match-source` against the source kind —
//! and `W0037` correctly stops firing for it
//! (`issue_234_m3_mask_paint::the_painted_shape_no_longer_raises_w0037`,
//! `issue_234_m4_mask_mode::*`). Every case left in *this* file is still
//! an unpainted shape, and after M4 that is carried by the **source**
//! rather than by the mode.
//!
//! **Issue 234 (M5) update.** M5 painted the last three source kinds — a
//! CSS gradient, an external SVG used as an image, and a same-document
//! `url(#m)` naming an SVG `<mask>` element — so `url(mask.svg)` stopped
//! being an unpainted shape and this file's reference moved to
//! `image-set("m.png" 1x)`, an `<image>` production the engine has no
//! model for and never will. That is the right anchor for a file about
//! *loudness*: it cannot be painted out from under the test by a later
//! issue in the lane. Every assertion below stands unchanged, including
//! `mask_render_is_still_byte_identical_to_unmasked`. As each later issue
//! lands, the rows it starts painting move out of this file;
//! `Mask::painted_layer`'s doc comment is the list.
//!
//! Out of scope, deliberately: painting the mask. That is weeks of work
//! (a Form XObject `/SMask` group pipeline on the PDF side and a
//! compositing pass on the raster side) and is designed separately. This
//! file is the loudness only.

use otisk::{DiagCode, Engine, RenderResult};

/// One masked `<div>`, with an `id` and a class so the diagnostic has a
/// recognisable element identity to name.
fn document() -> String {
    "<!doctype html><html><body><div id=\"hero\" class=\"banner\">Print me</div></body></html>"
        .to_owned()
}

/// Geometry + paint shared by every case, so the only difference between
/// the masked and unmasked renders is the masking declarations.
const BASE: &str = "div { width: 100pt; height: 50pt; background-color: #333; }";

/// A mask reference the engine cannot paint under **any** later issue in
/// the lane.
///
/// Issue 234 (M5) update: this used to be `url(mask.svg)`, which was the
/// right choice while an SVG source was unpaintable and is the wrong one
/// now that M5 paints it. What this file tests is the *loudness* of the
/// diagnostic surface — one warning per element, naming every longhand,
/// on both front-ends, in both locales — so its reference has to be a
/// shape that stays unpaintable while the rest of the lane lands.
/// `image-set()` is that shape permanently: the engine has no model for
/// the production, so there is no coverage to compute and no issue that
/// will change it (`MaskSourceKind::NoImage`).
const REFERENCE: &str = "mask-image: image-set(\"m.png\" 1x);";

/// The same reference inside a `mask` shorthand.
const SHORTHAND_REFERENCE: &str = "image-set(\"m.png\" 1x)";

fn render(css: &str) -> RenderResult {
    Engine::builder()
        .build()
        .expect("engine builds")
        .render(&document(), css)
        .expect("the render succeeds — a dropped mask is a warning, not an error")
}

fn messages(diagnostics: &[otisk::Diagnostic], code: DiagCode) -> Vec<String> {
    diagnostics
        .iter()
        .filter(|d| d.code == code)
        .map(|d| d.message.clone())
        .collect()
}

fn mask_messages(result: &RenderResult) -> Vec<String> {
    messages(&result.diagnostics, DiagCode::MaskDeclarationIgnored)
}

/// Every member of the CSS Masking 1 family the parser recognises today,
/// paired with a declaration block that actually masks something.
///
/// Enumerated from `Property::Mask*` in
/// `crates/otisk-style/src/css/property.rs` — ten variants, whose
/// `Property::name()` arms are `mask-image`, `mask-mode`,
/// `mask-position`, `mask-repeat`, `mask-clip`, `mask-origin`,
/// `mask-size`, `mask-composite`, `mask` and `mask-type` — plus the
/// `-webkit-` aliases, which reach the cascade as `Property::Unknown` and
/// are recognised by name.
///
/// Each non-reference longhand is paired with a reference, because a
/// longhand with nothing to act on paints identically to no declaration
/// at all and is *supposed* to stay silent (the case below the table).
fn family() -> Vec<(&'static str, String)> {
    vec![
        ("mask-image", format!("div {{ {REFERENCE} }}")),
        (
            "mask-mode",
            format!("div {{ {REFERENCE} mask-mode: alpha; }}"),
        ),
        (
            "mask-position",
            format!("div {{ {REFERENCE} mask-position: 10pt 20pt; }}"),
        ),
        (
            "mask-repeat",
            format!("div {{ {REFERENCE} mask-repeat: no-repeat; }}"),
        ),
        (
            "mask-clip",
            format!("div {{ {REFERENCE} mask-clip: no-clip; }}"),
        ),
        (
            "mask-origin",
            format!("div {{ {REFERENCE} mask-origin: content-box; }}"),
        ),
        (
            "mask-size",
            format!("div {{ {REFERENCE} mask-size: cover; }}"),
        ),
        (
            "mask-composite",
            format!("div {{ {REFERENCE} mask-composite: subtract; }}"),
        ),
        (
            "mask",
            format!("div {{ mask: {SHORTHAND_REFERENCE} alpha; }}"),
        ),
        (
            "mask-type",
            format!("div {{ {REFERENCE} mask-type: alpha; }}"),
        ),
        (
            "-webkit-mask-image",
            format!("div {{ -webkit-{REFERENCE} }}"),
        ),
        (
            "-webkit-mask",
            format!("div {{ -webkit-mask: {SHORTHAND_REFERENCE} luminance; }}"),
        ),
    ]
}

/// One `W0037` per family member on the **PDF** path, naming the property
/// the author wrote.
#[test]
fn every_masking_longhand_raises_the_diagnostic_on_the_pdf_path() {
    for (property, css) in family() {
        let full = format!("{BASE} {css}");
        let out = render(&full);
        let found = mask_messages(&out);
        assert_eq!(
            found.len(),
            1,
            "`{property}` must raise exactly one W0037 on the PDF path; got {found:?}",
        );
        assert!(
            found[0].contains(property),
            "the W0037 for `{property}` must name the property; got {found:?}",
        );
        assert!(
            found[0].contains("div#hero.banner"),
            "the W0037 for `{property}` must name the element; got {found:?}",
        );
        assert!(
            found[0].contains("unmasked"),
            "the W0037 for `{property}` must say the element renders unmasked; got {found:?}",
        );
    }
}

/// The same, on the **raster preview** path — the surface a design team
/// actually looks at. Issue 297's drift (a diagnostic on print and none
/// on preview) is the shape this must not reintroduce, and it cannot,
/// because both front-ends run the one shared collector.
#[cfg(feature = "raster-preview")]
#[test]
fn every_masking_longhand_raises_the_diagnostic_on_the_raster_path() {
    for (property, css) in family() {
        let full = format!("{BASE} {css}");
        let out = Engine::builder()
            .build()
            .expect("engine builds")
            .render_page_rgba_bounded_with_failure_diagnostics(&document(), &full, 0, 1.0, u64::MAX)
            .expect("the raster render succeeds");
        let found = messages(&out.diagnostics, DiagCode::MaskDeclarationIgnored);
        assert_eq!(
            found.len(),
            1,
            "`{property}` must raise exactly one W0037 on the raster path too; got {found:?}",
        );
        assert!(
            found[0].contains(property),
            "the raster W0037 for `{property}` must name the property; got {found:?}",
        );
    }
}

/// The two paths must agree message-for-message, not merely both be
/// non-empty. A preview that says something *different* from print is the
/// same hazard in a subtler dress.
#[cfg(feature = "raster-preview")]
#[test]
fn the_preview_and_the_print_path_emit_the_same_message() {
    let css = format!("{BASE} div {{ mask: {SHORTHAND_REFERENCE} alpha; mask-clip: no-clip; }}");
    let pdf = mask_messages(&render(&css));
    let raster = Engine::builder()
        .build()
        .expect("engine builds")
        .render_page_rgba_bounded_with_failure_diagnostics(&document(), &css, 0, 1.0, u64::MAX)
        .expect("the raster render succeeds");
    let preview = messages(&raster.diagnostics, DiagCode::MaskDeclarationIgnored);
    assert_eq!(
        pdf, preview,
        "print and preview must raise the identical W0037; got {pdf:?} vs {preview:?}",
    );
}

/// `mask-image: none` is the initial value (CSS Masking 1 §4.2) and masks
/// nothing, so warning on it would be pure noise — and noise is what gets
/// a diagnostic filtered out of the build log the one time it matters.
/// A document with no masking at all is likewise silent.
#[test]
fn a_mask_that_masks_nothing_is_silent() {
    let cases = [
        // No masking anywhere.
        BASE.to_owned(),
        // The initial value, written out.
        format!("{BASE} div {{ mask-image: none; }}"),
        format!("{BASE} div {{ mask: none; }}"),
        // A reference the cascade overrode back to `none`: nothing is
        // masked, so nothing is dropped.
        format!("{BASE} div {{ {REFERENCE} }} div {{ mask-image: none; }}"),
        // Longhands with no reference to act on paint identically to no
        // declaration at all in a conforming UA.
        format!("{BASE} div {{ mask-mode: alpha; mask-repeat: no-repeat; mask-size: cover; }}"),
        format!("{BASE} div {{ mask-type: alpha; }}"),
        // The prefixed aliases follow exactly the same rule.
        format!("{BASE} div {{ -webkit-mask-image: none; }}"),
        format!("{BASE} div {{ -webkit-mask-repeat: no-repeat; }}"),
    ];
    for css in cases {
        let out = render(&css);
        let found = mask_messages(&out);
        assert!(
            found.is_empty(),
            "`{css}` masks nothing and must raise no W0037; got {found:?}",
        );
    }
}

/// One element, one diagnostic. The `mask` shorthand expands to eight
/// longhand declarations; eight warnings for one mistake is a log nobody
/// reads, and the per-code cap would then suppress the *eighth element*
/// rather than the eighth longhand.
#[test]
fn one_element_with_the_mask_shorthand_raises_exactly_one_diagnostic() {
    let css = format!(
        "{BASE} div {{ mask: {SHORTHAND_REFERENCE} alpha 50% / cover no-repeat content-box border-box add; }}"
    );
    let found = mask_messages(&render(&css));
    assert_eq!(
        found.len(),
        1,
        "the eight-component shorthand is one mistake and must yield one W0037; got {found:?}",
    );
    assert!(
        found[0].contains("mask on") || found[0].contains("mask "),
        "the shorthand must be reported as `mask`, as the author spelled it; got {found:?}",
    );
}

/// Piling every longhand onto one element is still one diagnostic, and it
/// names all of them in spec order so the author can see the whole
/// declaration block that was dropped.
#[test]
fn all_ten_longhands_on_one_element_raise_one_diagnostic_naming_each() {
    let css = format!(
        "{BASE} div {{ {REFERENCE} mask-mode: alpha; mask-position: 0 0; \
         mask-repeat: no-repeat; mask-clip: no-clip; mask-origin: content-box; \
         mask-size: cover; mask-composite: subtract; mask-type: alpha; }}"
    );
    let found = mask_messages(&render(&css));
    assert_eq!(
        found.len(),
        1,
        "nine longhands on one element is one element's problem; got {found:?}",
    );
    let expected = "mask-image, mask-mode, mask-position, mask-repeat, mask-clip, \
                    mask-origin, mask-size, mask-composite, mask-type";
    assert!(
        found[0].contains(expected),
        "the message must list every dropped property in spec order; got {found:?}",
    );
}

/// Per *element*, though — two masked elements are two unmasked boxes on
/// the sheet and get one diagnostic each, even from a single rule.
#[test]
fn two_masked_elements_raise_two_diagnostics() {
    let html = "<!doctype html><html><body><div class=\"a\">one</div>\
                <div class=\"b\">two</div></body></html>";
    let css = format!("{BASE} div {{ {REFERENCE} }}");
    let out = Engine::builder()
        .build()
        .expect("engine builds")
        .render(html, &css)
        .expect("renders");
    let found = mask_messages(&out);
    assert_eq!(
        found.len(),
        2,
        "one rule masking two elements leaves two unmasked boxes; got {found:?}",
    );
    assert!(
        found[0].contains("div.a") && found[1].contains("div.b"),
        "each diagnostic must name its own element; got {found:?}",
    );
}

/// `-webkit-mask-image` is a name the engine **knows**: it is the legacy
/// alias of a standard longhand the parser already recognises, and both
/// are dropped for the same reason. Reporting it as an *unknown property*
/// while saying nothing about the standard `mask-image` beside it is what
/// made the old output worse than silence, so the two codes must not both
/// fire for it.
#[test]
fn the_webkit_aliases_are_known_but_unsupported_not_unknown() {
    let css = format!("{BASE} div {{ {REFERENCE} -webkit-mask-image: image-set(\"m.png\" 1x); }}");
    let out = render(&css);
    let unknown = messages(&out.diagnostics, DiagCode::UnknownProperty);
    assert!(
        unknown.is_empty(),
        "no masking name may be reported as an unknown CSS property; got {unknown:?}",
    );
    let found = mask_messages(&out);
    assert_eq!(
        found.len(),
        1,
        "the standard property and its alias are one element's problem; got {found:?}",
    );
    assert!(
        found[0].contains("mask-image, -webkit-mask-image"),
        "the message must name both spellings; got {found:?}",
    );
}

/// A genuine unknown property still warns — the alias exemption is
/// exactly as wide as the masking family and no wider.
#[test]
fn a_real_unknown_property_still_raises_w0003() {
    let out = render(&format!("{BASE} div {{ -webkit-foo: 1; }}"));
    let unknown = messages(&out.diagnostics, DiagCode::UnknownProperty);
    assert_eq!(
        unknown.len(),
        1,
        "`-webkit-foo` is not a masking alias and must keep its W0003; got {unknown:?}",
    );
}

/// The defect, asserted. A masked render is still byte-identical to the
/// unmasked one: this change adds a diagnostic and moves not one byte of
/// output.
///
/// This is both the regression guard for *this* commit and the tripwire
/// for the real feature: when masking is implemented, this test must fail
/// and be deleted, and `W0037` must stop firing for a mask that is
/// actually painted. A diagnostic that outlives the gap it reports is the
/// next lie.
#[test]
fn mask_render_is_still_byte_identical_to_unmasked() {
    let unmasked = render(BASE);
    let masked = render(&format!(
        "{BASE} div {{ mask: {SHORTHAND_REFERENCE} alpha; mask-clip: no-clip; \
         -webkit-mask-image: image-set(\"m.png\" 1x); }}"
    ));
    assert_eq!(
        masked.bytes, unmasked.bytes,
        "the diagnostic must not change the emitted bytes by one byte",
    );
    assert_eq!(
        mask_messages(&masked).len(),
        1,
        "…and the masked render is the one that warns",
    );
    assert!(
        mask_messages(&unmasked).is_empty(),
        "…while the unmasked render stays silent",
    );
}

/// Issue 234 (M1) — the shorthand forms the parser **newly** accepts.
///
/// M1 made four more forms parse — a comma-separated layer list, an
/// `<image>` function reference, the full `<repeat-style>`, and the 3/4-
/// value `<position>` — and each turns a previously *dropped* declaration
/// into a live computed value. This is where the consequences of that are
/// pinned, one row per form.
///
/// **Issue 234 (M5) reshaped the table rather than deleting it.** The
/// original assertion was "every one of these still moves zero bytes and
/// still warns", which was true only while nothing painted a mask. Three
/// outcomes are now possible and each row says which it expects:
///
/// * `Unpainted` — a shape no backend paints, so `W0037` fires and the
///   bytes cannot move. After M7 painted stacks the only row left here is
///   the un-modelled `<image>` function, which is never paintable.
/// * `Unresolved` — a shape the engine *would* paint, whose asset never
///   arrived. That is `W0011 ImageLoadFailed`'s business and deliberately
///   **not** `W0037`'s: the declaration was understood, the file was
///   missing. The element renders unmasked, so the bytes still do not
///   move. Every bare `url(*.svg)` row is here, the two-layer list
///   included, because this file's engine has no asset resolver.
/// * `Painted` — M5 paints it. The gradient row, whose source needs no
///   asset at all.
#[test]
fn newly_parsing_mask_shorthand_forms_land_in_the_right_bucket() {
    #[derive(PartialEq)]
    enum Outcome {
        Unpainted,
        Unresolved,
        Painted,
    }
    use Outcome::{Painted, Unpainted, Unresolved};

    let unmasked = render(BASE);
    for (declaration, outcome) in [
        // Defect 1 — comma-separated layer list. Issue 234 (M7) paints
        // stacks, and (M5) paints an SVG source, so what is left keeping
        // these bytes still is only the missing asset.
        ("mask: url(a.svg), url(b.svg);", Unresolved),
        // Defect 2 — an <image> function reference. A gradient is one
        // M5 paints; `image-set()` is one nothing will.
        ("mask: linear-gradient(black, white) no-repeat;", Painted),
        ("mask: image-set(\"m.png\" 1x);", Unpainted),
        // Defect 3 — the full <repeat-style>.
        ("mask: url(m.svg) round;", Unresolved),
        ("mask: url(m.svg) repeat space;", Unresolved),
        // Defect 4 — 3- and 4-value <position>.
        ("mask: url(m.svg) right 10pt;", Unresolved),
        ("mask: url(m.svg) right 10pt bottom 20pt;", Unresolved),
        // The client's own declaration is deliberately NOT here any
        // more: `mask: url(banner-mask.png) center / contain no-repeat`
        // is a shape Issue 234 (M4) paints, so it must no longer raise
        // this code. `issue_234_m4_mask_mode::the_clients_literal_
        // declaration_masks` is where it lives now, asserted against a
        // resolvable asset rather than against silence.
    ] {
        let masked = render(&format!("{BASE} div {{ {declaration} }}"));
        let warnings = mask_messages(&masked).len();
        match outcome {
            Unpainted => {
                assert_eq!(
                    masked.bytes, unmasked.bytes,
                    "`{declaration}` paints nothing, so it must not move one emitted byte",
                );
                assert_eq!(
                    warnings, 1,
                    "`{declaration}` carries a mask reference no backend paints, so it must warn",
                );
            }
            Unresolved => {
                assert_eq!(
                    masked.bytes, unmasked.bytes,
                    "`{declaration}` has no asset to paint, so it must not move one emitted byte",
                );
                assert_eq!(
                    warnings, 0,
                    "`{declaration}` is a paintable shape whose file is missing — that is \
                     W0011's report to make, not W0037's; got {:?}",
                    masked.diagnostics,
                );
            }
            Painted => {
                assert_ne!(
                    masked.bytes, unmasked.bytes,
                    "`{declaration}` is painted by Issue 234 (M5), so the bytes must move",
                );
                assert_eq!(
                    warnings, 0,
                    "…and a painted mask must not also be reported as ignored; got {:?}",
                    masked.diagnostics,
                );
            }
        }
    }
}

/// The corollary: fixing the parser must not start warning about a
/// declaration that still masks nothing. An invalid layer list is dropped
/// (CSS Syntax §3) and nothing is masked, so `W0037` stays silent — the
/// author already gets `W0002` for the dropped declaration.
#[test]
fn an_invalid_mask_shorthand_is_dropped_and_raises_no_mask_diagnostic() {
    for declaration in [
        "mask: url(m.svg) bogus;",
        "mask: url(m.svg) border-box padding-box content-box;",
    ] {
        let out = render(&format!("{BASE} div {{ {declaration} }}"));
        assert!(
            mask_messages(&out).is_empty(),
            "`{declaration}` parses to nothing, so there is no ignored mask to report; got {:?}",
            mask_messages(&out),
        );
    }
}

/// The diagnostic is a `Warning`, so a default build still ships the PDF
/// and `--strict` is what refuses it. The CLI half of that contract lives
/// in `crates/otisk-cli/tests/cli.rs`; this pins the severity the CLI
/// keys off.
#[test]
fn the_diagnostic_is_a_warning_so_strict_can_fail_the_build() {
    assert_eq!(
        DiagCode::MaskDeclarationIgnored.default_severity(),
        otisk::Severity::Warning,
    );
    assert_eq!(DiagCode::MaskDeclarationIgnored.to_string(), "W0037");
    let out = render(&format!("{BASE} div {{ {REFERENCE} }}"));
    assert!(out
        .diagnostics
        .iter()
        .any(|d| d.code == DiagCode::MaskDeclarationIgnored
            && d.severity == otisk::Severity::Warning),);
}

/// The Czech bundle carries a real message, not the English placeholder.
#[test]
fn the_czech_bundle_reports_it_too() {
    let out = Engine::builder()
        .with_locale("cs")
        .build()
        .expect("engine builds")
        .render(&document(), &format!("{BASE} div {{ {REFERENCE} }}"))
        .expect("renders");
    let found = mask_messages(&out);
    assert_eq!(found.len(), 1, "one W0037 in Czech too; got {found:?}");
    assert!(
        found[0].contains("bez masky") && found[0].contains("mask-image"),
        "the Czech message must be Czech and still name the property; got {found:?}",
    );
}
