//! Render-time configuration: locale, color profile, resource limits, page
//! geometry.
//!
//! Defaults match `SPECIFICATION.md` §3.8 (resource limits) and §4.1
//! (performance targets / memory budget). The intent is that
//! [`RenderOptions::default`] produces a configuration safe for untrusted
//! input out of the box.
//!
//! Issue 33 (Phase 2) widened the page-geometry surface from the Phase 1
//! "single A4 + uniform mm margin" pair to the trio of [`PageSize`],
//! [`Orientation`], and [`Margins`]; the previous `margins_mm: f32`
//! field is gone, `crate::EngineBuilder::with_margins_mm` now writes
//! through the new [`Margins`] field via [`Margins::uniform_mm`].
//!
//! Issue 34 (`@page` rule support) further turned each of the three
//! page-geometry fields into an `Option<...>` so the pipeline can tell
//! apart "the builder explicitly set this" from "use the default, but
//! let an `@page` rule override". `None` means "default; @page may
//! override"; `Some(v)` means "builder explicit; @page loses". The
//! precedence stack the pipeline applies on every render is therefore:
//!
//!   1. explicit builder call (`Some(v)` in the corresponding `Option`),
//!   2. first `@page` rule in the stylesheet (Phase 2 ignores any
//!      page selector and applies to all pages),
//!   3. hard-coded Phase 1 default (A4 portrait, 25 mm uniform).
//!
//! ## Asset resolver placement (Issue 32 / Issue 115)
//!
//! The `crate::asset::AssetResolver` does **not** live on this
//! struct — it sits on `crate::Engine` itself, alongside the
//! immutable `RenderOptions`. The split keeps `RenderOptions: Clone`
//! (the resolver is `Box<dyn AssetResolver>` and therefore not
//! cheaply cloneable) and lets the engine hand a `&dyn AssetResolver`
//! to the pipeline without going through the options struct. Issue 115
//! widens the wasm-bindgen surface to accept a JS-side resolver and
//! adapts it into the same `Box<dyn AssetResolver>` the
//! `crate::EngineBuilder::with_asset_resolver` method takes — the
//! native side is unchanged.

use otisk_diag::Locale;
use otisk_geom::{Margins, Orientation, PageSize};

/// Severity level driving how the engine reacts to a preflight report.
/// Default is [`PreflightLevel::None`] (the pass does not run at all —
/// preserves the WASM-parity byte-identical baseline).
///
/// Lives here (the engine config surface) rather than in the pdf emitter:
/// it is a `RenderOptions` field that flows *into* the emitter, so keeping
/// it in the options crate lets the emitter depend on it downward. The
/// `Fail` path aborts the render with `RenderError::Preflight`; the pdf
/// emitter's `PreflightReport` carries the failed rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PreflightLevel {
    /// Skip preflight entirely. The engine emits the PDF exactly as it did
    /// pre-Issue-104. Default.
    #[default]
    None,
    /// Run preflight, log findings via stderr, but never fail the render.
    /// The PDF bytes are returned regardless.
    Warn,
    /// Run preflight; on any failed rule, abort the render with
    /// `RenderError::Preflight`.
    Fail,
}

impl PreflightLevel {
    /// The names [`PreflightLevel::parse_lenient`] accepts, one per
    /// variant, for the error messages of the surfaces that call it.
    pub const NAMES: &'static [&'static str] = &["none", "warn", "fail"];

    /// Parse a preflight-level name leniently (ASCII case-insensitive).
    ///
    /// The single source of truth for the `none` / `warn` / `fail`
    /// vocabulary. Both request surfaces that accept a preflight string —
    /// today only the HTTP server's `POST /render` body — call through
    /// here rather than hand-rolling the match, so the preview and final
    /// render can never drift onto different spellings (review
    /// consolidation: the string→enum table lived in
    /// `otisk-server/src/routes/render.rs` before this).
    ///
    /// | input (any case) | maps to                  |
    /// |------------------|--------------------------|
    /// | `"none"`         | [`PreflightLevel::None`]  |
    /// | `"warn"`         | [`PreflightLevel::Warn`]  |
    /// | `"fail"`         | [`PreflightLevel::Fail`]  |
    /// | anything else    | `None`                    |
    ///
    /// Returns `None` for an unknown name; the caller owns the error
    /// contract (the server turns `None` into a `400` carrying the
    /// offending input).
    #[must_use]
    pub fn parse_lenient(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "warn" => Some(Self::Warn),
            "fail" => Some(Self::Fail),
            _ => None,
        }
    }
}

/// Output color profile.
///
/// Phase 1 shipped [`ColorProfile::SrgbOnly`] only; Issue 74 (Phase 4)
/// added the two CMYK output intents [`ColorProfile::Fogra39`] and
/// [`ColorProfile::SwopV2`]. Selecting a CMYK variant flips the PDF
/// emitter into DeviceCMYK mode: the `/OutputIntent` dict declares the
/// CMYK profile, the content-stream operators become `k` / `K` (in
/// place of `rg` / `RG`), and the bundled FOGRA39 / SWOP v2 ICC profile
/// is embedded as the `DestOutputProfile`.
///
/// Deliberately **exhaustive** (no `#[non_exhaustive]`): the pipeline maps
/// every variant to a specific PDF `OutputIntent`, so a new profile must be
/// a compile error there (forcing the output-intent mapping) rather than
/// silently falling through. This is an internal `publish = false` crate,
/// so there is no external-semver reason to keep the enum open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorProfile {
    /// sRGB only — Phase 1+ default. DeviceRGB content stream + sRGB
    /// IEC 61966-2.1 `DestOutputProfile`.
    #[default]
    SrgbOnly,
    /// Coated FOGRA39 — European print CMYK reference. Issue 74.
    Fogra39,
    /// US Web Coated SWOP v2 substitute (CGATS001). Issue 74.
    SwopV2,
}

