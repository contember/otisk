//! GH #174. The layout report says how the engine set the elements a caller
//! names by `id`.
//!
//! [`crate::Engine::layout_report`] runs the same pipeline as a PDF render
//! up to the laid-out pages and stops there. For each requested id it
//! reports the facts of the layout: the element's boxes on each page, the
//! lines it set with their baselines, how far its content overflows its
//! content box, and whether something of it is clipped. It reports facts
//! only. Limits, tolerances, grids and what to do about a result stay with
//! the caller.
//!
//! The engine knows nothing about what an element means: ids are plain
//! HTML `id` attributes, and the report's tree is the nearest requested
//! ancestor ([`ElementLayout::parent`]), so a caller that names a group
//! and its items gets the group → item tree back.
//!
//! [`LayoutReport::to_json`] writes the versioned JSON form
//! (`schema: "otisk.layout/1"`). Within a major schema version fields are
//! only added; changing a field's meaning or removing one is a new major.

use crate::diag::Diagnostic;
pub use otisk_page::layout_probe::{BoxFragment, LayoutReason, LayoutRect, LineBox, Overflow};

/// Which elements a layout report measures.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct LayoutQuery {
    /// The `id`s to report on, in the order the report lists them.
    pub ids: Vec<String>,
}

impl LayoutQuery {
    /// The most ids one query may name. A query past it fails with
    /// [`crate::RenderError::LayoutReportTooLarge`] before anything is
    /// rendered.
    pub const MAX_IDS: usize = 512;

    /// The most lines one report may list, counted over all elements: an
    /// element lists every line inside it, so nested ids list the same
    /// lines again. A report past it fails with
    /// [`crate::RenderError::LayoutReportTooLarge`]; 200 000 lines is about
    /// 25 MB of JSON.
    pub const MAX_REPORTED_LINES: usize = 200_000;

    /// A query for these ids.
    #[must_use]
    pub fn ids<I, S>(ids: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            ids: ids.into_iter().map(Into::into).collect(),
        }
    }
}

/// How completely an element could be measured.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ElementStatus {
    /// Every field is measured.
    Complete,
    /// The element is measured, but some facts are missing or are layout
    /// boxes rather than painted ones; [`ElementLayout::reasons`] says
    /// which.
    Partial,
    /// The element is rendered, but the engine cannot measure it;
    /// [`ElementLayout::reasons`] says why.
    Unsupported,
    /// No element in the document has this id.
    NotFound,
    /// The element exists but is not rendered (`display: none` on it or
    /// an ancestor).
    NotRendered,
}

impl ElementStatus {
    /// The stable code the JSON report writes for this status.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Partial => "partial",
            Self::Unsupported => "unsupported",
            Self::NotFound => "not-found",
            Self::NotRendered => "not-rendered",
        }
    }
}

/// What the report says about one requested element.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ElementLayout {
    /// The requested id.
    pub id: String,
    /// How completely the element was measured.
    pub status: ElementStatus,
    /// Why the status is not [`ElementStatus::Complete`], when the engine
    /// knows. Empty for a complete, missing or hidden element.
    pub reasons: Vec<LayoutReason>,
    /// The id of the nearest ancestor that was also requested, or `None`.
    pub parent: Option<String>,
    /// The element's box on each page it spans, in page order.
    pub fragments: Vec<BoxFragment>,
    /// Every line set inside the element (its own text and its
    /// descendants'), in document order.
    pub lines: Vec<LineBox>,
    /// How far the content reaches past the content box; zero when it
    /// fits.
    pub overflow: Overflow,
    /// Some content is not visible: cut by `overflow: hidden` on the
    /// element or an ancestor, past the page edge, or past the end of the
    /// document.
    pub clipped: bool,
    /// The engine shortened the text. Always `false` today: otisk applies
    /// neither `text-overflow` nor `line-clamp`.
    pub truncated: bool,
}

impl ElementLayout {
    /// An element with nothing measured.
    pub(crate) fn unmeasured(
        id: String,
        status: ElementStatus,
        reasons: Vec<LayoutReason>,
    ) -> Self {
        Self {
            id,
            status,
            reasons,
            parent: None,
            fragments: Vec::new(),
            lines: Vec::new(),
            overflow: Overflow::default(),
            clipped: false,
            truncated: false,
        }
    }
}

/// One page of the laid-out document.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct ReportPage {
    /// Page (trim box) width in points.
    pub width: f32,
    /// Page (trim box) height in points.
    pub height: f32,
}

/// The layout report for one `(html, css)` pair and one [`LayoutQuery`].
///
/// Units are points. Coordinates are page coordinates: the origin is the
/// page's top-left corner and y grows down, as in CSS. Rectangles are the
/// untransformed layout boxes.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct LayoutReport {
    /// Every page of the document, in order. A fragment's or a line's
    /// `page` indexes into this list.
    pub pages: Vec<ReportPage>,
    /// One entry per requested id, in the query's order.
    pub elements: Vec<ElementLayout>,
    /// The non-fatal diagnostics the layout raised: the same codes a PDF
    /// render of the same input raises up to layout. Codes only the PDF
    /// writer or preflight raise are not here.
    pub diagnostics: Vec<Diagnostic>,
    /// A digest of the input, when the caller has one to pair the report
    /// with a PDF of the same input (the HTTP server sets it). The engine
    /// leaves it `None`; [`LayoutReport::to_json`] writes it when set.
    pub input_sha256: Option<String>,
}

impl LayoutReport {
    /// The schema the JSON form follows.
    pub const SCHEMA: &'static str = "otisk.layout/1";

