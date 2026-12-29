//! `otisk`: the command-line driver for the otisk pipeline.
//!
//! It ships a single subcommand:
//!
//! ```text
//! otisk render <html-file> <css-file> --out <pdf-file>
//!              [--asset-dir <path>] [--locale <BCP47>] [--margins <mm>]
//!              [--page-size <name>] [--orientation portrait|landscape]
//!              [--color-profile srgb|fogra39|swop_v2] [--conformance pdfx4|pdfa2b]
//!              [--preflight none|warn|fail] [--strict]
//! ```
//!
//! The colour / page / preflight flags drive the **same** `EngineBuilder`
//! setters the HTTP server and the WASM preview use (via the shared
//! `parse_lenient` vocabularies in `otisk-options` / `otisk-geom`), so a
//! FOGRA39 PDF/X-4 render from the CLI is byte-identical to the server's for the
//! same inputs.
//!
//! ## Diagnostics
//!
//! A successful render still returns a `Vec<Diagnostic>` alongside the PDF
//! bytes: unresolved `@font-face` sources (`W0004 FontNotFound`), files in
//! `--font-dir` that provisioned no family (`W0035 FontDirFileSkipped`) and a
//! `--font-dir` that provisioned none at all (`W0036 FontDirNoFamilies`),
//! dropped `<img>` elements (`W0011 ImageLoadFailed`), CSS Masking
//! declarations no backend paints (`W0037 MaskDeclarationIgnored`) and
//! painted masks whose source cuts nothing (`W0038
//! MaskSourceUniformlyOpaque`), unknown CSS properties, page overflow, …
//! Without them, a render that silently substituted the bundled fallback face
//! for the brand face and dropped every image would exit `0` with an empty
//! stderr. `otisk` writes every diagnostic to **stderr** (never stdout, so
//! the binary stays pipeable), in the locale selected by `--locale`, capped at
//! [`otisk::diag::PER_CODE_DIAGNOSTIC_CAP`] lines per code so hostile input
//! cannot flood the terminal.
//!
//! A render that produces no diagnostics prints **nothing**.
//!
//! ## Error handling and exit codes
//!
//! * `0` — success. The PDF was written; no diagnostic reached the failure
//!   threshold. Warnings and notes may still have been printed.
//! * `1` — render error (HTML/CSS parse, layout, font, PDF emit, resource
//!   limit). `RenderError` is printed via its `Display` impl, which already
//!   carries the variant tag (`parse error: …`, `layout error: …`, …) per
//!   §4.6's designer-friendly messaging contract. No PDF is written.
//! * `2` — CLI / I/O error (missing input file, unreadable file, failed to
//!   write the output PDF, etc.). Anything `clap` itself rejects is left to
//!   clap, which exits `2` on parse failure by default. A `--font-dir`
//!   the process cannot *read* is in this class; a `--font-dir` it reads
//!   and can make nothing of is **not**: that is a `W0036
//!   FontDirNoFamilies` warning (exit `0`, or `3` under `--strict`),
//!   because promoting a silent fallback to a hard error is a
//!   `docs/versioning.md` §2 breaking trigger. A directory
//!   with no font files in it at all raises nothing either way:
//!   `--font-dir` is also the asset root (`--asset-dir`), and pointing it
//!   at a folder of images stays a clean, silent exit `0`.
//! * `3` — the render *succeeded* and the PDF **was** written, but at least one
//!   diagnostic reached the failure threshold. The threshold is
//!   [`otisk::Severity::Error`] by default; `--strict` lowers it to
//!   [`otisk::Severity::Warning`] for CI use. [`otisk::Severity::Info`] never
//!   fails a build. Exit `3` is distinct from `1` precisely because the file
//!   exists: the caller can inspect the damage rather than guess at it.
//!
//! The *fallback behaviour* itself stays: falling back to a bundled face is
//! a reasonable default for a preview. Exit `3` is
//! about telling the caller before they ship the file.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Context;
use clap::{Parser, Subcommand};
use otisk::diag::PER_CODE_DIAGNOSTIC_CAP;
use otisk::{
    AssetResolver, ColorProfile, ConformanceTarget, DiagCode, Diagnostic, Engine,
    FilesystemResolver, InMemoryResolver, Orientation, PageSize, PreflightLevel, RenderError,
    Severity,
};

