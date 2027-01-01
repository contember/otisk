# Third-party notices

otisk itself is licensed under Apache-2.0, see [`LICENSE`](./LICENSE) and
[`NOTICE`](./NOTICE). The components and data listed here come from others and
keep their own terms.

This file is **generated** from the dependency graph with all features enabled.
Do not hand-edit it:

```text
UPDATE_NOTICES=1 cargo test -p otisk --test third_party_licenses
```

## Mozilla Public License 2.0 — source availability

The components listed under MPL-2.0 below are file-level copyleft. When you
receive an otisk binary (the `@otisk/preview` npm package, a release tarball, a
container image), you are entitled to the source of those components, including
any modifications otisk has made to their files.

otisk uses them **unmodified**, at the versions named below. Their
source is published by their authors and is obtainable at
`https://crates.io/crates/<crate>` for each. Should a future release modify any of those files,
the modified source must be published and this section updated to say where.

## Embedded assets

These are not packages — they are third-party *bytes* compiled into every
artifact with `include_bytes!`, so `cargo metadata` cannot see them and they
are inventoried by hand in `crates/otisk/tests/third_party_licenses.rs`.

| asset | licence | notice |
|---|---|---|
| `crates/assets/font…` — Noto Sans Regular + Bold | SIL OFL 1.1 | crates/otisk-text/assets/README.md |
| `crates/assets/NotoSans…` — Noto Sans Hebrew / Arabic / CJK JP (subset) / variable | SIL OFL 1.1 | crates/otisk-text/assets/README.md |
| `crates/assets/MorxTest…` — synthesised AAT `morx` test face — first-party, test-only | Apache-2.0 (otisk) | crates/otisk/assets/synth/ |
| `crates/assets/CFFTest…` — synthesised CFF test face — first-party, test-only | Apache-2.0 (otisk) | crates/otisk/assets/synth/ |
| `crates/assets/hyphenation/cs…` — Czech hyphenation patterns of hyph-cs (contember/hyph-cs, a9b15798), built into the `hyphenation` crate's bincode | CC BY 4.0 | crates/otisk-text/assets/hyphenation/cs-hyph-cs.NOTICE |
| `crates/assets/hyphenation/…` — TeX `hyph-utf8` pattern sets (en-us, en-gb, de-1996, fr), frozen as the bincode the `hyphenation` crate generates | MIT (en-gb, de-1996, fr); permissive notice of its author (en-us) | crates/otisk-text/assets/hyphenation/hyph-utf8.NOTICE |
| `crates/assets/icc/sRGB…` — sRGB IEC 61966-2.1 profile by Hewlett-Packard | HP's own: free to use and redistribute, unmodified only | crates/otisk-color/assets/icc/LICENSE-sRGB.txt |
| `crates/assets/icc/CoatedFOGRA39…` — Coated FOGRA39 (basICColor ISO Coated v2 300%) | zlib/libpng | crates/otisk-color/assets/icc/LICENSE-CoatedFOGRA39.txt |
| `crates/assets/icc/USWebCoatedSWOP…` — U.S. Web Coated SWOP v2 substitute (CGATS001 compact) | CC0 1.0 | crates/otisk-color/assets/icc/LICENSE-USWebCoatedSWOP.txt |
| `crates/svg2pdf/src/icc/…` — sRGB v4 and sGrey v4 compact profiles, embedded by the vendored svg2pdf | CC0 1.0 | crates/svg2pdf/NOTICE |

### Czech hyphenation patterns: CC BY 4.0