impl ColorProfile {
    /// The canonical names [`ColorProfile::parse_lenient`] accepts, one
    /// per variant, for the error messages of the surfaces that call it.
    pub const NAMES: &'static [&'static str] = &["srgb", "fogra39", "swop_v2"];

    /// Parse a colour-profile / output-intent name leniently.
    ///
    /// The single source of truth for the output-intent vocabulary. Both
    /// request surfaces that turn a UTF-8 string into a [`ColorProfile`] —
    /// the HTTP server's `POST /render` body and the wasm-bindgen
    /// `render_pdf` preview surface (`otisk-wasm`) — call through here
    /// (Issue 116). Consolidating the two formerly-independent parsers
    /// into one method is what makes "preview and final render share the
    /// same vocabulary" true *by construction* rather than by two lookalike
    /// tables that could silently drift.
    ///
    /// Matching is ASCII case-insensitive and tolerant of `-` vs `_`
    /// separator drift, so `swop-v2`, `swop_v2`, and `swopv2` all reach
    /// the same variant:
    ///
    /// | input (any case)            | maps to                    |
    /// |-----------------------------|----------------------------|
    /// | `"srgb"`                    | [`ColorProfile::SrgbOnly`]  |
    /// | `"fogra39"`                 | [`ColorProfile::Fogra39`]   |
    /// | `"swop_v2"` / `"swop-v2"` / `"swopv2"` | [`ColorProfile::SwopV2`] |
    /// | anything else               | `None`                      |
    ///
    /// Returns `None` for an unknown name; each caller owns its own error
    /// contract (the server turns `None` into a `400`; the wasm surface
    /// turns it into an `Err(name)` on the `JsValue` channel).
    #[must_use]
    pub fn parse_lenient(s: &str) -> Option<Self> {
        // Normalise on the stack — ASCII-lowercase and collapse `-` to
        // `_` — so callers can write `swop-v2` or `swop_v2`
        // interchangeably without allocating a fresh `String` for the
        // common short inputs. Lifted verbatim from the byte-buffer
        // implementation that lived in `otisk-wasm`, so the wasm
        // surface's accepted/rejected sets are preserved bit-for-bit
        // (including the over-length reject below).
        let mut buf = [0u8; 16];
        let bytes = s.as_bytes();
        if bytes.len() > buf.len() {
            // Longer than any accepted spelling (the longest, `fogra39`,
            // is 7 bytes) — reject without touching the buffer.
            return None;
        }
        for (i, &b) in bytes.iter().enumerate() {
            buf[i] = match b {
                b'A'..=b'Z' => b + (b'a' - b'A'),
                b'-' => b'_',
                other => other,
            };
        }
        match &buf[..bytes.len()] {
            b"srgb" => Some(Self::SrgbOnly),
            b"fogra39" => Some(Self::Fogra39),
            b"swop_v2" | b"swopv2" => Some(Self::SwopV2),
            _ => None,
        }
    }
}

/// Issue 447 — which ISO conformance level the emitted document claims.
///
/// `SPECIFICATION.md` (line 26) has listed PDF/A-2b as an alternative
/// output since v0.1; this enum is the carrier that selects it.
///
/// ## Mutually exclusive, by construction
///
/// A single file **cannot** claim both PDF/X-4 and PDF/A-2b, which is
/// why this is an enum and not an additive boolean. The two targets
/// disagree on the document's own identification metadata:
///
/// | surface                        | [`Self::PdfX4`]              | [`Self::PdfA2b`]                          |
/// |--------------------------------|------------------------------|-------------------------------------------|
/// | XMP identification namespace   | `pdfxid:GTS_PDFXVersion`     | `pdfaid:part=2` + `pdfaid:conformance=B`  |
/// | `/OutputIntent` `/S` subtype   | `/GTS_PDFX`                  | `/GTS_PDFA1`                              |
///
/// Emitting the PDF/A-2b spellings un-claims PDF/X-4 and vice versa, so
/// the caller picks exactly one.
///
/// ## Orthogonal to [`ColorProfile`]
///
/// Conformance target and output intent are **independent axes** — the
/// target decides *which standard the file claims*, the profile decides
/// *which colour space the OutputIntent describes*. A-2b × sRGB and
/// A-2b × FOGRA39 are both valid combinations and neither implies the
/// other. Do not couple them.
///
/// ## Inert as of Issue 447
///
/// This issue introduces the carrier only: [`Self::PdfX4`] is the
/// default and **no emit-side code reads this field yet**, so every
/// document — whichever variant is selected — is byte-for-byte the
/// PDF/X-4 output the engine produced before the carrier existed. That
/// keeps the whole `wasm_parity` SHA-256 corpus pinned. Issues 448-450
/// add the behaviour that makes [`Self::PdfA2b`] observable.
///
/// Deliberately **exhaustive** (no `#[non_exhaustive]`), for the same
/// reason [`ColorProfile`] is: every variant must map to a concrete
/// identification spelling in the emitter, so adding a target (PDF/A-1b,
/// PDF/A-4, PDF/X-1a) should be a compile error at each match site
/// rather than a silent fall-through. This is an internal
/// `publish = false` crate, so there is no external-semver reason to
/// keep the enum open.
///
/// ## Home crate
///
/// Lives here (the engine config surface) rather than in the pdf
/// emitter, for the same reason [`PreflightLevel`] does: it is a
/// [`RenderOptions`] field that flows *into* the emitter, and
/// `otisk-pdf` depends on `otisk-options` (not the other way round).
/// The emitter re-exports it as `otisk::pdf::emit::ConformanceTarget`
/// so it reads as a sibling of `OutputIntent` at the emit call sites.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConformanceTarget {
    /// PDF/X-4 (ISO 15930-7) — the engine's default and only implemented
    /// target through Issue 447. XMP carries `pdfxid:GTS_PDFXVersion`
    /// and the `/OutputIntent` subtype is `/GTS_PDFX`.
    #[default]
    PdfX4,
    /// PDF/A-2b (ISO 19005-2, conformance level B) — archival output.
    /// XMP carries `pdfaid:part=2` + `pdfaid:conformance=B` in place of
    /// the `pdfxid:` namespace and the `/OutputIntent` subtype becomes
    /// `/GTS_PDFA1`.
    ///
    /// Selecting this variant is **inert** as of Issue 447 — see the
    /// type-level docs. Issue 448 makes it observable in the bytes.
    PdfA2b,
}

