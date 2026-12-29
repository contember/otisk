//! What placing this page does to the output's ISO conformance.
//!
//! This is the load-bearing half of the feature. A placed PDF page carries
//! its producer's fonts, colour spaces and transparency into a file that
//! claims PDF/X-4 or PDF/A-2b, and **the engine's own self-preflight cannot
//! see any of it**: `otisk_pdf::pdf::preflight` is a flat byte-grep over
//! the serialised output that never decompresses a stream and never
//! recurses into an XObject's resources (see its module docs, "we
//! deliberately do NOT re-parse the PDF"). A non-embedded font inside a
//! placed logo would sail through the engine and fail at the RIP.
//!
//! So the gate has to be here, on the read side, where the object graph is
//! already in hand and the content stream is already decoded.
//!
//! The audit is **descriptive**; the policy that turns it into a refusal or
//! a warning lives at the call site, because two of the findings only mean
//! something relative to the declared output intent.

use std::collections::{BTreeMap, BTreeSet};

use crate::doc::Doc;
use crate::lexer::{is_regular, is_ws, parse_object, skip_ws};
use crate::object::{Dict, ObjId, Object};

/// An unmanaged device colour space the placed page paints in.
///
/// ICCBased, `/Separation`, `/DeviceN`, `/Indexed` and `/Lab` are absent by
/// design: they are colour-managed (or reduce to a managed alternate) and
/// ISO 15930-7 §6.2.4 permits them under any output intent. Only the three
/// device spaces are conditional on which intent the file declares.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum DeviceSpace {
    /// `g` / `G` / `/DeviceGray`.
    Gray,
    /// `rg` / `RG` / `/DeviceRGB` / `/CalRGB`.
    Rgb,
    /// `k` / `K` / `/DeviceCMYK`.
    Cmyk,
}

impl DeviceSpace {
    /// The PDF name for this space.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            DeviceSpace::Gray => "DeviceGray",
            DeviceSpace::Rgb => "DeviceRGB",
            DeviceSpace::Cmyk => "DeviceCMYK",
        }
    }
}

/// One thing the audit noticed, in a form a diagnostic can quote.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum AuditFinding {
    /// A font in the placed page's resource graph has no embedded font
    /// program. **This is the hard one**: ISO 15930-7 §6.2.11 and ISO
    /// 19005-2 §6.3.5 both require every font to be embedded, and neither
    /// the engine's preflight nor its emitter can retrofit one.
    FontNotEmbedded {
        /// The font's `/BaseFont`, or `<unnamed>`.
        base_font: String,
        /// The font's `/Subtype`.
        subtype: String,
    },
    /// The page paints in an unmanaged device space.
    DeviceColor(DeviceSpace),
    /// The page uses transparency (a group, a non-`Normal` blend mode, a
    /// constant alpha below 1, or a soft mask). Legal under PDF/X-4, and
    /// under PDF/A-2b; illegal under PDF/X-1a, which this engine does not
    /// emit.
    Transparency(&'static str),
    /// The page carries a `/Group` whose `/CS` is missing. The engine's own
    /// invariant (and the 433-B validation profile's `containsGroupCS`
    /// rule) is that every transparency group names its blending space.
    GroupWithoutColorSpace,
    /// The page carries an inline image (`BI … ID … EI`).
    InlineImage,
}

/// The audit result for one placed page.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Audit {
    /// Every finding, deduplicated and in a stable order.
    pub findings: BTreeSet<AuditFinding>,
    /// Whether any font in the resource graph lacks an embedded program.
    pub has_unembedded_font: bool,
    /// The unmanaged device spaces the page paints in.
    pub device_spaces: BTreeSet<DeviceSpace>,
    /// Whether the page uses transparency.
    pub uses_transparency: bool,
    /// Whether the page uses optional content (OCG layers).
    ///
    /// Placing optional content correctly means merging the source's
    /// `/OCProperties` default configuration into the output catalog, and
    /// ISO 15930-7 §6.4 constrains what that configuration may say. Until
    /// that is built, an OCG source is refused rather than placed with its
    /// visibility silently decided by the viewer.
    pub uses_optional_content: bool,
}

