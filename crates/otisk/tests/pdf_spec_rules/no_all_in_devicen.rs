//! Rule #1 — `NoAllInDeviceN` (PDF 32000-1:2008 §8.6.6.5).
//!
//! Every COS array whose first element is `/DeviceN` MUST NOT carry
//! `/All` in its names array. `/All` is reserved for the `/Separation`
//! colour-space family (§8.6.6.4) where it means "apply the tint to
//! every colorant of the device"; in DeviceN it's not defined and
//! Acrobat 2025 hard-rejects it. This is the Issue 282 trigger:
//! pre-fix `obj:31 0 R` of `examples/brand-brochure/output.pdf` was
//! `["/DeviceN", ["/All"], "/DeviceCMYK", ...]` and every engine-side
//! gate (cargo, wasm_parity, visual_regression, pdftotext, pdfinfo,
//! qpdf --check, veraPDF PDF/A-4) accepted it.

use std::path::Path;

use super::{iter_objects, walk, SpecRule, Violation};

pub struct NoAllInDeviceN;

impl SpecRule for NoAllInDeviceN {
    fn name(&self) -> &'static str {
        "NoAllInDeviceN"
    }
    fn spec_clause(&self) -> &'static str {
        "PDF 32000-1:2008 §8.6.6.5"
    }
    fn check(&self, pdf_path: &Path, json: &serde_json::Value) -> Vec<Violation> {
        let mut violations = Vec::new();
        for (obj_id, root) in iter_objects(json) {
            for (path, v) in walk(root) {
                let Some(arr) = v.as_array() else { continue };
                if arr.first().and_then(|x| x.as_str()) != Some("/DeviceN") {
                    continue;
                }
                // Second element is the names array.
                let Some(names) = arr.get(1).and_then(|n| n.as_array()) else {
                    continue;
                };
                for (i, name) in names.iter().enumerate() {
                    if name.as_str() == Some("/All") {
                        violations.push(Violation {
                            rule: self.name(),
                            spec_clause: self.spec_clause(),
                            pdf: pdf_path.to_path_buf(),
                            object: if path.is_empty() {
                                obj_id.clone()
                            } else {
                                format!("{obj_id}{path}")
                            },
                            message: format!(
                                "DeviceN color space contains forbidden colorant name /All at \
                                 names[{i}]; use Separation /All instead",
                            ),
                        });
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

    /// Wrap a single COS object as the qpdf `objects` map would.
    #[allow(clippy::needless_pass_by_value)]
    fn wrap_object(value: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "qpdf": [
                { "maxobjectid": 31 },
                { "obj:31 0 R": { "value": value } }
            ]
        })
    }

    #[test]
    fn good_separation_all_passes() {
        // Post-Issue-282 brand-brochure object 31: correctly uses
        // Separation /All, not DeviceN /All.
        let json = wrap_object(serde_json::json!([
            "/Separation",
            "/All",
            "/DeviceCMYK",
            { "/FunctionType": 2, "/Domain": [0, 1], "/Range": [0, 1, 0, 1, 0, 1, 0, 1],
              "/C0": [0, 0, 0, 0], "/C1": [1, 1, 1, 1], "/N": 1 }
        ]));
        let v = NoAllInDeviceN.check(Path::new("synthetic.pdf"), &json);
        assert!(v.is_empty(), "Separation /All must NOT flag: {v:?}");
    }

    #[test]
    fn bad_devicen_all_flags() {
        // Pre-Issue-282 brand-brochure object 31: forbidden DeviceN /All.
        let json = wrap_object(serde_json::json!([
            "/DeviceN",
            ["/All"],
            "/DeviceCMYK",
            { "/FunctionType": 2, "/Domain": [0, 1], "/Range": [0, 1, 0, 1, 0, 1, 0, 1],
              "/C0": [0, 0, 0, 0], "/C1": [1, 1, 1, 1], "/N": 1 }
        ]));
        let v = NoAllInDeviceN.check(Path::new("synthetic.pdf"), &json);
        assert_eq!(v.len(), 1, "expected exactly one violation, got {v:?}");
        let only = &v[0];
        assert_eq!(only.rule, "NoAllInDeviceN");
        assert_eq!(only.spec_clause, "PDF 32000-1:2008 §8.6.6.5");
        assert_eq!(only.object, "obj:31 0 R");
        assert!(
            only.message.contains("/All"),
            "message must mention /All: {}",
            only.message
        );
        assert!(
            only.message.contains("Separation"),
            "message must suggest Separation: {}",
            only.message
        );
    }

    #[test]
    fn nested_devicen_all_is_flagged() {
        // A DeviceN /All array buried inside a /Resources/ColorSpace
        // dict must still be flagged — rules walk the whole sub-tree.
        let json = wrap_object(serde_json::json!({
            "/Type": "/Pattern",
            "/Resources": {
                "/ColorSpace": {
                    "/CS0": ["/DeviceN", ["/All", "/Black"], "/DeviceCMYK", { "/FunctionType": 2 }]
                }
            }
        }));
        let v = NoAllInDeviceN.check(Path::new("synthetic.pdf"), &json);
        assert_eq!(v.len(), 1, "nested DeviceN /All must flag: {v:?}");
        assert!(
            v[0].object.contains("Resources") && v[0].object.contains("ColorSpace"),
            "object path must locate the nested colour space, got {:?}",
            v[0].object,
        );
    }
}
