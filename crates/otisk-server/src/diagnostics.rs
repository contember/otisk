//! Issue 473 — the `POST /render` **diagnostics channel**.
//!
//! Until this module existed, a render over HTTP could substitute a font,
//! drop an unparseable CSS declaration or truncate an overflowing box and
//! tell the caller nothing: `Engine::render` hands back
//! [`otisk::RenderResult::diagnostics`] and the raster path hands back
//! [`otisk::RasterPreview::diagnostics`], and the server dropped both on the
//! floor. The CLI has surfaced these since Issue 26 and the WASM preview
//! since Issue 297; the HTTP surface — the one that renders the artwork that
//! actually ships — had no way to say *"this rendered, but not the way you
//! asked"*.
//!
//! ## Why a response header
//!
//! `POST /render` answers in three shapes and one channel has to reach a
//! caller through all of them:
//!
//! | Path | Response |
//! |---|---|
//! | inline | raw PDF / PNG / JPEG bytes + `Content-Type` — **opaque**, there is no field to add |
//! | `store_output` (Issue 466) | small `StoredArtifact` JSON naming the stored object |
//! | async collect (Issue 437/470) | `GET /render/jobs/{id}/result` — raw bytes again; the `done` poll is JSON |
//!
//! Two of those three carry no JSON body at all, so a body field could only
//! ever have covered `store_output` and the poll — i.e. the channel would
//! have been absent exactly where a caller is most likely to be handed bytes
//! it cannot interpret. Restructuring the inline response into a JSON
//! envelope would reach all three, but at the cost of breaking every current
//! caller (and is explicitly out of scope for Issue 473). **A response
//! header is the only carrier the three shapes already share**, and by
//! [`docs/versioning.md`] §1.5.2 a new response header is explicitly *not* a
//! breaking change — so the channel could be added without moving
//! [`crate::HTTP_SURFACE_REVISION`].
//!
//! The header is therefore stamped on all four response sites uniformly: the
//! inline `200`, the `store_output` `200`, the job poll (`done`), and the job
//! collect. A caller reads one header name and never has to know which shape
//! it asked for. (Issue 475 added the *failure* responses to that list, for
//! the same reason — see below.)
//!
//! ## Why the same header on a failure (Issue 475)
//!
//! 473 reached a caller only on **success**, because the diagnostics hung off
//! the *result*: [`JobResult`](crate::jobs::JobResult) on the async path, the
//! response tail on the sync one. So a render that raised ten warnings and
//! then hit the page ceiling reported the `403` and nothing else — discarding
//! the warnings at exactly the moment they explain the failure. Issue 475
//! moved the carrier up to [`JobRecord`](crate::jobs::JobRecord) and routed
//! the sync refusals through [`error_response`].
//!
//! **The carrier question is genuinely reopened by a failure**, because the
//! argument above does not transfer: an error response *does* have a JSON
//! body, and it is one the client already parses. `ErrorBody` could have
//! grown a `diagnostics` array. It did not, for two reasons:
//!
//! 1. **A body field fragments the channel across the two routes.** An async
//!    failure is not an error response at all — `GET /render/jobs/{id}`
//!    answers `200` with `{"status":"failed", …}`, and the collect answers
//!    `409`. A `diagnostics` field on `ErrorBody` would therefore have to be
//!    mirrored onto `JobStatusBody` and `NotReadyBody` to reach the async
//!    caller, and a client would need **four** readers (sync success header,
//!    sync failure body, poll body, collect body) for **one** channel. The
//!    header is the only carrier every one of those shapes already has — the
//!    same argument 473 made about the success shapes, and it survives being
//!    re-asked. A test pins that the sync and async failures agree.
//! 2. **Diagnostics are about the render, not about the refusal.** Putting
//!    them in `ErrorBody` would make them part of the error contract, read by
//!    every `4xx`/`5xx` on the surface — including the `401`s and `404`s that
//!    never rendered anything. On the header they stay what they are: a
//!    property of a render, present when there was one.
//!
//! So: one header name, on the success and on the failure, on both routes.
//! A caller reads it the same way whatever came back.
//!
//! ### The bounded gap: a timeout or a panic reports nothing
//!
//! Both paths lose the render's diagnostics with the render, and Issue 475
//! deliberately left it that way. `render_output` reports diagnostics by
//! *returning* them; a timeout has no return value (the blocking task is
//! still running — the render cannot be cancelled) and a panic has none
//! either. Making those paths report anything means collecting diagnostics
//! **as they are raised** — a shared sink threaded through the engine
//! boundary, live across `spawn_blocking`, mutated by the render thread and
//! read by the timing-out one. That is a new concurrency question, in
//! exchange for diagnostics on the one class of failure where "the document
//! is too slow" is already the whole finding. Not worth it here; the gap is
//! documented in `docs/http-api.md` so a caller knows it is a decision
//! rather than an oversight.
//!
//! What those paths **do** carry is the request-level entries
//! ([`RenderDiagnostic::OptionIgnored`]), which are known before the engine
//! runs. So a timed-out render still reports that its `dpi` was ignored.
//!
//! ### What Issues 477 and 480 took *out* of that gap: the engine's failures
//!
//! 475 listed a third uncovered failure alongside those two, and it did not
//! belong there. An engine `RenderError` **returns** — the diagnostics were
//! raised into a vec the pipeline owned, and then discarded because
//! `Result<RenderResult, RenderError>` gave the error arm nowhere to put
//! them. No sink and no concurrency were needed, only somewhere to put the
//! list. [`otisk::Engine::render_with_failure_diagnostics`] is that
//! somewhere: an additive sibling returning [`otisk::FailedRender`] — the
//! same `RenderError`, plus what the render had raised — with
//! `otisk::Engine::render` kept as a thin wrapper that drops them, so no
//! existing caller and no pattern match on `RenderError` changed. The PDF
//! branch of `render_output` uses it, which is why a `500 engine_error`
//! carries this header now.
//!
//! Issue 477 left the raster branch behind, and Issue 480 closed it the same
//! way: [`otisk::Engine::render_page_rgba_bounded_with_failure_diagnostics`]
//! answers with [`otisk::FailedRaster`] — the unchanged
//! [`otisk::RasterError`] plus the list — so a `400 page_out_of_range`, a
//! `413 raster_too_large` and a raster-side `RenderError` now carry what
//! their render saw. The information always existed at the moment each was
//! raised: `PageOutOfRange` reports the document's real page count, which is
//! only knowable after layout ran, and `TooManyPixels` reports dimensions
//! measured off the laid-out page. No `RasterError` variant changed either,
//! so `raster_error` maps the same three answers it always did.
//!
//! So every failure this surface can produce *with a value in hand* now
//! reports the diagnostics that value carried, and the gap described above is
//! exactly the two failures that produce no value at all — verified by
//! enumeration in Issue 480, not assumed.
//!
//! ## Why it is bounded *by construction*
//!
//! A hostile (or merely large) document can raise thousands of diagnostics —
//! `UnknownProperty` alone is capped at
//! [`otisk::diag::PER_CODE_DIAGNOSTIC_CAP`] occurrences *per code*. Putting
//! one entry per occurrence in a header is not an option, so the channel
//! **aggregates by (code, severity) and carries an occurrence `count`**: 247
//! truncated boxes are one entry reading `"count":247`, not 247 entries.
//! That is the bound that matters, because it makes the entry count a
//! function of the *vocabulary* (a couple of dozen [`otisk::DiagCode`]s plus
//! this module's own codes) rather than of the document.
//!
//! On top of that, [`MAX_ENTRIES`] caps the list and the overflow is
//! reported as a [`diagnostics_truncated`](DiagnosticCode::Truncated) entry
//! rather than silently dropped — a truncation nobody can see is the failure
//! mode this whole issue was filed about.
//!
//! Because **every** token in the value comes from a closed vocabulary —
//! a `&'static str` code, a `&'static str` severity, a fixed-width engine
//! slug like `W0009`, an integer count — no caller-controlled text ever
//! reaches the header. That is worth stating plainly: it means the value is
//! ASCII by construction (no header-injection surface, no `obs-text`, no
//! encoding question), and it means the entry cap implies a byte cap of
//! well under 2 KiB, comfortably inside every proxy's header budget without
//! any second, byte-counting bound that could truncate the JSON mid-token.
//!
//! ## The `code` vocabulary
//!
//! Modelled on the error `code` contract (`docs/http-api.md`, *Error body
//! shape*): a short, stable, lowercase identifier a client branches on,
//! never prose. Three codes ship here — see [`DiagnosticCode`].
//!
//! Engine diagnostics are deliberately **not** promoted to one HTTP `code`
//! each. They travel under [`DiagnosticCode::EngineDiagnostic`] with the
//! engine's own slug in `diag`, because curating a stable per-`DiagCode`
//! HTTP contract (as `docs/diagnostic-codes.md` does for the CLI) is a
//! larger piece of work that Issue 473 explicitly leaves open. This keeps
//! the HTTP vocabulary tiny and stable *today* while carrying the engine's
//! full code fidelity, and leaves the promotion path free: a `DiagCode` that
//! earns its own HTTP code later gains one without any of these three
//! changing meaning.
//!
//! [`docs/versioning.md`]: https://github.com/contember/otisk/blob/main/docs/versioning.md

