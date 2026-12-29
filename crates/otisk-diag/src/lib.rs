//! The diagnostic surface.
//!
//! Per `SPECIFICATION.md` §4.6 the engine emits non-fatal diagnostics
//! (overflow, font fallback usage, unknown CSS properties, preflight
//! findings, …) alongside the PDF output. Every diagnostic carries a
//! stable error code (`E0005` / `W0003`-style; the prefix follows the
//! code's default severity), a severity, an optional source
//! span, an already-localized message, and the structured arguments used
//! to format that message, so downstream tools (the CLI pretty-printer,
//! IDE plugins) can re-translate or re-render without re-running the
//! whole pipeline.
//!
//! ## Layering
//!
//! * [`code`]: [`DiagCode`] enum + the static metadata for each variant
//!   (numeric code, Fluent id, default severity, surface, help pointer).
//! * [`i18n`]: the typed [`Locale`] a caller picks messages in.
//! * [`bundle`]: [`LocaleBundle`], a thin wrapper over `fluent-bundle`
//!   that owns one parsed `.ftl` resource per locale. The FTL strings
//!   are embedded via `include_str!` at compile time so the engine never
//!   touches the filesystem at runtime (spec §3.7 sandbox default).
//!
//! The public surface is intentionally small: callers either read a
//! [`Diagnostic`]'s typed fields off the render result's `diagnostics`
//! or call `Diagnostic::to_string` (`Display`) for the canonical
//! one-line form.

pub mod bundle;
pub mod code;
pub mod i18n;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::fmt;

pub use bundle::LocaleBundle;
pub use code::{DiagCode, DiagSeverity, Severity, Surface};
pub use i18n::Locale;

/// Soft cap on diagnostics emitted per render.
///
/// Hostile stylesheets ("p { wibble: 1px; wobble: 2px; … }" repeated
/// thousands of times) could otherwise inflate [`crate::RenderResult`]
/// without bound. The cascade is already O(rules × elements); folding a
/// per-render budget into the diagnostic builder keeps memory growth
/// linear in the budget rather than the input size. Spec §3.8 calls
/// this out as "DoS-resistant by design".
///
/// The cap applies *per code class* — currently only
/// [`DiagCode::UnknownProperty`] uses it, but the helper
/// `emit_capped` generalises for future code classes (e.g. fuzz-style
/// `InvalidColor` floods).
pub const PER_CODE_DIAGNOSTIC_CAP: usize = 50;

/// A non-fatal diagnostic emitted during rendering.
///
/// Pre-localized at construction time via a [`LocaleBundle`]; `args`
/// preserves the structured arguments so a consumer that wants a
/// different locale (e.g. server in `en`, client in `cs`) can re-format
/// without re-running the pipeline. The combination of `code` + `args`
/// is the canonical machine-readable identity of a diagnostic.
///
/// `#[non_exhaustive]` so adding fields is not a breaking change. Match
/// by named field, not destructure.
///
/// ## Issue 140
///
/// The `help` field carries a stable, English-only pointer at the
/// relevant CSS / PDF spec section (e.g.
/// `"see CSS Color 4 §15.4 for the list of recognised colour
/// syntaxes"`). It is populated automatically by
/// [`Diagnostic::from_code`] from [`DiagCode::help`]; callers that use
/// [`Diagnostic::new`] start with `help: None` and may attach a help
/// line via [`Diagnostic::with_help`].
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct Diagnostic {
    /// Stable error code (e.g. [`DiagCode::FontNotFound`] is `W0004`).
    pub code: DiagCode,
    /// Severity classification — drives whether a CLI prints in red
    /// (`Error`), yellow (`Warning`) or grey (`Info`).
    pub severity: Severity,
    /// Optional pointer into the source HTML/CSS. `None` when the
    /// diagnostic does not correspond to a specific source location
    /// (e.g. a font fetch failure references the resolver, not the
    /// stylesheet line).
    pub span: Option<SourceSpan>,
    /// The diagnostic message, already formatted in the active locale.
    /// Same content [`fmt::Display`] would produce, minus the
    /// `[Wxxxx Sev] ` prefix — that prefix is added by `Display`.
    pub message: String,
    /// Structured arguments used to format `message`. Preserved so a
    /// downstream consumer can re-render in a different locale. Keys
    /// match the `{$arg}` placeholders in the FTL bundle.
    pub args: BTreeMap<String, String>,
    /// Optional `help:` pointer at the relevant CSS / PDF spec
    /// section. English-only — the help string is intentionally not
    /// localised because the spec it points at is itself in English.
    /// Populated automatically by [`Diagnostic::from_code`] from
    /// [`DiagCode::help`]; surfaced as a second line by
    /// [`Diagnostic`]'s `Display` impl.
    pub help: Option<String>,
}