    /// The major version of [`LayoutReport::SCHEMA`]: the number after the
    /// slash. A server advertises the majors it answers with this.
    pub const SCHEMA_MAJOR: u32 = 1;

    /// The entry for `id`, if it was requested.
    #[must_use]
    pub fn element(&self, id: &str) -> Option<&ElementLayout> {
        self.elements.iter().find(|e| e.id == id)
    }

    /// The report as JSON, in the `otisk.layout/1` schema.
    ///
    /// ```json
    /// {
    ///   "schema": "otisk.layout/1",
    ///   "engine": { "version": "3.1.0", "build": "…" },
    ///   "units": "pt",
    ///   "origin": "page-top-left",
    ///   "pages": [{ "width": 595.28, "height": 841.89 }],
    ///   "elements": [{
    ///     "id": "title", "status": "complete", "reasons": [], "parent": null,
    ///     "fragments": [{ "page": 0,
    ///       "borderBox": { "x": 56.69, "y": 56.69, "width": 481.89, "height": 28.8 },
    ///       "contentBox": { "x": 56.69, "y": 56.69, "width": 481.89, "height": 28.8 } }],
    ///     "lines": [{ "page": 0,
    ///       "box": { "x": 56.69, "y": 56.69, "width": 481.89, "height": 28.8 },
    ///       "baseline": 79.5 }],
    ///     "overflow": { "bottom": 0, "right": 0 },
    ///     "clipped": false, "truncated": false
    ///   }],
    ///   "diagnostics": [{ "code": "W0001", "severity": "warning", "message": "…" }]
    /// }
    /// ```
    ///
    /// `inputSha256` follows `origin` when [`LayoutReport::input_sha256`]
    /// is set. Numbers are rounded to 1/1000 pt. `page` is a 0-based index
    /// into `pages`.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(256 + self.elements.len() * 256);
        out.push_str("{\"schema\":");
        push_str(&mut out, Self::SCHEMA);
        out.push_str(",\"engine\":{\"version\":");
        push_str(&mut out, crate::ENGINE_VERSION);
        out.push_str(",\"build\":");
        push_str(&mut out, crate::ENGINE_BUILD);
        out.push_str("},\"units\":\"pt\",\"origin\":\"page-top-left\"");
        if let Some(sha) = &self.input_sha256 {
            out.push_str(",\"inputSha256\":");
            push_str(&mut out, sha);
        }
        out.push_str(",\"pages\":[");
        for (i, page) in self.pages.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"width\":");
            push_num(&mut out, page.width);
            out.push_str(",\"height\":");
            push_num(&mut out, page.height);
            out.push('}');
        }
        out.push_str("],\"elements\":[");
        for (i, e) in self.elements.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            push_element(&mut out, e);
        }
        out.push_str("],\"diagnostics\":[");
        for (i, d) in self.diagnostics.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"code\":");
            push_str(&mut out, &d.code.to_string());
            out.push_str(",\"severity\":");
            push_str(&mut out, d.severity.as_str());
            out.push_str(",\"message\":");
            push_str(&mut out, &d.message);
            out.push('}');
        }
        out.push_str("]}");
        out
    }
}

fn push_element(out: &mut String, e: &ElementLayout) {
    out.push_str("{\"id\":");
    push_str(out, &e.id);
    out.push_str(",\"status\":");
    push_str(out, e.status.code());
    out.push_str(",\"reasons\":[");
    for (i, r) in e.reasons.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_str(out, r.code());
    }
    out.push_str("],\"parent\":");
    match &e.parent {
        Some(p) => push_str(out, p),
        None => out.push_str("null"),
    }
    out.push_str(",\"fragments\":[");
    for (i, f) in e.fragments.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("{\"page\":");
        out.push_str(&f.page.to_string());
        out.push_str(",\"borderBox\":");
        push_rect(out, f.border_box);
        out.push_str(",\"contentBox\":");
        match f.content_box {
            Some(r) => push_rect(out, r),
            None => out.push_str("null"),
        }
        out.push('}');
    }
    out.push_str("],\"lines\":[");
    for (i, l) in e.lines.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("{\"page\":");
        out.push_str(&l.page.to_string());
        out.push_str(",\"box\":");
        push_rect(out, l.rect);
        out.push_str(",\"baseline\":");
        push_num(out, l.baseline);
        out.push('}');
    }
    out.push_str("],\"overflow\":{\"bottom\":");
    push_num(out, e.overflow.bottom);
    out.push_str(",\"right\":");
    push_num(out, e.overflow.right);
    out.push_str("},\"clipped\":");
    out.push_str(if e.clipped { "true" } else { "false" });
    out.push_str(",\"truncated\":");
    out.push_str(if e.truncated { "true" } else { "false" });
    out.push('}');
}

fn push_rect(out: &mut String, r: LayoutRect) {
    out.push_str("{\"x\":");
    push_num(out, r.x);
    out.push_str(",\"y\":");
    push_num(out, r.y);
    out.push_str(",\"width\":");
    push_num(out, r.width);
    out.push_str(",\"height\":");
    push_num(out, r.height);
    out.push('}');
}

/// A JSON number rounded to 1/1000 pt. Non-finite values (which a broken
/// layout can produce) become `null` rather than invalid JSON.
fn push_num(out: &mut String, v: f32) {
    if !v.is_finite() {
        out.push_str("null");
        return;
    }
    let rounded = (f64::from(v) * 1000.0).round() / 1000.0;
    // `-0` reads as noise in a report.
    let rounded = if rounded == 0.0 { 0.0 } else { rounded };
    out.push_str(&rounded.to_string());
}

/// RFC 8259 §7 string escape, with the surrounding quotes.
fn push_str(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}