#[cfg(feature = "http")]
use otisk::HttpResolver;

/// Top-level CLI.
///
/// `clap`'s `Parser` derive autogenerates the `--help` / `--version`
/// surface from the doc-comments on this struct and its subcommands;
/// no manual `App::new` wiring.
#[derive(Parser, Debug)]
#[command(
    name = "otisk",
    about = "otisk — render HTML+CSS to print-ready PDF/X-4 (FOGRA39 / SWOP CMYK output intents, or sRGB)",
    // Issue 471 — report the ENGINE version, not `CARGO_PKG_VERSION`.
    //
    // A bare `version` resolves to this crate's Cargo version, which is the
    // workspace `0.0.0` placeholder: `otisk --version` printed `otisk 0.0.0` and a
    // released tarball had NO way to say what it was. Releases are tag-driven
    // and stamp `OTISK_RELEASE_VERSION` at build time, so this is the value
    // that actually identifies the artifact — the same one `/healthz` and the
    // WASM `engine_version()` export report, from the same constant, so the
    // three cannot drift.
    version = otisk::ENGINE_VERSION,
    arg_required_else_help = true
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

/// Subcommands. `render` is the only one.
#[derive(Subcommand, Debug)]
enum Command {
    /// Render a single `(html, css)` pair to a PDF file.
    Render(RenderArgs),
}

/// Arguments for `otisk render`.
///
/// All paths are `PathBuf` so clap parses them as `OsString` underneath;
/// non-UTF-8 filenames round-trip cleanly on Unix.
#[derive(clap::Args, Debug)]
struct RenderArgs {
    /// Path to the input HTML file.
    html: PathBuf,
    /// Path to the input CSS file.
    css: PathBuf,
    /// Destination path for the rendered PDF. The file will be created
    /// (or truncated if it already exists).
    #[arg(long)]
    out: PathBuf,
    /// Directory rooted at which **every** external asset reference is
    /// resolved — `@font-face src: url(...)`, `<img src="...">`,
    /// `background-image: url(...)`, `@color-profile src: url(...)` and
    /// SVG sub-resources alike. The flag is named `--font-dir` for
    /// historical reasons; `--asset-dir` is the accurate alias and both
    /// spellings are identical.
    ///
    /// Without this flag the engine has no filesystem resolver: every
    /// `url(...)` misses, text falls back to the bundled font and every
    /// `<img>` is dropped. That degradation is reported — see the
    /// `W0004` / `W0011` diagnostics on stderr and the exit-code
    /// contract below.
    ///
    /// Every `.ttf` / `.otf` / `.ttc` / `.woff` / `.woff2` in the
    /// directory is also *registered* as a face. GH #63 — one that
    /// cannot be read, parsed, or named raises `W0035` naming the file;
    /// a directory whose font files are **all** unusable raises `W0036`
    /// naming the directory, so the log distinguishes one bad file from
    /// a directory that provisioned nothing. Both are warnings: the
    /// render completes in the bundled fallback and exits 0, and
    /// `--strict` turns either into exit 3. Only an unreadable
    /// `--font-dir` path still exits 2.
    #[arg(long, visible_alias = "asset-dir")]
    font_dir: Option<PathBuf>,
    /// BCP-47 locale tag used for diagnostic / error messages: `en` or
    /// `cs`; unknown tags fall back to English.
    #[arg(long)]
    locale: Option<String>,
    /// Override the uniform page margin in millimeters. Applies to every
    /// side; default is the engine's built-in 25 mm.
    #[arg(long)]
    margins: Option<f32>,
    /// Page size by name: `A3`, `A4`, `A5`, `Letter`, `Legal`, `Tabloid`
    /// (case-insensitive). Default is the engine's built-in A4. Custom
    /// millimetre dimensions are not exposed on the CLI (use the HTTP API).
    #[arg(long, value_parser = parse_page_size)]
    page_size: Option<PageSize>,
    /// Page orientation: `portrait` or `landscape` (case-insensitive).
    /// Default is the engine's built-in portrait.
    #[arg(long, value_parser = parse_orientation)]
    orientation: Option<Orientation>,
    /// Output colour profile / PDF/X-4 output intent: `srgb`, `fogra39`, or
    /// `swop_v2` (case-insensitive; `-`/`_` tolerant, so `swop-v2` also works).
    /// Default is the engine's built-in sRGB. `fogra39` / `swop_v2` emit a
    /// full CMYK + ICC print-ready PDF/X-4 — the same output the server and
    /// WASM preview produce for the same value.
    #[arg(long, value_parser = parse_color_profile)]
    color_profile: Option<ColorProfile>,
    /// ISO conformance level the emitted file claims: `pdfx4` or `pdfa2b`
    /// (case-insensitive; `-`/`_` tolerant, so `pdf-x4` also works). Default is
    /// the engine's built-in `pdfx4`. The two are mutually exclusive — a file
    /// cannot claim both — and this axis is independent of `--color-profile`.
    /// Since Issue 448 the choice is fully observable in the emitted file:
    /// `pdfa2b` writes the PDF/A identification schema and the `GTS_PDFA1`
    /// output-intent subtype in place of the PDF/X-4 ones, and validates
    /// `144/0` under `verapdf -f 2b` at both output intents.
    #[arg(long, value_parser = parse_conformance)]
    conformance: Option<ConformanceTarget>,
    /// Engine self-preflight level: `none`, `warn`, or `fail`
    /// (case-insensitive). `fail` rejects a render that would violate PDF/X-4;
    /// default is the engine's built-in `none`.
    #[arg(long, value_parser = parse_preflight)]
    preflight: Option<PreflightLevel>,
    /// Opt in to network fetches for `http://` / `https://` URLs (e.g.
    /// `@import url(https://fonts.googleapis.com/...)`). Requires the
    /// binary to be built with `--features http`; otherwise the flag is
    /// accepted but renders fail with a clear "rebuild with --features
    /// http" message. Off by default: the engine is network-free unless
    /// the caller opts in.
    #[arg(long)]
    fetch_remote: bool,
    /// Treat diagnostic warnings as failures (exit 3) as well as errors.
    ///
    /// Default contract: `Error` diagnostics exit 3, `Warning` and `Info`
    /// diagnostics are printed and exit 0. `--strict` lowers the failure
    /// threshold to `Warning`, so an unresolved `@font-face` (`W0004`) or a
    /// dropped `<img>` (`W0011`) fails a CI job. `Info` never fails.
    ///
    /// The PDF is written either way — the exit code says "do not ship
    /// this", not "there is nothing to look at".
    #[arg(long)]
    strict: bool,
}

