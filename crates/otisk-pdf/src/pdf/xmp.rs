//! Issue 105 — XMP packet generator audited against ISO 15930-7:2010
//! §6.2.4 ("PDF/X Identification and Conformance").
//!
//! The PDF/X-4 conforming packet is the load-bearing surface preflight
//! tools (veraPDF, callas pdfaPilot, Acrobat Preflight) key on. Phase 0
//! Issue 07 and Phase 1 FU4 + Phase 4 Issue 74 shipped a baseline packet
//! inline in `pdf::emit::build_xmp`; Issue 105 carves the
//! generator into its own module and reconciles four ISO discrepancies
//! the Phase 4 closing report (Issue 95) flagged:
//!
//! 1. **`pdfx:GTS_PDFXConformance` removed.** ISO 15930-7:2010 §6.2.4
//!    confines that descriptor to PDF/X-1a; for PDF/X-4 the spec calls
//!    only for `pdfxid:GTS_PDFXVersion = "PDF/X-4"`. Acrobat tolerates
//!    the extra entry but veraPDF (in the PDF/X profile it is gaining)
//!    treats it as a non-conformant addition.
//!
//! 2. **`xmpMM:DocumentID` + `xmpMM:InstanceID` added.** Both are
//!    required by the PDF Reference, by ISO 15930-7:2010 §6.2.4
//!    ("non-graphic metadata"), and by every preflight tool that
//!    inspects the XMP layer. Issued as deterministic UUIDs derived
//!    from the same content seeds that drive the (private)
//!    `pdf::emit::deterministic_file_id` helper: same input → same
//!    UUIDs → byte-identical PDF, native ↔ WASM. The values use the
//!    Adobe-conventional `xmp.did:` and `xmp.iid:` prefixes (XMP
//!    Specification §8.6 "Document IDs").
//!
//! 3. **`pdfaid:part` + `pdfaid:conformance` deliberately absent**
//!    *under the PDF/X-4 target*. The two claims are mutually
//!    exclusive: the PDF/A Identification schema would force PDF/A
//!    rules veraPDF cannot satisfy alongside PDF/X-4 (Info-dict shape,
//!    file header, etc.). Issue 448 adds the *other* arm — see
//!    [`build_xmp`] — where the packet claims PDF/A-2b instead of
//!    PDF/X-4. Never both.
//!
//! 4. **Deterministic generator.** No system time, no random source.
//!    Same `EmitOptions` content → same XMP bytes. This is the
//!    invariant the WASM-parity SHA-256 baseline keys off (a random
//!    UUID per render would shift PDF bytes between native and WASM
//!    runtimes whenever the host's RNGs diverged).
//!
//! The packet's prologue / epilogue (`<?xpacket … ?>`, the
//! `W5M0MpCehiHzreSzNTczkc9d` magic, the trailing `<?xpacket end="w"?>`)
//! and the dc / xmp / pdf / pdfxid namespace bindings carry over
//! verbatim from the Phase 0 spike.
//!
//! # Issue 448 — the PDF/A-2b arm
//!
//! [`build_xmp`] branches on [`EmitOptions::conformance`]. Everything
//! outside the *identification* surface is shared verbatim between the
//! two arms, so the two packets differ in exactly three places:
//!
//! | | `ConformanceTarget::PdfX4` | `ConformanceTarget::PdfA2b` |
//! |---|---|---|
//! | id namespace | `xmlns:pdfxid="http://www.npes.org/pdfx/ns/id/"` | `xmlns:pdfaid="http://www.aiim.org/pdfa/ns/id/"` |
//! | id property | `<pdfxid:GTS_PDFXVersion>PDF/X-4</…>` | `<pdfaid:part>2</…>` + `<pdfaid:conformance>B</…>` |
//! | `pdf:Trapped` | `False` | **absent** |
//!
//! `pdf:Trapped` is *dropped* rather than declared through a
//! `pdfaExtension` schema. veraPDF's PDF/A-2 model does not treat it as
//! a predefined Adobe-PDF-schema property, so leaving it in trips ISO
//! 19005-2 §6.6.2.3.1 t1+t2 ("XMP property is either not predefined, or
//! is not defined in any XMP extension schema"). An extension schema
//! would satisfy the rule too, but at the cost of ~30 extra lines of
//! `rdf:Bag`-shaped boilerplate in every A-2b packet for a property no
//! PDF/A consumer reads. The **Info dict `/Trapped /False` stays** (see
//! [`crate::pdf::emit`]'s `write_info`): PDF/A-2's Info↔XMP consistency
//! rule (§6.6.2.1) does not cover `Trapped`, so PDF/X-4 §6.2.6's Info
//! requirement and PDF/A-2b's XMP restriction do not collide.
//!
//! The deterministic UUID derivation ([`fnv1a_128_for_options`]) is
//! deliberately **not** widened with a conformance discriminator: doing
//! so would move `/ID` and every `xmpMM:` UUID for the default PDF/X-4
//! target too (the hash input would grow a byte), breaking the
//! `wasm_parity` SHA-256 corpus. The two targets are alternative
//! *claims* about the same rendered document, so sharing a DocumentID
//! is also the semantically right answer.
//!
//! # See also
//!
//! * [`crate::pdf::emit::EmitOptions`] — the caller-facing knobs that
//!   feed the deterministic UUID derivation.
//! * `pdf::emit::deterministic_file_id` (private) — sibling
//!   determinism helper that hashes `EmitOptions::title` for the PDF
//!   `/ID` array.