use axum::http::{HeaderName, HeaderValue};
use serde::Serialize;

use otisk::{DiagCode, Diagnostic, Severity};

/// The response header carrying the diagnostics list.
///
/// `X-`-prefixed because it matched the `X-Quota-*` family this service used
/// to emit. RFC 6648 deprecates the `X-` convention for *new* protocols, and a
/// greenfield surface would spell this `render-diagnostics`. Issue 487 removed
/// the quota headers, so this is now the only custom header the service sends
/// — but it is a **published** name, and renaming it would break every reader
/// for a cosmetic gain.
pub const RENDER_DIAGNOSTICS_HEADER: HeaderName = HeaderName::from_static("x-render-diagnostics");

/// The most entries the header will carry, before
/// [`DiagnosticCode::Truncated`] takes over.
///
/// Entries are already aggregated per (code, severity), so this bounds the
/// *vocabulary* a single render can report, not its diagnostic volume. 16 is
/// comfortably above what any real document produces (the engine ships 26
/// codes in total and a document that trips more than 16 distinct ones has
/// problems a header will not fix) while keeping the worst-case value under
/// 2 KiB.
pub const MAX_ENTRIES: usize = 16;

/// The stable `code` vocabulary of the diagnostics channel.
///
/// These are HTTP-surface identifiers, in the same spirit as the error
/// `code`s: a client branches on them, and they do not change meaning. Codes
/// may be **added** for new conditions (which by `docs/versioning.md` §1.5.2
/// is not a breaking change), so a client must ignore ones it does not know
/// rather than fail on them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticCode {
    /// `option_ignored` — a field in `options` had no effect on the output
    /// that was produced.
    ///
    /// The entry names the `field` and a machine-readable `reason`. This is
    /// the code Issue 473 downgraded four `400`s into: a `dpi` on a PDF
    /// render is a no-op on a *correct* output (a PDF is vector; there is no
    /// raster to scale), so refusing the whole render bought no output
    /// correctness and broke every caller that forwards one options object
    /// across formats.
    ///
    /// It is emphatically **not** a licence to ignore options in general —
    /// `format` itself is still a hard `415`, because ignoring *that* one
    /// puts PDF bytes at a caller's `.png` key.
    OptionIgnored,
    /// `engine_diagnostic` — a non-fatal diagnostic the render itself
    /// raised: a substituted font, a truncated overflow, a dropped CSS
    /// declaration, a preflight finding.
    ///
    /// The engine's own stable slug travels in `diag` (`W0004`, `W0009`, …);
    /// see `docs/diagnostic-codes.md` for the table. Those slugs are the
    /// engine's contract, not yet this surface's — see the module docs.
    EngineDiagnostic,
    /// `diagnostics_truncated` — the list was longer than [`MAX_ENTRIES`]
    /// and the remainder is not in this header. `count` is how many distinct
    /// entries were dropped.
    ///
    /// Present so that exceeding the bound is **visible**: a silently short
    /// list is indistinguishable from a clean render, which is precisely the
    /// class of lie this channel exists to end.
    Truncated,
}

