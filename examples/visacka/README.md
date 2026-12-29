# Name-tag badge

A name tag ("visačka" in Czech) for an invented event, *Otisk Days*:
**100 × 80 mm**, 3 mm bleed, crop marks, black background.

```sh
cargo example visacka
# writes examples/visacka/output.pdf
```

## What it demonstrates

- **`@page` with a custom trim, `bleed` and `marks: crop`**, the smallest page
  in the gallery.
- **A PDF placed as an image.** `<img src="assets/otisk-days-white.pdf">`
  places the logo's page as vector art, not as a bitmap. See
  [`docs/api-reference.md` § Supported formats](../../docs/api-reference.md#supported-formats).
- **CMYK output.** The logo paints in DeviceCMYK (`0 0 0 0 K`, white in ink).
  A CMYK page is only accepted under a CMYK output intent; under the default
  sRGB one the engine refuses it with `W0039 PdfImageRejected`. `example.toml`
  therefore sets `color_profile = "fogra39"`.
- **CFF outlines through `@font-face`**: Source Sans 3 Regular and Bold (`.otf`).
- **`position: absolute` layers**: artwork, logo, lanyard hole, name.

## Files

| File | What it is |
|---|---|
| `visacka.html`, `visacka.css` | the badge |
| `data.json` | the name and company in the HTML, as a template would get them |
| `example.toml` | the output intent |
| `assets/rings.png` | the artwork, rendered from `assets/rings.svg` |
| `assets/otisk-days-white.pdf` | the logo |
| `assets/SourceSans3-*.otf` | the typeface |

## Sources and licenses

The event, the person and the company are invented. The artwork and the logo
were made for this example and are under otisk's own license (Apache-2.0).
Source Sans 3 is © Adobe, SIL Open Font License 1.1, see
[`assets/SourceSans3-LICENSE.md`](./assets/SourceSans3-LICENSE.md); it comes
from [adobe-fonts/source-sans](https://github.com/adobe-fonts/source-sans).

`chrome.pdf` is the same page printed by headless Chrome for comparison
(`xtask/regen-example-chrome.sh visacka`). Chrome has no bleed, no crop marks
and no CMYK, and does not draw a PDF in an `<img>`, so there the logo is
missing.