impl ConformanceTarget {
    /// The canonical names [`ConformanceTarget::parse_lenient`] accepts,
    /// one per variant, for the error messages of the surfaces that call
    /// it.
    pub const NAMES: &'static [&'static str] = &["pdfx4", "pdfa2b"];

    /// Parse a conformance-target name leniently.
    ///
    /// The single source of truth for the conformance vocabulary,
    /// mirroring [`ColorProfile::parse_lenient`]: the `otisk
    /// --conformance` flag and the `otisk-wasm` `render_pdf`
    /// `conformance` argument both call through here, so the CLI and the
    /// preview surface share one vocabulary *by construction* rather
    /// than by two lookalike tables that could silently drift.
    ///
    /// Matching is ASCII case-insensitive and tolerant of `-` vs `_`
    /// separator drift, so `pdf-x4`, `pdf_x4`, and `pdfx4` all reach the
    /// same variant:
    ///
    /// | input (any case)                        | maps to                       |
    /// |-----------------------------------------|-------------------------------|
    /// | `"pdfx4"` / `"pdf_x4"` / `"pdf-x4"`     | [`ConformanceTarget::PdfX4`]  |
    /// | `"pdfa2b"` / `"pdf_a2b"` / `"pdf-a2b"`  | [`ConformanceTarget::PdfA2b`] |
    /// | anything else                           | `None`                        |
    ///
    /// Returns `None` for an unknown name; each caller owns its own
    /// error contract (the CLI turns `None` into a clap exit-2 parse
    /// error listing the accepted spellings; the wasm surface turns it
    /// into an `Err(name)` on the `JsValue` channel).
    #[must_use]
    pub fn parse_lenient(s: &str) -> Option<Self> {
        // Same stack-normalising shape as `ColorProfile::parse_lenient`
        // — ASCII-lowercase and collapse `-` to `_` — so the two
        // vocabularies behave identically on separator / case drift
        // without allocating for the common short inputs.
        let mut buf = [0u8; 16];
        let bytes = s.as_bytes();
        if bytes.len() > buf.len() {
            // Longer than any accepted spelling (the longest, `pdf_a2b`,
            // is 7 bytes) — reject without touching the buffer.
            return None;
        }
        for (i, &b) in bytes.iter().enumerate() {
            buf[i] = match b {
                b'A'..=b'Z' => b + (b'a' - b'A'),
                b'-' => b'_',
                other => other,
            };
        }
        match &buf[..bytes.len()] {
            b"pdfx4" | b"pdf_x4" => Some(Self::PdfX4),
            b"pdfa2b" | b"pdf_a2b" => Some(Self::PdfA2b),
            _ => None,
        }
    }
}

/// Resource limits applied during a render.
///
/// Three of the four fields are enforced, each in its own way:
///
/// * [`Self::max_pages`] bounds the page count. A document that runs
///   longer is cut at the limit and reports one `OverflowTruncated`
///   diagnostic; it does **not** fail. Only `0`, which no document can
///   satisfy, returns [`crate::error::RenderError::ResourceLimit`].
/// * [`Self::max_render_seconds`] is checked between the pipeline
///   stages, inside layout and inside the page assembler's loops. It does
///   not interrupt an SVG while it is converted. A breach returns
///   [`crate::error::RenderError::ResourceLimit`]. It has no effect on
///   `wasm32-unknown-unknown`, which has no clock; a WASM host enforces
///   its own deadline.
/// * [`Self::max_data_url_bytes`] caps the decoded size of each inline
///   `data:` URL. An asset over the cap is left out, as any asset that
///   fails to load is, and the render goes on.
///
/// `max_memory_bytes` is **not** enforced and is deprecated: the engine
/// does not measure its own memory use. Bound memory in the host (a
/// container or cgroup limit, `ulimit -v`).
///
/// Defaults: 100 pages, 30 s, 64 MiB per `data:` URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceLimits {
    /// Maximum number of pages the rendered document may contain.
    pub max_pages: u32,
    /// Has no effect: the engine does not measure or cap its memory
    /// use, whatever this is set to. Bound memory in the host (a
    /// container or cgroup limit, `ulimit -v`). Kept, with its old
    /// default of 200 MiB, so code that sets it keeps compiling.
    #[deprecated(
        since = "3.1.0",
        note = "has no effect: the engine does not measure or cap its memory use. Bound \
                memory in the host (container or cgroup limit, `ulimit -v`) and stop setting \
                this field"
    )]
    pub max_memory_bytes: u64,
    /// Maximum wall-clock time (seconds) the render may take.
    pub max_render_seconds: u32,
    /// Maximum *decoded* size (bytes) of a single `data:` URL payload (an
    /// inline base64 or percent-encoded image, font, ICC profile,
    /// stylesheet or SVG `<image>`). The engine decodes every `data:` URL
    /// it meets under this cap, whatever resolver is configured. An
    /// over-cap payload fails to load with `FetchError::DataUrl` and is
    /// treated as any asset that fails to load: the image, font, profile
    /// or stylesheet is left out and the render goes on.
    ///
    /// Defaults to `otisk_asset::DEFAULT_MAX_DATA_URL_BYTES` (64 MiB).
    pub max_data_url_bytes: u64,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        // `max_memory_bytes` is deprecated, but it still needs a value.
        #[allow(deprecated)]
        Self {
            max_pages: 100,
            // 200 MiB, the value this field has always defaulted to.
            max_memory_bytes: 200 * 1024 * 1024,
            max_render_seconds: 30,
            // 64 MiB, the same value as
            // `otisk_asset::DEFAULT_MAX_DATA_URL_BYTES`. Hard-coded here
            // (rather than referencing the const) because `otisk-options`
            // is a low-tier crate with no `otisk-asset` dependency.
            max_data_url_bytes: 64 * 1024 * 1024,
        }
    }
}

