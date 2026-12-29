//! PDF 32000-1 spec-rule gate — shared trait + Violation type.
//!
//! See [`crate::pdf_spec_rules`] (the integration-test entry at
//! `crates/otisk/tests/pdf_spec_rules.rs`) for the runtime
//! orchestration; this module holds the data types every rule shares.
//!
//! Issue 283 — the gate closes the gap that let Issue 282 ship a
//! DeviceN `/All` colour space (forbidden by PDF 32000-1:2008
//! §8.6.6.5). veraPDF (PDF/A-4 profile), `qpdf --check`, `pdfinfo`,
//! and every engine-side gate accepted the malformed object; only
//! Acrobat 2025 (Issue 163, externally blocked) caught it. The gate
//! here is the local equivalent: a growable set of structural rules
//! over the qpdf-extracted COS object tree, each rule independent and
//! independently unit-tested.

use std::path::{Path, PathBuf};

/// Trait implemented by every rule in the gate. Each rule walks the
/// `qpdf --json` output for a single PDF and returns a list of
/// violations (zero, one, or many — a single PDF may have multiple
/// offending objects).
///
/// Rules are stateless and shareable across threads (`Send + Sync`)
/// so the harness can iterate over the static `RULES` slice for every
/// PDF in the corpus without per-call allocation.
pub trait SpecRule: Send + Sync {
    /// Stable identifier — surfaced in failure messages and used as
    /// the rule's filename under `pdf_spec_rules/`.
    fn name(&self) -> &'static str;
    /// PDF 32000-1 (or PDF/X-4) clause the rule enforces. Quoted
    /// verbatim in violation messages so a maintainer can jump
    /// straight to the spec.
    fn spec_clause(&self) -> &'static str;
    /// Inspect the qpdf JSON object tree for `pdf_path` and return
    /// every violation found. An empty vec means the rule passed.
    fn check(&self, pdf_path: &Path, json: &serde_json::Value) -> Vec<Violation>;
}

/// A single rule failure — one (rule × PDF × offending object) tuple.
#[derive(Debug, Clone)]
pub struct Violation {
    /// Rule that fired (matches `SpecRule::name()`).
    pub rule: &'static str,
    /// Spec clause the rule enforces (matches `SpecRule::spec_clause()`).
    pub spec_clause: &'static str,
    /// PDF the violation was found in.
    pub pdf: PathBuf,
    /// qpdf-style object identifier — e.g. `"obj:31 0 R"`. For
    /// violations inside an inlined dict (e.g. an OutputIntent dict
    /// nested inside a Catalog), the identifier carries a `/Path`
    /// suffix so the human reader can locate it.
    pub object: String,
    /// Human-readable violation description.
    pub message: String,
}

impl Violation {
    /// Render a single violation in the panic-friendly format the
    /// integration test uses to surface failures.
    pub fn render(&self) -> String {
        format!(
            "{rule} ({clause}) — {pdf}: {object}: {msg}",
            rule = self.rule,
            clause = self.spec_clause,
            pdf = self.pdf.display(),
            object = self.object,
            msg = self.message,
        )
    }
}

/// Return qpdf's COS object map: the `qpdf` top-level key is a
/// 2-element array whose second element is a `{ "obj:N G R": { value: ... } }`
/// dictionary. Returns `None` if the JSON shape doesn't match (qpdf
/// version drift) so individual rules can no-op rather than panic.
pub fn objects_map(
    json: &serde_json::Value,
) -> Option<&serde_json::Map<String, serde_json::Value>> {
    json.get("qpdf")?.as_array()?.get(1)?.as_object()
}

/// Walk every `(object_id, value)` pair in the qpdf objects map.
/// Each `value` is the raw COS object (the inner `value` field has
/// already been unwrapped).
pub fn iter_objects(
    json: &serde_json::Value,
) -> Box<dyn Iterator<Item = (&String, &serde_json::Value)> + '_> {
    match objects_map(json) {
        Some(map) => Box::new(
            map.iter()
                .filter_map(|(id, entry)| entry.get("value").map(|v| (id, v))),
        ),
        None => Box::new(std::iter::empty()),
    }
}

/// Depth-first walk of a COS value: yields every sub-value reached
/// from `root`. Each yielded value carries a JSON-Pointer-style path
/// suffix so a rule can quote where inside the parent object the
/// offending sub-value lives. The root itself is yielded with path `""`.
pub fn walk<'a>(
    root: &'a serde_json::Value,
) -> impl Iterator<Item = (String, &'a serde_json::Value)> {
    let mut stack: Vec<(String, &'a serde_json::Value)> = vec![(String::new(), root)];
    std::iter::from_fn(move || {
        let (path, v) = stack.pop()?;
        match v {
            serde_json::Value::Array(arr) => {
                // Push children in reverse so the iterator yields in order.
                for (i, c) in arr.iter().enumerate().rev() {
                    stack.push((format!("{path}/{i}"), c));
                }
            }
            serde_json::Value::Object(obj) => {
                for (k, c) in obj.iter() {
                    stack.push((format!("{path}/{k}"), c));
                }
            }
            _ => {}
        }
        Some((path, v))
    })
}

pub mod devicen_array_well_formed;
pub mod no_all_in_devicen;
pub mod output_intent_required_keys;
pub mod page_boxes_nested;
pub mod separation_array_well_formed;