// The string→enum vocabularies below are NOT re-implemented here: each accepted-
// spellings table is owned by the enum in its home crate and reached through the
// `otisk` re-exports (`PageSize::parse_lenient` / `Orientation::parse_lenient`
// from `otisk-geom`, `ColorProfile::parse_lenient` / `PreflightLevel::parse_lenient`
// from `otisk-options`). The HTTP server route and the WASM preview surface call
// the very same parsers, so the CLI, server, and preview share one vocabulary by
// construction. Each wrapper maps a `None` to a clap-friendly `Err(String)` that
// lists the accepted spellings (each enum's `NAMES`), so a typo is a clean
// exit-2 parse error with a helpful message rather than a silent default.

/// Parse a named page size, listing the accepted names on failure.
fn parse_page_size(s: &str) -> Result<PageSize, String> {
    PageSize::parse_lenient(s).ok_or_else(|| {
        let names = PageSize::NAMES.join(", ");
        format!("unknown page size {s:?}; accepted (case-insensitive): {names}")
    })
}

/// Parse the orientation, listing the accepted names on failure.
fn parse_orientation(s: &str) -> Result<Orientation, String> {
    Orientation::parse_lenient(s).ok_or_else(|| {
        let names = Orientation::NAMES.join(", ");
        format!("unknown orientation {s:?}; accepted: {names}")
    })
}

/// Parse the colour profile / output intent, listing the accepted names.
fn parse_color_profile(s: &str) -> Result<ColorProfile, String> {
    ColorProfile::parse_lenient(s).ok_or_else(|| {
        let names = ColorProfile::NAMES.join(", ");
        format!("unknown color profile {s:?}; accepted (case-insensitive, -/_ tolerant): {names}")
    })
}

/// Parse the conformance target, listing the accepted names on failure.
fn parse_conformance(s: &str) -> Result<ConformanceTarget, String> {
    ConformanceTarget::parse_lenient(s).ok_or_else(|| {
        let names = ConformanceTarget::NAMES.join(", ");
        format!(
            "unknown conformance target {s:?}; accepted (case-insensitive, -/_ tolerant): {names}"
        )
    })
}

