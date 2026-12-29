//! Rule #5 — `PageBoxesNested` (PDF 32000-1:2008 §14.11.2).
//!
//! For every `/Type /Page` dict, the declared page boxes must nest:
//! `MediaBox ⊇ BleedBox ⊇ TrimBox ⊇ ArtBox`. Coordinates are
//! `[llx lly urx ury]` rectangles; nesting means the inner rect lies
//! entirely inside the outer rect. Only boxes actually present in
//! the page dict are checked — the engine fills sensible defaults
//! for omitted boxes and PDF readers do the same.
//!
//! Issue 284 — CropBox is also covered: the spec explicitly says
//! "CropBox shall always be contained within the MediaBox", so the
//! rule adds a `MediaBox ⊇ CropBox` check. The spec is silent on
//! the CropBox / BleedBox / TrimBox / ArtBox relations (CropBox
//! defines the visible region; the trimmed page content may extend
//! past it per the author's choice), so the rule does NOT pair
//! CropBox against any of the other boxes.

use std::path::Path;

use super::{iter_objects, walk, SpecRule, Violation};

pub struct PageBoxesNested;

/// `[llx, lly, urx, ury]` in PDF user-space units. Returns `None`
/// when the value is not a well-formed 4-element numeric rectangle.
fn rect(v: &serde_json::Value) -> Option<(f64, f64, f64, f64)> {
    let arr = v.as_array()?;
    if arr.len() != 4 {
        return None;
    }
    let llx = arr[0].as_f64()?;
    let lly = arr[1].as_f64()?;
    let urx = arr[2].as_f64()?;
    let ury = arr[3].as_f64()?;
    Some((llx, lly, urx, ury))
}

/// `true` iff `inner` is fully contained within `outer`. Uses a
/// 1e-3 user-space epsilon to absorb fixed-point rounding from PDF's
/// 6-decimal serialisation — Issue 282-class spec violations are
/// orders of magnitude larger than this tolerance.
fn contains(outer: (f64, f64, f64, f64), inner: (f64, f64, f64, f64)) -> bool {
    const EPS: f64 = 1e-3;
    outer.0 - EPS <= inner.0
        && outer.1 - EPS <= inner.1
        && inner.2 <= outer.2 + EPS
        && inner.3 <= outer.3 + EPS
}

fn box_name(idx: usize) -> &'static str {
    match idx {
        0 => "/MediaBox",
        1 => "/BleedBox",
        2 => "/TrimBox",
        3 => "/ArtBox",
        _ => unreachable!(),
    }
}