use crate::pdf::emit::EmitOptions;

/// FNV-1a 128-bit offset basis (RFC-quality seed for the hash that
/// drives the deterministic UUIDs). Identical pattern to
/// [`crate::pdf::emit::deterministic_file_id`].
const FNV128_OFFSET: u128 = 0xa3b1_c0a7_e5d4_2f93_a3b1_c0a7_e5d4_2f93;

/// FNV-1a 128-bit prime. Identical pattern to the helper in `emit.rs`.
const FNV128_PRIME: u128 = 0x0000_0001_0000_0193_0000_0001_0000_0193;

// The four identification line-slices below carry **no leading
// indentation**, and that is load-bearing rather than sloppy: the packet
// template is a Rust multi-line string literal whose `\<newline>`
// continuation escape swallows the newline *and every leading whitespace
// character on the following source line*. The emitted packet has
// therefore always been flat-left (verify with any pre-448 PDF: the
// `/Metadata` stream's `<rdf:Description>` attributes sit at column 0).
// Re-adding the source-level indentation here would grow every emitted
// XMP by 20 bytes under the default PDF/X-4 target and move all 92
// pinned `wasm_parity` SHA-256s.

/// The `rdf:Description` attribute line that binds the identification
/// namespace and closes the start tag — PDF/X-4 arm (ISO 15930-7:2010
/// §6.2.4, NPES namespace).
const NS_DECL_PDFX4: &str = "xmlns:pdfxid=\"http://www.npes.org/pdfx/ns/id/\">\n";

/// Same line, PDF/A-2b arm (ISO 19005-2 §6.6.4, AIIM namespace).
const NS_DECL_PDFA2B: &str = "xmlns:pdfaid=\"http://www.aiim.org/pdfa/ns/id/\">\n";

/// `pdf:Trapped` — emitted only under PDF/X-4. See the module docs for
/// why the A-2b arm drops it instead of declaring a `pdfaExtension`
/// schema, and why the *Info dict* `/Trapped` is untouched either way.
const TRAPPED_PDFX4: &str = "<pdf:Trapped>False</pdf:Trapped>\n";

/// The single PDF/X-4 identifier ISO 15930-7:2010 §6.2.4 calls for.
const ID_PROPS_PDFX4: &str = "<pdfxid:GTS_PDFXVersion>PDF/X-4</pdfxid:GTS_PDFXVersion>\n";

/// The PDF/A Identification Schema pair ISO 19005-2 §6.6.4 requires:
/// part `2`, conformance level `B`.
const ID_PROPS_PDFA2B: &str =
    "<pdfaid:part>2</pdfaid:part>\n<pdfaid:conformance>B</pdfaid:conformance>\n";

