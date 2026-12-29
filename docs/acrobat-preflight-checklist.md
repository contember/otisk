# Adobe Acrobat Pro Preflight: PDF/X-4 manual acceptance

A recipe for checking otisk's PDF/X-4 output in Adobe Acrobat Pro. The goal is
**zero errors** (warnings permitted) from the "Convert to PDF/X-4" Preflight
profile on the `brand_brochure` fixture.

**No such pass has been recorded yet**: CI has no Acrobat license. The engine's
own preflight and veraPDF ([`verapdf.md`](./verapdf.md)) cover the same family
of rules in the meantime. If you have a license, running this is a welcome
contribution.

## 1. Fixture under test

| Field             | Value                                                                  |
|-------------------|------------------------------------------------------------------------|
| Fixture name      | `brand_brochure`                                                       |
| HTML              | `crates/otisk/tests/fixtures/visual/brand_brochure.html`               |
| CSS               | `crates/otisk/tests/fixtures/visual/brand_brochure.css`                |
| Assets            | `crates/otisk/tests/fixtures/visual/assets/logo.png`                   |
| Output intent     | `ColorProfile::Fogra39` (Coated FOGRA39, ISO 12647-2:2004 / Amd 1)     |
| Surfaces exercised| cmyk() + device-cmyk(), @color-profile, @spot-color, pure-black K-only, -gs-overprint-fill, mix-blend-mode, @page bleed + crop marks, untagged `<img>` + sRGB fallback |

The same fixture drives `tests/cmyk_deliverable.rs` and
`tests/verapdf_preflight.rs`.

## 2. Generate the PDF under test

The stylesheet names the profile as `CoatedFOGRA39.icc`, which the test harness
serves from the engine's own copy, so put one beside it first (and don't commit
it):

```bash
cp crates/otisk/assets/icc/CoatedFOGRA39.icc crates/otisk/tests/fixtures/visual/
cargo run -p otisk-cli -- render \
    crates/otisk/tests/fixtures/visual/brand_brochure.html \
    crates/otisk/tests/fixtures/visual/brand_brochure.css \
    --asset-dir crates/otisk/tests/fixtures/visual \
    --color-profile fogra39 \
    --out brand_brochure.pdf
```

The render is byte-deterministic, so everyone who runs this on the same commit
inspects the same file.

## 3. Run Acrobat Pro Preflight

1. Open `brand_brochure.pdf` in Adobe Acrobat Pro.
2. **Tools → Print Production → Preflight** (or `Ctrl/Cmd + Shift + X`).
3. In the Preflight dialog, switch to the **PDF Standards** tab.
4. Expand **Convert to PDF/X** and select **Convert to PDF/X-4**.
5. Click **Analyze** (not *Analyze and fix*: the goal is to inspect what the
   engine wrote, not to let Acrobat rewrite it).

Note the Acrobat version (**About Adobe Acrobat Pro**, with the build number).

## 4. Report the findings

Save the report via **Report → Save Report → PDF Report** and open an issue
with it, the Acrobat version and the otisk version. For each finding:

| Severity         | What to record                                                  |
|------------------|-----------------------------------------------------------------|
| **Error**        | The rule ID, Acrobat's verbatim message and the smallest document that triggers it. |
| **Warning**      | The rule, and whether the engine's own preflight (`--preflight warn`) reports the same thing. |
| **Information**  | Check that the values agree with what was asked for (e.g. `/Producer`, the output intent's name). |

## 5. The automated gates

Acrobat Preflight overlaps with these, but does not replace them:

| Gate                                   | Coverage                                                 | Where it runs               |
|----------------------------------------|----------------------------------------------------------|-----------------------------|
| `tests/verapdf_preflight.rs`, `tests/verapdf_pdfx4_profile.rs` | veraPDF, see [`verapdf.md`](./verapdf.md) | `--features verapdf`        |
| the engine's preflight                 | PDF/X-4 §6 rules, at render time                         | `--preflight warn` / `fail` |
| `tests/cmyk_deliverable.rs`            | the CMYK surfaces of `brand_brochure`                    | `--features visual_regression` |
| `tests/pdfx4_forbidden_annotations.rs` | PDF/X-4 §6.4 forbidden annotation subtypes               | always                      |
| `tests/acrobat_preflight_proxies.rs`   | byte-level checks of what Acrobat's PDF/X-4 profile trips on: `pdfxid:GTS_PDFXVersion`, no PDF/X-1a `GTS_PDFXConformance`, no PDF/A `pdfaid:part`, a valid `/Trapped` | always |

A rule that Acrobat flags and none of these catch belongs in the engine's own
preflight.