```text
hyph-cs: Czech hyphenation patterns, https://github.com/contember/hyph-cs
Generated from word forms of the Czech National Corpus, labelled by the rules of the
ÚJČ Internet Language Reference Book. Licence: CC BY 4.0,
https://creativecommons.org/licenses/by/4.0/
Contains data from: Český národní korpus: Srovnávací frekvenční seznamy.
Ústav Českého národního korpusu FF UK, Praha 2016. http://www.korpus.cz
Source: https://github.com/contember/hyph-cs, dist/hyph-cs.pat.txt at commit
a9b157980698b8f555ddaa5124761b5cccdb2b38, vendored unchanged as cs-hyph-cs.pat.
Modification: compiled into the `hyphenation` crate's bincode dictionary format
(Czech minima 2, 3; no exceptions).
Licence text: crates/otisk-text/assets/hyphenation/cs-hyph-cs.LICENSE and
https://creativecommons.org/licenses/by/4.0/legalcode. The patterns are provided
as-is, without warranties; see Section 5 of the licence.

hyph-cs: open Czech hyphenation patterns

The word forms, the labels derived from them and the generated patterns contain data from:

  Český národní korpus: Srovnávací frekvenční seznamy.
  Ústav Českého národního korpusu FF UK, Praha 2016. Dostupné z WWW: http://www.korpus.cz
  Licensed under Creative Commons Attribution 4.0 International (CC BY 4.0),
  https://creativecommons.org/licenses/by/4.0/

The word list was lowercased, filtered to Czech letters, merged by form and labelled with
hyphenation points; the patterns are generated from those labels.
```

### English, German and French hyphenation patterns

```text
American English, British English, German (1996) and French hyphenation patterns
from the TeX hyph-utf8 package, https://github.com/hyphenation/tex-hyphen, in
the compiled form published with the Rust `hyphenation` crate 0.8.4. The notices
below are those of the upstream pattern files.

en-us: hyph-en-us.tex
Copyright (C) 1990, 2004, 2005 Gerard D.C. Kuiken

    Copying and distribution of this file, with or without modification,
    are permitted in any medium without royalty provided the copyright
    notice and this notice are preserved.

en-gb: hyph-en-gb.tex
Copyright (C) 1992, 1996, 2005, 2016 Dominik Wujastyk, Graham Toal
MIT license, text below

de-1996: hyph-de-1996.tex
Copyright (c) 2013-2024 Stephan Hennig, Werner Lemberg, Günter Milde,
Sander van Geloven, Georg Pfeiffer, Gisbert W. Selke, Tobias Wendorf, Keno Wehr
MIT license, text below

fr: hyph-fr.tex
Copyright (C) 1994-2002 Daniel Flipo, Bernard Gaulle, 2016 Arthur Reutenauer
MIT license, text below

MIT license:

    Permission is hereby granted, free of charge, to any person obtaining a
    copy of this software and associated documentation files (the "Software"),
    to deal in the Software without restriction, including without limitation
    the rights to use, copy, modify, merge, publish, distribute, sublicense,
    and/or sell copies of the Software, and to permit persons to whom the
    Software is furnished to do so, subject to the following conditions:

    The above copyright notice and this permission notice shall be included in
    all copies or substantial portions of the Software.

    THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
    IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
    FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
    AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
    LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
    FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
    DEALINGS IN THE SOFTWARE.
```

### sRGB ICC profile

```text
Obtained from: http://www.srgb.com/usingsrgb.html

The file "sRGB Color Space Profile.icm" is:
Copyright (c) 1998 Hewlett-Packard Company

To anyone who acknowledges that the file "sRGB Color Space Profile.icm" 
is provided "AS IS" WITH NO EXPRESS OR IMPLIED WARRANTY:
permission to use, copy and distribute this file for any purpose is hereby 
granted without fee, provided that the file is not changed including the HP 
copyright notice tag, and that the name of Hewlett-Packard Company not be 
used in advertising or publicity pertaining to distribution of the software 
without specific, written prior permission.  Hewlett-Packard Company makes 
no representations about the suitability of this software for any purpose.
```

### Coated FOGRA39 ICC profile: zlib/libpng license

```text
Open Source Initiative OSI - The zlib/libpng License:Licensing
[OSI Approved License]
The zlib/libpng License

Copyright (c) 2007-2010, basICColor GmbH

This software is provided 'as-is', without any express or implied
warranty. In no event will the authors be held liable for any damages
arising from the use of this software.

Permission is granted to anyone to use this software for any purpose,
including commercial applications, and to alter it and redistribute it
freely, subject to the following restrictions:

1. The origin of this software must not be misrepresented; you must not
claim that you wrote the original software. If you use this software
in a product, an acknowledgment in the product documentation would be
appreciated but is not required.

2. Altered source versions must be plainly marked as such, and must not be
misrepresented as being the original software.

3. This notice may not be removed or altered from any source distribution.
```

### Fonts — SIL Open Font License 1.1, in full