/// Parse the preflight level, listing the accepted names on failure.
fn parse_preflight(s: &str) -> Result<PreflightLevel, String> {
    PreflightLevel::parse_lenient(s).ok_or_else(|| {
        let names = PreflightLevel::NAMES.join(", ");
        format!("unknown preflight level {s:?}; accepted: {names}")
    })
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Command::Render(args) => match run_render(&args) {
            Ok(Outcome::Clean) => ExitCode::SUCCESS,
            // Issue 454 — the render produced the file, but at least one
            // diagnostic reached the failure threshold. Exit 3 so a
            // pipeline stops before the PDF ships; the file is on disk so
            // the operator can see what went wrong.
            Ok(Outcome::DiagnosticFailure) => ExitCode::from(3),
            Err(RunError::Cli(err)) => {
                // CLI / I/O failure — exit 2.
                eprintln!("otisk: {err:#}");
                ExitCode::from(2)
            }
            Err(RunError::Render(err)) => {
                // Render-pipeline failure — exit 1. `Display` carries
                // the variant tag + message (`parse error: …`, etc.).
                eprintln!("otisk: render failed: {err}");
                ExitCode::from(1)
            }
        },
    }
}

/// Errors `run_render` can surface. Split between "the CLI couldn't even
/// get to the engine" (`Cli`, exit code 2) and "the engine ran and
/// rejected the input" (`Render`, exit code 1) so `main` can pick the
/// exit code without re-introspecting the error.
#[derive(Debug)]
enum RunError {
    Cli(anyhow::Error),
    Render(RenderError),
}

/// Issue 454 — the two *successful* terminations of `otisk render`. Both
/// wrote the PDF; they differ only in whether the reported diagnostics
/// reached the configured failure threshold.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Outcome {
    /// No diagnostic reached the failure threshold — exit 0.
    Clean,
    /// At least one diagnostic did — exit 3.
    DiagnosticFailure,
}

impl From<RenderError> for RunError {
    fn from(err: RenderError) -> Self {
        RunError::Render(err)
    }
}

impl From<anyhow::Error> for RunError {
    fn from(err: anyhow::Error) -> Self {
        RunError::Cli(err)
    }
}