impl DiagnosticCode {
    /// The wire string.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            DiagnosticCode::OptionIgnored => "option_ignored",
            DiagnosticCode::EngineDiagnostic => "engine_diagnostic",
            DiagnosticCode::Truncated => "diagnostics_truncated",
        }
    }
}

/// Why an option had no effect — a closed vocabulary, so the *reason* is
/// branchable without parsing prose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IgnoredReason {
    /// The field only means something for raster output, and this render
    /// produced a PDF (`page`, `dpi`, `jpeg_quality`).
    RasterOnly,
    /// The field only means something for JPEG, and this render produced a
    /// PNG (`jpeg_quality`; PNG is lossless, so there is no quality to set).
    JpegOnly,
    /// GH #174 — the field only means something for a layout report, and
    /// this render produced a PDF or a raster (`layout`).
    LayoutOnly,
}

impl IgnoredReason {
    /// The wire string.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            IgnoredReason::RasterOnly => "raster_only",
            IgnoredReason::JpegOnly => "jpeg_only",
            IgnoredReason::LayoutOnly => "layout_only",
        }
    }
}

/// One diagnostic, before aggregation.
///
/// Cheap to clone (two words at most): the option variants are resolved
/// during request validation and carried on
/// [`PreparedRender`](crate::routes::render::PreparedRender) so the sync
/// route and the async worker report the identical list, exactly as they
/// already share the identical [`OutputSpec`](crate::routes::render::OutputSpec).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderDiagnostic {
    /// A request option that had no effect on this output.
    OptionIgnored {
        /// The `options` field name, verbatim as the caller spelled it in
        /// the request body.
        field: &'static str,
        /// Why it had no effect.
        reason: IgnoredReason,
    },
    /// A diagnostic raised by the render itself.
    Engine {
        /// The engine's stable diagnostic code.
        code: DiagCode,
        /// The severity this occurrence carried (which a call site may
        /// override away from the code's default, hence carrying it rather
        /// than deriving it).
        severity: Severity,
    },
}

