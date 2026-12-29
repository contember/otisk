# How otisk is checked with veraPDF

otisk writes PDF/X-4 by default and PDF/A-2b on request. This page explains
how both are checked with [veraPDF](https://verapdf.org/), why the PDF/X-4
check needs three gates, and what those gates do not prove.

| Output | Check | Expected result |
|---|---|---|
| PDF/X-4 | allow-list over `verapdf -f 4` | only the six rules listed below fail |
| PDF/X-4 | Policy `xtask/pdfx4.policy.sch` over the feature report | `failedChecks="0"` |
| PDF/X-4 | profile `xtask/pdfx4-profile.xml` through `verapdf -p` | `failedRules="0"` |
| PDF/A-2b | `verapdf -f 2b` | `failedRules="0"`, `isCompliant="true"` |

Run them on one file with `xtask/verapdf.sh`. In CI the `verapdf-preflight`
job runs the matching Rust tests, `crates/otisk/tests/verapdf_*.rs` (feature
`verapdf`). Those tests skip silently when `verapdf` is not on `PATH`.

## Why veraPDF reports 6 failures

veraPDF ships profiles for PDF/A, PDF/UA and WTPDF. **It does not ship a
PDF/X-4 profile** (`verapdf -l` lists what it has). The closest one is
PDF/A-4, which shares the OutputIntent, XMP and font-embedding clauses with
PDF/X-4 but contradicts it in these places:

| veraPDF rule | What it says | Why PDF/X-4 disagrees |
|---|---|---|
| 6.1.2 test 1 | Header must be `%PDF-2.n` | PDF/X-4 (ISO 15930-7:2010) is based on PDF 1.x; otisk writes 1.7. |
| 6.1.3 test 4 | Info dict forbidden in the trailer unless PieceInfo is present | PDF/X-4 requires the Info dict. |
| 6.1.3 test 5 | Info dict shall only contain ModDate | PDF/X-4 requires Title, Creator, Producer, CreationDate, ModDate and Trapped. |
| 6.7.3 test 1 | XMP must contain the PDF/A identification schema | PDF/X-4 identifies itself in another namespace (`pdfxid:`). A file that is not PDF/A must not claim to be. |
| 6.2.4.2 test 3 | ICCBased CMYK shall not match the OutputIntent profile | In PDF/X-4 page content may use the same colour space as the destination. |
| 6.2.4.3 test 3 | `DeviceCMYK` only with a PDF/A `GTS_PDFA1` OutputIntent (or a CMYK transparency blending space) | PDF/X-4 declares its intent as `GTS_PDFX`, which this check does not see. |

**These six rules are the allow-list.** Both `xtask/verapdf.sh` and
`crates/otisk/tests/verapdf_preflight.rs` read the report per failed rule and
compare its clause and test number with the list. Any other failed rule breaks
the build. The number of failed *checks* does not matter: a page with more
CMYK fills fails 6.2.4.3 more often, and that says nothing new. Keep the table
above, `ALLOW_LIST` in the test and `ALLOW_LIST` in the script in sync.

## The direct PDF/X-4 gate

The allow-list is a negative proof: it says that every rule we fail is a known
contradiction. It does not assert what PDF/X-4 requires and PDF/A-4 does not.
A header changed from `%PDF-1.7` to `%PDF-2.0`, for example, would make the
file *more* compliant with PDF/A-4.

`xtask/pdfx4.policy.sch` (Schematron) asserts the positive half over veraPDF's
feature report:

| Requirement | Element in the feature report | Pattern |
|---|---|---|
| header `%PDF-1.4` to `1.7` | `lowLevelInfo/pdfVersion` | `pdfx4-header-version` |
| OutputIntent `/S /GTS_PDFX` with a DestOutputProfile | `outputIntents/outputIntent` | `pdfx4-output-intent` |
| the profile's colour model is CMYK | `iccProfiles/iccProfile/dataColorSpace` | `pdfx4-dest-profile-colour-model` |
| six Info descriptors | `informationDict/entry/@key` | `pdfx4-info-descriptors` |
| XMP `pdfxid:GTS_PDFXVersion` is `PDF/X-4`, no `pdfaid:` | `metadata/xmpPackage` | `pdfx4-xmp-pdfxid` |

Two things to know when changing it:

- veraPDF's exit code is not the verdict. It is 1 whenever the PDF/A
  validation underneath fails, which it always does here. The gates read
  `failedChecks` from the report.
- The elements of the feature report are in no XML namespace, so the contexts
  have no prefix. The test for a missing `pdfaid:` uses `name()`, which keeps
  the prefix.

The feature report does not show the trailer `/Info` reference, the absence of
`/PieceInfo` and the blend space of each page's transparency group.
`crates/otisk/tests/pdfx4_strict_conformance.rs` pins those three in the bytes.

## The full PDF/X-4 validation profile

`xtask/pdfx4-profile.xml` is a validation profile of the same kind as
veraPDF's own. Run with `verapdf -p`, only its rules apply, so a conformant
file passes with no allow-list:

| Rule | Assertion on veraPDF's object model |
|---|---|
| 6.2.2 test 1 | `CosDocument`: header at offset 0, version 1.4 to 1.7 |
| 6.2.6 test 1 | `CosDocument.containsInfo == true` |
| 6.2.6 test 2 | `CosInfo`: Title, Creator, Producer, CreationDate and ModDate present |
| 6.2.6 test 3 | `CosInfo.size == 6` (the sixth is Trapped) |
| 6.2.4 test 1 | `PDOutputIntent.S == "GTS_PDFX"` with an embedded profile |
| 6.2.4 test 2 | `ICCOutputProfile.colorSpace == "CMYK"` |
| 6.2.4 test 3 | `MainXMPPackage.containsPDFAIdentification == false` |
| 6.2.5 test 1 | `PDPage`: no transparency, or a group with a colour space |

### veraPDF expression-engine quirks

A string property of the model compares correctly with a literal
(`S == "GTS_PDFX"`). A string *derived* from a property does not behave like a
JavaScript string: `keysString.split("&")` returns the right six segments, but
`keysString.indexOf("Title")`, `/Title/.test(keysString)` and comparing one of
the segments with a literal all return `false`. So the profile checks the Info
descriptors without searching in strings: five through their getters and
Trapped, which has none, by the count of six.

## The PDF/A-2b lane

veraPDF validates PDF/A-2b natively, so this gate is a plain pass or fail with
no allow-list, no Policy and no profile of our own.

The default PDF/X-4 output fails `-f 2b`, and must: it does not carry the
`pdfaid:` schema and its OutputIntent is `/GTS_PDFX`. With
`--conformance pdfa2b` the file carries `pdfaid:part`, `pdfaid:conformance` and
a `/GTS_PDFA1` OutputIntent instead.

## What this does not prove

The profile and the Policy are our reading of ISO 15930-7, not an official
validator. For a print job that depends on conformance, run the preflight your
print shop uses. [`acrobat-preflight-checklist.md`](./acrobat-preflight-checklist.md)
describes the manual check in Adobe Acrobat Pro.