impl Audit {
    /// Human-readable summary for a diagnostic, or `None` when the page is
    /// unconditionally clean.
    #[must_use]
    pub fn summary(&self) -> Option<String> {
        if self.findings.is_empty() {
            return None;
        }
        let mut parts: Vec<String> = Vec::new();
        for f in &self.findings {
            parts.push(match f {
                AuditFinding::FontNotEmbedded { base_font, subtype } => {
                    format!("font {base_font} ({subtype}) is not embedded")
                }
                AuditFinding::DeviceColor(s) => s.as_str().to_string(),
                AuditFinding::Transparency(what) => format!("transparency ({what})"),
                AuditFinding::GroupWithoutColorSpace => "group without /CS".to_string(),
                AuditFinding::InlineImage => "inline image".to_string(),
            });
        }
        Some(parts.join(", "))
    }
}

/// Audit a placed page.
///
/// `objects` is the transitively reachable resource graph; `content` is the
/// **decoded** content stream.
#[must_use]
pub fn audit_page(
    doc: &Doc,
    resources: &Dict,
    group: Option<&Dict>,
    content: &[u8],
    objects: &BTreeMap<ObjId, Object>,
) -> Audit {
    let mut a = Audit::default();

    // --- optional content -------------------------------------------------
    for obj in objects.values() {
        if let Some(d) = obj.as_dict() {
            let ty = d.get(b"Type".as_slice()).and_then(Object::as_name);
            if ty == Some(b"OCG") || ty == Some(b"OCMD") {
                a.uses_optional_content = true;
            }
            if d.contains_key(b"OC".as_slice()) {
                a.uses_optional_content = true;
            }
        }
    }

    // --- transparency -----------------------------------------------------
    if let Some(g) = group {
        if g.get(b"S".as_slice()).and_then(Object::as_name) == Some(b"Transparency") {
            a.uses_transparency = true;
            a.findings.insert(AuditFinding::Transparency("page group"));
            if !g.contains_key(b"CS".as_slice()) {
                a.findings.insert(AuditFinding::GroupWithoutColorSpace);
            }
        }
    }
    for obj in objects.values() {
        let Some(d) = obj.as_dict() else { continue };
        if d.get(b"Type".as_slice()).and_then(Object::as_name) == Some(b"ExtGState") {
            if let Some(bm) = d.get(b"BM".as_slice()) {
                let names: Vec<&[u8]> = match doc.resolve(bm) {
                    Object::Name(n) => vec![n.as_slice()],
                    Object::Array(arr) => arr.iter().filter_map(Object::as_name).collect(),
                    _ => Vec::new(),
                };
                if names.iter().any(|n| *n != b"Normal" && *n != b"Compatible") {
                    a.uses_transparency = true;
                    a.findings.insert(AuditFinding::Transparency("blend mode"));
                }
            }
            for key in [b"ca".as_slice(), b"CA".as_slice()] {
                if let Some(v) = d.get(key).and_then(Object::as_f64) {
                    if v < 1.0 {
                        a.uses_transparency = true;
                        a.findings
                            .insert(AuditFinding::Transparency("constant alpha"));
                    }
                }
            }
            if let Some(sm) = d.get(b"SMask".as_slice()) {
                let is_none = matches!(doc.resolve(sm), Object::Name(n) if n == b"None");
                if !is_none && !doc.resolve(sm).is_null() {
                    a.uses_transparency = true;
                    a.findings.insert(AuditFinding::Transparency("soft mask"));
                }
            }
        }
        // A nested form's own transparency group.
        if let Some(g) = d.get(b"Group".as_slice()) {
            if let Some(gd) = doc.resolve(g).as_dict() {
                if gd.get(b"S".as_slice()).and_then(Object::as_name) == Some(b"Transparency") {
                    a.uses_transparency = true;
                    a.findings.insert(AuditFinding::Transparency("form group"));
                    if !gd.contains_key(b"CS".as_slice()) {
                        a.findings.insert(AuditFinding::GroupWithoutColorSpace);
                    }
                }
            }
        }
        if d.get(b"Subtype".as_slice()).and_then(Object::as_name) == Some(b"Image")
            && d.get(b"SMask".as_slice())
                .is_some_and(|s| !doc.resolve(s).is_null())
        {
            a.uses_transparency = true;
            a.findings.insert(AuditFinding::Transparency("image SMask"));
        }
    }

    // --- fonts ------------------------------------------------------------
    for obj in objects.values() {
        let Some(d) = obj.as_dict() else { continue };
        if d.get(b"Type".as_slice()).and_then(Object::as_name) != Some(b"Font") {
            continue;
        }
        if let Some(finding) = audit_font(doc, d) {
            a.has_unembedded_font = true;
            a.findings.insert(finding);
        }
    }

    // --- colour -----------------------------------------------------------
    for space in named_color_spaces(doc, resources, objects) {
        a.device_spaces.insert(space);
    }
    let scan = scan_content(content);
    for space in scan.spaces {
        a.device_spaces.insert(space);
    }
    if scan.inline_image {
        a.findings.insert(AuditFinding::InlineImage);
    }
    for s in &a.device_spaces {
        a.findings.insert(AuditFinding::DeviceColor(*s));
    }

    a
}

