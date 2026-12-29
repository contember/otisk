//! Rule #4 — `OutputIntentRequiredKeys`
//! (PDF 32000-1:2008 §11.6 + PDF/X-4 §6.6).
//!
//! Every `/Type /OutputIntent` dict MUST carry `/S` and
//! `/OutputConditionIdentifier`. When `/S` is `/GTS_PDFX` (the PDF/X-4
//! subtype the engine emits for the brand-brochure colour-managed
//! deliverable), the dict MUST also carry `/DestOutputProfile` —
//! without it the PDF/X-4 output intent is incomplete and the
//! consumer has no ICC profile to reference for proofing.
//!
//! The OutputIntent dict can live inline inside the document catalog
//! (most common — qpdf emits it as a nested array under the catalog
//! object) OR as its own indirect object. Walking the qpdf object
//! tree handles both shapes.

use std::path::Path;

use super::{iter_objects, walk, SpecRule, Violation};

pub struct OutputIntentRequiredKeys;

impl SpecRule for OutputIntentRequiredKeys {
    fn name(&self) -> &'static str {
        "OutputIntentRequiredKeys"
    }
    fn spec_clause(&self) -> &'static str {
        "PDF 32000-1:2008 §11.6 + PDF/X-4 §6.6"
    }
    fn check(&self, pdf_path: &Path, json: &serde_json::Value) -> Vec<Violation> {
        let mut violations = Vec::new();
        for (obj_id, root) in iter_objects(json) {
            for (path, v) in walk(root) {
                let Some(obj) = v.as_object() else { continue };
                // Only OutputIntent dicts.
                if obj.get("/Type").and_then(|t| t.as_str()) != Some("/OutputIntent") {
                    continue;
                }
                let location = if path.is_empty() {
                    obj_id.clone()
                } else {
                    format!("{obj_id}{path}")
                };
                let mut missing: Vec<&str> = Vec::new();
                if obj.get("/S").is_none() {
                    missing.push("/S");
                }
                if obj.get("/OutputConditionIdentifier").is_none() {
                    missing.push("/OutputConditionIdentifier");
                }
                // PDF/X-4 specific: /GTS_PDFX requires /DestOutputProfile.
                let is_pdfx = obj.get("/S").and_then(|s| s.as_str()) == Some("/GTS_PDFX");
                if is_pdfx && obj.get("/DestOutputProfile").is_none() {
                    missing.push("/DestOutputProfile");
                }
                if !missing.is_empty() {
                    violations.push(Violation {
                        rule: self.name(),
                        spec_clause: self.spec_clause(),
                        pdf: pdf_path.to_path_buf(),
                        object: location,
                        message: format!(
                            "OutputIntent dict missing required key(s): {}{}",
                            missing.join(", "),
                            if is_pdfx {
                                " (PDF/X-4 / /GTS_PDFX)"
                            } else {
                                ""
                            }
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
                { "maxobjectid": 1 },
                { "obj:1 0 R": { "value": value } }
            ]
        })
    }

    #[test]
    fn good_pdfx4_output_intent_passes() {
        // The post-Issue-107 brand-brochure /OutputIntent dict.
        let json = wrap(serde_json::json!({
            "/Type": "/Catalog",
            "/OutputIntents": [{
                "/Type": "/OutputIntent",
                "/S": "/GTS_PDFX",
                "/OutputConditionIdentifier": "u:FOGRA39",
                "/DestOutputProfile": "9 0 R",
                "/Info": "u:Coated FOGRA39",
                "/RegistryName": "u:http://www.color.org"
            }]
        }));
        let v = OutputIntentRequiredKeys.check(Path::new("synthetic.pdf"), &json);
        assert!(v.is_empty(), "good /GTS_PDFX must not flag: {v:?}");
    }

    #[test]
    fn bad_missing_dest_output_profile_flags() {
        // PDF/X-4 /GTS_PDFX without /DestOutputProfile.
        let json = wrap(serde_json::json!({
            "/Type": "/Catalog",
            "/OutputIntents": [{
                "/Type": "/OutputIntent",
                "/S": "/GTS_PDFX",
                "/OutputConditionIdentifier": "u:FOGRA39"
            }]
        }));
        let v = OutputIntentRequiredKeys.check(Path::new("synthetic.pdf"), &json);
        assert_eq!(v.len(), 1, "{v:?}");
        assert!(
            v[0].message.contains("/DestOutputProfile"),
            "{}",
            v[0].message
        );
    }

    #[test]
    fn bad_missing_subtype_and_identifier_flags() {
        let json = wrap(serde_json::json!({
            "/Type": "/OutputIntent"
        }));
        let v = OutputIntentRequiredKeys.check(Path::new("synthetic.pdf"), &json);
        assert_eq!(v.len(), 1, "{v:?}");
        assert!(v[0].message.contains("/S"), "{}", v[0].message);
        assert!(
            v[0].message.contains("/OutputConditionIdentifier"),
            "{}",
            v[0].message
        );
    }

    #[test]
    fn good_non_pdfx_output_intent_does_not_require_profile() {
        // /GTS_PDFA1 doesn't trigger the /DestOutputProfile branch here
        // (PDF/A has its own rule we'd add separately). We only enforce
        // /S + /OutputConditionIdentifier for non-PDF/X subtypes.
        let json = wrap(serde_json::json!({
            "/Type": "/Catalog",
            "/OutputIntents": [{
                "/Type": "/OutputIntent",
                "/S": "/GTS_PDFA1",
                "/OutputConditionIdentifier": "u:sRGB"
            }]
        }));
        let v = OutputIntentRequiredKeys.check(Path::new("synthetic.pdf"), &json);
        assert!(
            v.is_empty(),
            "non-PDF/X intent must not require profile: {v:?}"
        );
    }
}