OFL §2 requires this notice and the licence text to travel **with the font
bytes**, embedded or not, which is why it is reproduced here rather than
linked: this file is what ships in the npm package, the container images and
the release tarballs.

```text
Bundled font assets — SIL Open Font License 1.1
================================================

The fonts compiled into every otisk artifact (the engine binaries, the
container images, and the `@otisk/preview` WebAssembly bundle) are members of
the Noto family, published by Google and licensed under the SIL Open Font
License, Version 1.1. They are NOT covered by otisk's own licence: the OFL
governs them, and OFL §2 requires this notice and the licence text below to
travel with the font bytes wherever they go — including when embedded in a
binary or a `.wasm`.

Copyright notices
-----------------

As the fonts' own name tables state them (for the CJK subset, as the upstream
font does: subsetting dropped its name records).

  Noto Sans Regular            -> font.ttf
      Copyright 2015-2021 Google LLC. All Rights Reserved.
  Noto Sans Bold               -> font-bold.ttf
      Copyright 2015 Google Inc. All Rights Reserved.
  Noto Sans (variable)         -> NotoSans-VariableFont_wdth_wght.ttf
      Copyright 2022 The Noto Project Authors
      (https://github.com/notofonts/latin-greek-cyrillic)
  Noto Sans Hebrew Regular     -> NotoSansHebrew-Regular.ttf
      Copyright 2024 The Noto Project Authors
      (https://github.com/notofonts/hebrew)
  Noto Sans Arabic Regular     -> NotoSansArabic-Regular.ttf
      Copyright 2022 The Noto Project Authors
      (https://github.com/notofonts/arabic)
  Noto Sans CJK JP Regular     -> NotoSansCJKjp-Regular-subset.ttf
      © 2014-2021 Adobe (http://www.adobe.com/).

Noto is a trademark of Google LLC.

Modifications
-------------

`NotoSansCJKjp-Regular-subset.ttf` is a SUBSET of Noto Sans CJK JP Regular,
reduced with fontTools to the CJK upright-punctuation codepoints the vertical
writing-mode path needs. The subset is a Modified Version under the OFL and
stays under it; it is not sold by itself.

The two test-only faces in this directory (`MorxTest-Regular.ttf`,
`CFFTest-Regular.otf`) are synthesised by otisk's own tooling
(`crates/otisk/assets/synth/`), are not Noto derivatives, and are not shipped
in any artifact.

Licence text
------------

-----------------------------------------------------------
SIL OPEN FONT LICENSE Version 1.1 - 26 February 2007
-----------------------------------------------------------

PREAMBLE
The goals of the Open Font License (OFL) are to stimulate worldwide
development of collaborative font projects, to support the font creation
efforts of academic and linguistic communities, and to provide a free and
open framework in which fonts may be shared and improved in partnership
with others.

The OFL allows the licensed fonts to be used, studied, modified and
redistributed freely as long as they are not sold by themselves. The
fonts, including any derivative works, can be bundled, embedded, 
redistributed and/or sold with any software provided that any reserved
names are not used by derivative works. The fonts and derivatives,
however, cannot be released under any other type of license. The
requirement for fonts to remain under this license does not apply
to any document created using the fonts or their derivatives.

DEFINITIONS
"Font Software" refers to the set of files released by the Copyright
Holder(s) under this license and clearly marked as such. This may
include source files, build scripts and documentation.

"Reserved Font Name" refers to any names specified as such after the
copyright statement(s).

"Original Version" refers to the collection of Font Software components as
distributed by the Copyright Holder(s).

"Modified Version" refers to any derivative made by adding to, deleting,
or substituting -- in part or in whole -- any of the components of the
Original Version, by changing formats or by porting the Font Software to a
new environment.

"Author" refers to any designer, engineer, programmer, technical
writer or other person who contributed to the Font Software.

PERMISSION & CONDITIONS
Permission is hereby granted, free of charge, to any person obtaining
a copy of the Font Software, to use, study, copy, merge, embed, modify,
redistribute, and sell modified and unmodified copies of the Font
Software, subject to the following conditions:

1) Neither the Font Software nor any of its individual components,
in Original or Modified Versions, may be sold by itself.

2) Original or Modified Versions of the Font Software may be bundled,
redistributed and/or sold with any software, provided that each copy
contains the above copyright notice and this license. These can be
included either as stand-alone text files, human-readable headers or
in the appropriate machine-readable metadata fields within text or
binary files as long as those fields can be easily viewed by the user.

3) No Modified Version of the Font Software may use the Reserved Font
Name(s) unless explicit written permission is granted by the corresponding
Copyright Holder. This restriction only applies to the primary font name as
presented to the users.

4) The name(s) of the Copyright Holder(s) or the Author(s) of the Font
Software shall not be used to promote, endorse or advertise any
Modified Version, except to acknowledge the contribution(s) of the
Copyright Holder(s) and the Author(s) or with their explicit written
permission.

5) The Font Software, modified or unmodified, in part or in whole,
must be distributed entirely under this license, and must not be
distributed under any other license. The requirement for fonts to
remain under this license does not apply to any document created
using the Font Software.

TERMINATION
This license becomes null and void if any of the above conditions are
not met.

DISCLAIMER
THE FONT SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO ANY WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT
OF COPYRIGHT, PATENT, TRADEMARK, OR OTHER RIGHT. IN NO EVENT SHALL THE
COPYRIGHT HOLDER BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY,
INCLUDING ANY GENERAL, SPECIAL, INDIRECT, INCIDENTAL, OR CONSEQUENTIAL
DAMAGES, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
FROM, OUT OF THE USE OR INABILITY TO USE THE FONT SOFTWARE OR FROM
OTHER DEALINGS IN THE FONT SOFTWARE.
```