impl Diagnostic {
    /// Build a diagnostic by formatting `code` through `bundle` with
    /// `args`. The resulting `Diagnostic` carries the already-localized
    /// message; the bundle is consulted exactly once per call. The
    /// `help` field is populated from [`DiagCode::help`].
    ///
    /// `severity` overrides [`DiagCode::default_severity`] — callers
    /// can promote a warning to an error (or vice versa) without
    /// touching the global table. Pass `code.default_severity()` if you
    /// have no reason to override.
    #[must_use]
    pub fn from_code(
        code: DiagCode,
        severity: Severity,
        span: Option<SourceSpan>,
        args: BTreeMap<String, String>,
        bundle: &LocaleBundle,
    ) -> Self {
        let message = bundle.format(code, &args);
        let help = code.help().map(str::to_owned);
        Self {
            code,
            severity,
            span,
            message,
            args,
            help,
        }
    }

    /// Lower-level constructor for diagnostics whose message is already
    /// known (tests, future callers that bypass the bundle).
    ///
    /// `help` is left as `None`; chain [`Self::with_help`] to attach a
    /// help line.
    #[must_use]
    pub fn new(code: DiagCode, severity: Severity, message: impl Into<String>) -> Self {
        Self {
            code,
            severity,
            span: None,
            message: message.into(),
            args: BTreeMap::new(),
            help: None,
        }
    }

    /// Builder-style setter for the `help` field.
    ///
    /// Replaces any existing `help` value (including the default
    /// pulled from [`DiagCode::help`]). Useful when a caller wants to
    /// override the generic pointer with a more specific tip — e.g.
    /// "did you mean `color: rebeccapurple`?".
    #[must_use]
    pub fn with_help(mut self, help: impl Into<String>) -> Self {
        self.help = Some(help.into());
        self
    }
}

impl fmt::Display for Diagnostic {
    /// Canonical form:
    ///
    /// ```text
    /// [Wxxxx Sev] message
    ///   help: <spec pointer>
    /// ```
    ///
    /// The code prefix follows [`DiagCode`]'s `Display`: `E` for
    /// Error-default codes, `W` otherwise — matching the canonical
    /// table in `docs/diagnostic-codes.md` (Issue 422).
    ///
    /// The `help:` line is omitted when [`Self::help`] is `None`.
    /// Multi-line output keeps each line under 100 columns when the
    /// upstream messages do; the indent (`  help:`) matches the rustc
    /// convention so CLI consumers don't have to special-case the
    /// engine's diagnostics.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{} {}] {}", self.code, self.severity, self.message)?;
        if let Some(help) = &self.help {
            write!(f, "\n  help: {help}")?;
        }
        Ok(())
    }
}

/// A pointer into the source HTML/CSS for diagnostic display.
///
/// Phase 1 only emits source spans for stylesheet declarations (we have
/// the byte offset from [`crate::style::css::cascade::MatchedDeclaration::source_offset`]);
/// HTML spans land alongside the rich-error HTML parser in a later
/// phase. `line` / `column` are 1-based to match `cssparser` /
/// `html5ever` conventions and what a designer would see in their
/// editor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SourceSpan {
    /// Start byte offset in the source string (inclusive, 0-based).
    pub start: u32,
    /// End byte offset in the source string (exclusive, 0-based).
    pub end: u32,
    /// 1-based line number of `start`.
    pub line: u32,
    /// 1-based column number of `start` (in bytes, not graphemes).
    pub column: u32,
}