/// `Some(finding)` when this font dictionary has no embedded font program.
fn audit_font(doc: &Doc, font: &Dict) -> Option<AuditFinding> {
    let subtype = font
        .get(b"Subtype".as_slice())
        .and_then(Object::as_name)
        .map_or_else(
            || "?".to_string(),
            |n| String::from_utf8_lossy(n).into_owned(),
        );

    // A Type 3 font's glyphs ARE content streams (`/CharProcs`); there is
    // no font program to embed and both ISO 15930-7 and ISO 19005-2 accept
    // one. Nothing to report.
    if subtype == "Type3" {
        return None;
    }

    let base_font = font
        .get(b"BaseFont".as_slice())
        .and_then(Object::as_name)
        .map_or_else(
            || "<unnamed>".to_string(),
            |n| String::from_utf8_lossy(n).into_owned(),
        );

    // A Type0 font's program hangs off its descendant CIDFont.
    let descriptor_owner: Dict = if subtype == "Type0" {
        let Some(desc) = doc
            .get(font, b"DescendantFonts")
            .and_then(Object::as_array)
            .and_then(<[Object]>::first)
            .map(|o| doc.resolve(o))
            .and_then(Object::as_dict)
        else {
            return Some(AuditFinding::FontNotEmbedded { base_font, subtype });
        };
        desc.clone()
    } else {
        font.clone()
    };

    let Some(fd) = doc
        .get(&descriptor_owner, b"FontDescriptor")
        .and_then(Object::as_dict)
    else {
        return Some(AuditFinding::FontNotEmbedded { base_font, subtype });
    };

    let embedded = [b"FontFile".as_slice(), b"FontFile2", b"FontFile3"]
        .iter()
        .any(|k| fd.get(*k).is_some_and(|v| !doc.resolve(v).is_null()));

    if embedded {
        None
    } else {
        Some(AuditFinding::FontNotEmbedded { base_font, subtype })
    }
}

/// The unmanaged device spaces named in the resource graph's `/ColorSpace`
/// dictionaries and image XObjects.
fn named_color_spaces(
    doc: &Doc,
    resources: &Dict,
    objects: &BTreeMap<ObjId, Object>,
) -> BTreeSet<DeviceSpace> {
    let mut out = BTreeSet::new();
    let mut visit = |cs: &Object| classify_color_space(doc, cs, 0, &mut out);

    if let Some(Object::Dict(csd)) = resources
        .get(b"ColorSpace".as_slice())
        .map(|o| doc.resolve(o))
    {
        for v in csd.values() {
            visit(v);
        }
    }
    for obj in objects.values() {
        let Some(d) = obj.as_dict() else { continue };
        if d.get(b"Subtype".as_slice()).and_then(Object::as_name) == Some(b"Image") {
            if let Some(cs) = d.get(b"ColorSpace".as_slice()) {
                visit(cs);
            }
        }
        // A nested form's own /Resources /ColorSpace.
        if let Some(Object::Dict(res)) = d.get(b"Resources".as_slice()).map(|o| doc.resolve(o)) {
            if let Some(Object::Dict(csd)) =
                res.get(b"ColorSpace".as_slice()).map(|o| doc.resolve(o))
            {
                for v in csd.values() {
                    visit(v);
                }
            }
        }
    }
    out
}