impl RenderDiagnostic {
    /// Convert one engine [`Diagnostic`] into a channel entry.
    ///
    /// The message, span, help text and Fluent arguments are deliberately
    /// dropped: they are localized prose of unbounded length, and a header
    /// is the wrong place for any of that. The code and severity are what a
    /// machine branches on; the prose lives in `docs/diagnostic-codes.md`,
    /// and a caller that wants the full text has the CLI and the WASM
    /// preview, both of which carry it.
    #[must_use]
    pub fn from_engine(diagnostic: &Diagnostic) -> Self {
        RenderDiagnostic::Engine {
            code: diagnostic.code,
            severity: diagnostic.severity,
        }
    }

    /// Map every engine diagnostic of a render onto channel entries,
    /// preserving the engine's own order.
    #[must_use]
    pub fn from_engine_all(diagnostics: &[Diagnostic]) -> Vec<Self> {
        diagnostics.iter().map(Self::from_engine).collect()
    }

    /// The HTTP `code` this entry reports under.
    fn code(self) -> DiagnosticCode {
        match self {
            RenderDiagnostic::OptionIgnored { .. } => DiagnosticCode::OptionIgnored,
            RenderDiagnostic::Engine { .. } => DiagnosticCode::EngineDiagnostic,
        }
    }