/// Execute one `otisk render` invocation.
///
/// Reads both input files, builds the engine with the optional flags
/// applied, runs the pipeline, and writes the resulting PDF bytes to
/// `args.out`.
fn run_render(args: &RenderArgs) -> Result<Outcome, RunError> {
    let html = read_input(&args.html, "html")?;
    let css = read_input(&args.css, "css")?;

    let mut builder = Engine::builder();
    let base_resolver: Box<dyn AssetResolver> = if let Some(font_dir) = &args.font_dir {
        // Existence check up-front: a typo in `--font-dir` should fail
        // fast with a CLI error, not silently render with the fallback
        // font because every fetch trips `NotFound`.
        if !font_dir.exists() {
            return Err(RunError::Cli(anyhow::anyhow!(
                "font directory does not exist: {}",
                font_dir.display(),
            )));
        }
        Box::new(FilesystemResolver::new(font_dir.clone()))
    } else {
        // No --font-dir: still need a resolver if --fetch-remote is on so
        // the chain has a fallback for any non-http URLs the document
        // happens to reference. InMemoryResolver returns NotFound for
        // every URL, which is the right "empty filesystem" behaviour.
        Box::new(InMemoryResolver::new())
    };
    let resolver = wrap_with_http(base_resolver, args.fetch_remote)?;
    if args.font_dir.is_some() || args.fetch_remote {
        builder = builder.with_asset_resolver(resolver);
    }
    // Issue 464 — also *register* every face in `--font-dir`, so a
    // document can use those families without declaring an `@font-face`
    // rule for each one, and so SVG `<text>` sees them too. The resolver
    // arm above still serves explicit `@font-face src: url(...)` lookups,
    // which continue to take precedence over a registered face.
    //
    // GH #63 — the only thing `with_font_dir` still fails on is a
    // `--font-dir` it cannot read, mapped to `RunError::Cli` (exit 2)
    // like any other "your flag is wrong". A directory it *can* read
    // and can make nothing of used to fail here too; v2.3.0 made that a
    // `W0036` instead, because promoting a silent fallback to a hard
    // error is a `docs/versioning.md` §2 breaking trigger and the
    // release is a minor. Nothing goes quiet: the skips ride the normal
    // diagnostic channel as `W0035`, the whole-directory verdict as
    // `W0036`, and `--strict` turns either into exit 3 like any other
    // warning.
    if let Some(font_dir) = &args.font_dir {
        builder = builder
            .with_font_dir(font_dir)
            .map_err(|e| RunError::Cli(anyhow::anyhow!("{e}")))?;
    }
    if let Some(locale) = &args.locale {
        builder = builder.with_locale(locale);
    }
    if let Some(margins) = args.margins {
        builder = builder.with_margins_mm(margins);
    }
    // Print-output options — the same `EngineBuilder` setters the server route
    // (`crates/otisk-server/src/routes/render.rs`) folds its request `options`
    // onto, so the CLI can emit the identical FOGRA39 / SWOP PDF/X-4 the server
    // and WASM preview do. Each value was already validated by its clap
    // `value_parser`, so these are pure applications.
    if let Some(page_size) = args.page_size {
        builder = builder.with_page_size(page_size);
    }
    if let Some(orientation) = args.orientation {
        builder = builder.with_page_orientation(orientation);
    }
    if let Some(color_profile) = args.color_profile {
        builder = builder.with_color_profile(color_profile);
    }
    // Issue 447 — independent axis from `--color-profile`; applying both is a
    // valid combination (A-2b x FOGRA39 as much as A-2b x sRGB).
    if let Some(conformance) = args.conformance {
        builder = builder.with_conformance(conformance);
    }
    if let Some(preflight) = args.preflight {
        builder = builder.with_preflight(preflight);
    }

    let engine = builder.build().map_err(RunError::Render)?;
    let result = engine.render(&html, &css)?;

    // Issue 454 — report BEFORE writing: if the write then fails we exit 2,
    // but the operator has already been told why the render was wrong. The
    // engine has already localized every message through `--locale`.
    let outcome = report_diagnostics(&result.diagnostics, args.strict, &mut std::io::stderr());

    write_output(&args.out, &result.bytes)?;

    Ok(outcome)
}

/// Issue 454 — write every diagnostic the render produced to `out`
/// (stderr in production; a `Vec<u8>` in the unit tests) and decide the
/// process outcome.
///
/// Contract:
///
/// * **Nothing is printed when `diagnostics` is empty.** This is the
///   regression guard for the whole existing fixture suite — the happy
///   path gains no new noise.
/// * Each diagnostic is rendered through its `Display` impl, which
///   already carries the `[W0004 Warning] …` prefix and the indented
///   `help:` continuation line, prefixed with `otisk: ` so the source is
///   unambiguous when the CLI is one stage of a shell pipeline.
/// * At most [`PER_CODE_DIAGNOSTIC_CAP`] lines are printed **per
///   `DiagCode`**; the first suppression per code emits a single
///   "… N more suppressed" note. A hostile stylesheet emitting tens of
///   thousands of `W0003`s therefore costs a bounded number of lines.
///   (The engine already caps some classes at the same constant on the
///   producing side; the CLI cap covers the classes that do not — e.g.
///   one `W0004` per `@font-face` rule.)
/// * One trailing summary line reports the counts and, when the failure
///   threshold was reached, why the exit code is 3.
///
/// The failure threshold is [`Severity::Error`], lowered to
/// [`Severity::Warning`] by `--strict`. [`Severity::Info`] never fails.
fn report_diagnostics(
    diagnostics: &[Diagnostic],
    strict: bool,
    out: &mut impl std::io::Write,
) -> Outcome {
    if diagnostics.is_empty() {
        return Outcome::Clean;
    }

    // Keyed on `DiagCode::code()` — the stable numeric slot — because
    // `DiagCode` is deliberately not `Ord` (its variant order is an
    // append-only implementation detail) and a `HashMap` would make the
    // suppression notes print in a nondeterministic order.
    let mut printed: BTreeMap<u32, usize> = BTreeMap::new();
    let mut suppressed: BTreeMap<u32, (DiagCode, usize)> = BTreeMap::new();
    let (mut errors, mut warnings, mut infos) = (0_usize, 0_usize, 0_usize);

    for diag in diagnostics {
        match diag.severity {
            Severity::Error => errors += 1,
            Severity::Warning => warnings += 1,
            Severity::Info => infos += 1,
            // `Severity` is `#[non_exhaustive]`; a future severity is
            // counted as a note rather than silently dropped.
            _ => infos += 1,
        }
        let seen = printed.entry(diag.code.code()).or_default();
        if *seen < PER_CODE_DIAGNOSTIC_CAP {
            *seen += 1;
            let _ = writeln!(out, "otisk: {diag}");
        } else {
            suppressed
                .entry(diag.code.code())
                .or_insert((diag.code, 0))
                .1 += 1;
        }
    }

    for (code, count) in suppressed.values() {
        let _ = writeln!(
            out,
            "otisk: … and {count} more {code} diagnostic(s) suppressed \
             (per-code cap is {PER_CODE_DIAGNOSTIC_CAP})",
        );
    }

    let failed = errors > 0 || (strict && warnings > 0);
    if failed {
        let _ = writeln!(
            out,
            "otisk: render completed with {errors} error(s), {warnings} warning(s), \
             {infos} note(s); the PDF was written but did not match the source — exiting 3{}",
            if strict && errors == 0 {
                " (--strict promotes warnings to failures)"
            } else {
                ""
            },
        );
        Outcome::DiagnosticFailure
    } else {
        let _ = writeln!(
            out,
            "otisk: render completed with {errors} error(s), {warnings} warning(s), \
             {infos} note(s); pass --strict to fail the build on warnings",
        );
        Outcome::Clean
    }
}