/// Reduce a colour-space object to the unmanaged device spaces it exposes.
fn classify_color_space(doc: &Doc, cs: &Object, depth: u32, out: &mut BTreeSet<DeviceSpace>) {
    if depth > 8 {
        return;
    }
    match doc.resolve(cs) {
        Object::Name(n) => match n.as_slice() {
            b"DeviceGray" | b"G" | b"CalGray" => {
                out.insert(DeviceSpace::Gray);
            }
            b"DeviceRGB" | b"RGB" | b"CalRGB" => {
                out.insert(DeviceSpace::Rgb);
            }
            b"DeviceCMYK" | b"CMYK" => {
                out.insert(DeviceSpace::Cmyk);
            }
            _ => {}
        },
        Object::Array(arr) => {
            let Some(family) = arr.first().and_then(Object::as_name) else {
                return;
            };
            match family {
                // ICCBased and Lab are managed; nothing to report.
                b"ICCBased" | b"Lab" => {}
                // CalRGB / CalGray carry a white point but no profile;
                // ISO 15930-7 treats them as device spaces.
                b"CalRGB" => {
                    out.insert(DeviceSpace::Rgb);
                }
                b"CalGray" => {
                    out.insert(DeviceSpace::Gray);
                }
                // The alternate space is what actually gets painted when
                // the ink is not available, so it is the one that matters.
                b"Separation" => {
                    if let Some(alt) = arr.get(2) {
                        classify_color_space(doc, alt, depth + 1, out);
                    }
                }
                b"DeviceN" => {
                    if let Some(alt) = arr.get(2) {
                        classify_color_space(doc, alt, depth + 1, out);
                    }
                }
                b"Indexed" | b"I" => {
                    if let Some(base) = arr.get(1) {
                        classify_color_space(doc, base, depth + 1, out);
                    }
                }
                b"Pattern" => {
                    if let Some(under) = arr.get(1) {
                        classify_color_space(doc, under, depth + 1, out);
                    }
                }
                other => {
                    classify_color_space(doc, &Object::Name(other.to_vec()), depth + 1, out);
                }
            }
        }
        _ => {}
    }
}

/// What a content-stream scan found.
struct ContentScan {
    spaces: BTreeSet<DeviceSpace>,
    inline_image: bool,
}

/// Walk a decoded content stream for colour operators and inline images.
///
/// This is a token scan, not an interpreter: it does not track graphics
/// state, so `cs`/`CS` operands are read as names and `sc`/`scn` are
/// ignored (the space they select was already seen at the `cs`). That is
/// the right trade for an audit — over-reporting a space the page selected
/// but never painted with is safe; missing one is not, and a selected space
/// that is never used still appears in `/Resources`, which
/// [`named_color_spaces`] covers.
fn scan_content(content: &[u8]) -> ContentScan {
    let mut spaces = BTreeSet::new();
    let mut inline_image = false;
    let mut pos = 0usize;

    while pos < content.len() {
        skip_ws(content, &mut pos);
        if pos >= content.len() {
            break;
        }
        let before = pos;
        if let Some(obj) = parse_object(content, &mut pos, 0) {
            if pos > before {
                // Remember the most recent name operand so `cs` / `CS` can
                // read it back.
                if let Object::Name(n) = obj {
                    // Look ahead for the operator that consumes it.
                    let mut probe = pos;
                    skip_ws(content, &mut probe);
                    let start = probe;
                    while probe < content.len() && is_regular(content[probe]) && probe - start < 8 {
                        probe += 1;
                    }
                    let op = &content[start..probe];
                    if op == b"cs" || op == b"CS" {
                        match n.as_slice() {
                            b"DeviceGray" | b"G" => {
                                spaces.insert(DeviceSpace::Gray);
                            }
                            b"DeviceRGB" | b"RGB" => {
                                spaces.insert(DeviceSpace::Rgb);
                            }
                            b"DeviceCMYK" | b"CMYK" => {
                                spaces.insert(DeviceSpace::Cmyk);
                            }
                            _ => {}
                        }
                    }
                }
                continue;
            }
        }
        // Not an object — read an operator token.
        let start = pos;
        while pos < content.len() && is_regular(content[pos]) {
            pos += 1;
        }
        if pos == start {
            // Neither an object nor an operator: a stray delimiter. Step
            // over it so the scan always makes progress.
            pos += 1;
            continue;
        }
        match &content[start..pos] {
            b"g" | b"G" => {
                spaces.insert(DeviceSpace::Gray);
            }
            b"rg" | b"RG" => {
                spaces.insert(DeviceSpace::Rgb);
            }
            b"k" | b"K" => {
                spaces.insert(DeviceSpace::Cmyk);
            }
            b"BI" => {
                inline_image = true;
                // Skip to `EI`; the binary payload between `ID` and `EI`
                // is not COS syntax and would desynchronise the scan.
                pos = skip_inline_image(content, pos).unwrap_or(content.len());
            }
            _ => {}
        }
    }

    ContentScan {
        spaces,
        inline_image,
    }
}