`crates/svg2pdf/` is a vendored copy of the Typst project's `svg2pdf`, MIT or
Apache-2.0, **with local modifications**. See `crates/svg2pdf/LICENSE-MIT`,
`crates/svg2pdf/LICENSE-APACHE`, `crates/svg2pdf/NOTICE` and
`crates/svg2pdf/CHANGELOG-LOCAL.md`, which lists every local patch.

`crates/usvg/` is a vendored copy of the Resvg Authors' `usvg`, MIT or
Apache-2.0, **with local modifications**. See `crates/usvg/LICENSE-MIT`,
`crates/usvg/LICENSE-APACHE`, `crates/usvg/NOTICE` and
`crates/usvg/CHANGELOG-LOCAL.md`, which lists every local patch.

`crates/resvg/` is a vendored copy of the Resvg Authors' `resvg`, MIT or
Apache-2.0, **with local modifications**. See `crates/resvg/LICENSE-MIT`,
`crates/resvg/LICENSE-APACHE`, `crates/resvg/NOTICE` and
`crates/resvg/CHANGELOG-LOCAL.md`, which lists every local patch.

## Components

### (Apache-2.0 OR MIT) AND BSD-3-Clause

- encoding_rs 0.8.35

### (MIT OR Apache-2.0) AND Unicode-3.0

- unicode-ident 1.0.24

### 0BSD OR MIT OR Apache-2.0

- adler2 2.0.1

### Apache-2.0

- ciborium 0.2.2
- ciborium-io 0.2.2
- ciborium-ll 0.2.2
- debugid 0.8.0
- normalize-line-endings 0.3.0
- sync_wrapper 1.0.2

### Apache-2.0 / MIT

- fnv 1.0.7

### Apache-2.0 AND ISC

- ring 0.17.14

### Apache-2.0 OR BSL-1.0

- ryu 1.0.23

### Apache-2.0 OR GPL-2.0-only

- self_cell 1.2.2

### Apache-2.0 OR ISC OR MIT

- hyper-rustls 0.27.9
- rustls 0.23.40
- rustls-native-certs 0.8.4

### Apache-2.0 OR MIT

- addr2line 0.26.1
- async-channel 2.5.0
- atomic-waker 1.1.2
- autocfg 1.5.0
- concurrent-queue 2.5.0
- criterion 0.5.1
- equivalent 1.0.2
- event-listener 5.4.1
- event-listener-strategy 0.5.4
- fastrand 2.4.1
- fluent-bundle 0.16.0
- fluent-langneg 0.13.1
- fluent-syntax 0.12.0
- idna_adapter 1.2.2
- indexmap 2.14.0
- intl-memoizer 0.5.3
- kurbo 0.12.0
- kurbo 0.13.1
- object 0.39.1
- parking 2.2.1
- pin-project-lite 0.2.17
- rustc-hash 2.1.2
- simplecss 0.2.2
- svgtypes 0.16.1
- tinytemplate 1.2.1
- utf8_iter 1.0.4
- utf8parse 0.2.2
- uuid 1.23.1
- zeroize 1.8.2