/// Build the XMP identification packet for the given emit options.
///
/// Output is a UTF-8 string suitable for writing as the body of the
/// catalog's `/Metadata` stream. The string is bit-for-bit stable
/// across runs and platforms as long as `options` is identical.
///
/// # Conformance
///
/// The packet claims **exactly one** ISO standard, selected by
/// [`EmitOptions::conformance`] (Issue 447/448):
///
/// * [`ConformanceTarget::PdfX4`] (the default) — one PDF/X-4
///   identifier, `pdfxid:GTS_PDFXVersion`, per ISO 15930-7:2010 §6.2.4,
///   plus `pdf:Trapped`. It does NOT emit `pdfx:GTS_PDFXConformance`
///   (PDF/X-1a-only) nor any `pdfaid:` property.
/// * [`ConformanceTarget::PdfA2b`] — the PDF/A Identification Schema
///   (`pdfaid:part` = `2`, `pdfaid:conformance` = `B`) per ISO 19005-2
///   §6.6.4, and NO `pdfxid:` property and no `pdf:Trapped` (see the
///   module docs).
///
/// Everything else — prologue, dates, `dc:title`, `pdf:Producer` and
/// the two `xmpMM:` UUIDs — is shared verbatim by both arms.
/// `xmpMM:DocumentID` and `xmpMM:InstanceID` are deterministic,
/// content-derived UUIDs (see [`derive_document_id`] /
/// [`derive_instance_id`]) and do **not** depend on the conformance
/// target.
///
/// [`ConformanceTarget::PdfX4`]: crate::pdf::emit::ConformanceTarget::PdfX4
/// [`ConformanceTarget::PdfA2b`]: crate::pdf::emit::ConformanceTarget::PdfA2b
#[must_use]
pub fn build_xmp(options: &EmitOptions) -> String {
    use crate::pdf::emit::ConformanceTarget;

    let stamp = xmp_iso_timestamp(options.source_date_epoch);
    let producer = xml_escape(&options.producer);
    let creator = xml_escape(&options.creator);
    let title = xml_escape(&options.title);
    let document_id = derive_document_id(options);
    let instance_id = derive_instance_id(options);
    // The three identification surfaces that differ between the two
    // targets. Splicing pre-formed line slices (rather than branching
    // over two whole `format!` templates) keeps the shared 90 % of the
    // packet single-sourced, so the PDF/X-4 bytes provably cannot drift
    // when the A-2b arm is edited.
    let (ns_decl, trapped, id_props) = match options.conformance {
        ConformanceTarget::PdfX4 => (NS_DECL_PDFX4, TRAPPED_PDFX4, ID_PROPS_PDFX4),
        ConformanceTarget::PdfA2b => (NS_DECL_PDFA2B, "", ID_PROPS_PDFA2B),
    };
    format!(
        "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
<x:xmpmeta xmlns:x=\"adobe:ns:meta/\" x:xmptk=\"otisk\">\n\
  <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n\
    <rdf:Description rdf:about=\"\"\n\
        xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\"\n\
        xmlns:xmpMM=\"http://ns.adobe.com/xap/1.0/mm/\"\n\
        xmlns:dc=\"http://purl.org/dc/elements/1.1/\"\n\
        xmlns:pdf=\"http://ns.adobe.com/pdf/1.3/\"\n\
{ns_decl}\
      <xmp:CreatorTool>{creator}</xmp:CreatorTool>\n\
      <xmp:CreateDate>{stamp}</xmp:CreateDate>\n\
      <xmp:ModifyDate>{stamp}</xmp:ModifyDate>\n\
      <xmp:MetadataDate>{stamp}</xmp:MetadataDate>\n\
      <xmpMM:DocumentID>{document_id}</xmpMM:DocumentID>\n\
      <xmpMM:InstanceID>{instance_id}</xmpMM:InstanceID>\n\
      <dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">{title}</rdf:li></rdf:Alt></dc:title>\n\
      <pdf:Producer>{producer}</pdf:Producer>\n\
{trapped}\
{id_props}\
    </rdf:Description>\n\
  </rdf:RDF>\n\
</x:xmpmeta>\n\
<?xpacket end=\"w\"?>",
    )
}

/// Derive the `xmpMM:DocumentID` for `options` as a deterministic
/// content-keyed UUID v4-shaped value with the Adobe `xmp.did:` prefix
/// (XMP Specification §8.6).
///
/// The hash mixes title, creator, producer, the `source_date_epoch`,
/// and an `OutputIntent` discriminator — all four `EmitOptions` fields
/// that the WASM-parity SHA-256 baseline already pins. The same input
/// always produces the same UUID; two PDFs with different titles get
/// different DocumentIDs without any random source.
#[must_use]
pub fn derive_document_id(options: &EmitOptions) -> String {
    let h = fnv1a_128_for_options(options, b"DocumentID");
    format!("xmp.did:{}", uuid_v4_string_from_hash(h))
}

/// Derive the `xmpMM:InstanceID` for `options` as a deterministic
/// content-keyed UUID v4-shaped value with the Adobe `xmp.iid:`
/// prefix. The XMP MM spec models DocumentID as "the same across
/// revisions" and InstanceID as "different per revision"; with no
/// revision concept in the engine we still emit two distinct UUIDs so
/// downstream tooling can round-trip the document through revision-
/// aware workflows without colliding.
#[must_use]
pub fn derive_instance_id(options: &EmitOptions) -> String {
    let h = fnv1a_128_for_options(options, b"InstanceID");
    format!("xmp.iid:{}", uuid_v4_string_from_hash(h))
}