/// Issue 464 — one caller-registered font face: family name + raw bytes.
///
/// The font *registry* exists so a caller can provision faces without
/// mutating the document's CSS. Before it, the only way to make bytes
/// usable was an `@font-face` rule with a `src: url(...)` the resolver
/// could serve — so a consumer rendering the same document two ways had
/// to append an `@font-face` block to **every** render's stylesheet, in
/// **both** the paginating call and the rasterising one. Miss one and the
/// two disagree on metrics, and pagination drifts with nothing failing.
///
/// Registration is provisioning only: it never overrides a document. An
/// author `@font-face` for the same family wins (see
/// `RenderOptions::fonts`).
///
/// GH #29 — the bytes are **not** validated by this struct. Constructing
/// one directly stores whatever it is given, and an unusable face
/// surfaces as a `W0004 FontNotFound` diagnostic on every render that
/// needed it (never as a silent fallback, which is what GH #29
/// reported). Callers that want the failure at the *call* use
/// `EngineBuilder::try_with_font`.
#[derive(Clone, PartialEq, Eq)]
pub struct RegisteredFont {
    /// CSS family name the face answers to.
    pub family: String,
    /// The font program. GH #29 / GH #62 — sfnt (`.ttf` / `.otf` /
    /// `.ttc`) or a WOFF 1.0 / WOFF 2.0 container, whose sfnt is
    /// reconstructed at parse time. Bytes that are none of those are
    /// stored but every render that needs them raises `W0004` and falls
    /// back to the bundled face.
    ///
    /// `Arc` so cloning `RenderOptions` — which happens per render —
    /// does not copy the font program.
    pub bytes: std::sync::Arc<Vec<u8>>,
}

impl std::fmt::Debug for RegisteredFont {
    /// Prints the family and byte length, never the font program — a
    /// derived `Debug` would dump megabytes of binary into any log line
    /// that formats `RenderOptions`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegisteredFont")
            .field("family", &self.family)
            .field("bytes", &format_args!("{} bytes", self.bytes.len()))
            .finish()
    }
}

/// GH #63 — why one file in a font directory provisioned no face.
///
/// `EngineBuilder::with_font_dir` walks a directory and can fail on a
/// given file in exactly three ways. Before GH #63 all three were a bare
/// `continue`, so a directory of four broken WOFF2s produced the same
/// artifact — and the same silence — as an empty one. The reason is kept
/// so the render can name it.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SkippedFontReason {
    /// The file matched the extension filter but could not be read at
    /// all (permissions, a dangling symlink, a race with a writer). The
    /// payload is the `std::io::Error`'s message.
    Unreadable(String),
    /// The bytes were read but are not a font this engine can parse — a
    /// malformed sfnt, or a WOFF / WOFF2 container it could not
    /// reconstruct. The payload is the `otisk_text::FontError`'s message,
    /// which distinguishes the two.
    Unparseable(String),
    /// The face parsed, but its `name` table declares no `FAMILY` record,
    /// so there is no name to register it under. `with_font_dir` takes
    /// the family from the face itself — use `EngineBuilder::with_font`
    /// to name such a face explicitly.
    NoFamilyName,
    /// The face is a font the engine understands perfectly well and is
    /// forbidden to embed: `OS/2.fsType = 2` (Restricted License).
    ///
    /// Kept apart from [`Self::Unparseable`] because the two mean
    /// opposite things about the directory. A restricted face is not a
    /// misconfigured deployment — it is a licence the engine is
    /// respecting, and a document that reaches the same file through
    /// `@font-face` still gets its own `E0005 FontFsTypeRestricted`. So
    /// this reason is reported like the others but does **not** count
    /// towards `with_font_dir`'s "nothing here was usable" failure.
    RestrictedEmbedding,
}

impl SkippedFontReason {
    /// The English reason phrase interpolated into the `W0035` message's
    /// `{$reason}` slot.
    ///
    /// English-only by the same convention `W0011 ImageLoadFailed` and
    /// `W0030 ColorProfileLoadFailed` follow: the localised template owns
    /// the sentence, the `{$reason}` argument carries the underlying
    /// library's own (untranslated) detail.
    #[must_use]
    pub fn detail(&self) -> String {
        match self {
            SkippedFontReason::Unreadable(err) => format!("the file could not be read ({err})"),
            SkippedFontReason::Unparseable(err) => {
                format!("the bytes are not a font this engine can parse ({err})")
            }
            SkippedFontReason::NoFamilyName => {
                "the face parsed but its name table declares no FAMILY name to register it under"
                    .to_owned()
            }
            SkippedFontReason::RestrictedEmbedding => {
                "the face has OS/2.fsType=2 (Restricted License) and cannot be embedded".to_owned()
            }
        }
    }
}

/// GH #63 — one file `EngineBuilder::with_font_dir` walked past, kept so
/// the render can say which one and why.
///
/// The GH #29 precedent decided this shape: bytes the engine cannot use
/// are never dropped in silence, and because a builder method has nowhere
/// to put a per-file report, the report is deferred to the render. Each
/// entry becomes one `W0035 FontDirFileSkipped` diagnostic on **every**
/// render made by the resulting engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkippedFontFile {
    /// The file's path as `with_font_dir` saw it, rendered with
    /// `Path::display`. Named in the diagnostic — a directory of thirty
    /// files has to say which one.
    pub path: String,
    /// Which of the three walks-past this was.
    pub reason: SkippedFontReason,
}