### Apache-2.0 WITH LLVM-exception

- cranelift-assembler-x64 0.131.1
- cranelift-assembler-x64-meta 0.131.1
- cranelift-bforest 0.131.1
- cranelift-bitset 0.131.1
- cranelift-codegen 0.131.1
- cranelift-codegen-meta 0.131.1
- cranelift-codegen-shared 0.131.1
- cranelift-control 0.131.1
- cranelift-entity 0.131.1
- cranelift-frontend 0.131.1
- cranelift-isle 0.131.1
- cranelift-native 0.131.1
- cranelift-srcgen 0.131.1
- pulley-interpreter 44.0.1
- pulley-macros 44.0.1
- regalloc2 0.15.1
- target-lexicon 0.13.5
- wasmtime 44.0.1
- wasmtime-environ 44.0.1
- wasmtime-internal-cache 44.0.1
- wasmtime-internal-component-macro 44.0.1
- wasmtime-internal-component-util 44.0.1
- wasmtime-internal-core 44.0.1
- wasmtime-internal-cranelift 44.0.1
- wasmtime-internal-fiber 44.0.1
- wasmtime-internal-jit-debug 44.0.1
- wasmtime-internal-jit-icache-coherence 44.0.1
- wasmtime-internal-unwinder 44.0.1
- wasmtime-internal-versioned-export-macros 44.0.1
- wasmtime-internal-winch 44.0.1
- wasmtime-internal-wit-bindgen 44.0.1
- winch-codegen 44.0.1

### Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT

- linux-raw-sys 0.12.1
- rustix 1.1.4
- wasi 0.11.1+wasi-snapshot-preview1
- wasip2 1.0.3+wasi-0.2.9
- wasip3 0.4.0+wasi-0.3.0-rc-2026-01-06
- wasm-compose 0.246.2
- wasm-encoder 0.244.0
- wasm-encoder 0.246.2
- wasm-encoder 0.248.0
- wasm-metadata 0.244.0
- wasmparser 0.244.0
- wasmparser 0.246.2
- wasmparser 0.248.0
- wasmprinter 0.246.2
- wast 248.0.0
- wat 1.248.0
- wit-bindgen 0.51.0
- wit-bindgen 0.57.1
- wit-bindgen-core 0.51.0
- wit-bindgen-rust 0.51.0
- wit-bindgen-rust-macro 0.51.0
- wit-component 0.244.0
- wit-parser 0.244.0
- wit-parser 0.246.2

### Apache-2.0/MIT

- console_error_panic_hook 0.1.7
- hyphenation 0.8.4
- hyphenation_commons 0.8.4
- intl_pluralrules 7.0.2
- postscript 0.14.1

### BSD-2-Clause

- arrayref 0.3.9

### BSD-2-Clause OR Apache-2.0 OR MIT

- zerocopy 0.8.48
- zerocopy-derive 0.8.48

### BSD-2-Clause OR MIT OR Apache-2.0

- mach2 0.4.3

### BSD-3-Clause

- alloc-no-stdlib 3.0.0
- alloc-stdlib 0.3.0
- subtle 2.6.1
- tiny-skia 0.12.0
- tiny-skia-path 0.12.0

### BSD-3-Clause OR Apache-2.0

- moxcms 0.8.1
- pxfm 0.1.29

### BSD-3-Clause/MIT

- brotli-decompressor 6.0.0

### CDLA-Permissive-2.0

- webpki-roots 0.26.11
- webpki-roots 1.0.7

### GPL-2.0-only OR BSD-3-Clause

- ittapi 0.4.0
- ittapi-sys 0.4.0

### ISC

- libloading 0.9.0
- rustls-webpki 0.103.13
- untrusted 0.9.0

### MIT