/// Skip an inline image, returning the offset just past its `EI`.
fn skip_inline_image(content: &[u8], from: usize) -> Option<usize> {
    let mut p = from;
    while p + 1 < content.len() {
        if content[p] == b'E' && content[p + 1] == b'I' {
            let pre_ok = p == 0 || is_ws(content[p - 1]);
            let post_ok = p + 2 >= content.len() || !is_regular(content[p + 2]);
            if pre_ok && post_ok {
                return Some(p + 2);
            }
        }
        p += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PdfSource;

    fn place(bytes: &[u8]) -> crate::PlacedPage {
        PdfSource::parse(bytes)
            .expect("parse")
            .place(0)
            .expect("place")
    }

    fn wrap(page_extra: &str, res: &str, contents: &str, extra_objs: &str) -> Vec<u8> {
        format!(
            "%PDF-1.5\n\
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n\
3 0 obj << /Type /Page /Parent 2 0 R /Contents 4 0 R /MediaBox [0 0 10 10] \
/Resources {res} {page_extra} >> endobj\n\
4 0 obj << /Length {len} >> stream\n{contents}\nendstream endobj\n\
{extra_objs}\
trailer << /Root 1 0 R >>\n%%EOF\n",
            len = contents.len()
        )
        .into_bytes()
    }

    #[test]
    fn cmyk_only_page_reports_only_cmyk() {
        let p = place(&wrap("", "<< >>", "0 0 0 0 k 1 1 1 1 K", ""));
        assert_eq!(
            p.audit.device_spaces.iter().copied().collect::<Vec<_>>(),
            vec![DeviceSpace::Cmyk]
        );
        assert!(!p.audit.has_unembedded_font);
        assert!(!p.audit.uses_transparency);
    }

    #[test]
    fn rgb_operators_are_seen() {
        let p = place(&wrap("", "<< >>", "1 0 0 rg 0 0 1 RG", ""));
        assert!(p.audit.device_spaces.contains(&DeviceSpace::Rgb));
    }

    #[test]
    fn a_named_color_space_resource_is_seen_even_if_the_content_never_paints() {
        let p = place(&wrap(
            "",
            "<< /ColorSpace << /CS0 [/Indexed /DeviceRGB 1 <FFFFFF000000>] >> >>",
            "q Q",
            "",
        ));
        assert!(p.audit.device_spaces.contains(&DeviceSpace::Rgb));
    }

    #[test]
    fn an_icc_based_space_is_managed_and_not_reported() {
        let p = place(&wrap(
            "",
            "<< /ColorSpace << /CS0 [/ICCBased 9 0 R] >> >>",
            "q Q",
            "9 0 obj << /N 3 /Length 1 >> stream\nx\nendstream endobj\n",
        ));
        assert!(p.audit.device_spaces.is_empty());
    }

    #[test]
    fn a_separations_alternate_space_is_what_counts() {
        let p = place(&wrap(
            "",
            "<< /ColorSpace << /S0 [/Separation /PANTONE /DeviceCMYK 9 0 R] >> >>",
            "q Q",
            "9 0 obj << /FunctionType 2 /Domain [0 1] /C0 [0 0 0 0] /C1 [0 1 1 0] /N 1 >> endobj\n",
        ));
        assert_eq!(
            p.audit.device_spaces.iter().copied().collect::<Vec<_>>(),
            vec![DeviceSpace::Cmyk]
        );
    }

    #[test]
    fn a_non_embedded_font_is_caught() {
        let p = place(&wrap(
            "",
            "<< /Font << /F1 9 0 R >> >>",
            "BT /F1 12 Tf (hi) Tj ET",
            "9 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> endobj\n",
        ));
        assert!(p.audit.has_unembedded_font);
        assert!(p.audit.summary().expect("summary").contains("Helvetica"));
    }

    #[test]
    fn an_embedded_font_is_not_flagged() {
        let p = place(&wrap(
            "",
            "<< /Font << /F1 9 0 R >> >>",
            "BT /F1 12 Tf (hi) Tj ET",
            "9 0 obj << /Type /Font /Subtype /TrueType /BaseFont /ABCDEF+Foo /FontDescriptor 10 0 R >> endobj\n\
10 0 obj << /Type /FontDescriptor /FontName /ABCDEF+Foo /FontFile2 11 0 R >> endobj\n\
11 0 obj << /Length 1 >> stream\nx\nendstream endobj\n",
        ));
        assert!(!p.audit.has_unembedded_font, "{:?}", p.audit.findings);
    }

    #[test]
    fn a_type0_font_is_checked_through_its_descendant() {
        let p = place(&wrap(
            "",
            "<< /Font << /F1 9 0 R >> >>",
            "BT /F1 12 Tf ET",
            "9 0 obj << /Type /Font /Subtype /Type0 /BaseFont /Foo /DescendantFonts [10 0 R] >> endobj\n\
10 0 obj << /Type /Font /Subtype /CIDFontType2 /BaseFont /Foo /FontDescriptor 11 0 R >> endobj\n\
11 0 obj << /Type /FontDescriptor /FontName /Foo >> endobj\n",
        ));
        assert!(p.audit.has_unembedded_font);
    }

    #[test]
    fn a_type3_font_needs_no_program() {
        let p = place(&wrap(
            "",
            "<< /Font << /F1 9 0 R >> >>",
            "BT /F1 12 Tf ET",
            "9 0 obj << /Type /Font /Subtype /Type3 /FontBBox [0 0 1 1] /FontMatrix [1 0 0 1 0 0] >> endobj\n",
        ));
        assert!(!p.audit.has_unembedded_font);
    }

    #[test]
    fn transparency_is_detected_three_ways() {
        let p = place(&wrap(
            "/Group << /S /Transparency /CS /DeviceRGB >>",
            "<< /ExtGState << /G0 9 0 R /G1 10 0 R >> >>",
            "q Q",
            "9 0 obj << /Type /ExtGState /ca 0.5 >> endobj\n\
10 0 obj << /Type /ExtGState /BM /Multiply >> endobj\n",
        ));
        assert!(p.audit.uses_transparency);
        assert!(p
            .audit
            .findings
            .contains(&AuditFinding::Transparency("page group")));
        assert!(p
            .audit
            .findings
            .contains(&AuditFinding::Transparency("constant alpha")));
        assert!(p
            .audit
            .findings
            .contains(&AuditFinding::Transparency("blend mode")));
    }

    #[test]
    fn a_group_without_cs_is_flagged() {
        let p = place(&wrap("/Group << /S /Transparency >>", "<< >>", "q Q", ""));
        assert!(p
            .audit
            .findings
            .contains(&AuditFinding::GroupWithoutColorSpace));
    }

    #[test]
    fn optional_content_is_refused_at_place_time() {
        let bytes = wrap(
            "",
            "<< /Properties << /MC0 9 0 R >> >>",
            "/OC /MC0 BDC EMC",
            "9 0 obj << /Type /OCG /Name (Layer 1) >> endobj\n",
        );
        assert_eq!(
            PdfSource::parse(&bytes).expect("parse").place(0),
            Err(crate::PdfSourceError::OptionalContent)
        );
    }

    #[test]
    fn an_illustrator_layer_property_list_is_not_optional_content() {
        // Illustrator writes `/Layer /MC0 BDC` with a plain property list
        // that is NOT an /OCG. That must not be mistaken for a layer.
        let p = place(&wrap(
            "",
            "<< /Properties << /MC0 9 0 R >> >>",
            "/Layer /MC0 BDC 0 0 0 0 k EMC",
            "9 0 obj << /Title (Layer 1) /Visible true >> endobj\n",
        ));
        assert!(!p.audit.uses_optional_content);
    }

    #[test]
    fn an_inline_image_does_not_desynchronise_the_scan() {
        // The payload deliberately carries bytes that are not COS syntax
        // (a bare `<`, an unbalanced `(`) — exactly what desynchronises a
        // naive scan.
        let p = place(&wrap(
            "",
            "<< >>",
            "BI /W 2 /H 2 /CS /G /BPC 8 ID <(\\ >> EI\n0 0 0 0 k",
            "",
        ));
        assert!(p.audit.findings.contains(&AuditFinding::InlineImage));
        // The `k` AFTER the inline image must still be seen.
        assert!(p.audit.device_spaces.contains(&DeviceSpace::Cmyk));
    }
}
