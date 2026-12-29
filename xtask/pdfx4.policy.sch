<?xml version="1.0" encoding="UTF-8"?>
<!--
  Issue 433-A — direct PDF/X-4 (ISO 15930-7) conformance Policy.

  This Schematron runs over veraPDF's feature extraction report
  (the verapdf "off" + "extract" feature mode piped through "policyfile"),
  NOT over the PDF/A-4 validation report. See xtask/verapdf.sh for the
  exact invocation. It is the POSITIVE half of the Issue 433-A direct
  gate: every
  rule below asserts an ISO 15930-7 requirement that the PDF/A-4 proxy
  gate (crates/otisk/tests/verapdf_preflight.rs ALLOW_LIST) does NOT
  positively check — it only tolerates the documented PDF/A-4-vs-PDF/X-4
  contradictions negatively.

  ## Relationship to the other two gates
  * `verapdf_preflight.rs` (PDF/A-4 + allow-list) — the NEGATIVE proxy
    guard: every failed PDF/A-4 rule must be a documented contradiction.
  * THIS policy (feature report) — the POSITIVE ISO 15930-7 assertion of
    the descriptors the feature report surfaces.
  * `pdfx4_strict_conformance.rs` byte-pins — cover the few PDF/X-4
    requirements the feature report does NOT surface (e.g. the trailer
    `/Info` reference, `/PieceInfo` absence, the page transparency-group
    blend space). The direct gate is the UNION of this policy and those
    byte-pins.

  ## What the feature report surfaces (confirmed on brand_brochure +
     spike-pdfx4 — Issue 433-A de-risk):
    lowLevelInfo/pdfVersion            -> header version
    outputIntents/outputIntent/subtype -> /S /GTS_PDFX
    outputIntent/destOutputIntent/@id  -> link to the DestOutputProfile
    iccProfiles/iccProfile/dataColorSpace -> destination colour model (CMYK)
    informationDict/entry/@key         -> Info descriptors
    metadata/xmpPackage/...            -> raw XMP (pdfxid: present, pdfaid: absent)

  Feature elements appear in NO XML namespace in the per-job document the
  policy runs against, so every context/test uses unprefixed names.

  Keep in sync with DEVIATIONS Issue 433-A + docs/verapdf.md.