- adobe-cmap-parser 0.4.1
- axum 0.8.9
- axum-core 0.5.6
- bincode 1.3.3
- bytes 1.11.1
- cfg_aliases 0.2.1
- color_quant 1.1.0
- core_maths 0.1.1
- crunchy 0.2.4
- derive_more 2.1.1
- derive_more-impl 2.1.1
- difflib 0.4.0
- ecb 0.1.2
- float-cmp 0.10.0
- float-cmp 0.9.0
- fontconfig-parser 0.5.8
- fontdb 0.23.0
- generic-array 0.14.7
- grid 1.0.1
- h2 0.4.15
- http-body 1.0.1
- http-body-util 0.1.3
- hyper 1.10.1
- hyper-util 0.1.20
- image-compare 0.5.0
- imagesize 0.14.0
- is-terminal 0.4.17
- libm 0.2.16
- libredox 0.1.16
- lopdf 0.42.0
- matchers 0.2.0
- mio 1.2.1
- new_debug_unreachable 1.0.6
- nom 8.0.0
- nu-ansi-term 0.50.3
- oorandom 11.1.5
- pdf-extract 0.12.1
- phf 0.13.1
- phf_codegen 0.13.1
- phf_generator 0.13.1
- phf_macros 0.13.1
- phf_shared 0.11.3
- phf_shared 0.13.1
- piston-float 1.0.1
- pom 1.1.0
- precomputed-hash 0.1.1
- quick-xml 0.39.4
- redox_syscall 0.5.18
- redox_users 0.4.6
- rgb 0.8.53
- rustybuzz 0.20.1
- schannel 0.1.29
- sharded-slab 0.1.7
- simd-adler32 0.3.9
- slab 0.4.12
- strict-num 0.1.1
- strsim 0.11.1
- synstructure 0.13.2
- taffy 0.10.1
- termtree 0.5.1
- tokio 1.52.3
- tokio-macros 2.7.0
- tokio-util 0.7.18
- tower 0.5.3
- tower-http 0.6.11
- tower-layer 0.3.3
- tower-service 0.3.3
- tracing 0.1.44
- tracing-attributes 0.1.31
- tracing-core 0.1.36
- tracing-log 0.2.0
- tracing-subscriber 0.3.23
- try-lock 0.2.5
- type1-encoding-parser 0.1.1
- valuable 0.1.1
- vecmath 1.0.0
- want 0.3.1
- winnow 0.7.15
- winnow 1.0.2
- xmlwriter 0.1.0
- zmij 1.0.21
- zstd 0.13.3

### MIT / Apache-2.0

- euclid 0.20.14
- futf 0.1.5

### MIT AND BSD-3-Clause

- matchit 0.8.4

### MIT OR Apache-2.0