/// Read a UTF-8 text file, attaching the role (`"html"` / `"css"`) to
/// any I/O error so the message is unambiguous.
fn read_input(path: &Path, role: &str) -> Result<String, anyhow::Error> {
    std::fs::read_to_string(path)
        .with_context(|| format!("failed to read {role} input file: {}", path.display()))
}

/// Write the rendered PDF bytes to `path`, creating the file if needed.
/// Errors carry the target path so the user can see what we tried.
fn write_output(path: &Path, bytes: &[u8]) -> Result<(), anyhow::Error> {
    std::fs::write(path, bytes)
        .with_context(|| format!("failed to write PDF output: {}", path.display()))
}

/// If `fetch_remote` is set and the binary was built with `--features
/// http`, wrap `inner` in an [`otisk::HttpResolver`] so `http://` and
/// `https://` URLs hit the network. If the feature is off, return an
/// actionable CLI error pointing the user at the rebuild flag.
#[cfg(feature = "http")]
fn wrap_with_http(
    inner: Box<dyn AssetResolver>,
    fetch_remote: bool,
) -> Result<Box<dyn AssetResolver>, RunError> {
    if fetch_remote {
        Ok(Box::new(HttpResolver::new(inner)))
    } else {
        Ok(inner)
    }
}

#[cfg(not(feature = "http"))]
fn wrap_with_http(
    inner: Box<dyn AssetResolver>,
    fetch_remote: bool,
) -> Result<Box<dyn AssetResolver>, RunError> {
    if fetch_remote {
        Err(RunError::Cli(anyhow::anyhow!(
            "--fetch-remote requires this binary to be built with `--features http`; rebuild with `cargo build --release --bin otisk --features http`",
        )))
    } else {
        Ok(inner)
    }
}

#[cfg(test)]
mod tests {
    //! Issue 454 — unit coverage for the reporting/threshold logic that
    //! the CLI integration tests in `tests/cli.rs` exercise end-to-end.
    //! These cover the arms that are awkward to provoke through a real
    //! render: the per-code flood cap and the full severity × `--strict`
    //! matrix.

    use super::{report_diagnostics, Outcome, PER_CODE_DIAGNOSTIC_CAP};
    use otisk::{DiagCode, Diagnostic, Severity};

    fn render(diags: &[Diagnostic], strict: bool) -> (Outcome, String) {
        let mut buf: Vec<u8> = Vec::new();
        let outcome = report_diagnostics(diags, strict, &mut buf);
        (outcome, String::from_utf8(buf).expect("utf-8 output"))
    }