-->
<sch:schema xmlns:sch="http://purl.oclc.org/dsdl/schematron" queryBinding="xslt">

  <!-- ===================================================================
       1. Header version — PDF/X-4 (ISO 15930-7 §6.2.2) mandates PDF
          1.4 / 1.5 / 1.6 / 1.7. PDF 2.0 (or any non-1.x) is forbidden.
          The PDF/A-4 proxy asserts the OPPOSITE (header must be 2.n), so
          this is purely an Issue 433-A positive check.
       =================================================================== -->
  <sch:pattern name="pdfx4-header-version">
    <sch:rule context="/report/jobs/job/featuresReport/lowLevelInfo">
      <sch:assert test="starts-with(pdfVersion, '1.')"
        >[PDFX4-HEADER] PDF header version must be 1.4-1.7 per ISO 15930-7 §6.2.2; got "<sch:value-of select="pdfVersion"/>".</sch:assert>
      <sch:assert test="pdfVersion = '1.4' or pdfVersion = '1.5' or pdfVersion = '1.6' or pdfVersion = '1.7'"
        >[PDFX4-HEADER] PDF header version must be one of 1.4/1.5/1.6/1.7 per ISO 15930-7 §6.2.2; got "<sch:value-of select="pdfVersion"/>".</sch:assert>
    </sch:rule>
  </sch:pattern>

  <!-- ===================================================================
       2. OutputIntent — PDF/X-4 (ISO 15930-7 §6.2.4) mandates exactly one
          PDF/X OutputIntent with subtype /S /GTS_PDFX and a
          DestOutputProfile (ICC stream). The PDF/A-4 proxy only resolves
          /GTS_PDFA1 intents, so this descriptor is invisible to it.
       =================================================================== -->
  <sch:pattern name="pdfx4-output-intent">
    <sch:rule context="/report/jobs/job/featuresReport">
      <sch:assert test="outputIntents/outputIntent[subtype = 'GTS_PDFX']"
        >[PDFX4-OUTPUTINTENT] document must carry an OutputIntent with subtype /S /GTS_PDFX (ISO 15930-7 §6.2.4).</sch:assert>
    </sch:rule>
    <sch:rule context="/report/jobs/job/featuresReport/outputIntents/outputIntent[subtype = 'GTS_PDFX']">
      <sch:assert test="destOutputIntent/@id"
        >[PDFX4-OUTPUTINTENT] the GTS_PDFX OutputIntent must reference a DestOutputProfile (ICC stream) via destOutputIntent (ISO 15930-7 §6.2.4).</sch:assert>
    </sch:rule>
  </sch:pattern>

  <!-- ===================================================================
       3. DestOutputProfile colour model — the ICC stream the OutputIntent
          points at must be a colour profile (this engine emits CMYK for
          the print profiles; the check asserts the linked iccProfile
          resolves and declares a data colour space). PDF/X-4 §6.2.4.
       =================================================================== -->
  <sch:pattern name="pdfx4-dest-profile-colour-model">
    <sch:rule context="/report/jobs/job/featuresReport/outputIntents/outputIntent[subtype = 'GTS_PDFX']/destOutputIntent">
      <sch:assert test="//iccProfiles/iccProfile[@id = current()/@id]"
        >[PDFX4-DESTPROFILE] the OutputIntent DestOutputProfile reference (<sch:value-of select="@id"/>) must resolve to an embedded ICC profile (ISO 15930-7 §6.2.4).</sch:assert>
      <sch:assert test="//iccProfiles/iccProfile[@id = current()/@id]/dataColorSpace = 'CMYK'"
        >[PDFX4-DESTPROFILE] the DestOutputProfile colour model must be CMYK for this engine's print output intent (ISO 15930-7 §6.2.4); got "<sch:value-of select="//iccProfiles/iccProfile[@id = current()/@id]/dataColorSpace"/>".</sch:assert>
    </sch:rule>
  </sch:pattern>

  <!-- ===================================================================
       4. Info descriptors — PDF/X-4 (ISO 15930-7 §6.2.6) mandates the
          document information dictionary carry Title, Creator, Producer,
          CreationDate, ModDate, Trapped. The PDF/A-4 proxy forbids all
          but ModDate, so these positive checks are Issue 433-A only.
       =================================================================== -->
  <sch:pattern name="pdfx4-info-descriptors">
    <sch:rule context="/report/jobs/job/featuresReport/informationDict">
      <sch:assert test="entry[@key = 'Title']"
        >[PDFX4-INFO] Info dict must carry /Title (ISO 15930-7 §6.2.6).</sch:assert>
      <sch:assert test="entry[@key = 'Creator']"
        >[PDFX4-INFO] Info dict must carry /Creator (ISO 15930-7 §6.2.6).</sch:assert>
      <sch:assert test="entry[@key = 'Producer']"
        >[PDFX4-INFO] Info dict must carry /Producer (ISO 15930-7 §6.2.6).</sch:assert>
      <sch:assert test="entry[@key = 'CreationDate']"
        >[PDFX4-INFO] Info dict must carry /CreationDate (ISO 15930-7 §6.2.6).</sch:assert>
      <sch:assert test="entry[@key = 'ModDate']"
        >[PDFX4-INFO] Info dict must carry /ModDate (ISO 15930-7 §6.2.6).</sch:assert>
      <sch:assert test="entry[@key = 'Trapped']"
        >[PDFX4-INFO] Info dict must carry /Trapped (ISO 15930-7 §6.2.6).</sch:assert>
    </sch:rule>
  </sch:pattern>

  <!-- ===================================================================
       5. XMP — PDF/X-4 (ISO 15930-7 §6.2.4 / NPES pdfxid schema) mandates
          the XMP packet declare pdfxid:GTS_PDFXVersion = "PDF/X-4" and
          NOT claim PDF/A via the pdfaid: schema (claiming both would make
          the document validate against PDF/A-4's contradictory rules).
          The feature report inlines the raw XMP under metadata/xmpPackage,
          so we assert on the descendant element names.
       =================================================================== -->
  <sch:pattern name="pdfx4-xmp-pdfxid">
    <sch:rule context="/report/jobs/job/featuresReport/metadata/xmpPackage">
      <sch:assert test=".//*[local-name() = 'GTS_PDFXVersion'] = 'PDF/X-4'"
        >[PDFX4-XMP] XMP must declare pdfxid:GTS_PDFXVersion = "PDF/X-4" (ISO 15930-7 §6.2.4); got "<sch:value-of select=".//*[local-name() = 'GTS_PDFXVersion']"/>".</sch:assert>
      <sch:assert test="not(.//*[starts-with(name(), 'pdfaid:')])"
        >[PDFX4-XMP] XMP must NOT carry any pdfaid: PDF/A identification element — this engine does not claim PDF/A (DEVIATIONS Issue 107.C).</sch:assert>
    </sch:rule>
  </sch:pattern>

</sch:schema>