/// GH #63 — one directory `EngineBuilder::with_font_dir` walked whole
/// without provisioning a single family, kept so the render can say so
/// once, for the directory, rather than only file by file.
///
/// The whole-directory companion to [`SkippedFontFile`]. Each entry
/// becomes one `W0036 FontDirNoFamilies` diagnostic on **every** render
/// made by the resulting engine, beside the per-file `W0035`s the same
/// walk produced.
///
/// Until v2.3.0 this case never became a value: `with_font_dir` returned
/// `RenderError::Font` at the call instead. Downgrading it to a
/// diagnostic is what made the change shippable in a minor —
/// `docs/versioning.md` §2 lists "promoting a silent fallback to a hard
/// error" as a breaking trigger, and the hard error was belt-and-braces
/// over a `W0035` that already names every file and every reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnusableFontDir {
    /// The directory as `with_font_dir` saw it, rendered with
    /// `Path::display`.
    pub path: String,
    /// How many files in it matched the extension filter. Never zero:
    /// a directory that offered nothing refused nothing, and produces no
    /// entry at all.
    pub candidates: usize,
    /// The refusals, rendered `path: reason` and joined with `; `,
    /// capped at `otisk::FONT_DIR_ERROR_PATH_CAP` entries plus an
    /// "and N more" tail so a hostile directory cannot turn one
    /// diagnostic into a megabyte of message.
    pub detail: String,
}

