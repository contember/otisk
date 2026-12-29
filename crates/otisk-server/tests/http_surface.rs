//! Issue 474 — the change-detector for the **HTTP surface** of `otisk-server`.
//!
//! `docs/versioning.md` §1.5 states what the HTTP surface promises and says
//! every break bumps [`otisk_server::HTTP_SURFACE_REVISION`] "in the same
//! commit". Issue 472 shipped the policy and the constant; nothing forced the
//! next author to move it. This file is that force: it enumerates the surface
//! from the source tree, compares it to the committed
//! `tests/http_surface.snapshot`, and fails on any drift with the §1.5
//! question spelled out.
//!
//! It is the HTTP counterpart of `crates/otisk/tests/public_api.rs` +
//! `public_api.snapshot`, and it is named after them.
//!
//! ## What this gate is, and what it is not
//!
//! The Rust snapshot works because it is mechanical: the compiler already
//! knows what `pub` means, so the enumeration cannot disagree with reality.
//! The HTTP surface has no such oracle — nothing in the type system knows that
//! `dpi` is a request field or that `page_out_of_range` is a string a caller
//! branches on. So this gate is **partly mechanical, and says exactly which
//! part**:
//!
//! | Section | Where it comes from |
//! |---|---|
//! | `revision` | the constant itself (`otisk_server::HTTP_SURFACE_REVISION`) |
//! | `route` | the route table in `build_app` (`src/lib.rs`), parsed |
//! | `status` | the `StatusCode::*` constants each routed handler names |
//! | `body` | **hand-maintained** — [`WIRE_TYPES`], the one table below |
//! | `request-field` / `response-field` | the serde types named by that table, parsed |
//! | `error` | `ApiError::code()` × `ApiError::status()` (`src/error.rs`), parsed |
//! | `accepted-value` | `parse_format`'s match arms, parsed; the four option
//!   vocabularies, **probed** through the very `parse_lenient` the handler calls |
//! | `constant` | the named surface defaults, parsed out of `src/routes/render.rs` |
//! | `diagnostic-*` / `job-status` | the `as_str` maps of the wire vocabularies, parsed |
//!
//! **The line is drawn at "which shape is on the wire".** That single fact —
//! `Health` is the `/healthz` body, `RenderRequest` is what `POST /render`
//! accepts — is not in the type system and cannot be derived from it, so it is
//! written by hand in [`WIRE_TYPES`]. Everything downstream of it (the fields,
//! their wire names, their JSON types, required/optional, always/conditional)
//! is read out of the source. The hand-maintained half is the 14 `body` lines,
//! which change about once a year; the mechanical half is the other 158, which
//! change every time somebody touches a handler.
//!
//! That table is itself gated: [`wire_type_table_covers_every_serde_type`]
//! fails if a `#[derive(Serialize)]`/`Deserialize` type appears anywhere under
//! `src/` without being classified as either on the wire ([`WIRE_TYPES`]) or
//! deliberately not ([`NOT_ON_THE_WIRE`]). A new response body therefore cannot
//! be added without a human writing down where it is observable.
//!
//! ## What this snapshot does NOT cover
//!
//! A green run of this test is **not** proof that the surface is unchanged.
//! Deliberately outside:
//!
//! 1. **Response headers**, except the `X-Render-Diagnostics` payload
//!    vocabulary. §1.5.1's trigger list does not mention headers at all, and
//!    §1.5.2 makes new ones explicitly non-breaking. `X-Quota-*`, `Retry-After`,
//!    `Location` and `X-Request-Id` are not enumerated here.
//! 2. **Numeric limits and validation ranges** — `jpeg_quality` 1..=100, the
//!    `dpi` and `page` bounds, the body caps, the per-tenant ceilings. A
//!    *lowered* limit is a §1.5.1 break and this gate will not see it. Only the
//!    named defaults in the `constant` section are pinned.
//! 3. **Which errors each route can produce.** The `error` section enumerates
//!    the whole `code → status` map; the route × code matrix is not derivable
//!    (any handler may return any `ApiError`).
//! 4. **Error `message` prose** — §1.5.2 makes it explicitly non-breaking.
//! 5. **Semantics.** Whether a request *means* the same thing — §1.5.1's
//!    "a default changes so an unchanged request produces a materially
//!    different response" — is a behaviour question. This gate compares shapes.
//!    `tests/api.rs` is where behaviour is pinned.
//! 6. **Configuration-dependent surface.** Body caps, auth on/off, store
//!    backend and quota budgets are deployment configuration, which §1.5.1
//!    explicitly distinguishes from the surface.
//! 7. **Widening.** A newly *accepted* spelling of an option value is invisible
//!    here unless it is in [`OPTION_VOCABULARIES`]' candidate list — by design:
//!    a widening is non-breaking under §1.5.2, and the probe exists to catch
//!    the narrowing that is.
//!
//! ## Additive vs. breaking (Issue 474, task 4)
//!
//! The gate classifies a diff structurally and **can** tell the two apart for
//! most of what it covers:
//!
//! - a **line added** is an addition — a new route, a new response field, a new
//!   error `code`, a widened value set. §1.5.2 says these do not bump the
//!   revision, and the failure message says so, so nobody bumps reflexively.
//! - a **line removed or its shape changed** is a candidate §1.5.1 break — a
//!   route or field that disappeared, a field that changed JSON type or became
//!   conditional, an error `code` whose status moved.
//! - a **reordering** with no line added or removed is neither: serde emits in
//!   declaration order, so the file records it, but JSON object order is not a
//!   §1.5.1 trigger.
//!
//! What it cannot do is *decide* the removal case, and it does not pretend to:
//! a removed error `code` may be a widening (the condition can no longer
//! arise), which §1.5.2 permits. So the human decision is **forced and
//! recorded** instead of implied — a removal or shape change with an unchanged
//! revision cannot be regenerated by `UPDATE_SNAPSHOT=1` alone. Either the
//! revision moves in the same commit, or the author states why it did not:
//!
//! ```bash
//! UPDATE_SNAPSHOT=1 HTTP_SURFACE_NON_BREAKING="why, per §1.5.2" \
//!   cargo test -p otisk-server --test http_surface
//! ```
//!
//! which writes the reason into the snapshot's header as an `# ack` line, next
//! to the lines it excuses. The judgement outlives the commit message.
//!
//! The reverse — a revision bump on an additive-only diff — is *allowed*
//! without ceremony, because the break may be in something this snapshot does
//! not cover (a lowered limit, a changed default). Refusing it would be the
//! gate claiming a completeness it does not have.
//!
//! ## Clause 2 — the `### Breaking` changelog entry (Issue 481)
//!
//! §1.5 states three clauses. Issue 474 gated the third — the revision bump —
//! and its own ledger recorded that the second, *every break is listed under
//! `### Breaking` in `CHANGELOG.md`*, was still honour-system. That is the half
//! a **human** reads, and the policy calls an unlisted break "a defect in the
//! release, not a permitted omission". [`an_http_break_is_listed_in_the_changelog`]
//! is that clause's gate.
//!
//! **The obstacle is that this house does not write changelog entries when work
//! lands.** Release notes are cut in their own commit at release time, and
//! `## [Unreleased]` has sat empty since it was created. A gate that demanded a
//! changelog edit from every commit would contradict the workflow on every issue
//! and be routed around inside a month. So the obligation is scoped to exactly
//! the case §1.5 calls a defect, and to nothing else:
//!
//! - `HTTP_SURFACE_REVISION` **equals** the revision the last release shipped —
//!   ordinary work, breaking or not on the Rust side — and there is **no
//!   changelog obligation whatever**. That is the overwhelming majority of
//!   commits, and it is pinned against the real file by
//!   [`a_non_breaking_change_needs_no_changelog_edit`] rather than promised.
//! - `HTTP_SURFACE_REVISION` is **above** it: `## [Unreleased]` must carry a
//!   `### Breaking` bullet. The release cut folds that bullet into the version
//!   entry and moves the marker; `[Unreleased]` goes back to empty.
//!
//! The revision the last release shipped is read from a marker line in
//! `CHANGELOG.md`'s header ([`RELEASED_MARKER`]), because nothing else in a
//! checkout knows it: tags are not always fetched, and no released binary is on
//! the machine running the test. Putting it in the changelog also means the
//! release cut — the one commit that changes the answer — edits it in the file
//! it is already editing.
//!
//! **The seed case read `none`, and that was not a dodge.** Revision 1 was
//! unreleased when this gate was written — Issue 472 introduced the field
//! additively and Issues 473, 475, 477 and 480 were each classified
//! non-breaking, so "the revision differs from the last release" was true
//! throughout while **no HTTP break had shipped**. A gate keyed naively on that
//! difference would have opened by demanding a `### Breaking` entry that would
//! be false. (v2.0.0 then shipped revision 1 and moved the marker off `none`;
//! v2.1.0 shipped the first real break and moved it to 2.) `none` means *no released build reports
//! `http_surface_revision` at all* — §1.5.3's "surface unknown", deliberately
//! not revision 0 — and the gate takes the introducing revision
//! ([`INTRODUCED_REVISION`]) as the baseline, because the introduction of a
//! response field is an addition under §1.5.2.
//!
//! Two things it deliberately does not do. It does not **read** the bullet:
//! whether the prose really names the old and the new behaviour is a review
//! question, and a gate that tried would be a spellchecker with opinions. And it
//! does not run in **reverse** — a `### Breaking` bullet with the revision
//! standing still is fine, because §2's Rust surface writes its breaks into the
//! same section and this gate has no business classifying those.
//!
//! ## Regenerating
//!
//! ```bash
//! UPDATE_SNAPSHOT=1 cargo test -p otisk-server --test http_surface
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use syn::visit::Visit;
use syn::{Expr, Fields, File, ImplItem, Item, Lit, Pat, Stmt, Type};

// ---------------------------------------------------------------------------
// The hand-maintained half: which shape is observable where.
// ---------------------------------------------------------------------------

/// Request bodies are read by the caller's writer; response bodies by its
/// reader. The distinction decides what the optionality column means.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Dir {
    /// The caller sends it: a field is `required` or `optional`.
    Request,
    /// The caller receives it: a field is `always` present or `conditional`.
    Response,
}

/// One serde type that reaches the wire, and where a caller observes it.
struct WireType {
    /// The observation site, in the caller's vocabulary: a route + status, a
    /// nested position inside another shape, or a header.
    site: &'static str,
    /// Which side of the exchange.
    dir: Dir,
    /// Path under `crates/otisk-server/src/` holding the type.
    file: &'static str,
    /// The Rust type whose fields are enumerated.
    ty: &'static str,
}