    /// The no-new-noise guard: no diagnostics means no bytes written,
    /// in either mode.
    #[test]
    fn empty_diagnostics_write_nothing() {
        for strict in [false, true] {
            let (outcome, text) = render(&[], strict);
            assert_eq!(outcome, Outcome::Clean);
            assert!(text.is_empty(), "expected silence, got {text:?}");
        }
    }

    /// Severity × `--strict` matrix. `Info` never fails; `Warning` fails
    /// only under `--strict`; `Error` always fails.
    #[test]
    fn failure_threshold_matrix() {
        let cases = [
            (
                Severity::Info,
                DiagCode::EmptyDocument,
                false,
                Outcome::Clean,
            ),
            (
                Severity::Info,
                DiagCode::EmptyDocument,
                true,
                Outcome::Clean,
            ),
            (
                Severity::Warning,
                DiagCode::FontNotFound,
                false,
                Outcome::Clean,
            ),
            (
                Severity::Warning,
                DiagCode::FontNotFound,
                true,
                Outcome::DiagnosticFailure,
            ),
            (
                Severity::Error,
                DiagCode::FontFsTypeRestricted,
                false,
                Outcome::DiagnosticFailure,
            ),
            (
                Severity::Error,
                DiagCode::FontFsTypeRestricted,
                true,
                Outcome::DiagnosticFailure,
            ),
        ];
        for (severity, code, strict, expected) in cases {
            let diag = Diagnostic::new(code, severity, "test message");
            let (outcome, text) = render(std::slice::from_ref(&diag), strict);
            assert_eq!(
                outcome, expected,
                "severity {severity:?} with strict={strict} must yield {expected:?}",
            );
            assert!(
                text.contains("test message"),
                "the diagnostic must always be printed regardless of outcome; got {text:?}",
            );
        }
    }

    /// A hostile stylesheet cannot flood the terminal: at most
    /// `PER_CODE_DIAGNOSTIC_CAP` lines per code, plus one suppression
    /// note that states how many were dropped.
    #[test]
    fn per_code_output_is_capped() {
        let overflow = 37;
        let diags: Vec<Diagnostic> = (0..PER_CODE_DIAGNOSTIC_CAP + overflow)
            .map(|i| {
                Diagnostic::new(
                    DiagCode::UnknownProperty,
                    Severity::Warning,
                    format!("unknown property #{i}"),
                )
            })
            .collect();
        let (outcome, text) = render(&diags, false);
        assert_eq!(outcome, Outcome::Clean);
        let printed = text.lines().filter(|l| l.contains("[W0003 ")).count();
        assert_eq!(
            printed, PER_CODE_DIAGNOSTIC_CAP,
            "exactly the cap many W0003 lines must print; got {printed}",
        );
        assert!(
            text.contains(&format!(
                "and {overflow} more W0003 diagnostic(s) suppressed"
            )),
            "the suppression note must state the dropped count; got {text}",
        );
        // The summary still counts every diagnostic, printed or not.
        assert!(
            text.contains(&format!(
                "{} warning(s)",
                PER_CODE_DIAGNOSTIC_CAP + overflow
            )),
            "the summary must count suppressed diagnostics too; got {text}",
        );
    }

    /// The cap is per code, not global — a second code gets its own
    /// budget and its own suppression note, in stable numeric order.
    #[test]
    fn cap_is_per_code_and_notes_are_ordered() {
        let mut diags: Vec<Diagnostic> = Vec::new();
        for _ in 0..PER_CODE_DIAGNOSTIC_CAP + 2 {
            diags.push(Diagnostic::new(
                DiagCode::ImageLoadFailed,
                Severity::Warning,
                "image",
            ));
        }
        for _ in 0..PER_CODE_DIAGNOSTIC_CAP + 1 {
            diags.push(Diagnostic::new(
                DiagCode::UnknownProperty,
                Severity::Warning,
                "property",
            ));
        }
        let (_, text) = render(&diags, false);
        let notes: Vec<&str> = text
            .lines()
            .filter(|l| l.contains("diagnostic(s) suppressed"))
            .collect();
        assert_eq!(notes.len(), 2, "one note per capped code; got {notes:?}");
        // W0003 sorts before W0011 by numeric slot.
        assert!(
            notes[0].contains("1 more W0003") && notes[1].contains("2 more W0011"),
            "suppression notes must be ordered by numeric code; got {notes:?}",
        );
    }
}