/// `YYYY-MM-DDThh:mm:ssZ` form of `epoch`. Lifted verbatim from the
/// pre-Issue-105 `pdf::emit::xmp_iso_timestamp` so both call sites stay
/// byte-identical (the Info dict's `/CreationDate` derives from the
/// same epoch via [`crate::pdf::emit::pdf_writer_date`]).
fn xmp_iso_timestamp(epoch: i64) -> String {
    let (y, mo, d, h, mi, s) = epoch_to_ymdhms(epoch);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

/// Convert UNIX seconds (UTC, no leap seconds, valid 1970-01-01..9999)
/// to a Gregorian Y/M/D h:m:s tuple. Standard "civil from days" by
/// Howard Hinnant — public domain. Lifted verbatim from `pdf::emit`.
fn epoch_to_ymdhms(epoch: i64) -> (u16, u8, u8, u8, u8, u8) {
    let secs_per_day = 86_400_i64;
    let days = epoch.div_euclid(secs_per_day);
    let secs_in_day = epoch.rem_euclid(secs_per_day);

    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
    let y = if mo <= 2 { y + 1 } else { y } as u16;

    let h = (secs_in_day / 3_600) as u8;
    let mi = ((secs_in_day % 3_600) / 60) as u8;
    let s = (secs_in_day % 60) as u8;
    (y, mo, d, h, mi, s)
}

/// FNV-1a 128-bit hash over every byte that the WASM-parity baseline
/// expects to influence the emitted PDF. Two callers (`DocumentID` and
/// `InstanceID`) pass distinct `domain` tags so they always derive
/// different UUIDs for the same `EmitOptions` — matching the XMP MM
/// spec's "two distinct IDs per packet" requirement.
fn fnv1a_128_for_options(options: &EmitOptions, domain: &[u8]) -> u128 {
    let mut h: u128 = FNV128_OFFSET;
    for &b in domain {
        h = fnv1a_step(h, b);
    }
    // Separator byte so `domain` bytes can't bleed into the title.
    h = fnv1a_step(h, 0x1F);
    for &b in options.title.as_bytes() {
        h = fnv1a_step(h, b);
    }
    h = fnv1a_step(h, 0x1F);
    for &b in options.creator.as_bytes() {
        h = fnv1a_step(h, b);
    }
    h = fnv1a_step(h, 0x1F);
    for &b in options.producer.as_bytes() {
        h = fnv1a_step(h, b);
    }
    h = fnv1a_step(h, 0x1F);
    for &b in &options.source_date_epoch.to_be_bytes() {
        h = fnv1a_step(h, b);
    }
    h = fnv1a_step(h, 0x1F);
    h = fnv1a_step(h, output_intent_discriminator(options));
    h
}

/// One FNV-1a-128 round.
fn fnv1a_step(h: u128, b: u8) -> u128 {
    (h ^ u128::from(b)).wrapping_mul(FNV128_PRIME)
}

/// Single-byte discriminator for the `OutputIntent` variant so two
/// otherwise-identical render configurations with different output
/// intents derive distinct UUIDs.
fn output_intent_discriminator(options: &EmitOptions) -> u8 {
    use crate::pdf::emit::OutputIntent;
    match options.output_intent {
        OutputIntent::Srgb => 0x01,
        OutputIntent::Fogra39 => 0x02,
        OutputIntent::SwopV2 => 0x03,
    }
}

/// Format the low 128 bits of `h` as the canonical UUID string form
/// (`8-4-4-4-12` lowercase hex), with version 4 + variant bits set per
/// RFC 4122 §4.4 so downstream parsers recognise it as a "well-formed"
/// random UUID even though it is deterministically derived.
fn uuid_v4_string_from_hash(h: u128) -> String {
    let bytes = h.to_be_bytes();
    let mut b = bytes;
    // RFC 4122 §4.4 — set version to 4 (random) in the high nibble of
    // byte 6 …
    b[6] = (b[6] & 0x0F) | 0x40;
    // … and variant to RFC 4122 (10xxxxxx) in the top two bits of
    // byte 8.
    b[8] = (b[8] & 0x3F) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3],
        b[4], b[5],
        b[6], b[7],
        b[8], b[9],
        b[10], b[11], b[12], b[13], b[14], b[15],
    )
}

/// Minimal XML-text escape sufficient for XMP packets. Mirrors the
/// pre-Issue-105 helper in `pdf::emit` so the carve-out stays byte-
/// identical for any input the inline version handled.
fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