- aes 0.8.4
- allocator-api2 0.2.21
- anes 0.1.6
- anstream 1.0.0
- anstyle 1.0.14
- anstyle-parse 1.0.0
- anstyle-query 1.1.5
- anstyle-wincon 3.0.11
- anyhow 1.0.102
- arbitrary 1.4.2
- arrayvec 0.7.6
- assert_cmd 2.2.2
- async-trait 0.1.89
- base64 0.22.1
- bitflags 2.13.2
- block-buffer 0.10.4
- block-padding 0.3.3
- bstr 1.12.1
- bumpalo 3.20.2
- cast 0.3.0
- cbc 0.1.2
- cc 1.2.62
- cff-parser 0.2.0
- cfg-if 1.0.4
- chacha20 0.10.0
- chrono 0.4.44
- cipher 0.4.4
- clap 4.6.1
- clap_builder 4.6.0
- clap_derive 4.6.1
- clap_lex 1.1.0
- cobs 0.3.0
- colorchoice 1.0.5
- core-foundation 0.10.1
- core-foundation-sys 0.8.7
- cpp_demangle 0.4.5
- cpufeatures 0.2.17
- cpufeatures 0.3.0
- crc32fast 1.5.0
- crossbeam-deque 0.8.6
- crossbeam-epoch 0.9.18
- crossbeam-utils 0.8.21
- crypto-common 0.1.7
- data-url 0.3.2
- digest 0.10.7
- directories-next 2.0.0
- dirs-sys-next 0.1.2
- displaydoc 0.2.5
- dtoa 1.0.11
- either 1.15.0
- embedded-io 0.4.0
- embedded-io 0.6.1
- errno 0.3.14
- euclid 0.22.14
- fdeflate 0.3.7
- find-msvc-tools 0.1.9
- flate2 1.1.9
- font-types 0.10.1
- form_urlencoded 1.2.2
- futures 0.3.32
- futures-channel 0.3.32
- futures-core 0.3.32
- futures-executor 0.3.32
- futures-io 0.3.32
- futures-macro 0.3.32
- futures-sink 0.3.32
- futures-task 0.3.32
- futures-util 0.3.32
- fxprof-processed-profile 0.8.1
- getrandom 0.2.17
- getrandom 0.3.4
- getrandom 0.4.2
- gif 0.14.2
- gimli 0.33.0
- half 2.7.1
- hashbrown 0.15.5
- hashbrown 0.16.1
- hashbrown 0.17.1
- heck 0.5.0
- hermit-abi 0.5.2
- html5ever 0.39.0
- http 1.4.2
- httparse 1.10.1
- httpdate 1.0.3
- humantime 2.3.0
- iana-time-zone 0.1.65
- iana-time-zone-haiku 0.1.2
- idna 1.1.0
- image 0.25.10
- image-webp 0.2.4
- image_hasher 3.1.1
- inout 0.1.4
- ipnet 2.12.0
- is_terminal_polyfill 1.70.2
- itertools 0.14.0
- itoa 1.0.18
- jobserver 0.1.34
- jpeg-decoder 0.3.2
- js-sys 0.3.98
- lazy_static 1.5.0
- leb128fmt 0.1.0
- libc 0.2.186
- lock_api 0.4.14
- log 0.4.29
- markup5ever 0.39.0
- maybe-owned 0.3.4
- md-5 0.10.6
- memfd 0.6.5
- memmap2 0.9.10
- mime 0.3.17
- num-complex 0.4.6
- num-integer 0.1.46
- num-traits 0.2.19
- once_cell 1.21.4
- once_cell_polyfill 1.70.2
- openssl-probe 0.2.1
- parking_lot 0.12.5
- parking_lot_core 0.9.12
- pdf-writer 0.14.0
- pdfium-render 0.9.1
- percent-encoding 2.3.2
- petgraph 0.6.5
- pkg-config 0.3.33
- png 0.18.1
- polycool 0.4.0
- postcard 1.1.3
- ppv-lite86 0.2.21
- predicates 3.1.4
- predicates-core 1.0.10
- predicates-tree 1.0.13
- prettyplease 0.2.37
- primal-check 0.3.4
- proc-macro2 1.0.106
- quinn 0.11.9
- quinn-proto 0.11.14
- quinn-udp 0.5.14
- quote 1.0.45
- rand 0.10.1
- rand 0.9.4
- rand_chacha 0.9.0
- rand_core 0.10.1
- rand_core 0.9.5
- rayon 1.12.0
- rayon-core 1.13.0
- read-fonts 0.35.0
- regex 1.12.3
- regex-automata 0.4.14
- regex-syntax 0.8.10
- reqwest 0.12.28
- roxmltree 0.20.0
- roxmltree 0.21.1
- rustc_version 0.4.1
- rustdct 0.7.1
- rustfft 6.4.1
- rustls-pki-types 1.14.1
- rustversion 1.0.22
- scopeguard 1.2.0
- security-framework 3.7.0
- security-framework-sys 2.17.0
- semver 1.0.28
- serde 1.0.228
- serde_core 1.0.228
- serde_derive 1.0.228
- serde_json 1.0.149
- serde_path_to_error 0.1.20
- serde_spanned 1.1.1
- servo_arc 0.4.3
- sha2 0.10.9
- shlex 1.3.0
- signal-hook-registry 1.4.8
- skrifa 0.37.0
- smallvec 1.15.1
- socket2 0.6.4
- stable_deref_trait 1.2.1
- strength_reduce 0.2.4
- string_cache 0.8.9
- string_cache 0.9.0
- string_cache_codegen 0.6.1
- subsetter 0.2.3
- syn 2.0.117
- tempfile 3.27.0
- tendril 0.5.0
- thiserror 1.0.69
- thiserror 2.0.18
- thiserror-impl 1.0.69
- thiserror-impl 2.0.18
- thread_local 1.1.9
- tokio-rustls 0.26.4
- toml 0.9.12+spec-1.1.0
- toml_datetime 0.7.5+spec-1.1.0
- toml_parser 1.1.2+spec-1.1.0
- toml_writer 1.1.1+spec-1.1.0
- transpose 0.2.3
- ttf-parser 0.25.1
- typenum 1.20.0
- unic-langid 0.9.6
- unic-langid-impl 0.9.6
- unicode-bidi 0.3.18
- unicode-normalization 0.1.25
- unicode-script 0.5.8
- unicode-width 0.2.2
- unicode-xid 0.2.6
- ureq 2.12.1
- url 2.5.8
- utf-8 0.7.6
- utf16string 0.2.0
- wasm-bindgen 0.2.121
- wasm-bindgen-futures 0.4.71
- wasm-bindgen-macro 0.2.121
- wasm-bindgen-macro-support 0.2.121
- wasm-bindgen-shared 0.2.121
- wasm-streams 0.4.2
- web-sys 0.3.98
- web-time 1.1.0
- web_atoms 0.2.4
- weezl 0.1.12
- windows-core 0.62.2
- windows-implement 0.60.2
- windows-interface 0.59.3
- windows-link 0.2.1
- windows-result 0.4.1
- windows-strings 0.5.1
- windows-sys 0.52.0
- windows-sys 0.61.2
- windows-targets 0.52.6
- windows_aarch64_gnullvm 0.52.6
- windows_aarch64_msvc 0.52.6
- windows_i686_gnu 0.52.6
- windows_i686_gnullvm 0.52.6
- windows_i686_msvc 0.52.6
- windows_x86_64_gnu 0.52.6
- windows_x86_64_gnullvm 0.52.6
- windows_x86_64_msvc 0.52.6
- write-fonts 0.43.0
- zstd-safe 7.2.4