/// **The one hand-maintained table in this file** (Issue 474, task 2).
///
/// The compiler knows `Health` has three `pub` fields; it does not know
/// `Health` is what `GET /healthz` answers with. That binding is written here
/// and nowhere else — the fields themselves are read from the source, so this
/// table cannot silently under-report a shape, only misplace it.
///
/// A type may appear twice when the same shape is observable at two sites
/// (`RenderRequest` is the body of both render routes, exactly as
/// `submit_job` deserialising `RenderRequest` guarantees).
const WIRE_TYPES: &[WireType] = &[
    WireType {
        site: "POST /render",
        dir: Dir::Request,
        file: "routes/render.rs",
        ty: "RenderRequest",
    },
    WireType {
        site: "POST /render/jobs",
        dir: Dir::Request,
        file: "routes/render.rs",
        ty: "RenderRequest",
    },
    WireType {
        site: "RenderRequest.options",
        dir: Dir::Request,
        file: "routes/render.rs",
        ty: "RenderOptionsBody",
    },
    WireType {
        site: "RenderOptionsBody.page_size",
        dir: Dir::Request,
        file: "routes/render.rs",
        ty: "PageSizeBody",
    },
    WireType {
        site: "RenderOptionsBody.margins_mm",
        dir: Dir::Request,
        file: "routes/render.rs",
        ty: "MarginsBody",
    },
    WireType {
        site: "RenderOptionsBody.pages",
        dir: Dir::Request,
        file: "routes/render.rs",
        ty: "PagesBody",
    },
    WireType {
        site: "RenderOptionsBody.layout",
        dir: Dir::Request,
        file: "routes/render.rs",
        ty: "LayoutOptionsBody",
    },
    WireType {
        site: "GET /healthz 200",
        dir: Dir::Response,
        file: "routes/health.rs",
        ty: "Health",
    },
    WireType {
        site: "POST /render 200 (store_output)",
        dir: Dir::Response,
        file: "routes/render.rs",
        ty: "StoredArtifact",
    },
    WireType {
        site: "POST /render 200 (stored pages)",
        dir: Dir::Response,
        file: "routes/render.rs",
        ty: "StoredPages",
    },
    WireType {
        site: "StoredPages.pages",
        dir: Dir::Response,
        file: "routes/render.rs",
        ty: "StoredPage",
    },
    WireType {
        site: "POST /render/jobs 202",
        dir: Dir::Response,
        file: "routes/jobs.rs",
        ty: "SubmitAccepted",
    },
    WireType {
        site: "GET /render/jobs/{id} 200",
        dir: Dir::Response,
        file: "routes/jobs.rs",
        ty: "JobStatusBody",
    },
    WireType {
        site: "GET /render/jobs/{id}/result 409",
        dir: Dir::Response,
        file: "routes/jobs.rs",
        ty: "NotReadyBody",
    },
    WireType {
        site: "any 4xx/5xx",
        dir: Dir::Response,
        file: "error.rs",
        ty: "ErrorBody",
    },
    WireType {
        site: "ErrorBody.missing[]",
        dir: Dir::Response,
        file: "error.rs",
        ty: "MissingAssetBody",
    },
    WireType {
        site: "header x-render-diagnostics []",
        dir: Dir::Response,
        file: "diagnostics.rs",
        ty: "WireEntry",
    },
    WireType {
        site: "POST {callback_url} (outbound)",
        dir: Dir::Response,
        file: "callback.rs",
        ty: "Notification",
    },
];

/// serde types under `src/` that are deliberately **not** part of the HTTP
/// surface, with the reason. Empty today; the mechanism exists so that a
/// future `#[derive(Serialize)]` on an internal record (a store manifest, a
/// config dump) can be classified rather than silently swelling the surface.
const NOT_ON_THE_WIRE: &[(&str, &str, &str)] = &[];

/// Option fields whose accepted spellings are owned by a `parse_lenient` in an
/// engine crate, and the candidate spellings this gate probes.
///
/// The probe calls the **same function the handler calls**, so an accepted
/// spelling that stops being accepted — a narrowing, §1.5.1 — loses its line
/// here. A spelling that starts being accepted and is not in the candidate
/// list stays invisible; that is a widening, which §1.5.2 makes non-breaking.
/// The list therefore never needs updating to keep the gate sound, only to
/// widen what it can see.
const OPTION_VOCABULARIES: &[(&str, &[&str])] = &[
    (
        "options.page_size",
        &[
            "A3", "a3", "A4", "a4", "A5", "a5", "Letter", "letter", "Legal", "legal", "Tabloid",
            "tabloid",
        ],
    ),
    (
        "options.orientation",
        &["portrait", "Portrait", "landscape", "Landscape"],
    ),
    (
        "options.color_profile",
        &[
            "srgb", "sRGB", "SRGB", "fogra39", "FOGRA39", "swop_v2", "swop-v2", "swopv2", "SWOP_V2",
        ],
    ),
    (
        "options.preflight",
        &["none", "None", "warn", "Warn", "fail", "Fail"],
    ),
];

/// Named constants in `src/routes/render.rs` that are surface **defaults** — a
/// change to one is §1.5.1's "a default changes so that an unchanged request
/// produces a materially different response". The values are read from the
/// source; which constants qualify is the hand-maintained part.
const SURFACE_CONSTANTS: &[(&str, &str, &str)] = &[
    ("routes/render.rs", "DEFAULT_DPI", "options.dpi default"),
    (
        "routes/render.rs",
        "DEFAULT_JPEG_QUALITY",
        "options.jpeg_quality default",
    ),
    (
        "diagnostics.rs",
        "MAX_ENTRIES",
        "x-render-diagnostics max entries",
    ),
];

/// `StatusCode::<NAME>` → the number a caller sees. Deliberately a closed list:
/// a handler naming a status that is not here fails the gate rather than being
/// dropped from the snapshot.
const STATUS_NUMBERS: &[(&str, u16)] = &[
    ("OK", 200),
    ("CREATED", 201),
    ("ACCEPTED", 202),
    ("NO_CONTENT", 204),
    ("SEE_OTHER", 303),
    ("BAD_REQUEST", 400),
    ("UNAUTHORIZED", 401),
    ("FORBIDDEN", 403),
    ("NOT_FOUND", 404),
    ("METHOD_NOT_ALLOWED", 405),
    ("CONFLICT", 409),
    ("PAYLOAD_TOO_LARGE", 413),
    ("UNSUPPORTED_MEDIA_TYPE", 415),
    ("UNPROCESSABLE_ENTITY", 422),
    ("TOO_MANY_REQUESTS", 429),
    ("INTERNAL_SERVER_ERROR", 500),
    ("SERVICE_UNAVAILABLE", 503),
];

/// The axum routing helpers that name an HTTP method in the route table.
const METHOD_FNS: &[&str] = &[
    "get", "post", "put", "head", "delete", "patch", "options", "trace",
];

// ---------------------------------------------------------------------------
// Snapshot lines
// ---------------------------------------------------------------------------

/// One snapshot line: a `kind`, a `key` (the identity §1.5.1 governs) and an
/// optional `shape` (what that identity currently looks like).
///
/// The split is what lets the failure message separate an addition from a
/// removal from a retyping. Columns are separated by two-or-more spaces, so
/// the file can be aligned and still parsed back.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct Line {
    kind: &'static str,
    key: String,
    shape: Option<String>,
}

impl Line {
    fn new(kind: &'static str, key: impl Into<String>, shape: Option<String>) -> Self {
        Self {
            kind,
            key: key.into(),
            shape,
        }
    }
    fn bare(kind: &'static str, key: impl Into<String>) -> Self {
        Self::new(kind, key, None)
    }
    fn render(&self, kind_w: usize, key_w: usize) -> String {
        match &self.shape {
            Some(shape) => format!(
                "{:<kind_w$}  {:<key_w$}  {shape}",
                self.kind,
                self.key,
                kind_w = kind_w,
                key_w = key_w
            ),
            None => format!("{:<kind_w$}  {}", self.kind, self.key, kind_w = kind_w),
        }
    }
}

/// A titled group of lines in the rendered file.
struct Section {
    comment: &'static str,
    lines: Vec<Line>,
}

// ---------------------------------------------------------------------------
// Source access
// ---------------------------------------------------------------------------

fn src_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")
}

fn parse_src(rel: &str) -> File {
    let path = src_root().join(rel);
    let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    syn::parse_file(&text).unwrap_or_else(|e| panic!("parse {}: {e}", path.display()))
}

