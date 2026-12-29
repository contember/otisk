# `crates/otisk/assets`

- [`icc/`](./icc/): a copy of the bundled ICC profiles (sRGB, Coated
  FOGRA39, U.S. Web Coated SWOP substitute), used by this crate's tests.
  The copy the engine embeds is in `crates/otisk-color/assets/icc/`, once
  for the whole engine (`otisk-pdf` reads it from there); `icc/README.md`
  has their provenance and licences.
- [`synth/`](./synth/): the scripts that synthesise the first-party test
  fonts `MorxTest-Regular.ttf` and `CFFTest-Regular.otf`.

The bundled fonts themselves live in
[`crates/otisk-text/assets/`](../../otisk-text/assets/): the licence
notice is its `README.md`, and provenance and update instructions are in
its [`FONTS.md`](../../otisk-text/assets/FONTS.md).