impl SpecRule for PageBoxesNested {
    fn name(&self) -> &'static str {
        "PageBoxesNested"
    }
    fn spec_clause(&self) -> &'static str {
        "PDF 32000-1:2008 §14.11.2"
    }
    fn check(&self, pdf_path: &Path, json: &serde_json::Value) -> Vec<Violation> {
        let mut violations = Vec::new();
        for (obj_id, root) in iter_objects(json) {
            for (path, v) in walk(root) {
                let Some(obj) = v.as_object() else { continue };
                if obj.get("/Type").and_then(|t| t.as_str()) != Some("/Page") {
                    continue;
                }
                let location = if path.is_empty() {
                    obj_id.clone()
                } else {
                    format!("{obj_id}{path}")
                };
                // Walk the four boxes in MediaBox → ArtBox order. For
                // each pair of (outer, inner) actually declared, check
                // containment. Skip pairs where either side is missing
                // or malformed.
                let boxes: [Option<(f64, f64, f64, f64)>; 4] = [
                    obj.get("/MediaBox").and_then(rect),
                    obj.get("/BleedBox").and_then(rect),
                    obj.get("/TrimBox").and_then(rect),
                    obj.get("/ArtBox").and_then(rect),
                ];
                for i in 0..boxes.len() {
                    for j in (i + 1)..boxes.len() {
                        let (Some(outer), Some(inner)) = (boxes[i], boxes[j]) else {
                            continue;
                        };
                        if !contains(outer, inner) {
                            violations.push(Violation {
                                rule: self.name(),
                                spec_clause: self.spec_clause(),
                                pdf: pdf_path.to_path_buf(),
                                object: location.clone(),
                                message: format!(
                                    "{} {:?} does not contain {} {:?}",
                                    box_name(i),
                                    outer,
                                    box_name(j),
                                    inner,
                                ),
                            });
                        }
                    }
                }
                // Issue 284 — CropBox is checked against MediaBox
                // only (PDF 32000-1:2008 §14.11.2: "CropBox shall
                // always be contained within the MediaBox"). The spec
                // is silent on CropBox's relation to BleedBox /
                // TrimBox / ArtBox — CropBox defines the visible
                // region and trimmed page content may legally extend
                // past it — so no other pairs are checked.
                let crop_box = obj.get("/CropBox").and_then(rect);
                if let Some(crop) = crop_box {
                    if let Some(media) = boxes[0] {
                        if !contains(media, crop) {
                            violations.push(Violation {
                                rule: self.name(),
                                spec_clause: self.spec_clause(),
                                pdf: pdf_path.to_path_buf(),
                                object: location.clone(),
                                message: format!(
                                    "/MediaBox {media:?} does not contain /CropBox {crop:?}",
                                ),
                            });
                        }
                    }
                }
            }
        }
        violations
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::needless_pass_by_value)]
    fn wrap(value: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "qpdf": [
                { "maxobjectid": 3 },
                { "obj:3 0 R": { "value": value } }
            ]
        })
    }

    #[test]
    fn good_brand_brochure_page_passes() {
        // The post-Issue-282 brand-brochure page 1 boxes — known good.
        let json = wrap(serde_json::json!({
            "/Type": "/Page",
            "/MediaBox": [-8.503937, -8.503937, 603.77954, 850.3937],
            "/BleedBox": [-8.503937, -8.503937, 603.77954, 850.3937],
            "/TrimBox": [0, 0, 595.2756, 841.8898],
            "/ArtBox": [0, 0, 595.2756, 841.8898]
        }));
        let v = PageBoxesNested.check(Path::new("synthetic.pdf"), &json);
        assert!(v.is_empty(), "well-nested boxes must pass: {v:?}");
    }

    #[test]
    fn good_only_mediabox_passes() {
        // Only MediaBox declared — no other box to compare. Must pass.
        let json = wrap(serde_json::json!({
            "/Type": "/Page",
            "/MediaBox": [0, 0, 595, 842]
        }));
        let v = PageBoxesNested.check(Path::new("synthetic.pdf"), &json);
        assert!(v.is_empty(), "MediaBox-only page must pass: {v:?}");
    }

    #[test]
    fn bad_trimbox_outside_mediabox_flags() {
        // TrimBox sticks out beyond MediaBox by 50pt on the right.
        let json = wrap(serde_json::json!({
            "/Type": "/Page",
            "/MediaBox": [0, 0, 595, 842],
            "/TrimBox": [0, 0, 645, 842]
        }));
        let v = PageBoxesNested.check(Path::new("synthetic.pdf"), &json);
        assert!(!v.is_empty(), "TrimBox larger than MediaBox must flag");
        assert!(v[0].message.contains("/MediaBox"), "{}", v[0].message);
        assert!(v[0].message.contains("/TrimBox"), "{}", v[0].message);
    }

    #[test]
    fn bad_artbox_outside_bleedbox_flags() {
        // ArtBox extends beyond BleedBox.
        let json = wrap(serde_json::json!({
            "/Type": "/Page",
            "/MediaBox": [0, 0, 1000, 1000],
            "/BleedBox": [10, 10, 200, 200],
            "/ArtBox": [0, 0, 500, 500]
        }));
        let v = PageBoxesNested.check(Path::new("synthetic.pdf"), &json);
        // ArtBox vs MediaBox is fine; ArtBox vs BleedBox is NOT.
        // Could also flag ArtBox vs TrimBox if TrimBox were present.
        assert!(
            v.iter()
                .any(|x| x.message.contains("/BleedBox") && x.message.contains("/ArtBox")),
            "expected BleedBox/ArtBox violation, got {v:?}"
        );
    }

    /// Issue 284 — CropBox protruding past MediaBox on every side
    /// (the headline pre-Issue-284 engine bug shape: `@page {
    /// crop-box: 3mm }` emitted `/CropBox [-8.5 -8.5 603.8 850.4]`
    /// while MediaBox stayed at A4 `[0 0 595.3 841.9]`). The rule
    /// must flag this.
    #[test]
    fn bad_cropbox_outside_mediabox_flags() {
        let json = wrap(serde_json::json!({
            "/Type": "/Page",
            "/MediaBox": [0, 0, 100, 100],
            "/CropBox": [-10, -10, 110, 110]
        }));
        let v = PageBoxesNested.check(Path::new("synthetic.pdf"), &json);
        assert!(
            v.iter()
                .any(|x| x.message.contains("/MediaBox") && x.message.contains("/CropBox")),
            "expected MediaBox/CropBox violation, got {v:?}"
        );
    }

    /// Issue 284 — CropBox correctly inset inward from MediaBox
    /// (the post-Issue-284 emit shape). Must pass.
    #[test]
    fn good_cropbox_inside_mediabox_passes() {
        let json = wrap(serde_json::json!({
            "/Type": "/Page",
            "/MediaBox": [0, 0, 100, 100],
            "/CropBox": [5, 5, 95, 95]
        }));
        let v = PageBoxesNested.check(Path::new("synthetic.pdf"), &json);
        assert!(v.is_empty(), "well-nested CropBox must pass: {v:?}");
    }

    /// Issue 284 — CropBox smaller than TrimBox is spec-legal (the
    /// spec is silent on the CropBox/TrimBox relation), so the rule
    /// must NOT flag this configuration. Pinned so a future refactor
    /// that re-introduces the dropped `CropBox ⊇ TrimBox` arm trips
    /// this test.
    #[test]
    fn good_cropbox_smaller_than_trimbox_passes() {
        let json = wrap(serde_json::json!({
            "/Type": "/Page",
            "/MediaBox": [0, 0, 100, 100],
            "/CropBox": [10, 10, 90, 90],
            "/TrimBox": [5, 5, 95, 95]
        }));
        let v = PageBoxesNested.check(Path::new("synthetic.pdf"), &json);
        assert!(
            v.iter().all(|x| !x.message.contains("/CropBox")),
            "CropBox smaller than TrimBox must not flag; got {v:?}"
        );
    }
}