### MIT OR Apache-2.0 OR LGPL-2.1-or-later

- r-efi 5.3.0
- r-efi 6.0.0

### MIT OR Apache-2.0 OR Zlib

- lru-slab 0.1.2
- tinyvec_macros 0.1.1
- zune-core 0.5.1
- zune-jpeg 0.5.15

### MIT OR Zlib OR Apache-2.0

- miniz_oxide 0.8.9

### MIT/Apache-2.0

- android_system_properties 0.1.5
- console_log 1.0.0
- criterion-plot 0.5.0
- fixedbitset 0.4.2
- id-arena 2.3.0
- itertools 0.10.5
- mac 0.1.1
- object_store 0.13.2
- quick-error 2.0.1
- rangemap 1.7.1
- rustc-demangle 0.1.27
- serde_urlencoded 0.7.1
- siphasher 1.0.3
- stringprep 0.1.5
- tendril 0.4.3
- type-map 0.5.1
- unicode-bidi-mirroring 0.4.0
- unicode-ccc 0.4.0
- unicode-properties 0.1.4
- unicode-vo 0.1.0
- version_check 0.9.5
- wait-timeout 0.2.1
- winapi 0.3.9
- winapi-i686-pc-windows-gnu 0.4.0
- winapi-x86_64-pc-windows-gnu 0.4.0
- zstd-sys 2.0.16+zstd.1.5.7

### MPL-2.0

- cssparser 0.37.0
- cssparser-macros 0.7.0
- dtoa-short 0.3.5
- selectors 0.38.0

### Unicode-3.0

- icu_collections 2.2.0
- icu_locale_core 2.2.0
- icu_normalizer 2.2.0
- icu_normalizer_data 2.2.0
- icu_properties 2.2.0
- icu_properties_data 2.2.0
- icu_provider 2.2.0
- litemap 0.8.2
- potential_utf 0.1.5
- tinystr 0.8.3
- writeable 0.6.3
- yoke 0.8.2
- yoke-derive 0.8.2
- zerofrom 0.1.7
- zerofrom-derive 0.1.7
- zerotrie 0.2.4
- zerovec 0.11.6
- zerovec-derive 0.11.3

### Unlicense OR MIT

- aho-corasick 1.1.4
- byteorder 1.5.0
- byteorder-lite 0.1.0
- memchr 2.8.0
- termcolor 1.4.1
- winapi-util 0.1.11

### Unlicense/MIT

- fst 0.4.7
- same-file 1.0.6
- walkdir 2.5.0

### Zlib

- foldhash 0.1.5
- foldhash 0.2.0
- slotmap 1.1.1

### Zlib OR Apache-2.0 OR MIT

- bytemuck 1.25.0
- bytemuck_derive 1.10.2
- tinyvec 1.11.0