// -----------------------------------------------------------------------------
// Tests
// -----------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf::emit::{ConformanceTarget, EmitOptions, OutputIntent};

    /// Default options with the conformance target overridden — the
    /// two-arm shorthand every mode-gated pin below uses.
    fn opts_for(target: ConformanceTarget) -> EmitOptions {
        EmitOptions {
            conformance: target,
            ..EmitOptions::default()
        }
    }

    /// The packet for `target`, built from otherwise-default options.
    fn xmp_for(target: ConformanceTarget) -> String {
        build_xmp(&opts_for(target))
    }

    /// Sanity check: the generator never re-emits `GTS_PDFXConformance`
    /// (ISO 15930-7:2010 §6.2.4 — PDF/X-1a-only) and, **under the
    /// PDF/X-4 target**, always emits `GTS_PDFXVersion = "PDF/X-4"` (the
    /// one identifier PDF/X-4 calls for).
    ///
    /// Issue 448 mode-gates the positive half: under
    /// [`ConformanceTarget::PdfA2b`] the `pdfxid:` claim MUST be gone
    /// (a file cannot claim both standards), while
    /// `GTS_PDFXConformance` stays absent in both arms.
    #[test]
    fn issue_105_packet_omits_gts_pdfxconformance_and_emits_gts_pdfxversion() {
        let x4 = xmp_for(ConformanceTarget::PdfX4);
        assert!(
            x4.contains("GTS_PDFXVersion>PDF/X-4<"),
            "PdfX4 XMP must declare GTS_PDFXVersion = PDF/X-4: {x4}",
        );
        assert!(
            !x4.contains("GTS_PDFXConformance"),
            "PdfX4 XMP must NOT declare PDF/X-1a-only GTS_PDFXConformance: {x4}",
        );

        // Issue 448 — the other direction.
        let a2b = xmp_for(ConformanceTarget::PdfA2b);
        for forbidden in [
            "GTS_PDFXVersion",
            "GTS_PDFXConformance",
            "pdfxid",
            "www.npes.org",
        ] {
            assert!(
                !a2b.contains(forbidden),
                "PdfA2b XMP must NOT carry the PDF/X-4 claim ({forbidden}): {a2b}",
            );
        }
    }

    /// Issue 105 — `xmpMM:DocumentID` and `xmpMM:InstanceID` must both
    /// be present and well-formed (UUID-shaped values with the Adobe
    /// `xmp.did:` / `xmp.iid:` prefixes).
    #[test]
    fn issue_105_packet_carries_document_id_and_instance_id_uuids() {
        let xmp = build_xmp(&EmitOptions::default());
        assert!(
            xmp.contains("xmpMM:DocumentID>xmp.did:"),
            "XMP must declare xmpMM:DocumentID with xmp.did: prefix: {xmp}",
        );
        assert!(
            xmp.contains("xmpMM:InstanceID>xmp.iid:"),
            "XMP must declare xmpMM:InstanceID with xmp.iid: prefix: {xmp}",
        );
        let did_idx = xmp.find("xmp.did:").expect("did present");
        let after = &xmp[did_idx + "xmp.did:".len()..];
        let did = &after[..after.find('<').expect("did terminator")];
        assert_eq!(
            did.len(),
            36,
            "DocumentID body must be canonical 8-4-4-4-12 (36 chars): {did}",
        );
        for (i, c) in did.chars().enumerate() {
            if matches!(i, 8 | 13 | 18 | 23) {
                assert_eq!(c, '-', "DocumentID dash position {i}: {did}");
            } else {
                assert!(
                    c.is_ascii_hexdigit() && !c.is_ascii_uppercase(),
                    "DocumentID hex position {i}: {did}",
                );
            }
        }
        // RFC 4122 §4.4 — version nibble at byte 6 (chars 14..15) MUST
        // be '4', variant bits at byte 8 (char 19) MUST be one of 8 /
        // 9 / a / b.
        assert_eq!(&did[14..15], "4", "DocumentID version nibble: {did}");
        let variant = did.chars().nth(19).expect("variant char");
        assert!(
            matches!(variant, '8' | '9' | 'a' | 'b'),
            "DocumentID variant char must be 8/9/a/b: {did}",
        );
    }

    /// Issue 105 — same `EmitOptions` → byte-identical packet (the
    /// deterministic-generator contract that WASM parity keys off).
    #[test]
    fn issue_105_packet_is_byte_identical_across_runs_for_same_options() {
        let opts = EmitOptions::default();
        let a = build_xmp(&opts);
        let b = build_xmp(&opts);
        assert_eq!(a, b, "Same options must produce byte-identical XMP");
    }

    /// Issue 105 — DocumentID and InstanceID MUST be different values
    /// for the same packet (XMP MM §8.6 — two distinct identifiers).
    #[test]
    fn issue_105_document_id_and_instance_id_differ_in_same_packet() {
        let opts = EmitOptions::default();
        let did = derive_document_id(&opts);
        let iid = derive_instance_id(&opts);
        assert_ne!(
            did, iid,
            "DocumentID and InstanceID MUST be distinct UUIDs in a single packet",
        );
    }

    /// Issue 105 — varying any `EmitOptions` field changes the
    /// DocumentID. Title change is the headline case ("same title
    /// stamps the same ID" is the determinism contract; "different
    /// title stamps a different ID" pins the content-derivation
    /// contract — together they show the hash hashes the full input).
    #[test]
    fn issue_105_document_id_varies_when_emit_options_change() {
        let base = EmitOptions::default();
        let other_title = EmitOptions {
            title: "another title".to_owned(),
            ..base.clone()
        };
        let other_creator = EmitOptions {
            creator: "another creator".to_owned(),
            ..base.clone()
        };
        let other_producer = EmitOptions {
            producer: "another producer".to_owned(),
            ..base.clone()
        };
        let other_epoch = EmitOptions {
            source_date_epoch: base.source_date_epoch + 1,
            ..base.clone()
        };
        let other_intent = EmitOptions {
            output_intent: OutputIntent::Fogra39,
            ..base.clone()
        };
        let base_did = derive_document_id(&base);
        for (label, alt) in [
            ("title", &other_title),
            ("creator", &other_creator),
            ("producer", &other_producer),
            ("epoch", &other_epoch),
            ("intent", &other_intent),
        ] {
            let alt_did = derive_document_id(alt);
            assert_ne!(
                base_did, alt_did,
                "Changing {label} must change DocumentID (base={base_did}, alt={alt_did})",
            );
        }
    }

    /// Issue 105 / 448 — the PDF/X-4 target deliberately does not claim
    /// PDF/A: the PDF/A Identification schema MUST be absent (matches
    /// the Issue 105 spec scope's "pdfaid:* absent" requirement). Issue
    /// 448 adds the mirror assertion — under
    /// [`ConformanceTarget::PdfA2b`] the very same three tokens MUST all
    /// be present, since that schema is what makes the file a PDF/A at
    /// all (ISO 19005-2 §6.6.4).
    #[test]
    fn issue_105_packet_omits_pdfa_identification_schema() {
        let x4 = xmp_for(ConformanceTarget::PdfX4);
        for forbidden in ["pdfaid:part", "pdfaid:conformance", "xmlns:pdfaid"] {
            assert!(
                !x4.contains(forbidden),
                "PdfX4 XMP must NOT carry PDF/A identification ({forbidden}): {x4}",
            );
        }

        // Issue 448 — the other direction.
        let a2b = xmp_for(ConformanceTarget::PdfA2b);
        for needed in ["pdfaid:part", "pdfaid:conformance", "xmlns:pdfaid"] {
            assert!(
                a2b.contains(needed),
                "PdfA2b XMP MUST carry PDF/A identification ({needed}): {a2b}",
            );
        }
    }

    /// Issue 105 — packet declares the required surfaces from the spec's
    /// scope checklist (CreatorTool + dates + DocumentID + InstanceID,
    /// and the dc:title via the dc Alt array). These are
    /// conformance-independent: both targets carry all of them.
    ///
    /// `pdf:Trapped` is the one exception and is pinned separately by
    /// [`issue_448_pdfa2b_drops_pdf_trapped_from_the_xmp_only`].
    #[test]
    fn issue_105_packet_carries_required_xmp_surfaces() {
        for target in [ConformanceTarget::PdfX4, ConformanceTarget::PdfA2b] {
            let xmp = xmp_for(target);
            for needed in [
                "xmp:CreatorTool>",
                "xmp:CreateDate>",
                "xmp:ModifyDate>",
                "xmp:MetadataDate>",
                "xmpMM:DocumentID>",
                "xmpMM:InstanceID>",
                "dc:title>",
                "pdf:Producer>",
            ] {
                assert!(
                    xmp.contains(needed),
                    "{target:?} XMP missing required surface `{needed}`: {xmp}",
                );
            }
        }
    }

    // -------------------------------------------------------------------------
    // Issue 448 — the PDF/A-2b identification arm
    // -------------------------------------------------------------------------

    /// Issue 448 — the A-2b packet declares the AIIM identification
    /// namespace and the exact `part` = `2` / `conformance` = `B` pair
    /// ISO 19005-2 §6.6.4 requires. Pinning the *values* (not just the
    /// element names) is the point: `part` = `1` or `conformance` = `A`
    /// would be a conformance lie veraPDF happily reports as compliant
    /// against the wrong profile.
    #[test]
    fn issue_448_pdfa2b_packet_declares_pdfaid_part_two_conformance_b() {
        let xmp = xmp_for(ConformanceTarget::PdfA2b);
        assert!(
            xmp.contains("xmlns:pdfaid=\"http://www.aiim.org/pdfa/ns/id/\""),
            "PdfA2b XMP must bind the AIIM pdfaid namespace: {xmp}",
        );
        assert!(
            xmp.contains("<pdfaid:part>2</pdfaid:part>"),
            "PdfA2b XMP must declare pdfaid:part = 2: {xmp}",
        );
        assert!(
            xmp.contains("<pdfaid:conformance>B</pdfaid:conformance>"),
            "PdfA2b XMP must declare pdfaid:conformance = B: {xmp}",
        );
    }

    /// Issue 448 — `pdf:Trapped` is **dropped** from the A-2b packet
    /// (and only from the packet). veraPDF's PDF/A-2 model does not
    /// treat it as a predefined Adobe-PDF-schema property, so leaving it
    /// in trips ISO 19005-2 §6.6.2.3.1 t1+t2. The remedy chosen is the
    /// drop, not a `pdfaExtension` schema — assert the extension schema
    /// is genuinely absent so a later "fix" cannot silently swap
    /// strategies without updating this pin.
    ///
    /// The Info dict `/Trapped /False` is untouched by this decision;
    /// `pdf/tests.rs` pins that at the emitted-bytes level.
    #[test]
    fn issue_448_pdfa2b_drops_pdf_trapped_from_the_xmp_only() {
        let x4 = xmp_for(ConformanceTarget::PdfX4);
        assert!(
            x4.contains("<pdf:Trapped>False</pdf:Trapped>"),
            "PdfX4 XMP must keep pdf:Trapped (PDF/X-4 §6.2.6 pairs it \
             with the Info dict entry): {x4}",
        );

        let a2b = xmp_for(ConformanceTarget::PdfA2b);
        assert!(
            !a2b.contains("Trapped"),
            "PdfA2b XMP must NOT carry pdf:Trapped: {a2b}",
        );
        assert!(
            !a2b.contains("pdfaExtension"),
            "Issue 448 drops pdf:Trapped rather than declaring an XMP \
             extension schema for it: {a2b}",
        );
        // The `pdf:` namespace itself stays bound — `pdf:Producer` still
        // uses it in both arms.
        assert!(
            a2b.contains("xmlns:pdf=\"http://ns.adobe.com/pdf/1.3/\""),
            "PdfA2b XMP must still bind the Adobe pdf namespace for \
             pdf:Producer: {a2b}",
        );
    }

    /// Issue 448 — the two packets differ in **exactly** the three
    /// identification surfaces and nothing else. A line-level diff is
    /// the strongest cheap statement of "no byte change under PdfX4 for
    /// anything shared": every line that is not one of the six listed
    /// below is present in both packets, in the same order.
    #[test]
    fn issue_448_packets_differ_only_in_the_identification_surfaces() {
        let x4_owned = xmp_for(ConformanceTarget::PdfX4);
        let x4: Vec<&str> = x4_owned.lines().collect();
        let a2b_owned = xmp_for(ConformanceTarget::PdfA2b);
        let a2b: Vec<&str> = a2b_owned.lines().collect();

        let only_x4: Vec<&str> = x4
            .iter()
            .filter(|l| !a2b.contains(*l))
            .copied()
            .map(str::trim)
            .collect();
        let only_a2b: Vec<&str> = a2b
            .iter()
            .filter(|l| !x4.contains(*l))
            .copied()
            .map(str::trim)
            .collect();

        assert_eq!(
            only_x4,
            vec![
                "xmlns:pdfxid=\"http://www.npes.org/pdfx/ns/id/\">",
                "<pdf:Trapped>False</pdf:Trapped>",
                "<pdfxid:GTS_PDFXVersion>PDF/X-4</pdfxid:GTS_PDFXVersion>",
            ],
            "PdfX4-only lines drifted — Issue 448 changes exactly three \
             identification surfaces",
        );
        assert_eq!(
            only_a2b,
            vec![
                "xmlns:pdfaid=\"http://www.aiim.org/pdfa/ns/id/\">",
                "<pdfaid:part>2</pdfaid:part>",
                "<pdfaid:conformance>B</pdfaid:conformance>",
            ],
            "PdfA2b-only lines drifted — Issue 448 changes exactly three \
             identification surfaces",
        );
    }

    /// Issue 448 — the conformance target must NOT reach the
    /// deterministic UUID derivation. Folding it into the FNV-1a hash
    /// would move `/ID` and `xmpMM:DocumentID` for the *default* PDF/X-4
    /// target too (the hash input would grow a byte), breaking every
    /// pinned `wasm_parity` SHA-256. The two targets are alternative
    /// claims about the same rendered document, so a shared DocumentID
    /// is also the semantically right answer.
    #[test]
    fn issue_448_document_and_instance_ids_are_shared_across_targets() {
        let x4 = opts_for(ConformanceTarget::PdfX4);
        let a2b = opts_for(ConformanceTarget::PdfA2b);
        assert_eq!(
            derive_document_id(&x4),
            derive_document_id(&a2b),
            "conformance must not participate in the DocumentID derivation",
        );
        assert_eq!(
            derive_instance_id(&x4),
            derive_instance_id(&a2b),
            "conformance must not participate in the InstanceID derivation",
        );
    }

    /// Issue 448 — **the byte-identity guard.** The whole PDF/X-4 packet
    /// is pinned verbatim, character for character, so any refactor of
    /// the template (splicing constants, re-indenting, reordering) that
    /// moves a single byte fails here rather than silently moving all 92
    /// `wasm_parity` fixture SHA-256s.
    ///
    /// Note the packet is **flat-left**: the template's `\<newline>`
    /// continuation escape swallows the source indentation, so the
    /// emitted XMP has never carried any. See the comment above
    /// [`NS_DECL_PDFX4`].
    #[test]
    fn issue_448_pdfx4_packet_is_pinned_byte_for_byte() {
        let opts = opts_for(ConformanceTarget::PdfX4);
        let expected = format!(
            "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
<x:xmpmeta xmlns:x=\"adobe:ns:meta/\" x:xmptk=\"otisk\">\n\
<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n\
<rdf:Description rdf:about=\"\"\n\
xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\"\n\
xmlns:xmpMM=\"http://ns.adobe.com/xap/1.0/mm/\"\n\
xmlns:dc=\"http://purl.org/dc/elements/1.1/\"\n\
xmlns:pdf=\"http://ns.adobe.com/pdf/1.3/\"\n\
xmlns:pdfxid=\"http://www.npes.org/pdfx/ns/id/\">\n\
<xmp:CreatorTool>otisk</xmp:CreatorTool>\n\
<xmp:CreateDate>2026-01-01T00:00:00Z</xmp:CreateDate>\n\
<xmp:ModifyDate>2026-01-01T00:00:00Z</xmp:ModifyDate>\n\
<xmp:MetadataDate>2026-01-01T00:00:00Z</xmp:MetadataDate>\n\
<xmpMM:DocumentID>{did}</xmpMM:DocumentID>\n\
<xmpMM:InstanceID>{iid}</xmpMM:InstanceID>\n\
<dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">otisk PDF</rdf:li></rdf:Alt></dc:title>\n\
<pdf:Producer>otisk</pdf:Producer>\n\
<pdf:Trapped>False</pdf:Trapped>\n\
<pdfxid:GTS_PDFXVersion>PDF/X-4</pdfxid:GTS_PDFXVersion>\n\
</rdf:Description>\n\
</rdf:RDF>\n\
</x:xmpmeta>\n\
<?xpacket end=\"w\"?>",
            did = derive_document_id(&opts),
            iid = derive_instance_id(&opts),
        );
        assert_eq!(
            build_xmp(&opts),
            expected,
            "the PDF/X-4 XMP packet moved — every wasm_parity SHA-256 has \
             moved with it",
        );
    }

    /// Issue 448 — the A-2b packet is pinned the same way. Reading the
    /// two pins side by side is the clearest statement of what the mode
    /// switch actually does.
    #[test]
    fn issue_448_pdfa2b_packet_is_pinned_byte_for_byte() {
        let opts = opts_for(ConformanceTarget::PdfA2b);
        let expected = format!(
            "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
<x:xmpmeta xmlns:x=\"adobe:ns:meta/\" x:xmptk=\"otisk\">\n\
<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n\
<rdf:Description rdf:about=\"\"\n\
xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\"\n\
xmlns:xmpMM=\"http://ns.adobe.com/xap/1.0/mm/\"\n\
xmlns:dc=\"http://purl.org/dc/elements/1.1/\"\n\
xmlns:pdf=\"http://ns.adobe.com/pdf/1.3/\"\n\
xmlns:pdfaid=\"http://www.aiim.org/pdfa/ns/id/\">\n\
<xmp:CreatorTool>otisk</xmp:CreatorTool>\n\
<xmp:CreateDate>2026-01-01T00:00:00Z</xmp:CreateDate>\n\
<xmp:ModifyDate>2026-01-01T00:00:00Z</xmp:ModifyDate>\n\
<xmp:MetadataDate>2026-01-01T00:00:00Z</xmp:MetadataDate>\n\
<xmpMM:DocumentID>{did}</xmpMM:DocumentID>\n\
<xmpMM:InstanceID>{iid}</xmpMM:InstanceID>\n\
<dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">otisk PDF</rdf:li></rdf:Alt></dc:title>\n\
<pdf:Producer>otisk</pdf:Producer>\n\
<pdfaid:part>2</pdfaid:part>\n\
<pdfaid:conformance>B</pdfaid:conformance>\n\
</rdf:Description>\n\
</rdf:RDF>\n\
</x:xmpmeta>\n\
<?xpacket end=\"w\"?>",
            did = derive_document_id(&opts),
            iid = derive_instance_id(&opts),
        );
        assert_eq!(build_xmp(&opts), expected, "the PDF/A-2b XMP packet moved");
    }

    /// Issue 448 — determinism holds in the new arm too: same options →
    /// byte-identical A-2b packet.
    #[test]
    fn issue_448_pdfa2b_packet_is_byte_identical_across_runs() {
        let opts = opts_for(ConformanceTarget::PdfA2b);
        assert_eq!(
            build_xmp(&opts),
            build_xmp(&opts),
            "Same options must produce byte-identical A-2b XMP",
        );
    }

    /// Issue 448 — the conformance axis is orthogonal to the output
    /// intent: switching the intent still changes the DocumentID under
    /// A-2b (the Issue 105 contract), and the identification surfaces
    /// stay A-2b-shaped under every intent.
    #[test]
    fn issue_448_pdfa2b_identification_is_orthogonal_to_output_intent() {
        for intent in [
            OutputIntent::Srgb,
            OutputIntent::Fogra39,
            OutputIntent::SwopV2,
        ] {
            let xmp = build_xmp(&EmitOptions {
                conformance: ConformanceTarget::PdfA2b,
                output_intent: intent,
                ..EmitOptions::default()
            });
            assert!(
                xmp.contains("<pdfaid:part>2</pdfaid:part>") && !xmp.contains("pdfxid"),
                "A-2b identification must hold under {intent:?}: {xmp}",
            );
        }
    }
}