    /// The severity this entry reports.
    ///
    /// An ignored option is a `warning`: the render is correct, but the
    /// caller asked for something that did not happen and would otherwise
    /// have no way to find out — which is the whole reason this is a
    /// diagnostic rather than nothing at all.
    fn severity(self) -> Severity {
        match self {
            RenderDiagnostic::OptionIgnored { .. } => Severity::Warning,
            RenderDiagnostic::Engine { severity, .. } => severity,
        }
    }
}

/// One aggregated entry as it appears in the header's JSON array.
///
/// Field order is the declaration order serde emits: `code`, `severity`,
/// `count`, then the per-code detail. Every value is a `&'static str`, a
/// fixed-width slug or an integer — see the module docs on why that matters.
#[derive(Debug, Serialize)]
struct WireEntry {
    /// The stable HTTP code ([`DiagnosticCode`]).
    code: &'static str,
    /// `"error"` | `"warning"` | `"info"`.
    severity: &'static str,
    /// How many times this (code, detail) pair occurred in the render — or,
    /// for `diagnostics_truncated`, how many entries were dropped.
    count: u32,
    /// `option_ignored` only: the `options` field that had no effect.
    #[serde(skip_serializing_if = "Option::is_none")]
    field: Option<&'static str>,
    /// `option_ignored` only: why ([`IgnoredReason`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
    /// `engine_diagnostic` only: the engine's stable slug (`W0009`).
    #[serde(skip_serializing_if = "Option::is_none")]
    diag: Option<String>,
}

/// Aggregate `diagnostics` into the wire entries, in first-occurrence order.
///
/// Order is deliberate and stable: the request-level `option_ignored`
/// entries are produced during option validation and therefore always
/// precede the engine's, and within each group the engine's own emission
/// order is preserved. A stable order is what lets a test pin the header
/// byte-for-byte.
fn aggregate(diagnostics: &[RenderDiagnostic]) -> Vec<WireEntry> {
    let mut keys: Vec<RenderDiagnostic> = Vec::new();
    let mut counts: Vec<u32> = Vec::new();
    for diagnostic in diagnostics {
        // Linear scan: the key space is a couple of dozen entries at the
        // absolute worst (see `MAX_ENTRIES`), so a map would cost more than
        // it saves and would have to be an ordered one anyway.
        if let Some(idx) = keys.iter().position(|k| k == diagnostic) {
            counts[idx] = counts[idx].saturating_add(1);
        } else {
            keys.push(*diagnostic);
            counts.push(1);
        }
    }

    let dropped = keys.len().saturating_sub(MAX_ENTRIES);
    let mut out: Vec<WireEntry> = keys
        .iter()
        .zip(&counts)
        .take(MAX_ENTRIES)
        .map(|(diagnostic, count)| {
            let (field, reason) = match diagnostic {
                RenderDiagnostic::OptionIgnored { field, reason } => {
                    (Some(*field), Some(reason.as_str()))
                }
                RenderDiagnostic::Engine { .. } => (None, None),
            };
            let diag = match diagnostic {
                RenderDiagnostic::Engine { code, .. } => Some(code.to_string()),
                RenderDiagnostic::OptionIgnored { .. } => None,
            };
            WireEntry {
                code: diagnostic.code().as_str(),
                severity: diagnostic.severity().as_str(),
                count: *count,
                field,
                reason,
                diag,
            }
        })
        .collect();
    if dropped > 0 {
        out.push(WireEntry {
            code: DiagnosticCode::Truncated.as_str(),
            severity: Severity::Info.as_str(),
            count: u32::try_from(dropped).unwrap_or(u32::MAX),
            field: None,
            reason: None,
            diag: None,
        });
    }
    out
}