impl SourceSpan {
    /// Construct a span from byte offsets, computing `line` / `column`
    /// against `source`. Convenience for diagnostic emitters that have
    /// access to the original input.
    ///
    /// If `start` is past the end of `source`, the line/column point at
    /// the last byte of `source`. Out-of-range inputs never panic.
    #[must_use]
    pub fn from_offsets(source: &str, start: u32, end: u32) -> Self {
        // Clamp once — saves repeated bounds checks below.
        let clamped = usize::try_from(start)
            .unwrap_or(usize::MAX)
            .min(source.len());
        let prefix = &source.as_bytes()[..clamped];
        let mut line: u32 = 1;
        let mut last_nl: usize = 0;
        for (i, b) in prefix.iter().enumerate() {
            if *b == b'\n' {
                line += 1;
                last_nl = i + 1;
            }
        }
        let column = u32::try_from(clamped - last_nl).unwrap_or(u32::MAX) + 1;
        Self {
            start,
            end,
            line,
            column,
        }
    }
}

/// Reserved `args` key on a truncation summary diagnostic naming the
/// capped class it summarizes.
///
/// [`emit_capped`] stamps the summary produced by `summary_factory`
/// with `args[CAPPED_CODE_ARG] = <fluent id of the capped code>` (e.g.
/// `"unknown-property"`). Two purposes:
///
/// 1. **Per-class dedup** (Issue 422) — several capped classes may
///    share one `summary_code` (all current `pipeline.rs` call sites
///    use [`DiagCode::ResourceLimitExceeded`]); without the marker the
///    second class's truncation would find the first class's summary
///    and stay silent. The marker lets the helper key the
///    "already summarized" check on the *capped* class.
/// 2. **Machine-readable provenance** — a downstream consumer can tell
///    which diagnostic class a `ResourceLimitExceeded` summary refers
///    to without parsing the localized message.
///
/// The marker is added *after* `summary_factory` has produced (and
/// formatted) the summary, so it can never leak into a localized
/// message; no shipped template uses a `capped-code` argument.
pub const CAPPED_CODE_ARG: &str = "capped-code";

/// Helper for emitters that need to honour [`PER_CODE_DIAGNOSTIC_CAP`].
///
/// Tracks the count of `diag.code` in `out` and, once the cap is reached,
/// pushes exactly one summary diagnostic carrying `summary_code` so the
/// consumer knows the list was truncated. The summary is stamped with
/// `args[`[`CAPPED_CODE_ARG`]`] = diag.code.fluent_id()` and the
/// "already summarized" check is keyed on that marker — so two capped
/// classes sharing the same `summary_code` (e.g. both summarizing as
/// [`DiagCode::ResourceLimitExceeded`]) each get their own summary
/// (Issue 422). `summary_factory` is only invoked on the first cap-hit
/// *per capped class*; subsequent calls observe the existing marked
/// summary in `out` and short-circuit. Returns `true` iff `diag` was
/// actually pushed.
pub fn emit_capped(
    out: &mut Vec<Diagnostic>,
    diag: Diagnostic,
    cap: usize,
    summary_code: DiagCode,
    summary_factory: impl FnOnce() -> Diagnostic,
) -> bool {
    let same_code_count = out.iter().filter(|d| d.code == diag.code).count();
    if same_code_count < cap {
        out.push(diag);
        return true;
    }
    let capped_id = diag.code.fluent_id();
    let already_summarized = out.iter().any(|d| {
        d.code == summary_code && d.args.get(CAPPED_CODE_ARG).map(String::as_str) == Some(capped_id)
    });
    if !already_summarized {
        let mut summary = summary_factory();
        summary
            .args
            .insert(CAPPED_CODE_ARG.to_owned(), capped_id.to_owned());
        out.push(summary);
    }
    false
}