/// Every `.rs` file under `src/`, relative to it, sorted.
fn all_src_files() -> Vec<String> {
    fn walk(dir: &Path, base: &Path, out: &mut Vec<String>) {
        let entries =
            fs::read_dir(dir).unwrap_or_else(|e| panic!("read_dir {}: {e}", dir.display()));
        for entry in entries {
            let entry = entry.expect("dir entry");
            let path = entry.path();
            if path.is_dir() {
                walk(&path, base, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(
                    path.strip_prefix(base)
                        .expect("under src")
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
    }
    let base = src_root();
    let mut out = Vec::new();
    walk(&base, &base, &mut out);
    out.sort();
    out
}

/// `#[cfg(test)]` on an item — test-only code is not surface.
fn is_cfg_test(attrs: &[syn::Attribute]) -> bool {
    attrs
        .iter()
        .any(|a| a.path().is_ident("cfg") && a.to_token_stream_string().contains("test"))
}

/// Minimal token rendering that does not need the `quote` crate: the attribute
/// is re-read from its span-free structure via `syn`'s `Meta`.
trait TokenText {
    fn to_token_stream_string(&self) -> String;
}

impl TokenText for syn::Attribute {
    fn to_token_stream_string(&self) -> String {
        match &self.meta {
            syn::Meta::Path(p) => path_string(p),
            syn::Meta::List(l) => format!("{}({})", path_string(&l.path), l.tokens),
            syn::Meta::NameValue(nv) => format!("{} = ..", path_string(&nv.path)),
        }
    }
}

fn path_string(path: &syn::Path) -> String {
    path.segments
        .iter()
        .map(|s| s.ident.to_string())
        .collect::<Vec<_>>()
        .join("::")
}

/// Walk the items of a file, skipping `#[cfg(test)]` modules, applying `f`.
fn visit_items(items: &[Item], f: &mut impl FnMut(&Item)) {
    for item in items {
        if let Item::Mod(m) = item {
            if is_cfg_test(&m.attrs) || m.ident == "tests" {
                continue;
            }
            if let Some((_, inner)) = &m.content {
                visit_items(inner, f);
            }
            continue;
        }
        f(item);
    }
}

// ---------------------------------------------------------------------------
// Section 1 — the route table, out of `build_app`
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct RouteDecl {
    method: String,
    path: String,
    handler: String,
}

#[derive(Default)]
struct RouterBinding {
    own: Vec<RouteDecl>,
    merges: Vec<String>,
}

/// `post(routes::render::render).layer(..)` → `("POST", "routes::render::render")`.
fn method_and_handler(expr: &Expr) -> (String, String) {
    match expr {
        Expr::MethodCall(mc) => method_and_handler(&mc.receiver),
        Expr::Call(call) => {
            let Expr::Path(func) = &*call.func else {
                panic!("build_app: unrecognised method-router callee");
            };
            let name = path_string(&func.path);
            assert!(
                METHOD_FNS.contains(&name.as_str()),
                "build_app: `{name}` is not a known axum method helper — add it to METHOD_FNS",
            );
            let Some(Expr::Path(handler)) = call.args.first() else {
                panic!("build_app: `{name}(..)` does not take a plain handler path");
            };
            (name.to_uppercase(), path_string(&handler.path))
        }
        _ => panic!("build_app: unrecognised method-router expression"),
    }
}

fn analyze_router_expr(expr: &Expr, binding: &mut RouterBinding) {
    match expr {
        Expr::MethodCall(mc) => {
            analyze_router_expr(&mc.receiver, binding);
            let method = mc.method.to_string();
            match method.as_str() {
                "route" => {
                    let Some(Expr::Lit(lit)) = mc.args.first() else {
                        panic!("build_app: `.route()` without a literal path");
                    };
                    let Lit::Str(path) = &lit.lit else {
                        panic!("build_app: `.route()` path is not a string literal");
                    };
                    let handler_expr = mc.args.iter().nth(1).expect("`.route()` handler argument");
                    let (http_method, handler) = method_and_handler(handler_expr);
                    binding.own.push(RouteDecl {
                        method: http_method,
                        path: path.value(),
                        handler,
                    });
                }
                "merge" => {
                    let Some(Expr::Path(p)) = mc.args.first() else {
                        panic!("build_app: `.merge()` of something other than a local router");
                    };
                    binding.merges.push(path_string(&p.path));
                }
                // Scopes middleware to a route group. Issue 487 removed the
                // only one this server had (the bearer-token gate), so a new
                // one is a surface change nobody has taught this extractor to
                // read — refuse rather than report a surface that is a guess.
                "route_layer" => panic!(
                    "build_app: a `route_layer` this extractor cannot classify — it scopes \
                     middleware to a route group, so it may change what a caller can reach. \
                     Teach `analyze_router_expr` what it is.",
                ),
                // Injects the shared state into the already-declared routes;
                // adds, removes and gates nothing a caller can see.
                "with_state" => {}
                // Body caps and the trace layer: they bound or observe a
                // request, they do not change which routes exist.
                "layer" => {}
                other => panic!(
                    "build_app: unrecognised Router builder method `.{other}()`; teach \
                     `analyze_router_expr` whether it changes the surface",
                ),
            }
        }
        Expr::Call(call) => {
            let Expr::Path(func) = &*call.func else {
                panic!("build_app: unrecognised router base expression");
            };
            assert_eq!(
                path_string(&func.path),
                "Router::new",
                "build_app: a router chain not rooted at `Router::new()`",
            );
        }
        _ => panic!("build_app: unrecognised router expression"),
    }
}

fn collect_routes(
    bindings: &BTreeMap<String, RouterBinding>,
    binding: &RouterBinding,
    out: &mut Vec<RouteDecl>,
) {
    for route in &binding.own {
        out.push(route.clone());
    }
    for name in &binding.merges {
        let child = bindings
            .get(name)
            .unwrap_or_else(|| panic!("build_app: merged router `{name}` is not a local binding"));
        collect_routes(bindings, child, out);
    }
}

/// The route table: `(METHOD, path, handler)`, sorted by path.
fn routes() -> Vec<RouteDecl> {
    let file = parse_src("lib.rs");
    let mut build_app = None;
    visit_items(&file.items, &mut |item| {
        if let Item::Fn(f) = item {
            if f.sig.ident == "build_app" {
                build_app = Some(f.clone());
            }
        }
    });
    let build_app = build_app.expect("src/lib.rs defines `build_app`");

    let mut bindings: BTreeMap<String, RouterBinding> = BTreeMap::new();
    let mut tail: Option<RouterBinding> = None;
    for stmt in &build_app.block.stmts {
        match stmt {
            Stmt::Local(local) => {
                let init = local.init.as_ref().expect("`let` with an initialiser");
                let syn::Pat::Ident(name) = &local.pat else {
                    panic!("build_app: a `let` binding this extractor cannot name");
                };
                let mut binding = RouterBinding::default();
                analyze_router_expr(&init.expr, &mut binding);
                bindings.insert(name.ident.to_string(), binding);
            }
            Stmt::Expr(expr, None) => {
                let mut binding = RouterBinding::default();
                analyze_router_expr(expr, &mut binding);
                tail = Some(binding);
            }
            _ => panic!("build_app: an unrecognised statement — teach the extractor"),
        }
    }
    let tail = tail.expect("build_app returns a router");

    let mut out = Vec::new();
    collect_routes(&bindings, &tail, &mut out);
    out.sort_by(|a, b| (&a.path, &a.method).cmp(&(&b.path, &b.method)));
    out
}

// ---------------------------------------------------------------------------
// Section 2 — the status codes each routed handler names
// ---------------------------------------------------------------------------

#[derive(Default)]
struct StatusCollector {
    found: BTreeSet<String>,
}

impl Visit<'_> for StatusCollector {
    fn visit_expr_path(&mut self, node: &syn::ExprPath) {
        let segments: Vec<String> = node
            .path
            .segments
            .iter()
            .map(|s| s.ident.to_string())
            .collect();
        if segments.len() == 2 && segments[0] == "StatusCode" {
            self.found.insert(segments[1].clone());
        }
        syn::visit::visit_expr_path(self, node);
    }
}

/// `routes::health::healthz` → (`routes/health.rs`, `healthz`).
fn handler_location(handler: &str) -> (String, String) {
    let mut segments: Vec<&str> = handler.split("::").collect();
    let name = segments.pop().expect("handler name").to_owned();
    assert!(
        !segments.is_empty(),
        "handler `{handler}` has no module path"
    );
    (format!("{}.rs", segments.join("/")), name)
}

fn handler_statuses(handler: &str) -> Vec<u16> {
    let (rel, name) = handler_location(handler);
    let file = parse_src(&rel);
    let mut target = None;
    visit_items(&file.items, &mut |item| {
        if let Item::Fn(f) = item {
            if f.sig.ident == name {
                target = Some(f.clone());
            }
        }
    });
    let target = target.unwrap_or_else(|| panic!("{rel} defines `{name}`"));
    let mut collector = StatusCollector::default();
    collector.visit_item_fn(&target);
    assert!(
        !collector.found.is_empty(),
        "handler `{handler}` names no `StatusCode::*` constant, so its success status cannot be \
         read from the source. A handler that returns a bare body implies `200` without saying \
         so — name it explicitly, or teach this extractor.",
    );
    let mut out: Vec<u16> = collector
        .found
        .iter()
        .map(|name| {
            STATUS_NUMBERS
                .iter()
                .find(|(n, _)| n == name)
                .unwrap_or_else(|| panic!("add `StatusCode::{name}` to STATUS_NUMBERS"))
                .1
        })
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

// ---------------------------------------------------------------------------
// Section 3 — serde types and their fields
// ---------------------------------------------------------------------------

/// What serde does with one field on the wire.
struct WireField {
    /// Wire name (`#[serde(rename)]` applied).
    name: String,
    /// JSON shape of the value.
    json: String,
    /// `required` / `optional` (request) or `always` / `conditional` (response).
    presence: &'static str,
}

fn serde_attrs(attrs: &[syn::Attribute]) -> Vec<String> {
    attrs
        .iter()
        .filter(|a| a.path().is_ident("serde"))
        .map(TokenText::to_token_stream_string)
        .collect()
}

fn serde_rename(attrs: &[syn::Attribute]) -> Option<String> {
    for attr in attrs.iter().filter(|a| a.path().is_ident("serde")) {
        let mut found = None;
        let _ = attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("rename") {
                let value = meta.value()?;
                let lit: syn::LitStr = value.parse()?;
                found = Some(lit.value());
            }
            Ok(())
        });
        if found.is_some() {
            return found;
        }
    }
    None
}

fn has_serde_flag(attrs: &[syn::Attribute], flag: &str) -> bool {
    serde_attrs(attrs).iter().any(|s| s.contains(flag))
}

/// `Option<T>` → `(true, T)`; anything else → `(false, ty)`.
fn split_option(ty: &Type) -> (bool, &Type) {
    if let Type::Path(p) = ty {
        if let Some(last) = p.path.segments.last() {
            if last.ident == "Option" {
                if let syn::PathArguments::AngleBracketed(args) = &last.arguments {
                    if let Some(syn::GenericArgument::Type(inner)) = args.args.first() {
                        return (true, inner);
                    }
                }
            }
        }
    }
    (false, ty)
}

/// The JSON shape a Rust type serialises to — the thing §1.5.1 calls "retyped".
/// The Rust type itself is deliberately not recorded: `usize` → `u64` is
/// invisible to a caller, and a snapshot that flagged it would train authors to
/// regenerate without reading.
fn json_type(ty: &Type, referenced: &mut BTreeSet<String>) -> String {
    match ty {
        Type::Reference(r) => json_type(&r.elem, referenced),
        // `&'static [T]` serialises as a JSON array, as `Vec<T>` does.
        Type::Slice(s) => format!("array<{}>", json_type(&s.elem, referenced)),
        Type::Path(p) => {
            let last = p.path.segments.last().expect("non-empty type path");
            let name = last.ident.to_string();
            let generics: Vec<&Type> = match &last.arguments {
                syn::PathArguments::AngleBracketed(args) => args
                    .args
                    .iter()
                    .filter_map(|a| match a {
                        syn::GenericArgument::Type(t) => Some(t),
                        _ => None,
                    })
                    .collect(),
                _ => Vec::new(),
            };
            match name.as_str() {
                "String" | "str" => "string".to_owned(),
                "bool" => "boolean".to_owned(),
                "u8" | "u16" | "u32" | "u64" | "usize" | "i8" | "i16" | "i32" | "i64" | "isize"
                | "f32" | "f64" => "number".to_owned(),
                "Option" => format!("{}|null", json_type(generics[0], referenced)),
                "Vec" => format!("array<{}>", json_type(generics[0], referenced)),
                "HashMap" | "BTreeMap" => format!(
                    "object<{},{}>",
                    json_type(generics[0], referenced),
                    json_type(generics[1], referenced)
                ),
                other => {
                    referenced.insert(other.to_owned());
                    format!("object({other})")
                }
            }
        }
        _ => panic!(
            "a wire field has a type shape `json_type` cannot map; teach it rather than \
             leaving the snapshot silent about the field",
        ),
    }
}

/// Enumerate the wire fields of one named serde type, in declaration order —
/// which is serde's serialisation order, and therefore observable.
fn type_fields(rel: &str, ty_name: &str, dir: Dir, referenced: &mut BTreeSet<String>) -> Vec<Line> {
    let kind = match dir {
        Dir::Request => "request-field",
        Dir::Response => "response-field",
    };
    let file = parse_src(rel);
    let mut lines = Vec::new();
    let mut found = false;
    visit_items(&file.items, &mut |item| match item {
        Item::Struct(s) if s.ident == ty_name => {
            found = true;
            let Fields::Named(named) = &s.fields else {
                panic!("{ty_name}: only named-field structs reach the wire here");
            };
            for field in &named.named {
                let f = wire_field(
                    field.ident.as_ref().expect("named field").to_string(),
                    &field.attrs,
                    &field.ty,
                    dir,
                    referenced,
                );
                lines.push(Line::new(
                    kind,
                    format!("{ty_name}.{}", f.name),
                    Some(format!("{} {}", f.json, f.presence)),
                ));
            }
        }
        Item::Enum(e) if e.ident == ty_name => {
            found = true;
            let untagged = has_serde_flag(&e.attrs, "untagged");
            assert!(
                untagged,
                "{ty_name} is a tagged enum on the wire; teach the extractor its tag before \
                 trusting the snapshot",
            );
            for variant in &e.variants {
                let path = format!("{ty_name}::{}", variant.ident);
                match &variant.fields {
                    Fields::Unnamed(unnamed) => {
                        let field = unnamed.unnamed.first().expect("newtype variant");
                        let f =
                            wire_field(String::new(), &variant.attrs, &field.ty, dir, referenced);
                        lines.push(Line::new(kind, path, Some(format!("{} untagged", f.json))));
                    }
                    Fields::Named(named) => {
                        lines.push(Line::new(
                            kind,
                            path.clone(),
                            Some("object untagged".to_owned()),
                        ));
                        for field in &named.named {
                            let f = wire_field(
                                field.ident.as_ref().expect("named field").to_string(),
                                &field.attrs,
                                &field.ty,
                                dir,
                                referenced,
                            );
                            lines.push(Line::new(
                                kind,
                                format!("{path}.{}", f.name),
                                Some(format!("{} {}", f.json, f.presence)),
                            ));
                        }
                    }
                    Fields::Unit => panic!("{path}: a unit variant on an untagged enum"),
                }
            }
        }
        _ => {}
    });
    assert!(found, "{rel} does not define `{ty_name}`");
    lines
}

fn wire_field(
    name: String,
    attrs: &[syn::Attribute],
    ty: &Type,
    dir: Dir,
    referenced: &mut BTreeSet<String>,
) -> WireField {
    let (optional_ty, inner) = split_option(ty);
    let has_default = has_serde_flag(attrs, "default");
    let skip_if = has_serde_flag(attrs, "skip_serializing_if");
    let presence = match dir {
        // serde treats `Option<T>` as omissible on deserialize, and
        // `#[serde(default)]` makes any field omissible.
        Dir::Request if optional_ty || has_default => "optional",
        Dir::Request => "required",
        Dir::Response if skip_if => "conditional",
        Dir::Response => "always",
    };
    let json = if optional_ty && (skip_if || dir == Dir::Request) {
        // Omitted rather than emitted as `null`, so the value's own type is
        // what a caller parses.
        json_type(inner, referenced)
    } else {
        json_type(ty, referenced)
    };
    WireField {
        name: serde_rename(attrs).unwrap_or(name),
        json,
        presence,
    }
}

/// Every `#[derive(Serialize)]` / `Deserialize` type under `src/`, as
/// `(file, type)` — the completeness oracle for [`WIRE_TYPES`].
fn serde_types() -> Vec<(String, String)> {
    let mut out = Vec::new();
    for rel in all_src_files() {
        let file = parse_src(&rel);
        visit_items(&file.items, &mut |item| {
            let (attrs, ident) = match item {
                Item::Struct(s) => (&s.attrs, s.ident.to_string()),
                Item::Enum(e) => (&e.attrs, e.ident.to_string()),
                _ => return,
            };
            let derives = attrs
                .iter()
                .filter(|a| a.path().is_ident("derive"))
                .map(TokenText::to_token_stream_string)
                .collect::<Vec<_>>()
                .join(" ");
            if derives.contains("Serialize") || derives.contains("Deserialize") {
                out.push((rel.clone(), ident));
            }
        });
    }
    out.sort();
    out
}

// ---------------------------------------------------------------------------
// Section 4 — error codes and their statuses
// ---------------------------------------------------------------------------

/// The variants named by one match arm's pattern (`A | B { .. } => ..`).
fn arm_variants(pat: &Pat) -> Vec<String> {
    match pat {
        Pat::Or(or) => or.cases.iter().flat_map(arm_variants).collect(),
        Pat::Struct(s) => vec![path_string(&s.path)],
        Pat::TupleStruct(t) => vec![path_string(&t.path)],
        Pat::Path(p) => vec![path_string(&p.path)],
        Pat::Wild(_) => Vec::new(),
        _ => panic!("an error-map match arm this extractor cannot read"),
    }
}

/// The `match self { … }` inside `impl <ty> { fn <name> }`, as
/// `variant → <rendered arm body>`.
fn match_map(rel: &str, impl_ty: &str, fn_name: &str) -> BTreeMap<String, String> {
    let file = parse_src(rel);
    let mut arms = BTreeMap::new();
    let mut seen_fn = false;
    visit_items(&file.items, &mut |item| {
        let Item::Impl(imp) = item else { return };
        let Type::Path(self_ty) = &*imp.self_ty else {
            return;
        };
        if path_string(&self_ty.path) != impl_ty {
            return;
        }
        for inner in &imp.items {
            let ImplItem::Fn(f) = inner else { continue };
            if f.sig.ident != fn_name {
                continue;
            }
            seen_fn = true;
            let matcher = f
                .block
                .stmts
                .iter()
                .find_map(|s| match s {
                    Stmt::Expr(Expr::Match(m), _) => Some(m),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("{impl_ty}::{fn_name} is not a single `match`"));
            for arm in &matcher.arms {
                let rendered = expr_summary(&arm.body);
                for variant in arm_variants(&arm.pat) {
                    arms.insert(variant, rendered.clone());
                }
            }
        }
    });
    assert!(seen_fn, "{rel} defines `{impl_ty}::{fn_name}`");
    arms
}

/// A stable, `quote`-free rendering of the small expressions this gate reads:
/// string literals, paths, and single-argument calls over them.
fn expr_summary(expr: &Expr) -> String {
    match expr {
        Expr::Lit(lit) => match &lit.lit {
            Lit::Str(s) => s.value(),
            Lit::Int(i) => i.base10_digits().to_owned(),
            Lit::Float(f) => f.base10_digits().to_owned(),
            Lit::Bool(b) => b.value.to_string(),
            _ => panic!("a literal this extractor cannot render"),
        },
        Expr::Path(p) => path_string(&p.path),
        Expr::Call(call) => {
            let head = expr_summary(&call.func);
            let args = call
                .args
                .iter()
                .map(expr_summary)
                .collect::<Vec<_>>()
                .join(", ");
            format!("{head}({args})")
        }
        Expr::MethodCall(mc) => format!("{}.{}(..)", expr_summary(&mc.receiver), mc.method),
        Expr::Reference(r) => expr_summary(&r.expr),
        Expr::Unary(u) if matches!(u.op, syn::UnOp::Neg(_)) => {
            format!("-{}", expr_summary(&u.expr))
        }
        _ => panic!("an expression this extractor cannot render"),
    }
}

/// `code → status`, joined over the two `ApiError` matches. Both are exhaustive
/// `match self` expressions, so the compiler — not this test — guarantees no
/// variant is missing from either.
fn error_codes() -> Vec<Line> {
    let codes = match_map("error.rs", "ApiError", "code");
    let statuses = match_map("error.rs", "ApiError", "status");
    let mut by_code: BTreeMap<String, String> = BTreeMap::new();
    for (variant, code) in &codes {
        let status = statuses
            .get(variant)
            .unwrap_or_else(|| panic!("`{variant}` has a code but no status"));
        let number = STATUS_NUMBERS
            .iter()
            .find(|(name, _)| format!("StatusCode::{name}") == *status)
            .unwrap_or_else(|| panic!("add `{status}` to STATUS_NUMBERS"))
            .1;
        if let Some(previous) = by_code.insert(code.clone(), number.to_string()) {
            assert_eq!(
                previous,
                number.to_string(),
                "error code `{code}` maps to two different statuses",
            );
        }
    }
    by_code
        .into_iter()
        .map(|(code, status)| Line::new("error", code, Some(status)))
        .collect()
}

// ---------------------------------------------------------------------------
// Section 5 — accepted option values
// ---------------------------------------------------------------------------

/// The string literals `parse_format` accepts, and what each maps to.
fn format_values() -> Vec<Line> {
    let file = parse_src("routes/render.rs");
    let mut lines = Vec::new();
    let mut found = false;
    visit_items(&file.items, &mut |item| {
        let Item::Fn(f) = item else { return };
        if f.sig.ident != "parse_format" {
            return;
        }
        found = true;
        let matcher = f
            .block
            .stmts
            .iter()
            .find_map(|s| match s {
                Stmt::Expr(Expr::Match(m), _) => Some(m),
                _ => None,
            })
            .expect("parse_format ends in a `match`");
        for arm in &matcher.arms {
            for literal in pattern_str_literals(&arm.pat) {
                lines.push(Line::new(
                    "accepted-value",
                    format!("options.format {literal:?}"),
                    Some(expr_summary(&arm.body)),
                ));
            }
        }
    });
    assert!(found, "routes/render.rs defines `parse_format`");
    lines.sort();
    lines
}

fn pattern_str_literals(pat: &Pat) -> Vec<String> {
    match pat {
        Pat::Or(or) => or.cases.iter().flat_map(pattern_str_literals).collect(),
        Pat::Lit(lit) => match &lit.lit {
            Lit::Str(s) => vec![s.value()],
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// Probe the four option vocabularies through the very `parse_lenient` the
/// handler calls. Only accepted spellings produce a line — see
/// [`OPTION_VOCABULARIES`] for why that asymmetry is the point.
fn probed_values() -> Vec<Line> {
    let mut lines = Vec::new();
    for (field, candidates) in OPTION_VOCABULARIES {
        for candidate in *candidates {
            let resolved = match *field {
                "options.page_size" => {
                    otisk::PageSize::parse_lenient(candidate).map(|v| format!("{v:?}"))
                }
                "options.orientation" => {
                    otisk::Orientation::parse_lenient(candidate).map(|v| format!("{v:?}"))
                }
                "options.color_profile" => {
                    otisk::ColorProfile::parse_lenient(candidate).map(|v| format!("{v:?}"))
                }
                "options.preflight" => {
                    otisk::PreflightLevel::parse_lenient(candidate).map(|v| format!("{v:?}"))
                }
                other => panic!("no probe wired for `{other}`"),
            };
            if let Some(value) = resolved {
                lines.push(Line::new(
                    "accepted-value",
                    format!("{field} {candidate:?}"),
                    Some(value),
                ));
            }
        }
    }
    lines.sort();
    lines
}

// ---------------------------------------------------------------------------
// Section 6 — surface constants and the small vocabularies
// ---------------------------------------------------------------------------

fn surface_constants() -> Vec<Line> {
    let mut lines = Vec::new();
    for &(rel, const_name, label) in SURFACE_CONSTANTS {
        let file = parse_src(rel);
        let mut value = None;
        visit_items(&file.items, &mut |item| {
            if let Item::Const(c) = item {
                if c.ident == const_name {
                    value = Some(expr_summary(&c.expr));
                }
            }
        });
        let value =
            value.unwrap_or_else(|| panic!("{rel} defines `{const_name}` (SURFACE_CONSTANTS)"));
        lines.push(Line::new("constant", label, Some(value)));
    }
    lines.sort();
    lines
}

/// The `as_str` vocabularies a caller branches on: the diagnostics channel's
/// codes and reasons, and the async job states.
fn vocabularies() -> Vec<Line> {
    let mut lines = Vec::new();
    lines.push(Line::bare(
        "diagnostic-header",
        header_name("RENDER_DIAGNOSTICS_HEADER"),
    ));
    for value in match_map("diagnostics.rs", "DiagnosticCode", "as_str").values() {
        lines.push(Line::bare("diagnostic-code", value.clone()));
    }
    for value in match_map("diagnostics.rs", "IgnoredReason", "as_str").values() {
        lines.push(Line::bare("diagnostic-reason", value.clone()));
    }
    // `Severity`'s wire spellings belong to the engine crate, so they are read
    // from the very values `WireEntry.severity` is built from.
    for severity in [
        otisk::Severity::Error,
        otisk::Severity::Warning,
        otisk::Severity::Info,
    ] {
        lines.push(Line::bare("diagnostic-severity", severity.as_str()));
    }
    for value in match_map("jobs.rs", "JobState", "as_str").values() {
        lines.push(Line::bare("job-status", value.clone()));
    }
    lines.sort();
    lines.dedup();
    lines
}

/// The literal a `HeaderName::from_static("…")` constant carries.
fn header_name(const_name: &str) -> String {
    let file = parse_src("diagnostics.rs");
    let mut out = None;
    visit_items(&file.items, &mut |item| {
        if let Item::Const(c) = item {
            if c.ident == const_name {
                out = Some(expr_summary(&c.expr));
            }
        }
    });
    let rendered = out.unwrap_or_else(|| panic!("diagnostics.rs defines `{const_name}`"));
    rendered
        .trim_start_matches("HeaderName::from_static(")
        .trim_end_matches(')')
        .to_owned()
}

// ---------------------------------------------------------------------------
// Rendering the snapshot
// ---------------------------------------------------------------------------

const SNAPSHOT_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/http_surface.snapshot");

const HEADER: &str = "\
# Issue 474 — the HTTP surface of `otisk-server`, as this tree serves it.
# Generated by `crates/otisk-server/tests/http_surface.rs`. Regenerate with:
#   UPDATE_SNAPSHOT=1 cargo test -p otisk-server --test http_surface
#
# This file exists so that a change to the surface and a decision about
# `HTTP_SURFACE_REVISION` land in the same reviewed diff (docs/versioning.md
# §1.5.3). A REMOVED or RETYPED line is a candidate break under §1.5.1 and
# cannot be regenerated without either bumping the revision or recording why
# it is not breaking (an `# ack` line below). An ADDED line is an addition
# under §1.5.2 and bumps nothing.
#
# Columns are `kind`, `key`, `shape`, separated by two or more spaces.
# Field lines are in declaration order, which is serde's emission order.
#
# NOT covered here — a green test is not proof the surface is unchanged:
# response headers other than the diagnostics channel; numeric limits and
# validation ranges; which errors each route can produce; error `message`
# prose; behaviour and defaults beyond the `constant` lines; anything
# deployment configuration decides. See the test's module docs for the full
# list and the reasoning.
";

/// The `# ack` block carried forward from the committed file: a record of the
/// removals a human judged non-breaking, and why.
fn parse_acks(committed: &str) -> Vec<String> {
    committed
        .lines()
        .filter(|l| l.starts_with("# ack") || l.starts_with("#     "))
        .map(str::to_owned)
        .collect()
}

fn sections() -> Vec<Section> {
    let mut out = Vec::new();

    let revision = otisk_server::HTTP_SURFACE_REVISION;
    out.push(Section {
        comment: "# The revision GET /healthz reports. It moves on a break (§1.5.1), never on an\n\
                  # addition (§1.5.2).",
        lines: vec![Line::bare("revision", revision.to_string())],
    });

    let table = routes();
    out.push(Section {
        comment: "# Routes — derived from the route table in `src/lib.rs`'s `build_app`.\n\
                  # Every route is open: Issue 487 removed authentication, and the network\n\
                  # boundary in front of this server is its only trust boundary. Removing a\n\
                  # route, or gating one, is a §1.5.1 break. The handler behind a route is\n\
                  # not recorded: renaming it changes nothing a caller sees.",
        lines: table
            .iter()
            .map(|route| Line::bare("route", format!("{} {}", route.method, route.path)))
            .collect(),
    });

    let mut status_lines = Vec::new();
    for route in &table {
        for status in handler_statuses(&route.handler) {
            status_lines.push(Line::bare(
                "status",
                format!("{} {} {status}", route.method, route.path),
            ));
        }
    }
    status_lines.sort();
    status_lines.dedup();
    out.push(Section {
        comment: "# Success statuses — the `StatusCode::*` constants each routed handler names.\n\
                  # Error statuses are in the `error` section: any handler may return any\n\
                  # `ApiError`, so the route × code matrix is not derivable from the source.",
        lines: status_lines,
    });

    out.push(Section {
        comment: "# Wire bodies — THE HAND-MAINTAINED TABLE (`WIRE_TYPES` in the test). The\n\
                  # compiler does not know which shape is observable where; everything below\n\
                  # this section is read from these types' declarations.",
        lines: WIRE_TYPES
            .iter()
            .map(|w| {
                Line::new(
                    "body",
                    format!(
                        "{} {}",
                        match w.dir {
                            Dir::Request => "request",
                            Dir::Response => "response",
                        },
                        w.site
                    ),
                    Some(w.ty.to_owned()),
                )
            })
            .collect(),
    });

    let mut referenced = BTreeSet::new();
    let mut field_lines = Vec::new();
    let mut emitted = BTreeSet::new();
    for wire in WIRE_TYPES {
        if !emitted.insert((wire.ty, wire.dir == Dir::Request)) {
            continue;
        }
        field_lines.extend(type_fields(wire.file, wire.ty, wire.dir, &mut referenced));
    }
    // Every nested object a wire field points at must itself be declared in the
    // table — otherwise the snapshot would name a shape it never enumerates.
    for name in &referenced {
        assert!(
            WIRE_TYPES.iter().any(|w| w.ty == name),
            "wire field references `{name}`, which is not declared in WIRE_TYPES — the snapshot \
             would name a nested shape without enumerating it",
        );
    }
    out.push(Section {
        comment: "# Fields — read from the serde types named above. The JSON shape, not the Rust\n\
                  # type: `usize`→`u64` is invisible to a caller, `number`→`string` is §1.5.1.\n\
                  # Request: required/optional. Response: always/conditional\n\
                  # (`skip_serializing_if`). Order is declaration order.",
        lines: field_lines,
    });

    out.push(Section {
        comment: "# Error codes — the join of `ApiError::code()` and `ApiError::status()` in\n\
                  # `src/error.rs`. Both are exhaustive `match self` expressions, so the\n\
                  # compiler guarantees this section cannot go stale: a new variant does not\n\
                  # compile until it has a code and a status. A renamed code, or a code whose\n\
                  # status moves, is a §1.5.1 break.",
        lines: error_codes(),
    });

    let mut values = format_values();
    values.extend(probed_values());
    values.sort();
    out.push(Section {
        comment: "# Accepted option values — `options.format` from `parse_format`'s match arms;\n\
                  # the rest probed through the same `parse_lenient` the handler calls. Only\n\
                  # accepted spellings appear: losing one is a narrowing (§1.5.1), gaining one\n\
                  # that is not probed is a widening (§1.5.2) and stays invisible on purpose.",
        lines: values,
    });

    out.push(Section {
        comment: "# Surface defaults and caps whose value an unchanged request can feel.",
        lines: surface_constants(),
    });

    out.push(Section {
        comment: "# Vocabularies a caller branches on, read from their `as_str` maps.",
        lines: vocabularies(),
    });

    out
}

fn render_snapshot(acks: &[String]) -> String {
    let sections = sections();
    let all: Vec<&Line> = sections.iter().flat_map(|s| s.lines.iter()).collect();
    let kind_w = all.iter().map(|l| l.kind.len()).max().unwrap_or(0);
    let key_w = all
        .iter()
        .filter(|l| l.shape.is_some())
        .map(|l| l.key.len())
        .max()
        .unwrap_or(0);

    let mut out = String::from(HEADER);
    if !acks.is_empty() {
        out.push_str("#\n");
        for line in acks {
            out.push_str(line);
            out.push('\n');
        }
    }
    for section in &sections {
        out.push('\n');
        out.push_str(section.comment);
        out.push('\n');
        for line in &section.lines {
            out.push_str(line.render(kind_w, key_w).trim_end());
            out.push('\n');
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Diffing: addition vs. removal vs. retyping vs. reordering
// ---------------------------------------------------------------------------

/// Split a rendered line into its columns (runs of two or more spaces).
fn columns(line: &str) -> Vec<String> {
    let mut cols = Vec::new();
    let mut current = String::new();
    let mut spaces = 0usize;
    for ch in line.chars() {
        if ch == ' ' {
            spaces += 1;
            continue;
        }
        if !current.is_empty() {
            if spaces >= 2 {
                cols.push(std::mem::take(&mut current));
            } else if spaces == 1 {
                current.push(' ');
            }
        }
        spaces = 0;
        current.push(ch);
    }
    if !current.is_empty() {
        cols.push(current);
    }
    cols
}

/// `key → shape` for every data line, plus the order they appeared in.
fn index(text: &str) -> (BTreeMap<String, Option<String>>, Vec<String>) {
    let mut map = BTreeMap::new();
    let mut order = Vec::new();
    for line in text.lines() {
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let cols = columns(line);
        let key = format!("{} {}", cols[0], cols.get(1).cloned().unwrap_or_default());
        let shape = if cols.len() > 2 {
            Some(cols[2..].join(" "))
        } else {
            None
        };
        order.push(key.clone());
        map.insert(key, shape);
    }
    (map, order)
}

struct Verdict {
    added: Vec<String>,
    removed: Vec<String>,
    changed: Vec<String>,
    reordered: bool,
}

impl Verdict {
    fn breaking_candidates(&self) -> bool {
        !self.removed.is_empty() || !self.changed.is_empty()
    }
}

fn classify(committed: &str, rendered: &str) -> Verdict {
    let (old, old_order) = index(committed);
    let (new, new_order) = index(rendered);
    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut changed = Vec::new();
    for (key, shape) in &new {
        match old.get(key) {
            None => added.push(format!("+ {key}{}", shape_suffix(shape))),
            Some(before) if before != shape => changed.push(format!(
                "~ {key}:{} ->{}",
                shape_suffix(before),
                shape_suffix(shape)
            )),
            Some(_) => {}
        }
    }
    for (key, shape) in &old {
        if !new.contains_key(key) {
            removed.push(format!("- {key}{}", shape_suffix(shape)));
        }
    }
    let reordered =
        added.is_empty() && removed.is_empty() && changed.is_empty() && old_order != new_order;
    Verdict {
        added,
        removed,
        changed,
        reordered,
    }
}

fn shape_suffix(shape: &Option<String>) -> String {
    shape.as_ref().map(|s| format!("  {s}")).unwrap_or_default()
}

fn revision_of(text: &str) -> Option<String> {
    text.lines()
        .filter(|l| !l.starts_with('#'))
        .find_map(|l| l.strip_prefix("revision").map(|r| r.trim().to_owned()))
}

fn bullet_list(items: &[String]) -> String {
    items
        .iter()
        .map(|i| format!("    {i}\n"))
        .collect::<Vec<_>>()
        .join("")
}

// ---------------------------------------------------------------------------
// The gates
// ---------------------------------------------------------------------------

/// The gate: the tree's HTTP surface matches the committed snapshot.
///
/// `UPDATE_SNAPSHOT=1` regenerates — except where a line was removed or
/// retyped with the revision standing still, which additionally needs
/// `HTTP_SURFACE_NON_BREAKING="<why>"` and records the reason in the file.
#[test]
fn http_surface_snapshot_matches_committed_file() {
    let committed_raw = fs::read_to_string(SNAPSHOT_PATH).unwrap_or_default();
    // No `.gitattributes` in the repo, so a Windows checkout has CRLF while the
    // renderer always emits LF — normalise, exactly as the Rust-surface gate does.
    let committed = committed_raw.replace("\r\n", "\n");
    let mut acks = parse_acks(&committed);
    let rendered = render_snapshot(&acks);

    let update = std::env::var("UPDATE_SNAPSHOT").is_ok();
    if rendered == committed && !update {
        return;
    }

    let verdict = classify(&committed, &rendered);
    let revision_moved = revision_of(&committed) != revision_of(&rendered);
    let acknowledgement = std::env::var("HTTP_SURFACE_NON_BREAKING").ok();

    if update {
        let rendered = if verdict.breaking_candidates() && !revision_moved {
            let Some(reason) = acknowledgement else {
                panic!(
                    "{}",
                    demand(&committed, &rendered, &verdict, revision_moved, true)
                );
            };
            acks.push(format!(
                "# ack rev={}: {reason}",
                revision_of(&rendered).unwrap_or_default()
            ));
            for line in verdict.removed.iter().chain(verdict.changed.iter()) {
                acks.push(format!("#     {line}"));
            }
            render_snapshot(&acks)
        } else {
            rendered
        };
        fs::write(SNAPSHOT_PATH, &rendered).expect("write snapshot");
        return;
    }

    panic!(
        "{}",
        demand(&committed, &rendered, &verdict, revision_moved, false)
    );
}

fn demand(
    committed: &str,
    rendered: &str,
    verdict: &Verdict,
    revision_moved: bool,
    regenerating: bool,
) -> String {
    let mut message = String::from(
        "\nThe committed HTTP-surface snapshot no longer describes this tree.\n\
         (crates/otisk-server/tests/http_surface.snapshot)\n\n",
    );
    if !verdict.removed.is_empty() || !verdict.changed.is_empty() {
        message.push_str(
            "  REMOVED or RETYPED — each is a candidate break under docs/versioning.md §1.5.1:\n",
        );
        message.push_str(&bullet_list(&verdict.removed));
        message.push_str(&bullet_list(&verdict.changed));
    }
    if !verdict.added.is_empty() {
        message.push_str(
            "  ADDED — additive under §1.5.2; these do NOT bump the revision on their own:\n",
        );
        message.push_str(&bullet_list(&verdict.added));
    }
    if verdict.reordered {
        message.push_str(
            "  REORDERED — serde emits in declaration order, so the file records it; JSON object\n  \
             order is not a §1.5.1 trigger by itself.\n",
        );
    }
    if verdict.added.is_empty()
        && verdict.removed.is_empty()
        && verdict.changed.is_empty()
        && !verdict.reordered
    {
        message.push_str("  Only the header or the revision line differs.\n");
    }
    message.push_str(&format!(
        "\n  revision: committed {}, this tree {} ({})\n\n",
        revision_of(committed).unwrap_or_else(|| "-".to_owned()),
        revision_of(rendered).unwrap_or_else(|| "-".to_owned()),
        if revision_moved { "moved" } else { "unchanged" },
    ));
    if regenerating {
        message.push_str(
            "This regeneration would drop or retype a surface line while leaving\n\
             HTTP_SURFACE_REVISION where it is. Decide, and say which:\n\n\
             \x20 * it IS breaking (§1.5.1) — bump `otisk_server::HTTP_SURFACE_REVISION` in THIS\n\
             \x20   commit, add the `### Breaking` CHANGELOG entry §1.5 clause 2 requires, then\n\
             \x20   re-run with UPDATE_SNAPSHOT=1;\n\
             \x20 * it is NOT breaking (§1.5.2 — a widening, a refusal that became a success, a\n\
             \x20   Rust-only rename) — record the judgement in the snapshot:\n\
             \x20     UPDATE_SNAPSHOT=1 HTTP_SURFACE_NON_BREAKING=\"why\" \\\n\
             \x20       cargo test -p otisk-server --test http_surface\n",
        );
    } else {
        message.push_str(
            "What to do:\n\n\
             \x20 1. Read the diff above against docs/versioning.md §1.5.1 / §1.5.2 and decide\n\
             \x20    whether this change is breaking. The gate cannot decide it for you — a\n\
             \x20    removed error `code` may be a widening, and §1.5.2 permits that.\n\
             \x20 2. If it IS breaking: bump `otisk_server::HTTP_SURFACE_REVISION` in the same\n\
             \x20    commit and add a `### Breaking` entry to CHANGELOG.md (§1.5 clauses 2 + 3).\n\
             \x20 3. Re-commit the snapshot:\n\
             \x20      UPDATE_SNAPSHOT=1 cargo test -p otisk-server --test http_surface\n\
             \x20    A removal or retyping with an unchanged revision needs the judgement too:\n\
             \x20      UPDATE_SNAPSHOT=1 HTTP_SURFACE_NON_BREAKING=\"why, per §1.5.2\" ...\n\
             \x20 4. Additive-only diffs need neither a bump nor a reason — just regenerate.\n\n\
             This gate covers routes, statuses, wire fields, error codes and the option\n\
             vocabularies. It does NOT cover numeric limits, headers, message prose or\n\
             behaviour — see the test's module docs. A green run is not proof of no change.\n",
        );
    }
    message
}

/// The hand-maintained table cannot silently miss a shape: every serde type
/// under `src/` is classified as on the wire or deliberately off it.
///
/// This is what keeps [`WIRE_TYPES`] from decaying into the "hand-maintained
/// list nobody updates" that this issue exists to avoid.
#[test]
fn wire_type_table_covers_every_serde_type() {
    let mut unclassified = Vec::new();
    for (file, ty) in serde_types() {
        let on_wire = WIRE_TYPES.iter().any(|w| w.ty == ty && w.file == file);
        let off_wire = NOT_ON_THE_WIRE
            .iter()
            .any(|(f, t, _)| *f == file && *t == ty);
        if !on_wire && !off_wire {
            unclassified.push(format!("{file}: {ty}"));
        }
    }
    assert!(
        unclassified.is_empty(),
        "these serde types are neither declared on the wire (WIRE_TYPES) nor deliberately off it \
         (NOT_ON_THE_WIRE), so the snapshot does not know whether they are surface:\n  {}\n\
         Classify each one in crates/otisk-server/tests/http_surface.rs.",
        unclassified.join("\n  "),
    );
    for (file, ty, reason) in NOT_ON_THE_WIRE {
        assert!(
            !reason.is_empty(),
            "{file}: {ty} is excluded from the surface without a reason",
        );
    }
}

// ---------------------------------------------------------------------------
// Clause 2 — the `### Breaking` changelog entry (Issue 481)
// ---------------------------------------------------------------------------

const CHANGELOG_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../CHANGELOG.md");

/// The marker line in `CHANGELOG.md`'s header that records the HTTP surface
/// revision the **last release** shipped.
///
/// It lives in the changelog rather than in this file because the release cut is
/// the only commit that changes the answer, and the cut is already editing that
/// file. It is matched at the start of a trimmed line, so prose may name the
/// marker without becoming one.
const RELEASED_MARKER: &str = "released-http-surface-revision:";

/// The value the marker carries while **no released build reports the field at
/// all** — every build before Issue 472. §1.5.3 is explicit that a consumer
/// reads a missing `http_surface_revision` as *surface unknown*, not as
/// revision 0, so the marker says the same thing rather than inventing a number.
const RELEASED_MARKER_UNKNOWN: &str = "none";

/// The revision at which `http_surface_revision` was introduced (Issue 472).
///
/// This is the baseline while the marker reads `none`. The introduction of a
/// response field is an addition under §1.5.2, so the first released build to
/// carry the field owes no `### Breaking` entry for carrying it — which is why
/// the seed case is handled here rather than by writing an untrue entry.
const INTRODUCED_REVISION: u32 = 1;

/// What `CHANGELOG.md` says about the surface of the last release.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Released {
    /// No released build reports `http_surface_revision` (§1.5.3).
    Unknown,
    /// The last release shipped this revision.
    At(u32),
}

impl Released {
    /// The revision a change is measured against.
    fn baseline(self) -> u32 {
        match self {
            Released::Unknown => INTRODUCED_REVISION,
            Released::At(revision) => revision,
        }
    }

    fn describe(self) -> String {
        match self {
            Released::Unknown => format!(
                "no released build reports `http_surface_revision` at all\n\
                 \x20 (`{RELEASED_MARKER} {RELEASED_MARKER_UNKNOWN}`), so the baseline is \
                 the revision the\n\
                 \x20 field was introduced at, {INTRODUCED_REVISION} (§1.5.3)"
            ),
            Released::At(revision) => {
                format!("the last release shipped revision {revision} (`{RELEASED_MARKER}`)")
            }
        }
    }
}

fn read_changelog() -> String {
    fs::read_to_string(CHANGELOG_PATH)
        .unwrap_or_else(|e| panic!("read {CHANGELOG_PATH}: {e}"))
        .replace("\r\n", "\n")
}

/// The marker's value, or a message saying how to restore it.
fn released_revision(changelog: &str) -> Result<Released, String> {
    let markers: Vec<&str> = changelog
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with(RELEASED_MARKER))
        .collect();
    let scaffolding = format!(
        "\n\
         CHANGELOG.md must carry exactly one `{RELEASED_MARKER}` marker line, recording the\n\
         HTTP surface revision the last release shipped (docs/versioning.md §1.5.5). It is\n\
         what tells `crates/otisk-server/tests/http_surface.rs` whether a revision has moved\n\
         since the last release and therefore owes a `### Breaking` entry.\n\n\
         \x20 Put it back in the header, on its own line:\n\
         \x20   {RELEASED_MARKER} {RELEASED_MARKER_UNKNOWN}\n\n\
         \x20 `{RELEASED_MARKER_UNKNOWN}` means no released build reports the field; otherwise\n\
         \x20 it is the integer that release served.\n"
    );
    match markers.as_slice() {
        [] => Err(format!("{scaffolding}\nFound: no marker line at all.\n")),
        [only] => {
            let value = only[RELEASED_MARKER.len()..].trim().trim_matches('`');
            if value == RELEASED_MARKER_UNKNOWN {
                return Ok(Released::Unknown);
            }
            value.parse::<u32>().map(Released::At).map_err(|_| {
                format!(
                    "{scaffolding}\nFound: `{value}`, which is neither \
                     `{RELEASED_MARKER_UNKNOWN}` nor an integer.\n"
                )
            })
        }
        many => Err(format!(
            "{scaffolding}\nFound {} marker lines:\n{}\n",
            many.len(),
            many.iter()
                .map(|line| format!("    {line}\n"))
                .collect::<String>(),
        )),
    }
}

/// The bullets under `### Breaking` inside `## [Unreleased]`.
///
/// `Err` means the `[Unreleased]` heading itself is gone — scaffolding this gate
/// needs, and a separate failure from "the section is empty".
fn unreleased_breaking_bullets(changelog: &str) -> Result<Vec<String>, String> {
    let mut lines = changelog.lines().skip_while(|line| {
        !line
            .trim()
            .to_ascii_lowercase()
            .starts_with("## [unreleased]")
    });
    if lines.next().is_none() {
        return Err("\n\
             CHANGELOG.md has no `## [Unreleased]` heading. It is where a break to the HTTP\n\
             surface is recorded between releases (docs/versioning.md §1.5.5), so this gate\n\
             cannot run without it. Restore it above the newest version entry:\n\n\
             \x20 ## [Unreleased]\n"
            .to_owned());
    }
    let unreleased: Vec<&str> = lines
        .take_while(|line| !line.trim_start().starts_with("## "))
        .collect();
    Ok(unreleased
        .iter()
        .skip_while(|line| !line.trim().to_ascii_lowercase().starts_with("### breaking"))
        .skip(1)
        .take_while(|line| !line.trim_start().starts_with("### "))
        .map(|line| line.trim())
        .filter(|line| line.starts_with("- ") || line.starts_with("* "))
        .map(str::to_owned)
        .collect())
}

/// §1.5 clause 2, as a decision over the two files that carry the answer.
///
/// `Ok` when the tree owes the changelog nothing, which is the ordinary case:
/// the revision has not moved past the last release, so no HTTP break is
/// waiting to be described.
fn changelog_accounts_for(changelog: &str, revision: u32) -> Result<(), String> {
    let released = released_revision(changelog)?;
    let baseline = released.baseline();
    if revision < baseline {
        return Err(format!(
            "\n\
             The HTTP surface revision is BEHIND what CHANGELOG.md says shipped.\n\
             (docs/versioning.md §1.5.3 — the revision is monotonic)\n\n\
             \x20 {}\n\
             \x20 this tree serves {revision} (`otisk_server::HTTP_SURFACE_REVISION`)\n\n\
             A released revision cannot be withdrawn: a consumer that pinned it would\n\
             silently start matching a different surface. Either the constant was lowered\n\
             by accident — put it back — or the marker names a release that never happened.\n",
            released.describe(),
        ));
    }
    if revision == baseline {
        // The ordinary case, and the one this gate is careful to stay out of:
        // no HTTP break since the last release, so nothing is owed here. A
        // non-breaking change needs no CHANGELOG.md edit at all.
        return Ok(());
    }
    if unreleased_breaking_bullets(changelog)?.is_empty() {
        return Err(demand_changelog_entry(released, revision));
    }
    Ok(())
}

/// The failure message, in the shape Issue 474's `demand` established: what
/// tripped, which clause governs it, what to write, and the command to re-run.
fn demand_changelog_entry(released: Released, revision: u32) -> String {
    format!(
        "\n\
         The HTTP surface revision has moved past the last release, and CHANGELOG.md does\n\
         not say what broke. (docs/versioning.md §1.5 clause 2)\n\n\
         \x20 {}\n\
         \x20 this tree serves {revision} (`otisk_server::HTTP_SURFACE_REVISION`)\n\
         \x20 `## [Unreleased]` in CHANGELOG.md carries no `### Breaking` bullet.\n\n\
         Clause 2: every HTTP-breaking change is listed under `### Breaking` in\n\
         CHANGELOG.md, named with the old and the new behaviour — \"a break that is not\n\
         listed there is a defect in the release, not a permitted omission\". Clause 3, the\n\
         bump you just made, is the half a consumer can assert on; this is the half a\n\
         consumer reads, and GH#24 was filed because that read is the whole upgrade.\n\n\
         What to do:\n\n\
         \x20 1. If the bump IS a break (§1.5.1) — write the entry now, while you still know\n\
         \x20    why you bumped. Under `## [Unreleased]` in CHANGELOG.md:\n\n\
         \x20      ## [Unreleased]\n\n\
         \x20      ### Breaking\n\n\
         \x20      - **<what a caller sees>.** Before: <old behaviour>. Now: <new behaviour>.\n\
         \x20        Name the route, field, error `code` or status verbatim, in the same\n\
         \x20        shape §2.1 requires of the Rust surface, and say who is unaffected.\n\n\
         \x20    That is the whole obligation. The release cut folds the bullet into the\n\
         \x20    version entry and moves the marker to `{RELEASED_MARKER} {revision}`;\n\
         \x20    non-breaking work needs no changelog edit at all, which is why this gate is\n\
         \x20    silent the rest of the time.\n\n\
         \x20 2. If it is NOT a break — put `HTTP_SURFACE_REVISION` back. §1.5.2 is the list\n\
         \x20    that does not move it: a new optional request field, a new response field, a\n\
         \x20    new error `code` for a new condition, a new route, a widened value set, a\n\
         \x20    refusal that became a success, `message` prose, a new response header.\n\n\
         \x20 3. Re-run:\n\
         \x20      cargo test -p otisk-server --test http_surface\n\n\
         This gate checks that the bullet EXISTS. Whether its prose really names the old and\n\
         the new behaviour is a review question, deliberately not a test.\n",
        released.describe(),
    )
}

/// The gate: a revision that moved past the last release is described in
/// `CHANGELOG.md` under `### Breaking` (docs/versioning.md §1.5 clause 2).
#[test]
fn an_http_break_is_listed_in_the_changelog() {
    if let Err(message) =
        changelog_accounts_for(&read_changelog(), otisk_server::HTTP_SURFACE_REVISION)
    {
        panic!("{message}");
    }
}

/// The noise case, pinned against the **real** files rather than promised.
///
/// A change that does not move `HTTP_SURFACE_REVISION` — the overwhelming
/// majority, including every Rust-surface break — owes `CHANGELOG.md` nothing.
///
/// It asserts that against the **committed** changelog at the released
/// baseline, plus two synthetic ones.
///
/// The "the committed `[Unreleased]` is empty" assertion is **conditional, not
/// deleted**: it binds whenever the tree's revision equals the one the last
/// release shipped, i.e. whenever no HTTP break is pending. Issue 487 moved the
/// revision 1 → 2 and wrote the bullet that owes, so it is legitimately skipped
/// today — and it comes back on its own at the next release cut, when the
/// marker moves to 2 and the two agree again. An unconditional version would
/// have had to be deleted here, which is how a gate quietly ships weaker than
/// it was built.
///
/// If this test ever has to be relaxed further, the gate has become the thing
/// Issue 481 set out not to build.
#[test]
fn a_non_breaking_change_needs_no_changelog_edit() {
    let committed = read_changelog();
    let released = released_revision(&committed).expect("the committed changelog carries a marker");
    if released == Released::At(otisk_server::HTTP_SURFACE_REVISION) {
        assert!(
            unreleased_breaking_bullets(&committed)
                .expect("the committed changelog has an `## [Unreleased]` heading")
                .is_empty(),
            "no HTTP break is pending (the tree serves revision {}, which is what the last \
             release shipped), so `## [Unreleased]` must carry no `### Breaking` bullet",
            otisk_server::HTTP_SURFACE_REVISION,
        );
    }
    assert_eq!(
        changelog_accounts_for(&committed, released.baseline()),
        Ok(()),
        "an unmoved revision must not ask for a changelog edit",
    );

    let bare = "# Changelog\n\nreleased-http-surface-revision: 7\n\n## [Unreleased]\n\n\
                ## [1.7.0] - 2026-08-14\n\n### Added\n\n- something non-breaking.\n";
    assert_eq!(
        changelog_accounts_for(bare, 7),
        Ok(()),
        "an empty `[Unreleased]` is the steady state, not a failure",
    );
}

/// A bump with nothing written down fails, and the message says what to write.
#[test]
fn a_revision_bump_without_a_breaking_entry_is_refused() {
    let changelog = "# Changelog\n\nreleased-http-surface-revision: 7\n\n## [Unreleased]\n\n\
                     ## [1.7.0] - 2026-08-14\n\n### Added\n\n- something.\n";
    let message = changelog_accounts_for(changelog, 8).expect_err("a bump owes an entry");
    for expected in [
        "§1.5 clause 2",
        "### Breaking",
        "## [Unreleased]",
        "the last release shipped revision 7",
        "this tree serves 8",
        "cargo test -p otisk-server --test http_surface",
    ] {
        assert!(
            message.contains(expected),
            "the failure must name `{expected}`, but said:\n{message}",
        );
    }

    // A `### Breaking` heading with no bullet under it is not an entry.
    let heading_only = changelog.replace("## [Unreleased]\n", "## [Unreleased]\n\n### Breaking\n");
    assert!(
        changelog_accounts_for(&heading_only, 8).is_err(),
        "an empty `### Breaking` section does not describe a break",
    );
}

/// The same bump passes once the break is named.
#[test]
fn a_revision_bump_with_a_breaking_entry_is_accepted() {
    let changelog = "# Changelog\n\nreleased-http-surface-revision: 7\n\n## [Unreleased]\n\n\
                     ### Breaking\n\n- **`POST /render` rejects `dpi` on a PDF render.**\n  \
                     Before: ignored. Now: `400 invalid_dpi`.\n\n\
                     ## [1.7.0] - 2026-08-14\n";
    assert_eq!(changelog_accounts_for(changelog, 8), Ok(()));

    // A bullet in a *released* entry is not the one being asked for: the gate
    // reads `[Unreleased]` only, so folding it into a version entry without
    // moving the marker still fails.
    let folded = changelog.replace(
        "## [Unreleased]\n\n### Breaking",
        "## [1.8.0] - 2026-09-01\n\n### Breaking",
    );
    assert!(
        changelog_accounts_for(&folded, 8).is_err(),
        "a break recorded under a version entry needs the marker moved with it",
    );
}

/// The seed case: introducing the field owes no entry, and the gate must not
/// open its life by demanding one that would be a lie. Revision 1 was unreleased
/// when this was written and shipped in v2.0.0; the synthetic changelog below
/// still pins the semantics, and the committed-state assertion at the end moved
/// with that release.
#[test]
fn the_introductory_revision_needs_no_breaking_entry() {
    let changelog = format!(
        "# Changelog\n\n{RELEASED_MARKER} {RELEASED_MARKER_UNKNOWN}\n\n## [Unreleased]\n\n\
         ## [1.7.0] - 2026-08-14\n"
    );
    assert_eq!(
        released_revision(&changelog),
        Ok(Released::Unknown),
        "`none` is the §1.5.3 'surface unknown' case, not revision 0",
    );
    assert_eq!(
        changelog_accounts_for(&changelog, INTRODUCED_REVISION),
        Ok(()),
        "introducing the field is an addition under §1.5.2",
    );
    assert!(
        changelog_accounts_for(&changelog, INTRODUCED_REVISION + 1).is_err(),
        "a revision above the introductory one is a break, released or not",
    );
    // The committed marker records the revision the LAST RELEASE shipped, so it
    // moves at every cut: `none` before v2.0.0, 1 after it, 2 after v2.1.0
    // carried the first break. Pinning it to a literal made this assertion
    // expire at each release -- it had to be edited at the v2.1.0 cut, which is
    // precisely the "edit the gate to make it pass" motion this file exists to
    // discourage.
    //
    // What is actually invariant: the marker never claims a release shipped a
    // revision this build does not serve. Equal means no break is pending;
    // below means one is. Above would mean somebody typed a number.
    let committed = released_revision(&read_changelog()).expect("the marker parses");
    let served = otisk_server::HTTP_SURFACE_REVISION;
    match committed {
        Released::Unknown => {}
        Released::At(released) => assert!(
            released <= served,
            "the changelog marker says the last release shipped revision {released}, but \
             this build serves {served}. A marker ABOVE the tree's revision cannot be \
             true: either the revision was lowered (never valid -- see \
             `a_revision_below_the_last_released_one_is_refused`) or the marker was \
             mistyped at a release cut.",
        ),
    }
}

/// The marker is scaffolding: losing it, or writing something unparseable in it,
/// fails loudly instead of quietly disabling the gate.
#[test]
fn a_missing_or_unparseable_marker_is_refused() {
    for changelog in [
        "# Changelog\n\n## [Unreleased]\n",
        "# Changelog\n\nreleased-http-surface-revision: soon\n\n## [Unreleased]\n",
        "# Changelog\n\nreleased-http-surface-revision: 1\nreleased-http-surface-revision: 2\n\n\
         ## [Unreleased]\n",
    ] {
        let message = changelog_accounts_for(changelog, 1).expect_err("the marker is required");
        assert!(
            message.contains(RELEASED_MARKER) && message.contains("§1.5.5"),
            "the failure must say how to restore the marker, but said:\n{message}",
        );
    }
}

/// A revision below the released one is a withdrawal, which §1.5.3 does not
/// allow — a consumer that pinned it would start matching a different surface.
#[test]
fn a_revision_below_the_last_released_one_is_refused() {
    let changelog = "# Changelog\n\nreleased-http-surface-revision: 7\n\n## [Unreleased]\n";
    let message = changelog_accounts_for(changelog, 6).expect_err("the revision is monotonic");
    assert!(
        message.contains("BEHIND") && message.contains("§1.5.3"),
        "the failure must name the monotonicity rule, but said:\n{message}",
    );
}

// ---------------------------------------------------------------------------
// Clause 3, the half a consumer *reads* — the documented revision (GH #24)
// ---------------------------------------------------------------------------
//
// `HTTP_SURFACE_REVISION` is only half a signal. The other half is the number a
// consumer compiles into its boot-time check, and that number is copied out of
// `docs/http-api.md` — the sample `GET /healthz` body, the field table, the
// boot-assert snippet — or out of `docs/versioning.md` §1.5.3. A document that
// names a *stale* revision is therefore worse than one that names none: it
// hands every consumer a constant that fails at startup against every server.
//
// That is not a hypothetical failure mode. v2.1.0 moved the constant, the
// snapshot and the changelog marker 1 → 2 and left both documents saying "the
// current surface is revision 1", so the boot check GH #24 asked for would have
// been written against a revision no build serves. The three gates around this
// surface each cover one artefact — the snapshot covers the shape, the
// changelog gate covers the prose a human upgrading reads — and nothing covered
// the number the docs *state*. This is that gate.
//
// It reads the claim about the **current** surface only. The worked examples in
// both documents say what was true at revision 1 and must keep saying it; a
// gate that rewrote history to make itself pass would be worse than none.

const HTTP_API_DOC: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/http-api.md");
const VERSIONING_DOC: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/versioning.md");

/// The sentence both documents use to name the revision this build serves.
/// Matched after `*` and `` ` `` are stripped, so the prose stays free to bold
/// the sentence or the number.
const CURRENT_CLAIM: &str = "current surface is revision ";

/// The field as it appears in a JSON sample body in `docs/http-api.md`.
const SAMPLE_FIELD: &str = "\"http_surface_revision\":";

/// The client-side pin in the boot-assert snippet in `docs/http-api.md`. The
/// snippet is copied verbatim by consumers, so its value is a claim about the
/// current surface even though it is nominally the *client's* number.
const SNIPPET_PIN: &str = "EXPECTED_SURFACE";

/// One documented number, with enough context to name it in a failure.
#[derive(Debug)]
struct Claim {
    file: &'static str,
    line: usize,
    what: &'static str,
    value: u32,
}

fn read_doc(path: &str) -> String {
    fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("read {path}: {e}"))
        .replace("\r\n", "\n")
}

/// The integer at the start of `s`, if there is one.
fn leading_u32(s: &str) -> Option<u32> {
    let digits: String = s
        .trim_start()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

/// Every `current surface is revision N` claim in `text`.
fn current_surface_claims(file: &'static str, text: &str) -> Vec<Claim> {
    text.lines()
        .enumerate()
        .filter_map(|(i, line)| {
            let plain: String = line.chars().filter(|c| *c != '*' && *c != '`').collect();
            let rest = plain.split_once(CURRENT_CLAIM)?.1.to_owned();
            Some(Claim {
                file,
                line: i + 1,
                what: "the stated current surface revision",
                value: leading_u32(&rest)?,
            })
        })
        .collect()
}

/// Every `"http_surface_revision": N` in a sample body in `text`.
fn sample_body_claims(file: &'static str, text: &str) -> Vec<Claim> {
    text.lines()
        .enumerate()
        .filter_map(|(i, line)| {
            let rest = line.split_once(SAMPLE_FIELD)?.1.to_owned();
            Some(Claim {
                file,
                line: i + 1,
                what: "the `GET /healthz` sample body",
                value: leading_u32(&rest)?,
            })
        })
        .collect()
}

/// Every `EXPECTED_SURFACE = N` pin in `text`. Uses of the name that assign
/// nothing (`${EXPECTED_SURFACE}`, `!== EXPECTED_SURFACE`) carry no number and
/// are skipped rather than guessed at.
fn snippet_pin_claims(file: &'static str, text: &str) -> Vec<Claim> {
    text.lines()
        .enumerate()
        .filter_map(|(i, line)| {
            let after_name = line.split_once(SNIPPET_PIN)?.1;
            let after_eq = after_name.split_once('=')?.1.to_owned();
            Some(Claim {
                file,
                line: i + 1,
                what: "the boot-assert snippet's client pin",
                value: leading_u32(&after_eq)?,
            })
        })
        .collect()
}

/// The gate: every documented statement of the *current* revision names
/// `otisk_server::HTTP_SURFACE_REVISION`.
#[test]
fn the_docs_state_the_revision_this_build_serves() {
    let served = otisk_server::HTTP_SURFACE_REVISION;
    let http_api = read_doc(HTTP_API_DOC);
    let versioning = read_doc(VERSIONING_DOC);

    let groups: [(&str, Vec<Claim>); 4] = [
        (
            "docs/http-api.md must state the current surface revision \
             (\"The current surface is **revision N**\")",
            current_surface_claims("docs/http-api.md", &http_api),
        ),
        (
            "docs/versioning.md §1.5.3 must state the current surface revision \
             (\"The current surface is revision N.\")",
            current_surface_claims("docs/versioning.md", &versioning),
        ),
        (
            "docs/http-api.md must show a `GET /healthz` sample body carrying \
             `\"http_surface_revision\": N`",
            sample_body_claims("docs/http-api.md", &http_api),
        ),
        (
            "docs/http-api.md's boot-assert snippet must pin `EXPECTED_SURFACE = N`",
            snippet_pin_claims("docs/http-api.md", &http_api),
        ),
    ];

    let mut problems = Vec::new();
    for (requirement, claims) in &groups {
        if claims.is_empty() {
            problems.push(format!("{requirement}, and no such statement was found"));
            continue;
        }
        for claim in claims {
            if claim.value != served {
                problems.push(format!(
                    "{}:{} — {} says {}, this build serves {served}",
                    claim.file, claim.line, claim.what, claim.value,
                ));
            }
        }
    }

    assert!(
        problems.is_empty(),
        "\n\
         The documented HTTP surface revision does not match the one this build serves.\n\
         (docs/versioning.md §1.5 clause 3 — GH #24)\n\n\
         {}\n\n\
         Why this is gated: the revision on `GET /healthz` is only useful if a consumer\n\
         knows which number to assert, and that number is copied out of the docs. A doc\n\
         a revision behind the constant hands every consumer a boot check that fails\n\
         against every server — the exact failure the revision exists to prevent. v2.1.0\n\
         bumped the constant and left both documents on revision 1, which is why this\n\
         test exists.\n\n\
         What to do: this build serves {served}, so update the statements listed above to\n\
         say {served}. Do NOT edit a *worked example* — sentences describing what was\n\
         true at an earlier revision are history and are deliberately not read here. If\n\
         you have just bumped the constant, the docs owe a new worked example naming what\n\
         broke, next to the changelog entry §1.5 clause 2 asks for.\n\n\
         Re-run:\n\
         \x20 cargo test -p otisk-server --test http_surface\n",
        bullet_list(&problems),
    );
}

/// The extractors read a claim about the *current* surface and nothing else —
/// pinned on synthetic text, so the rule survives the real docs being rewritten.
#[test]
fn the_docs_gate_reads_claims_not_history() {
    let doc = "\
The current surface is **revision 7**.

**Worked example — Issue 473, and why it is still revision 1.** That change
made `{\"format\":\"pdf\",\"dpi\":300}` render instead of `400`.

```
→ 200 {\"status\":\"ok\",\"engine_version\":\"2.1.0\",\"http_surface_revision\":7}
```

const EXPECTED_SURFACE  = 7;        // the API revision this client was written against
if (h.http_surface_revision !== EXPECTED_SURFACE) { fail(`${EXPECTED_SURFACE}`); }
";
    let current: Vec<u32> = current_surface_claims("doc", doc)
        .iter()
        .map(|c| c.value)
        .collect();
    assert_eq!(
        current,
        vec![7],
        "only the current-surface sentence is a claim; a worked example is history",
    );
    let sample: Vec<u32> = sample_body_claims("doc", doc)
        .iter()
        .map(|c| c.value)
        .collect();
    assert_eq!(
        sample,
        vec![7],
        "the sample body is read out of the JSON example"
    );
    let pins: Vec<u32> = snippet_pin_claims("doc", doc)
        .iter()
        .map(|c| c.value)
        .collect();
    assert_eq!(
        pins,
        vec![7],
        "only the assignment is a pin; `${{EXPECTED_SURFACE}}` and `!==` carry no number",
    );

    // A stale claim is caught wherever it sits.
    let stale = doc.replace("**revision 7**", "**revision 6**");
    assert_eq!(
        current_surface_claims("doc", &stale)[0].value,
        6,
        "the number is read from the sentence, not from the file it lives in",
    );
}