/// Encode `diagnostics` as the header value, or `None` when there is nothing
/// to say.
///
/// **A clean render emits no header at all**, rather than an empty `[]`. The
/// two are equivalent for a client that treats "absent" as "none" — which it
/// must anyway, since every pre-473 build sends nothing — and the vast
/// majority of renders are clean, so this keeps the common response
/// byte-for-byte what it was.
#[must_use]
pub fn header_value(diagnostics: &[RenderDiagnostic]) -> Option<HeaderValue> {
    if diagnostics.is_empty() {
        return None;
    }
    let entries = aggregate(diagnostics);
    let json = serde_json::to_string(&entries).ok()?;
    // Infallible in practice — every byte of `json` comes from a closed
    // ASCII vocabulary (see the module docs) — but a header that cannot be
    // built must never fail the render that succeeded, so this degrades to
    // "no diagnostics header" and says so in the log.
    match HeaderValue::from_str(&json) {
        Ok(value) => Some(value),
        Err(e) => {
            tracing::warn!(
                error = %e,
                "render diagnostics could not be encoded as a header value; dropping them"
            );
            None
        }
    }
}

/// Stamp the diagnostics header onto a finished response, if there are any.
///
/// The single place the channel is attached, so every response site (the
/// inline `200`, `store_output`, the job poll, the job collect, and — since
/// Issue 475 — the refusals) cannot drift into spelling the header
/// differently.
pub fn stamp(response: &mut axum::response::Response, diagnostics: &[RenderDiagnostic]) {
    if let Some(value) = header_value(diagnostics) {
        response
            .headers_mut()
            .insert(RENDER_DIAGNOSTICS_HEADER, value);
    }
}

