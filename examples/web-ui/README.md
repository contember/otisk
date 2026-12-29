# otisk web UI example

This is a static browser console that shows the intended product surface for
the Rust engine:

- edit HTML and CSS side by side,
- edit predefined poster fields such as title, image URL, caption, CTA and
  accent color,
- preview an A4 print page in the browser,
- show diagnostics and the render pipeline,
- compare a browser-render hash with a server-render hash,
- expose a drop-in adapter for a future `wasm-bindgen` bundle,
- **switch between the gallery presets** (book, invoice, brochure, paper,
  letterhead, vertical-jp, business-card, data-table, contract, poster,
  report-with-notes) via the source dropdown — see "Gallery presets"
  below.

Run it from the repository root:

```sh
python3 -m http.server 4173 --directory examples/web-ui
```

Then open <http://localhost:4173>.

The current repository does not ship a production WASM binding crate yet. If a
bundle is later built at `examples/web-ui/pkg/gs_otisk_wasm.js` and exports a
`render_pdf(html, css, margin_mm)` function returning PDF bytes, the UI will use
it automatically. Until then it runs in preview-adapter mode and uses browser
layout for the visual proof.

For server parity, expose a local `POST /render` endpoint that accepts:

```json
{ "html": "<!doctype html>...", "css": "body { font-size: 12pt; }", "margin_mm": 18 }
```

and returns `application/pdf` bytes from the native `Engine::render` path. The
console hashes those bytes against the browser result.

## Gallery presets (Issue 160 Phase C)

The source dropdown carries two `<optgroup>` sections:

- **Console demos** — the four built-in field-bound poster / production-sheet /
  brand-card / diagnostics templates that ship with the original web-ui bundle.
- **Gallery presets** — populated at boot from
  [`presets/manifest.json`](./presets/manifest.json). Each preset entry maps to
  one of the directories under
  [`examples/<slug>/`](../) and ships the same HTML / CSS source under
  [`presets/<slug>.{html,css}`](./presets/). Selecting a preset replaces the
  editor contents with the preset's source so the browser console renders
  byte-for-byte the same input the Rust runner does.

The preset payloads are plain copies of the example sources — keeping them in
this directory means the static console works without any cross-origin or
file:// fetch awkwardness. When an example HTML / CSS source changes, refresh
the matching preset payload by re-copying from `examples/<slug>/`.

The presets available out of the box:

| Slug                 | Description                                                          |
|----------------------|----------------------------------------------------------------------|
| `invoice`            | Single-page invoice with line-item table + totals.                   |
| `brand-brochure`     | Two-page CMYK brochure (FOGRA39 output intent).                      |
| `paper`              | Scientific paper with `float: footnote` + `flow-into: endnotes`.     |
| `letterhead`         | A4 letterhead with 3 mm bleed + crop marks.                          |
| `vertical-jp`        | `writing-mode: vertical-rl` Japanese document.                       |
| `business-card`      | 3.5in x 2in front + back card with bleed (Phase C).                  |
| `data-table`         | Quarterly revenue datasheet with CMYK accents (Phase C).             |
| `contract`           | Multi-page legal agreement with numbered clauses (Phase C).          |
| `poster`             | A2 poster with 5 mm bleed + 96 pt headline (Phase C).                |
| `report-with-notes`  | Quarterly business report with footnotes + endnotes (Phase C).       |

The console's existing render-browser / compare-server / diagnostics surfaces
all work against any preset; the only difference is that the field-binding
form (kicker / title / accent / etc.) is hidden when a preset is active —
presets ship as ready-to-render documents rather than templated shells.