/// Render-time configuration shared by an `crate::Engine`.
///
/// Holds the locale used for diagnostic translation, the color profile, the
/// active resource limits and the default page geometry. Built up via
/// `crate::EngineBuilder`; rarely constructed directly outside of tests.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderOptions {
    /// Issue 464 — caller-registered font faces, applied on top of the
    /// bundled defaults and the document's own `@font-face` rules.
    ///
    /// Precedence is **author `@font-face` > registered font > bundled
    /// default**: registration provisions faces, it does not override what
    /// a document explicitly asks for. Empty by default, and an empty
    /// registry leaves every render byte-identical to the pre-464 engine.
    pub fonts: Vec<RegisteredFont>,
    /// GH #63 — files `crate::EngineBuilder::with_font_dir` walked past,
    /// each with the reason it could not be used.
    ///
    /// Every entry becomes one `W0035 FontDirFileSkipped` diagnostic on
    /// every render, on both the PDF and the raster-preview path. Empty
    /// by default and empty for a directory the engine read whole, so a
    /// clean font directory leaves every render byte-identical **and**
    /// diagnostic-identical to the pre-GH-#63 engine.
    ///
    /// It is a report, not an input: nothing downstream of the
    /// diagnostic pass reads it, so it cannot change a single byte of
    /// the emitted PDF.
    pub skipped_fonts: Vec<SkippedFontFile>,
    /// GH #63 — directories `crate::EngineBuilder::with_font_dir` read
    /// whole without provisioning a single family.
    ///
    /// Every entry becomes one `W0036 FontDirNoFamilies` diagnostic on
    /// every render, on both the PDF and the raster-preview path, beside
    /// the per-file `W0035`s in [`Self::skipped_fonts`]. Empty by
    /// default and empty for any directory that provisioned at least one
    /// face, so a clean font directory is byte- **and**
    /// diagnostic-identical to the pre-GH-#63 engine.
    ///
    /// A report, not an input: nothing downstream of the diagnostic pass
    /// reads it, so it cannot change a byte of the emitted PDF.
    pub font_dirs_without_families: Vec<UnusableFontDir>,
    /// Typed locale used to translate diagnostic messages
    /// (`SPECIFICATION.md` §4.6). v1 ships [`Locale::En`] (the default)
    /// and [`Locale::Cs`]; unknown BCP-47 tags fed through
    /// `crate::EngineBuilder::with_locale` fall back to
    /// [`Locale::En`] per the same spec section.
    ///
    /// Issue 141 (Phase 6) replaced the pre-existing
    /// `locale: String` with a typed enum so the WASM-binding and CLI
    /// surfaces can't drift onto a locale the engine doesn't ship a
    /// bundle for. The underlying Fluent bundle still resolves
    /// against the BCP-47 string returned by [`Locale::as_bcp47`].
    pub locale: Locale,
    /// Output color profile. Default [`ColorProfile::SrgbOnly`].
    pub color_profile: ColorProfile,
    /// Issue 447 — which ISO conformance level the emitted document
    /// claims. Default [`ConformanceTarget::PdfX4`].
    ///
    /// Independent of [`Self::color_profile`]: the target picks the
    /// standard, the profile picks the OutputIntent colour space, and
    /// every (target × profile) pair is a valid combination. See
    /// [`ConformanceTarget`] for the mutual-exclusivity rationale.
    ///
    /// Inert as of Issue 447 — the value is threaded all the way into
    /// `otisk::pdf::emit::EmitOptions` but nothing reads it there yet,
    /// so both variants emit the identical PDF/X-4 bytes and the
    /// `wasm_parity` SHA-256 corpus stays pinned.
    pub conformance: ConformanceTarget,
    /// Hard resource caps for this render. Default per [`ResourceLimits`].
    pub resource_limits: ResourceLimits,
    /// Explicit page trim-box size override. `None` keeps the default
    /// [`PageSize::A4`] and lets a stylesheet's `@page { size: ...; }`
    /// override it; `Some(s)` means the builder picked the size and
    /// `@page` cannot change it. See the module-level precedence
    /// documentation for the full stack.
    pub page_size: Option<PageSize>,
    /// Explicit orientation override, same `Option<...>` semantics as
    /// [`Self::page_size`]. Default is [`Orientation::Portrait`]; an
    /// `@page` rule may flip to landscape unless the builder pinned the
    /// orientation explicitly.
    pub page_orientation: Option<Orientation>,
    /// Explicit per-side page-margin override, same `Option<...>`
    /// semantics as [`Self::page_size`]. Default is 25 mm uniform (≈
    /// 70.866 pt), and an `@page { margin: ...; }` rule may replace
    /// that default unless the builder set the margins via
    /// `crate::EngineBuilder::with_margins` /
    /// `crate::EngineBuilder::with_margins_mm`.
    pub margins: Option<Margins>,
    /// Issue 104 — engine-side self-preflight pass level. Default
    /// [`PreflightLevel::None`] keeps the WASM-parity byte-identical
    /// baseline; `Warn` runs the pass and logs findings via stderr;
    /// `Fail` runs the pass and returns
    /// [`crate::error::RenderError::Preflight`] on any failed rule. See
    /// `crate::pdf::run_preflight`.
    pub preflight: PreflightLevel,
    /// Issues 118 + 119 — run the `lopdf`-based compact-output
    /// post-process pass after `pdf-writer`'s `Pdf::finish()`. Default
    /// `false` keeps the WASM-parity byte-identical baseline
    /// (52 fixtures); set to `true` to:
    ///
    /// * **Issue 118 — `/Type /ObjStm`.** Batch non-stream /
    ///   non-encryption / generation-0 indirect objects into
    ///   `/Type /ObjStm` containers (PDF 1.5+, ISO 32000-1 §7.5.7).
    /// * **Issue 119 — `/Type /XRef`.** Replace the legacy
    ///   `xref<NL>0 N` cross-reference table with a `/Type /XRef`
    ///   cross-reference stream (§7.5.8). The stream carries the
    ///   Type-1 offsets for top-level objects AND the Type-2
    ///   `{container, index}` pairs for objects packed into the
    ///   `/ObjStm` containers — a legacy `xref` table cannot
    ///   represent Type-2 entries, so the two emit modes are
    ///   intentionally coupled under this single flag.
    ///
    /// Typical 20-40 % file-size reduction on text-heavy fixtures.
    /// The pass is **identity** on any input lopdf cannot parse —
    /// see `crate::pdf::rebuild_with_objstm` for the failure mode.
    ///
    /// Gated behind the `compressed-objstm` Cargo feature; default
    /// `cargo test` and the WASM build leave it off.
    #[cfg(feature = "compressed-objstm")]
    pub compress_objstm: bool,
    /// Issue 351 — opt-in ČSN 01 6910 smart-quote substitution. When
    /// `true`, the inline text-prep pass rewrites straight ASCII quotes
    /// (`"` / `'`) to their locale-correct Unicode forms *before*
    /// shaping, so they shape and hang (Issue 308) like hand-typed
    /// quotes. The locale is the cascaded per-run `lang` (Czech →
    /// `„…“` / `‚…‘` / apostrophe `’`; English → `“…”` / `‘…’`; other
    /// languages are left verbatim). The pass only ever rewrites the
    /// ASCII quote bytes, so it is idempotent over Czech quotes a
    /// document already contains.
    ///
    /// Default `false` is load-bearing: with the flag off the segment
    /// text is not touched and output is byte-identical to the
    /// pre-Issue-351 baseline, so the WASM-parity SHA-256 fixtures
    /// (which never set it) stay green.
    pub smart_quotes: bool,

    /// Issue 352 — opt in to ČSN 01 6910 §C smart-dash + ellipsis
    /// substitution. When `true`, the inline text-prep pass rewrites a
    /// few ASCII punctuation patterns to their typographically-correct
    /// Unicode forms *before* shaping: `...` → `…` (U+2026), a spaced
    /// hyphen ` - ` → ` – ` (U+2013, the Czech *pomlčka*, spaces kept),
    /// a numeric range `5-10` → `5–10` (U+2013, no spaces), and
    /// `<num> x <num>` → `<num> × <num>` (U+00D7). Compound-word hyphens
    /// (`Praha-východ`, `bude-li`) stay an ASCII hyphen U+002D (a
    /// *spojovník*, not a dash). The pass only rewrites the ASCII trigger
    /// bytes, so it is idempotent over dashes / ellipses a document
    /// already contains.
    ///
    /// Default `false` is load-bearing: with the flag off the segment
    /// text is not touched and output is byte-identical to the
    /// pre-Issue-352 baseline, so the WASM-parity SHA-256 fixtures (which
    /// never set it) stay green. Composes freely with [`Self::smart_quotes`].
    pub smart_dashes: bool,

    /// Issue 354 — opt in to ČSN 01 6910 thin-space thousands rendering.
    /// When `true`, the inline text-prep pass rewrites the regular space
    /// (U+0020) used as a thousands separator inside a number to a U+202F
    /// NARROW NO-BREAK SPACE *before* shaping (`1 234 567` → the groups
    /// joined by a narrow no-break space). The separator must already be
    /// present and well-formed: the leading digit group is 1–3 digits and
    /// every following group is *exactly* three digits — bare numbers
    /// (`1234567`) are never given separators, and non-thousands spaces
    /// (`12 cats`, `12 34`) are left as a regular space. The pass only
    /// rewrites a qualifying U+0020, so it is idempotent over numbers that
    /// already use a narrow separator. This is the visual companion to
    /// Issue 353's *non-breaking* thousands (a line-breaker penalty): the
    /// U+202F is both non-breaking **and** narrow.
    ///
    /// Numbers are language-neutral, so the pass applies generally whenever
    /// the flag is on (no `lang=cs` gate). Default `false` is load-bearing:
    /// with the flag off the segment text is not touched and output is
    /// byte-identical to the pre-Issue-354 baseline, so the WASM-parity
    /// SHA-256 fixtures (which never set it) stay green. Composes freely
    /// with [`Self::smart_quotes`] and [`Self::smart_dashes`].
    pub smart_numbers: bool,
}