/// Issue 475 — an [`ApiError`](crate::error::ApiError) response, carrying the
/// diagnostics the render raised before it failed.
///
/// The refusal itself is untouched: same status, same `code`, same body,
/// byte-for-byte what [`IntoResponse`](axum::response::IntoResponse) already
/// produced (including its log line). The only difference is the header —
/// which is the whole point of routing failures through here rather than
/// adding a `diagnostics` field to `ErrorBody`. See the module docs,
/// *Why the same header on a failure*.
#[must_use]
pub fn error_response(
    error: crate::error::ApiError,
    diagnostics: &[RenderDiagnostic],
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let mut response = error.into_response();
    stamp(&mut response, diagnostics);
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine(code: DiagCode) -> RenderDiagnostic {
        RenderDiagnostic::Engine {
            code,
            severity: code.default_severity(),
        }
    }

    #[test]
    fn a_clean_render_emits_no_header() {
        assert!(
            header_value(&[]).is_none(),
            "an empty list must not become an empty array on the wire — the \
             overwhelming majority of renders are clean and must stay \
             byte-identical to the pre-473 response",
        );
    }

    #[test]
    fn repeats_of_one_code_aggregate_into_a_count() {
        // The bound that actually matters: a document with hundreds of
        // truncated boxes must produce ONE entry, not hundreds. Without
        // this the header would be unbounded in the document, and no entry
        // cap could rescue it without hiding real, distinct diagnostics.
        let diagnostics = vec![engine(DiagCode::OverflowTruncated); 247];
        let value = header_value(&diagnostics).expect("diagnostics present");
        assert_eq!(
            value.to_str().unwrap(),
            r#"[{"code":"engine_diagnostic","severity":"info","count":247,"diag":"W0009"}]"#,
        );
    }

    #[test]
    fn option_diagnostics_precede_engine_ones_and_name_the_field() {
        let diagnostics = vec![
            RenderDiagnostic::OptionIgnored {
                field: "dpi",
                reason: IgnoredReason::RasterOnly,
            },
            engine(DiagCode::FontNotFound),
        ];
        let value = header_value(&diagnostics).expect("diagnostics present");
        assert_eq!(
            value.to_str().unwrap(),
            r#"[{"code":"option_ignored","severity":"warning","count":1,"field":"dpi","reason":"raster_only"},{"code":"engine_diagnostic","severity":"warning","count":1,"diag":"W0004"}]"#,
        );
    }

    #[test]
    fn exceeding_the_bound_is_visible_not_silent() {
        // ACCEPTANCE (473): the list is bounded AND exceeding the bound is
        // reported. A short list that looks complete is the same lie the
        // channel exists to remove.
        let codes: Vec<DiagCode> = DiagCode::ALL.to_vec();
        assert!(
            codes.len() > MAX_ENTRIES,
            "the engine must ship more codes than the cap for this test to mean anything",
        );
        let diagnostics: Vec<RenderDiagnostic> = codes.iter().map(|c| engine(*c)).collect();
        let value = header_value(&diagnostics).expect("diagnostics present");
        let text = value.to_str().unwrap();
        let parsed: serde_json::Value = serde_json::from_str(text).expect("valid JSON array");
        let array = parsed.as_array().expect("array");
        assert_eq!(
            array.len(),
            MAX_ENTRIES + 1,
            "the cap plus exactly one truncation entry",
        );
        let last = array.last().unwrap();
        assert_eq!(last["code"], "diagnostics_truncated");
        assert_eq!(
            last["count"].as_u64().unwrap() as usize,
            codes.len() - MAX_ENTRIES,
            "the truncation entry must say how many entries were dropped",
        );
    }

    #[test]
    fn the_worst_case_value_stays_well_inside_a_header_budget() {
        // The entry cap is only a real byte bound because every token comes
        // from a closed vocabulary. Pin the arithmetic: 8 KiB is the
        // conventional per-header ceiling (nginx `large_client_header_buffers`,
        // most CDNs), and the worst case must not be close to it.
        let diagnostics: Vec<RenderDiagnostic> = DiagCode::ALL.iter().map(|c| engine(*c)).collect();
        let value = header_value(&diagnostics).expect("diagnostics present");
        assert!(
            value.len() < 2048,
            "worst-case header is {} bytes; the bound is meant to keep it under 2 KiB",
            value.len(),
        );
    }

    #[test]
    fn a_refusal_carries_the_channel_a_success_would() {
        // ACCEPTANCE (475): the failure path uses the SAME header, produced by
        // the SAME encoder, as the success path — not a body field, not a
        // second name. Asserted by construction: the value on a `403` is
        // byte-identical to `header_value` for the same list.
        use axum::http::StatusCode;
        let diagnostics = vec![engine(DiagCode::OverflowTruncated)];
        let response = error_response(
            crate::error::ApiError::PageLimitExceeded { pages: 3, limit: 2 },
            &diagnostics,
        );
        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "the refusal itself must be untouched — this issue changes what a \
             failure REPORTS, never which renders fail or with what status",
        );
        let stamped = response
            .headers()
            .get(RENDER_DIAGNOSTICS_HEADER)
            .expect("a refusal with diagnostics must carry them");
        assert_eq!(
            stamped,
            &header_value(&diagnostics).expect("diagnostics present"),
            "one encoder, one header: a client parses a failure exactly as it \
             parses a success",
        );
    }

    #[test]
    fn a_refusal_with_nothing_to_report_carries_no_header() {
        // The rule 473 set holds on the failure path too: absent means none.
        // A pre-render refusal (the engine never ran) is therefore
        // byte-for-byte the response every earlier build sent.
        let response = error_response(
            crate::error::ApiError::BadRequest {
                reason: "unknown option".to_owned(),
            },
            &[],
        );
        assert!(
            response.headers().get(RENDER_DIAGNOSTICS_HEADER).is_none(),
            "an empty list must not become an empty array on a refusal either",
        );
    }

    #[test]
    fn the_value_is_pure_ascii() {
        // No caller-controlled text ever reaches the header, so the value
        // cannot carry a non-ASCII byte, a control character or a CRLF. This
        // is what makes the channel injection-free by construction rather
        // than by escaping.
        let diagnostics: Vec<RenderDiagnostic> = DiagCode::ALL.iter().map(|c| engine(*c)).collect();
        let value = header_value(&diagnostics).expect("diagnostics present");
        assert!(
            value.as_bytes().iter().all(|b| (0x20..0x7f).contains(b)),
            "every byte must be printable ASCII",
        );
    }
}
