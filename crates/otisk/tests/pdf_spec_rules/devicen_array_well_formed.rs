//! Rule #3 — `DeviceNArrayWellFormed` (PDF 32000-1:2008 §8.6.6.5).
//!
//! A DeviceN colour space is an array of 4 or 5 elements:
//! `[ /DeviceN, namesArray, alternateSpace, tintTransform ]` with an
//! optional 5th `attributes` dict. Anything else is malformed.

use std::path::Path;

use super::{iter_objects, walk, SpecRule, Violation};

pub struct DeviceNArrayWellFormed;

impl SpecRule for DeviceNArrayWellFormed {
    fn name(&self) -> &'static str {
        "DeviceNArrayWellFormed"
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
                if arr.len() < 4 || arr.len() > 5 {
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
                            "DeviceN color space must have 4 or 5 elements \
                             [/DeviceN, namesArray, alternateSpace, tintTransform, attrs?]; got {}",
                            arr.len()
                        ),
                    });
                    continue;
                }
                // namesArray must actually be an array (PDF spec; qpdf
                // would normally surface this too but the check is cheap).
                if arr.get(1).map(|n| !n.is_array()).unwrap_or(true) {
                    violations.push(Violation {
                        rule: self.name(),
                        spec_clause: self.spec_clause(),
                        pdf: pdf_path.to_path_buf(),
                        object: if path.is_empty() {
                            obj_id.clone()
                        } else {
                            format!("{obj_id}{path}")
                        },
                        message: "DeviceN names (element 1) must be an array".to_string(),
                    });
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
                { "maxobjectid": 13 },
                { "obj:13 0 R": { "value": value } }
            ]
        })
    }

    #[test]
    fn good_four_element_devicen_passes() {
        let json = wrap(serde_json::json!([
            "/DeviceN",
            ["/Cyan", "/Magenta"],
            "/DeviceCMYK",
            { "/FunctionType": 2 }
        ]));
        let v = DeviceNArrayWellFormed.check(Path::new("synthetic.pdf"), &json);
        assert!(v.is_empty(), "4-element DeviceN must not flag: {v:?}");
    }

    #[test]
    fn good_five_element_devicen_with_attrs_passes() {
        let json = wrap(serde_json::json!([
            "/DeviceN",
            ["/Cyan", "/Magenta"],
            "/DeviceCMYK",
            { "/FunctionType": 2 },
            { "/Subtype": "/NChannel", "/Process": {} }
        ]));
        let v = DeviceNArrayWellFormed.check(Path::new("synthetic.pdf"), &json);
        assert!(v.is_empty(), "5-element DeviceN must not flag: {v:?}");
    }

    #[test]
    fn bad_three_element_devicen_flags() {
        let json = wrap(serde_json::json!(["/DeviceN", ["/Cyan"], "/DeviceCMYK"]));
        let v = DeviceNArrayWellFormed.check(Path::new("synthetic.pdf"), &json);
        assert_eq!(v.len(), 1, "{v:?}");
        assert!(v[0].message.contains("3"), "{}", v[0].message);
    }

    #[test]
    fn bad_devicen_with_scalar_names_flags() {
        // names (element 1) is a string, not an array.
        let json = wrap(serde_json::json!([
            "/DeviceN",
            "/Cyan",
            "/DeviceCMYK",
            { "/FunctionType": 2 }
        ]));
        let v = DeviceNArrayWellFormed.check(Path::new("synthetic.pdf"), &json);
        assert_eq!(v.len(), 1, "{v:?}");
        assert!(v[0].message.contains("names"), "{}", v[0].message);
    }
}