impl RenderOptions {
    /// Effective page size after the Issue 34 precedence stack. The
    /// builder's explicit choice wins over the stylesheet's `@page`
    /// rule, which in turn wins over the hard-coded Phase 1 default
    /// ([`PageSize::A4`]).
    #[must_use]
    pub fn effective_page_size(&self, css_page_size: Option<PageSize>) -> PageSize {
        self.page_size.or(css_page_size).unwrap_or(PageSize::A4)
    }

    /// Effective orientation after the Issue 34 precedence stack —
    /// builder explicit > `@page` > [`Orientation::default`].
    #[must_use]
    pub fn effective_page_orientation(
        &self,
        css_page_orientation: Option<Orientation>,
    ) -> Orientation {
        self.page_orientation
            .or(css_page_orientation)
            .unwrap_or_default()
    }

    /// Effective margins after the Issue 34 precedence stack — builder
    /// explicit > `@page` > [`Margins::DEFAULT`].
    #[must_use]
    pub fn effective_margins(&self, css_margins: Option<Margins>) -> Margins {
        self.margins.or(css_margins).unwrap_or(Margins::DEFAULT)
    }

    /// Sets [`Self::preflight`] and returns `self`.
    ///
    /// Duplicates `EngineBuilder::with_preflight`, which sets the field
    /// itself and does not call this.
    #[deprecated(
        since = "3.1.0",
        note = "use `EngineBuilder::with_preflight`, or assign the `preflight` field"
    )]
    #[must_use]
    pub fn preflight(mut self, level: PreflightLevel) -> Self {
        self.preflight = level;
        self
    }

    /// Sets [`Self::compress_objstm`] and returns `self`.
    ///
    /// Duplicates `EngineBuilder::with_compress_objstm`, which sets the
    /// field itself and does not call this. Gated behind the
    /// `compressed-objstm` Cargo feature.
    #[cfg(feature = "compressed-objstm")]
    #[deprecated(
        since = "3.1.0",
        note = "use `EngineBuilder::with_compress_objstm`, or assign the `compress_objstm` field"
    )]
    #[must_use]
    pub fn compress_objstm(mut self, enabled: bool) -> Self {
        self.compress_objstm = enabled;
        self
    }

    /// Sets [`Self::smart_quotes`] and returns `self`.
    ///
    /// Duplicates `EngineBuilder::with_smart_quotes`, which sets the
    /// field itself and does not call this.
    #[deprecated(
        since = "3.1.0",
        note = "use `EngineBuilder::with_smart_quotes`, or assign the `smart_quotes` field"
    )]
    #[must_use]
    pub fn smart_quotes(mut self, enabled: bool) -> Self {
        self.smart_quotes = enabled;
        self
    }

    /// Sets [`Self::smart_dashes`] and returns `self`.
    ///
    /// Duplicates `EngineBuilder::with_smart_dashes`, which sets the
    /// field itself and does not call this.
    #[deprecated(
        since = "3.1.0",
        note = "use `EngineBuilder::with_smart_dashes`, or assign the `smart_dashes` field"
    )]
    #[must_use]
    pub fn smart_dashes(mut self, enabled: bool) -> Self {
        self.smart_dashes = enabled;
        self
    }

    /// Sets [`Self::smart_numbers`] and returns `self`.
    ///
    /// Duplicates `EngineBuilder::with_smart_numbers`, which sets the
    /// field itself and does not call this.
    #[deprecated(
        since = "3.1.0",
        note = "use `EngineBuilder::with_smart_numbers`, or assign the `smart_numbers` field"
    )]
    #[must_use]
    pub fn smart_numbers(mut self, enabled: bool) -> Self {
        self.smart_numbers = enabled;
        self
    }
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            // Issue 464 — no registered fonts: byte-identical to pre-464.
            fonts: Vec::new(),
            // GH #63 — nothing was skipped because nothing was walked:
            // diagnostic-identical to pre-GH-#63 for every caller that
            // never touches `with_font_dir`.
            skipped_fonts: Vec::new(),
            // GH #63 — likewise: no directory was walked, so none
            // failed whole.
            font_dirs_without_families: Vec::new(),
            locale: Locale::default(),
            color_profile: ColorProfile::default(),
            // Issue 447 — `PdfX4` is load-bearing: it is the only
            // target any emit-side code path implements, and the
            // carrier is inert either way, so a freshly defaulted
            // `RenderOptions` reproduces the pre-Issue-447 bytes
            // exactly (the `wasm_parity` SHA-256 baseline).
            conformance: ConformanceTarget::default(),
            resource_limits: ResourceLimits::default(),
            // Three `None`s: a freshly defaulted `RenderOptions` does
            // not pin any of the page-geometry knobs, so a stylesheet's
            // `@page` rule has full authority. The pipeline's
            // `effective_*` accessors fall back to the Phase 1
            // hard-coded defaults (A4 portrait, 25 mm uniform) when no
            // `@page` rule is present either — Issue 31's WASM parity
            // SHA-256 keys off those defaults, so the bit pattern must
            // not drift.
            page_size: None,
            page_orientation: None,
            margins: None,
            // Issue 104 — default `None` is load-bearing: it
            // short-circuits the preflight pass entirely so the
            // WASM-parity byte-identical baseline holds for every
            // pre-Issue-104 caller.
            preflight: PreflightLevel::None,
            // Issue 118 — default `false` is load-bearing: it keeps
            // the WASM-parity SHA-256 baseline (52 byte-identical
            // fixtures) intact. Flip to `true` via the builder
            // helper to opt into the `/ObjStm` post-process pass.
            #[cfg(feature = "compressed-objstm")]
            compress_objstm: false,
            // Issue 351 — default `false` keeps the WASM-parity
            // byte-identical baseline: with smart quotes off the
            // text-prep pass leaves every segment's text untouched.
            smart_quotes: false,
            // Issue 352 — default `false` keeps the WASM-parity
            // byte-identical baseline: with smart dashes off the
            // text-prep pass leaves every segment's text untouched.
            smart_dashes: false,
            // Issue 354 — default `false` keeps the WASM-parity
            // byte-identical baseline: with smart numbers off the
            // text-prep pass leaves every segment's text untouched.
            smart_numbers: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ColorProfile, ConformanceTarget, PreflightLevel, RenderOptions};

    /// Every listed name parses, to a different variant, in declaration
    /// order. The `match`es are exhaustive so a new variant does not
    /// compile until it is placed here, which is the reminder to list
    /// its name.
    #[test]
    fn names_parse_to_every_variant_in_order() {
        for (i, name) in PreflightLevel::NAMES.iter().enumerate() {
            let index = match PreflightLevel::parse_lenient(name).expect("listed name parses") {
                PreflightLevel::None => 0,
                PreflightLevel::Warn => 1,
                PreflightLevel::Fail => 2,
            };
            assert_eq!(index, i, "{name}");
        }
        assert_eq!(PreflightLevel::NAMES.len(), 3);
        for (i, name) in ColorProfile::NAMES.iter().enumerate() {
            let index = match ColorProfile::parse_lenient(name).expect("listed name parses") {
                ColorProfile::SrgbOnly => 0,
                ColorProfile::Fogra39 => 1,
                ColorProfile::SwopV2 => 2,
            };
            assert_eq!(index, i, "{name}");
        }
        assert_eq!(ColorProfile::NAMES.len(), 3);
        for (i, name) in ConformanceTarget::NAMES.iter().enumerate() {
            let index = match ConformanceTarget::parse_lenient(name).expect("listed name parses") {
                ConformanceTarget::PdfX4 => 0,
                ConformanceTarget::PdfA2b => 1,
            };
            assert_eq!(index, i, "{name}");
        }
        assert_eq!(ConformanceTarget::NAMES.len(), 2);
    }

    /// Issue 447 — the default target is PDF/X-4. This is the
    /// load-bearing default: it is what keeps every `wasm_parity`
    /// fixture on its pinned SHA-256, because no caller that does not
    /// explicitly opt in can reach the A-2b arm.
    #[test]
    fn issue_447_conformance_defaults_to_pdfx4() {
        assert_eq!(ConformanceTarget::default(), ConformanceTarget::PdfX4);
        assert_eq!(
            RenderOptions::default().conformance,
            ConformanceTarget::PdfX4,
        );
    }

    /// Issue 447 — the documented spellings all parse, case-insensitively
    /// and tolerant of `-` vs `_`. This is the single vocabulary the
    /// `otisk --conformance` flag and the wasm `render_pdf` argument both
    /// call through, so a regression here is visible on both surfaces.
    #[test]
    fn issue_447_parse_lenient_accepts_documented_spellings() {
        for s in ["pdfx4", "PDFX4", "PdfX4", "pdf_x4", "pdf-x4", "PDF-X4"] {
            assert_eq!(
                ConformanceTarget::parse_lenient(s),
                Some(ConformanceTarget::PdfX4),
                "{s:?} must parse to PdfX4",
            );
        }
        for s in [
            "pdfa2b", "PDFA2B", "PdfA2b", "pdf_a2b", "pdf-a2b", "PDF-A2B",
        ] {
            assert_eq!(
                ConformanceTarget::parse_lenient(s),
                Some(ConformanceTarget::PdfA2b),
                "{s:?} must parse to PdfA2b",
            );
        }
    }

    /// Issue 447 — unknown, adjacent-standard, and over-long names are
    /// rejected rather than silently coerced onto a target the engine
    /// does not implement. PDF/A-1b, PDF/A-3, PDF/A-4 and PDF/X-1a are
    /// explicitly out of scope for this lane and must NOT parse.
    #[test]
    fn issue_447_parse_lenient_rejects_unknown_names() {
        for s in [
            "",
            "pdf",
            "pdfa1b",
            "pdfa3b",
            "pdfa4",
            "pdfx1a",
            "a2b",
            "x4",
            "pdfx4-extra",
        ] {
            assert_eq!(
                ConformanceTarget::parse_lenient(s),
                None,
                "{s:?} must not parse to a conformance target",
            );
        }
        // Longer than the on-stack normalisation buffer — must reject
        // cleanly, with no panic and no truncation-into-a-match.
        assert_eq!(ConformanceTarget::parse_lenient(&"x".repeat(64)), None);
    }

    /// Issue 447 — conformance and colour profile are independent axes.
    /// Setting one must not disturb the other, and every (target ×
    /// profile) pair must be constructible: A-2b x sRGB and
    /// A-2b x FOGRA39 are both valid documents.
    #[test]
    fn issue_447_conformance_and_color_profile_are_orthogonal() {
        for target in [ConformanceTarget::PdfX4, ConformanceTarget::PdfA2b] {
            for profile in [
                ColorProfile::SrgbOnly,
                ColorProfile::Fogra39,
                ColorProfile::SwopV2,
            ] {
                let opts = RenderOptions {
                    conformance: target,
                    color_profile: profile,
                    ..RenderOptions::default()
                };
                assert_eq!(opts.conformance, target);
                assert_eq!(opts.color_profile, profile);
            }
        }
        // The two fields are distinct storage: flipping the target
        // leaves a non-default profile untouched and vice versa.
        let base = RenderOptions {
            color_profile: ColorProfile::Fogra39,
            ..RenderOptions::default()
        };
        // `base.clone()`, not `..base`: Issue 464 added a non-`Copy`
        // `fonts` field, so the struct-update form would partially move
        // `base` and the comparison below could not borrow it.
        let flipped = RenderOptions {
            conformance: ConformanceTarget::PdfA2b,
            ..base.clone()
        };
        assert_eq!(flipped.color_profile, ColorProfile::Fogra39);
        assert_ne!(base, flipped, "the carrier is observable on RenderOptions");
    }
}
