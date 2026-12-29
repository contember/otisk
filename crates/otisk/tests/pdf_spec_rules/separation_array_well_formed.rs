//! Rule #2 — `SeparationArrayWellFormed` (PDF 32000-1:2008 §8.6.6.4).
//!
//! A Separation colour space is an array of exactly four elements:
//! `[ /Separation, name, alternateSpace, tintTransform ]`. Any other
//! arity (3 elements, 5+ elements, missing tint transform, etc.) is
//! malformed.

use std::path::Path;

use super::{iter_objects, walk, SpecRule, Violation};

pub struct SeparationArrayWellFormed;

impl SpecRule for SeparationArrayWellFormed {
    fn name(&self) -> &'static str {
        "SeparationArrayWellFormed"
    }
    fn spec_clause(&self) -> &'static str {
        "PDF 32000-1:2008 §8.6.6.4"
    }
    fn check(&self, pdf_path: &Path, json: &serde_json::Value) -> Vec<Violation> {
        let mut violations = Vec::new();
        for (obj_id, root) in iter_objects(json) {
            for (path, v) in walk(root) {
                let Some(arr) = v.as_array() else { continue };
                if arr.first().and_then(|x| x.as_str()) != Some("/Separation") {
                    continue;
                }
                if arr.len() != 4 {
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
                            "Separation color space must have exactly 4 elements \
                             [/Separation, name, alternateSpace, tintTransform]; got {}",
                            arr.len()
                        ),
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
                { "maxobjectid": 7 },
                { "obj:7 0 R": { "value": value } }
            ]
        })
    }

    #[test]
    fn good_well_formed_separation_passes() {
        let json = wrap(serde_json::json!([
            "/Separation",
            "/All",
            "/DeviceCMYK",
            { "/FunctionType": 2, "/Domain": [0, 1] }
        ]));
        let v = SeparationArrayWellFormed.check(Path::new("synthetic.pdf"), &json);
        assert!(v.is_empty(), "well-formed Separation must not flag: {v:?}");
    }

    #[test]
    fn bad_too_short_separation_flags() {
        // 3 elements — missing tintTransform.
        let json = wrap(serde_json::json!(["/Separation", "/All", "/DeviceCMYK"]));
        let v = SeparationArrayWellFormed.check(Path::new("synthetic.pdf"), &json);
        assert_eq!(v.len(), 1, "got {v:?}");
        assert_eq!(v[0].object, "obj:7 0 R");
        assert!(v[0].message.contains("3"), "{}", v[0].message);
    }

    #[test]
    fn bad_too_long_separation_flags() {
        // 5 elements — extra trailing dict.
        let json = wrap(serde_json::json!([
            "/Separation",
            "/PANTONE 185 C",
            "/DeviceCMYK",
            { "/FunctionType": 2, "/Domain": [0, 1] },
            { "/some": "extra" }
        ]));
        let v = SeparationArrayWellFormed.check(Path::new("synthetic.pdf"), &json);
        assert_eq!(v.len(), 1, "got {v:?}");
        assert!(v[0].message.contains("5"), "{}", v[0].message);
    }
}
