# Versioning and stability policy

This document is the canonical statement of how `otisk` versions its
public surface, deprecates APIs, and guarantees behaviour across
releases.

Companion documents:

- [`docs/migration.md`](./migration.md) — how to upgrade from a
  pre-1.0 build to v1.0.
- [`CHANGELOG.md`](../CHANGELOG.md) — per-release notes in
  [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) format.
- [`docs/api-reference.md`](./api-reference.md) — the long-form
  walkthrough of the `otisk` public API.
- [`crates/otisk/tests/public_api.snapshot`](../crates/otisk/tests/public_api.snapshot)
  — the committed list of every public symbol, including since GH #60
  the **signature** of every public function, method and trait method,
  the declared type of every `pub const`, and the **JS name** each
  `#[wasm_bindgen]` export is reachable under; the
  `public_api_snapshot_matches_committed_file` test fails on any
  drift.
- [`crates/otisk-server/tests/http_surface.snapshot`](../crates/otisk-server/tests/http_surface.snapshot)
  — the same thing for the HTTP surface of `otisk-server` (§1.5): the
  committed enumeration of its routes, wire fields, error `code`s and
  accepted option values, carrying the revision it describes. The
  `http_surface_snapshot_matches_committed_file` test fails on any drift.

---

## 1. Semantic Versioning

`otisk` follows [SemVer 2.0.0](https://semver.org/spec/v2.0.0.html)
once v1.0 ships. The version line of the `engine` and `otisk-wasm`
crates is the **single source of truth** for the API contract: both
crates always share the same major / minor / patch triple (the
`otisk-wasm` cdylib is a thin wrapper around `otisk::Engine`).

### 1.1 What is covered

The SemVer commitment covers, from v1.0 onwards:

- **Public Rust API** of the `otisk` crate — every `pub` item visible
  from `otisk::` (the union of the surface enumerated in
  `crates/otisk/tests/public_api.snapshot`, minus items annotated
  `#[doc(hidden)]`). `otisk::` re-exports the peeled leaf crates
  wholesale (`pub use otisk_style as style;` and eighteen siblings), so
  the snapshot's per-crate paths — `otisk_options::options::…`,
  `otisk_layout::…` — are inside this commitment, not beside it.
- **Public WASM API** of the `otisk-wasm` crate — every
  `#[wasm_bindgen]` export **that a given feature set enables**, and
  its argument shape. The JS-facing call signature is part of the
  contract. The crate has three shipped feature sets and they do not
  have the same surface: a default build exports
  `render_pdf` / `OtiskEngine#renderPdf`, and the published
  `@otisk/preview` npm bundle
  (`--no-default-features --features raster-preview,document-pdf`) does
  not, and exports `render_document_pdf` / `OtiskEngine#renderDocumentPdf`
  instead (Issue 489). `@otisk/preview/slim` is that bundle plus
  `external-data`, which adds `supplyData` and `dataFileNames`. See §5 for
  the `pdf-export`, `document-pdf` and `external-data` flags and the
  reasoning. The commitment is read
  per feature set: removing an export from a set that had it is
  breaking *for consumers of that set*.
- **Output format**: the same engine version and the same input
  `(html, css, RenderOptions)` triple MUST produce a PDF that is
  *semantically* identical across patch releases (see §3 below for
  the precise definition of "semantically identical").
- **Feature-flag stability** for the feature flags marked **Stable**
  in §5 of this document.
- **MSRV**: the minimum supported Rust version — **Rust 1.88**,
  declared in `[workspace.package]` and inherited by every
  workspace member. Gated by
  `crates/otisk/tests/msrv_declared.rs`; the number and the
  reasoning behind it are in §4.

The `otisk-server` **HTTP surface** is deliberately absent from this list.
It is not unlisted-by-oversight: it is governed by a *weaker, stated*
policy in §1.5, which exists because the release cadence would break a
SemVer promise over it and a broken promise is worse than an honest
smaller one.

### 1.1.1 What the snapshot records, and what it still does not (GH #60)

The snapshot is the enumeration §1.1 leans on, so what it can and cannot
see is part of the promise. Since GH #60 every line that *has* a shape
records it:

| Line | Records |
|---|---|
| `pub fn` / `pub method` | the **normalised signature** — argument types in order and the return type |
| `pub const` / `pub static` / `pub assoc const` | the declared **type** (not the value) |
| `pub type` / `pub assoc type` | the alias **target** |
| `pub struct` / `pub enum` | the name, plus a `pub field` / `pub variant` line each |
| `pub impl Type: Trait` | that the impl exists — no signatures; the trait's own entry fixes those |
| `pub js` / `pub js class` | the name a JavaScript consumer writes for a `#[wasm_bindgen]` export |
| `pub trait` | the name, its generics and its **supertraits** |
| `pub trait method` / `pub trait required method` | one line per trait method **with its signature**; `required` means no default body, which is what makes *adding* one breaking rather than additive |
| `pub trait assoc type` / `pub trait assoc const` | likewise, with the `required` distinction |
| `pub mod` / `pub macro` / `pub use` | the name |

A signature is **normalised**, so that a cosmetic edit never moves the
file: argument *names*, binding modes (`mut self`), lifetimes, `-> ()`
versus an omitted return type, and the inline-versus-`where` spelling of
a bound all render identically. Argument types in order, the return
type, generic bounds and the `const` / `async` / `unsafe` / `extern`
qualifiers are kept, so every §2 signature trigger is a changed line —
for a free function (`render_pdf`) exactly as much as for a method.

Still outside the enumeration, and therefore **not** gated:

- associated items inside a *trait* impl, and generic parameters and
  where-clauses on an `impl` block itself, so `impl<T: Copy> Foo for T`
  and `impl<T> Foo for T` are one line;
- the *value* of a `pub const` / `pub static`, and the matcher arms of a
  `#[macro_export]` macro;
- anything declared inside a private module, which the walker never
  enters — such items reach the surface through a `pub use`, and it is
  the `pub use` line that is recorded;
- derived impls (`#[derive(Debug)]`), which are attributes rather than
  `impl` blocks and are invisible to the parser;
- behaviour. The snapshot compares shapes; §3 and the fixture corpora
  are where semantics are pinned.

### 1.2 What is NOT covered

The following are explicitly outside the SemVer contract:

- Items marked `#[doc(hidden)]` in the rustdoc — they appear in the
  snapshot file with the `[hidden]` prefix and are tools-only.
- Feature flags marked **Experimental** in §5.
- The exact byte sequence of PDF output. Determinism (byte-identical
  output for byte-identical input on the same engine version) is a
  hard guarantee; byte-stability *across* versions is not. A patch
  release MAY tighten compression, reorder annotation dictionaries,
  rewrite the XMP packet, or otherwise rearrange the file as long as
  semantic equivalence holds (§3).
- Diagnostic message text. The `DiagCode` enum is stable; the human-
  readable string a given code maps to in any locale is not. Callers
  that key off diagnostic strings instead of the code are out of
  contract.
- The **HTTP surface of `otisk-server`** — its routes, request bodies,
  response bodies, status codes and error `code`s. It is versioned with
  the release tag but is not under the SemVer commitment of §1.1: an
  HTTP-breaking change may land in a **minor**. This is not a licence to
  break it quietly — §1.5 states exactly what counts as breaking, what
  does not, and the two things every break must do (a `Breaking`
  CHANGELOG entry and a bump of the revision `GET /healthz` reports).
- The `otisk` CLI: its command-line surface is stabilised separately
  and released under the same tag as the engine, but its argument
  parser and exit codes are NOT covered by the engine's SemVer.

---

## 1.4 Asserting which engine you are running (Issue 467)

Releases are **git-tag-driven**: a `v*` tag builds the Docker images and
stamps the `@otisk/preview` npm version from the tag. The `Cargo.toml`
versions are not bumped per release, so `CARGO_PKG_VERSION` is not the
release line and should not be used to identify a build.

The engine reports its own version in two places, both reading one
constant (`otisk::ENGINE_VERSION`), so they cannot drift from each other:

| Half | How to read it |
|---|---|
| `otisk-server` | `GET /healthz` → `engine_version` / `build` (unauthenticated) |
| `@otisk/preview` (WASM) | `engineVersion()` / `engineBuild()` |

A release reports the tag (`1.5.0`); a developer or CI build reports
`<cargo-version>+dev` and a `build` of `unknown`, so an unstamped build is
never mistaken for a release.

**Why you should assert on it.** If you render the same document through
both halves, the native↔WASM byte-parity guarantee is what makes a browser
preview trustworthy — and it only holds while both are the same engine.
The two are pinned independently, so a skew is silent: the preview is
simply wrong and nothing fails. Compare the two values at boot and fail
loudly. `build` is the stronger check: two builds of one tag share a
version but not necessarily bytes.

**What it does not answer.** These two values certify *render parity* —
same engine in, same pixels out. They say nothing about whether a request
that worked against the previous build still works, because the HTTP
surface rides along on the release tag rather than on the engine's version
line. That is a separate question with a separate number: see §1.5.

## 1.5 The HTTP surface of `otisk-server` (Issue 472)

The surface in question is everything a caller of `otisk-server` can
observe: the set of routes, the accepted request bodies (including which
field/value combinations are *rejected*), the response bodies and their
field types, the status codes, and the error `code` values.
[`docs/http-api.md`](./http-api.md) documents it.

**The policy, stated plainly:**

1. An **HTTP-breaking change MAY land in a minor release.** It does not
   force a major bump.
2. Every HTTP-breaking change is listed under `### Breaking` in
   [`CHANGELOG.md`](../CHANGELOG.md), named with the old and the new
   behaviour, in the same shape §2.1 requires of the Rust surface. This is
   what makes the changelog the **contract** rather than a courtesy: a
   break that is not listed there is a defect in the release, not a
   permitted omission. The entry is written under `## [Unreleased]` in
   the same commit as the bump, and the release cut folds it into the
   version entry — **gate-enforced, not an expectation** (§1.5.5).
3. Every HTTP-breaking change **bumps `otisk_server::HTTP_SURFACE_REVISION`
   in the same commit**, and `GET /healthz` reports it as
   `http_surface_revision`. That is the half a consumer can *enforce*.

Clauses 2 and 3 are both gated rather than remembered: §1.5.3 for the
bump, §1.5.5 for the changelog entry that explains it. Clause 1 is a
permission and has nothing to enforce.

**Why weaker than SemVer, and why stated rather than silent.** Four minors
have broken this surface: 1.6.0 turned `/healthz` from a bare `ok` string
into a JSON body, 1.7.0 turned `dpi` / `page` / `jpeg_quality` on a PDF render
from silently ignored into a `400`, 2.1.0 took authentication and metering
out of it altogether, and 3.7.0 refuses CSS that nests too deep (§1.5.3).
Writing
"HTTP breaks require a major" would not have prevented any of them; it would
have produced a policy the project violates twice a quarter, or frozen
corrections like the raster-option refusal behind the yearly major cadence
(§2.2) they do not deserve. The realistic choice is not *strong policy vs.
weak policy*, it is *a weak policy consumers can assert on vs. no policy at
all* — which is what this surface had until this issue. Hence the trade:
minors may break it, and in exchange every break is named in the changelog
**and** carries a number a boot-time check can compare.

### 1.5.1 What counts as HTTP-breaking

The definition mirrors §2's Rust-surface rule — *a request that previously
succeeded now fails, or the same request now means something different* —
and the triggers are exhaustive:

- **A request that previously succeeded now fails.** A newly required
  field, a newly rejected field/value combination, a tightened validation,
  a narrowed accepted value set, or a lowered limit that rejects a body
  the old build accepted.
- **A response field is removed, renamed, or retyped** — including a type
  change that looks harmless (`number` → `string`, scalar → object), and a
  documented field that stops being emitted for a case where it used to
  appear.
- **The status code changes for an unchanged request** — `200` → `4xx`,
  but equally `422` → `400`, or `200` → `201`. Callers branch on these.
  (Read this against the governing rule above: it covers a request whose
  outcome gets *worse or differently-shaped*, not one that stops being
  refused. A refusal becoming a success is the widening in §1.5.2, and the
  two clauses would otherwise contradict each other — see §1.5.2's closing
  note.)
- **An error `code` is renamed**, or an existing `code` is reused for a
  different condition. (`code` is the stable identifier; see the
  non-breaking list for `message`.)
- **A route is removed, or its path or method changes.**
- **A default changes so that an unchanged request produces a materially
  different response** — the HTTP analogue of §2's "promoting a silent
  fallback to a hard error".
- **A route that previously served unauthenticated begins to require
  credentials.** Issue 487 removed authentication from this server entirely —
  identity and metering belong to a gateway in front of it — so today every
  route is open and this clause guards the direction of travel: growing a
  credential requirement back is a break, whoever asks for it.

### 1.5.2 What is explicitly NOT breaking

None of these bump the revision, and a client that breaks on them was out
of contract:

- **A new optional request field** whose omission reproduces the previous
  behaviour exactly.
- **A new field in a response body.** Clients MUST ignore unknown fields;
  that obligation is what buys the server room to add anything at all.
  (`http_surface_revision` itself is such an addition.)
- **A new error `code` for a new condition** — one that could not
  previously arise, or that previously surfaced as an unhelpful `500`.
- **A new route, or a new method on an existing path.**
- **A widened accepted value set** — e.g. a new `options.format` value.
- **Error `message` prose.** The `code` is stable; the human-readable
  string is not, exactly as §1.2 rules for `DiagCode` text.
- **New response headers, request-id / log formats, and performance.**
  This holds when the header appears on an **error** response too, which
  reads less obviously than it sounds: a client parses an error *body*, and
  the clause could be misread as covering only the `2xx` case. A header adds
  no field to that body — nothing is added, removed or retyped in it — so
  §1.5.1's response-field trigger is not engaged, and a client that ignores
  the header sees a byte-identical response. (Recorded when Issue 475 put
  `X-Render-Diagnostics` on a refusal.)
- **A refusal becoming a success** — a request the old build rejected is
  accepted by the new one, with the previously-accepted requests answered
  exactly as before. This is the same widening as the entry above it, stated
  for the case where the widening is a *validation* being relaxed rather
  than a value set being extended.
- **A generic `code` replaced by a specific one for a condition that
  already produced an error** — `bad_request` → `invalid_dpi`. Not a
  rename: `bad_request` keeps its meaning and its other conditions; a
  condition that had no distinguishable identifier gains one. The status
  code must not move, and the new `code` must not be one that already meant
  something else.

**A note on these last two, and where they came from.** They were added
when this policy was first applied to a real change (Issue 473), and
they are the two places the original lists could be read as
self-contradictory: §1.5.1's status-code trigger, taken literally, swallows
every widening in §1.5.2, since a widened value set necessarily turns some
`4xx` into a `200`; and §1.5.2's "new `code` for a new condition" mentioned
only the `500` case, leaving the `4xx` refinement unclassified. Both are
resolved in favour of the governing rule — *a request that previously
succeeded now fails, or the same request now means something different* —
because that is the sentence the whole section is a decomposition of.
Recorded here rather than resolved silently, since the fix was worked out
by the change it exempts and a future reader is entitled to weigh that.

### 1.5.3 The revision number

`GET /healthz` reports `http_surface_revision`: a monotonically increasing
**integer**, read from the single constant
`otisk_server::HTTP_SURFACE_REVISION`. An integer rather than a semver
triple because it answers exactly one question — *is this the surface I was
built against?* — and a triple invites a compatibility-range argument this
service is far too young to have.

**The current surface is revision 3.**

Revision **1** was the surface documented in `docs/http-api.md` as of v1.7.0,
this policy included — and it stayed revision 1 through Issue 473, whose
`/render` changes (raster-only options warning instead of `400`, two new error
`code`s, a new `X-Render-Diagnostics` header) all fall under §1.5.2, and
through Issue 475, which extended that header onto the failure responses (a
new response header on a response that did not carry one; no body field, no
status, no `code` moved). That is the intended behaviour, not an oversight: the
revision moves on a break, and a build that accepts strictly more than its
predecessor while answering every previously-accepted request identically has
not broken anybody. Bumping it there would have failed every consumer's
boot-time equality check to announce good news.

Revision **2** is v2.1.0 (Issue 487), the first release to actually break this
surface: authentication and per-tenant metering left the server and took
response fields, headers and error `code`s with them — `401 unauthorized`, the
`429` / `403` quota codes, the `X-Quota-*` and `Retry-After` headers, the
`retry_after` field on `ErrorBody`. Those are removals, which §1.5.1's
response-field and error-`code` triggers name, so the revision moved and
`CHANGELOG.md` carries the break under `### Breaking`. That release is the
whole bargain of clause 1 in one place: the break shipped in a **minor**, and
a consumer running the boot-time equality check below is stopped by it at
startup rather than by a `401` in production.

Revision **3** is v3.7.0: a stylesheet or `style` attribute that nests more
than 64 levels, and a selector with more than 256 combinators, used to render
and are now refused with `500 engine_error`. That is §1.5.1's lowered limit.

**Retroactive numbering: there is none, deliberately.** The 1.6.0 and
1.7.0 surfaces are not renumbered 0 and 1 after the fact, because no build
of them reports a revision — a retroactive number would be a history that
exists only in this document and that nothing can be asserted against. A
consumer that reads **no `http_surface_revision`** is talking to a
**pre-472 build**: the correct reading is *surface unknown*, not *revision
0*. Handle that as its own case; for those builds the changelog is the only
record.

**The number stated in this document is gate-enforced too (GH #24).** A
document that names a *stale* revision is worse than one that names none,
because the number a consumer compiles into its boot check is copied from
here and from `docs/http-api.md` — a doc still saying "revision 1" against a
server serving 2 turns the compatibility signal into a guaranteed startup
failure. That is not hypothetical: v2.1.0 moved the constant, the snapshot and
the changelog marker and left both documents saying revision 1.
`the_docs_state_the_revision_this_build_serves`
(`crates/otisk-server/tests/http_surface.rs`) now fails when the
current-surface sentence here, or the `GET /healthz` sample body or the
boot-assert snippet in [`docs/http-api.md`](./http-api.md), names anything
other than `otisk_server::HTTP_SURFACE_REVISION`. Historical statements — the
worked examples above, which say what *was* true at revision 1 — are outside
it by construction: the gate reads the claim about the current surface, not
every mention of a number.

The revision moves only on a **break** (§1.5.1), never on an addition
(§1.5.2). That is what lets a consumer assert plain equality without being
re-alarmed by every new optional field. The corollary is worth stating: the
revision is a **compatibility** number, not a feature number. *"Does this
build have feature X?"* is answered by `engine_version` and the changelog,
not by the revision.

**The bump is gate-enforced, not a discipline (Issue 474).** When this policy
first shipped, nothing forced the next author to move the constant — which is
strictly worse than no revision at all, because a consumer's boot-time check
then looks trustworthy while asserting a number that no longer means what it
says. It is now enforced the same way the Rust surface is (§1.1):
[`crates/otisk-server/tests/http_surface.snapshot`](../crates/otisk-server/tests/http_surface.snapshot)
is a committed enumeration of the surface — the routes and their methods and
whether each requires a credential, the success statuses, the wire fields of
every request/response body with their JSON types and optionality, the error
`code` → status map, the accepted option-value spellings, the named defaults —
and the `http_surface_snapshot_matches_committed_file` test
(`crates/otisk-server/tests/http_surface.rs`) fails on any drift. The snapshot
carries the current revision on its first line, so **the surface and the
decision about the revision land in one reviewed diff**.

The gate separates the two cases and treats them differently, because
conflating them is what turns a snapshot into noise that authors regenerate
without reading:

- **An added line** is an addition under §1.5.2. Regenerate; bump nothing.
- **A removed or retyped line** is a candidate break under §1.5.1. Plain
  regeneration is **refused**: either `HTTP_SURFACE_REVISION` moves in the same
  commit, or the author records why it did not
  (`HTTP_SURFACE_NON_BREAKING="…"`, which writes the judgement into the
  snapshot's header next to the lines it excuses).

It decides nothing on the author's behalf — a removed error `code` may be a
widening, which §1.5.2 permits — and its coverage is partial by construction:
numeric limits, response headers, `message` prose and behaviour are outside it,
which is why a revision bump on an additive-only diff is allowed without
ceremony. The test states its own blind spots in full; read them before
treating a green run as proof.

### 1.5.4 Escalation: when the revision stops being enough

This policy suits exactly one deployment shape — a single consumer who can
be told, and who upgrades both halves together. The move to a versioned
path (`/v1/render`) or an opt-in surface header is **pre-decided here**, so
it is not re-argued under pressure at the moment it is needed. Either of
these triggers it:

- **A second independent consumer.** With one consumer a break is a
  conversation; with two on different upgrade schedules it is a
  coordination problem, and a version in the path is the mechanism that
  lets them move separately.
- **The first break that cannot be absorbed by a client-side field drop**
  — i.e. the client can no longer keep *one* request body that both the
  old and the new server accept. 1.7.0 was absorbable that way (stop
  sending `dpi` on a PDF render and both builds are happy). A break where
  old and new servers demand mutually exclusive bodies forces the client to
  fork on server version, and at that point the fork belongs in the URL,
  not in the client.

Neither trigger has fired. Until one does, the surface stays unversioned in
the path: introducing `/v1/` touches the sync route, both async job routes,
the docs, the images and the consumer's client, and buys nothing while a
changelog line plus a boot-time assert cover the case.

When a trigger does fire, the escalation gets its own issue, and from that
point the revision numbers the **legacy unversioned surface** only — a
versioned path carries its own contract.

### 1.5.5 The changelog entry, and `[Unreleased]` (Issue 481)

**Clause 2 is gate-enforced too.** Issue 474 gated the bump and left the
sentence that makes the changelog a contract on the honour system — which
is the wrong half to leave unchecked, because the bump is the half a
consumer's boot check already covers and the changelog is the half a
*human* upgrading has to read. `an_http_break_is_listed_in_the_changelog`
(`crates/otisk-server/tests/http_surface.rs`) closes it: when
`HTTP_SURFACE_REVISION` stands **above the revision the last release
shipped**, [`CHANGELOG.md`](../CHANGELOG.md) must carry a `### Breaking`
bullet under `## [Unreleased]`, or the test fails naming this clause and
the entry to write.

**Why `[Unreleased]` rather than the release cut.** This project does not
write changelog entries when work lands: release notes are cut at release
time in their own commit, and a gate that demanded an edit from every
commit would contradict the workflow on every issue and be routed around
inside a month. The obligation is therefore **scoped to the bump alone**,
and it is a `[Unreleased]` bullet rather than a check at cut time because
that is the moment the knowledge is cheapest and most accurate — the
author knows what they broke *because they have just decided to bump*,
and a check at the cut fires weeks after everyone involved has moved on.
The cut then folds the bullet into the version entry and moves the
marker, so the pairing is checkable twice: at every commit, and again at
the cut when the marker moves.

**A change that does not move the revision owes this file nothing.** That
is the majority of commits — including every Rust-surface break, which
§2.1 governs and this gate deliberately does not police (it never runs in
reverse: a `### Breaking` bullet with a still revision is fine). The
quiet case is pinned by a test of its own,
`a_non_breaking_change_needs_no_changelog_edit`, against the committed
`CHANGELOG.md`, so that "the gate stays out of ordinary work" is a fact
about the tree rather than a promise about intentions.

**The last released revision is a marker in `CHANGELOG.md`'s header**
(`released-http-surface-revision:`), because nothing else in a checkout
knows it — tags are not always fetched, and no released binary is on the
machine running the test — and because the release cut is the one commit
that changes the answer, in the file it is already editing.

**The seed: the marker read `none`, and that was not a dodge.** Revision 1
was **unreleased** until v2.0.0 (2026-08-21), the first release to carry
the field, which shipped it and moved the marker from `none` to `1`. The
reasoning that made `none` correct in the meantime is worth keeping,
because it is the reasoning any future seed case gets:
Issue 472 introduced the field additively and
Issues 473, 475, 477 and 480 were each classified non-breaking, so "the
revision differs from the last release" was true throughout, while no
break had shipped. A gate keyed naively on that difference would open its life by
demanding a `### Breaking` entry that would be **false**. `none` is
§1.5.3's *surface unknown* — no released build reports the field at all,
deliberately not revision 0 — and against it the baseline is the revision
the field was **introduced** at (1), since carrying a new response field
is an addition under §1.5.2. Revision 2 would owe an entry; revision 1
does not.

**What it does not check.** Whether the bullet's prose actually names the
old and the new behaviour. That is a review question, and a gate that
tried to answer it would be a spellchecker with opinions. It checks that
the sentence exists and that somebody had to write it.

---

## 2. Breaking changes: signalling and cadence

This section is about the **Rust crate surface**. The HTTP surface's
definition of breaking is the same rule pointed at a wire protocol —
§1.5.1 — and it carries a weaker cadence: there, a break may ship in a
minor. Here a break waits for a major, except in the cases of §2.3.

A change is **breaking** if it would fail to compile or change the
runtime semantics of code that previously compiled against the
crate's public surface. The exhaustive triggers are:

- Removing a `pub` item.
- Renaming a `pub` item.
- Changing a function or method signature (argument or return type).
- Changing a `pub` field's type, removing a field, or marking a
  field non-`pub` (the inverse — making a field `pub` — is an
  addition, not a break).
- Adding a variant to an `enum` that is not `#[non_exhaustive]`.
  Most public enums in `engine` are `#[non_exhaustive]` precisely so
  adding a variant is a *minor*, not a major, change.
- Adding a method to a trait without a default body, or tightening
  a trait method's signature.
- Changing the documented semantics of an item (e.g. promoting a
  silent fallback to a hard error).

### 2.1 Signalling

Every breaking change is announced in three places, in this order:

1. The CHANGELOG entry for the release lists the change under
   **Breaking** (top of the entry, ahead of `Added` / `Changed` /
   `Removed`). The change is named verbatim with old and new
   surface, e.g. `RenderOptions::locale: String → Locale`.
2. The release migration guide (a section in [`docs/migration.md`](./migration.md))
   documents the upgrade path with a code diff: pre / post snippets,
   and a one-line "do this" instruction.
3. The `public_api.snapshot` file diff shows the symbol removal
   (and any replacement). The CI gate that fails on any snapshot
   drift forces a reviewer to acknowledge the surface change before
   the PR can merge. Since GH #60 that includes a **signature** change
   on any function or method — the failure names the removed and the
   added line side by side, e.g.

   ```text
     1 REMOVED — gone from the surface; a §2 breaking trigger …
       [cfg=bindgen] pub method otisk_wasm::OtiskEngine::register_font(&mut self, &str, Vec<u8>)
     1 ADDED — new public-API commitments
       [cfg=bindgen] pub method otisk_wasm::OtiskEngine::register_font(&mut self, &str, Vec<u8>) -> Result<(), JsValue>
   ```

   which is the GH #29 break this gate previously let through in
   silence. Read the caveat list in §1.1.1 before treating a green run
   as proof — §1.1.1's list is short, but it is not empty.

### 2.2 Major version cadence

Major versions ship **at most yearly** with a minimum 3-month RC
window. The RC window exists so consumers
can integrate against the candidate, file regression reports, and
exercise the migration guide before the production tag.

A "free" major bump — one that ships no behaviour change and only
asserts the contract — is allowed (and is exactly what v1.0 is).

### 2.3 When a formally breaking change ships in a minor

`otisk` re-exports the crates it is made of, so §2 also covers types that
only the engine itself uses, such as the parsed stylesheet or the result of
inline layout. A change there is formally breaking even when nobody who
renders documents can notice it. Such a change may ship in a minor when all
of this holds:

- It is one of these:
  - a field added to a struct, or a variant added to an enum, that is not
    `#[non_exhaustive]`;
  - a changed type of an internal item that a fix or a feature needs;
  - a new limit that refuses input the engine cannot render safely, set far
    above what documents use.
- `Engine` and its builder, `RenderOptions`, `RenderResult`, the asset
  resolvers and the exports of `@otisk/preview` keep their names and
  signatures. Apart from such a limit, they keep their meaning too.
- Nothing is removed or renamed. That goes through §6 and a major.
- The change is listed under `Breaking` in the CHANGELOG with the old and the
  new form, and [`docs/migration.md`](./migration.md) says what to do.

Any other breaking change waits for a major.

This is weaker than strict SemVer, and it is deliberate: the crates are not
published on crates.io, and a major for every such change would make the
major number say nothing. 3.7.0 is the first release under this rule. Earlier
minors shipped such changes before it was written down; the notes of 3.4.0 to
3.6.0 name them in the introduction, not under `Breaking`. If your Rust code
works with the engine's internal types, depend on an exact tag and read
`Breaking` before you move to another one.

---

## 3. Output format stability

`otisk` is **deterministic** by design: identical input on the same engine version MUST produce a
byte-identical PDF. The 52-fixture native ↔ WASM parity corpus in
`crates/otisk/tests/wasm_parity.rs` is the load-bearing test for
this property and runs on every commit.

Across **patch** releases (`x.y.z` → `x.y.z+1`), the engine MAY:

- Recompress a stream (e.g. tighten DEFLATE block boundaries).
- Reorder dictionary entries that PDF readers consume as a set.
- Rewrite the XMP packet so long as the metadata triple set is
  preserved.
- Update font subsets, ICC profile binaries, or hyphenation pattern
  data so long as the rendered glyph positions and colour values
  do not change.

Across **minor** releases (`x.y.z` → `x.y+1.0`), all of the above
plus:

- Add new public items (functions, types, fields on
  `#[non_exhaustive]` structs, variants on `#[non_exhaustive]`
  enums).
- Add new `RenderOptions` fields with safe defaults.
- Add new `DiagCode` variants.

Across **major** releases (`x.y.z` → `(x+1).0.0`), all of the above
plus the explicit breaking changes called out in the CHANGELOG and
the migration guide.

**Visual regression**: a change that affects rendered glyph
positions, colour values, or page geometry counts as a semantic
change and is gated by the visual-regression corpus
(`tests/visual_regression.rs`, 51 fixtures + Chrome / WeasyPrint
reference renders). It MUST be either a patch-level bug fix
(visual regression accepted as a correction) or land in a minor
release.

---

## 4. Minimum supported Rust version (MSRV)

The current MSRV is **Rust 1.88**, declared once in
[`Cargo.toml`](../Cargo.toml) (`[workspace.package] rust-version =
"1.88"`) and inherited by every workspace member via
`rust-version.workspace = true`, bar the one exception named below.
`rust-toolchain.toml` is a *separate* knob and does not pin the MSRV:
it selects `channel = "stable"` for day-to-day development, which is
deliberately newer than the floor.

The number is where the tree actually is, not a target: `cargo check
--workspace --all-targets --locked` passes on 1.88 and is refused on
1.87, because `image 0.25.10` declares `rust-version = "1.88"`.

Inside `otisk`, the **test-only** feature flags that pull `wasmtime`
(`wasm_parity`) need **1.92**, because `wasmtime 44` pulls
`cranelift-*` 0.131. No production build path does, so they do not
raise the shipped MSRV.

One member is an exception, recorded in
[`crates/otisk/tests/msrv_declared.rs`](../crates/otisk/tests/msrv_declared.rs):
[`svg2pdf`](../crates/svg2pdf/Cargo.toml), which declares
nothing: it is vendored from upstream so cherry-picks apply cleanly.
It is `publish = false` and only ever builds as part of `otisk`, whose
own declaration covers it.

The MSRV is part of the SemVer contract:

- An MSRV bump is a **minor**-level change and ships in the CHANGELOG
  under `Changed`. It does NOT require a major bump (this matches
  the de-facto Rust ecosystem convention; the alternative, a major
  bump per MSRV move, pushes the version line to where the channel
  cadence dominates the API cadence, which is the wrong signal).
- The MSRV will not move ahead of the most recent stable Rust
  release minus six minor versions, so consumers always have at
  least nine months of toolchain runway.

Three checks keep the declared number true:

- **Declaration**, on every `cargo test` run:
  [`crates/otisk/tests/msrv_declared.rs`](../crates/otisk/tests/msrv_declared.rs)
  reads `cargo metadata` and fails, naming the crate and the line to
  add, if a member stops inheriting the workspace value or drifts from
  it without a recorded reason. The same file fails if this section
  stops quoting the declared number.
- **Compilation**, in CI: the `msrv` job in
  [`.github/workflows/ci.yml`](../.github/workflows/ci.yml) installs
  the toolchain named in `Cargo.toml` and runs `cargo check
  --workspace --all-targets --locked` on it. It is in the heavy tier,
  so it runs on pushes to `main`, not on pull requests. It catches a
  dependency whose own `rust-version` rises past ours and language
  syntax newer than the floor.
- **Our own API use**, on every PR: `clippy::incompatible_msrv` runs
  in the `clippy` job and flags a `std`/`core` API newer than the
  declared floor.

`.cargo/config.toml` also sets `incompatible-rust-versions =
"fallback"`, so `cargo update` prefers dependency versions that build
on the MSRV. To reproduce the CI check locally:

```
rustup toolchain install 1.88
cargo +1.88 check --workspace --all-targets --locked
```

A failure names the crate and the version it wants; either restore
the floor or move the MSRV per the bump rules above.

---

## 5. Feature-flag stability

The `engine` and `otisk-wasm` crates ship a small set of Cargo
feature flags. Each flag carries one of three stability levels:

| Flag | Crate | Stability | Purpose |
|---|---|---|---|
| (no flag, default build) | `engine` | **Stable** | The production rendering surface. Pulls only the production dep set (`html5ever`, `selectors`, `cssparser`, `taffy`, `rustybuzz`, `ttf-parser`, `pdf-writer`, `subsetter`, `image`, `fluent-bundle`, `unicode-bidi`, `hyphenation`). Colour management is the pure-Rust `otisk-color` on every target; no build links `lcms2` (Issue 489 correction). |
| `bindgen` (default) | `otisk-wasm` | **Stable** | The `#[wasm_bindgen]` bridge itself: the `OtiskEngine` handle (the font registry — `registerFont` / `tryRegisterFont` (GH #29) / `fontCount` — plus `pageCount` / `renderPageRgba` when `raster-preview` is also on), the layout report (the free `layout_report` and `OtiskEngine#layoutReport`, GH #174) and the `engineVersion` / `engineBuild` probes. Since Issue 483 it does **not** by itself enable any PDF export — that is `pdf-export`, which `default` also carries, so a default build is unchanged. Only `wasm-pack` consumers care. |
| `pdf-export` (default) | `otisk-wasm` | **Stable** | Issue 483. The PDF byte exports: the free `render_pdf` and `OtiskEngine#renderPdf`. Split out of `bindgen` so a bundle can carry the preview surface without offering JS a route to PDF bytes. **The published `@otisk/preview` npm package builds without it**: these exports take a CMYK output intent and PDF/X-4, so they make print masters, and print masters come from `otisk-server` / the `otisk` CLI. Gated by `crates/otisk/tests/issue_483_preview_bundle_surface.rs`. |
| `document-pdf` (default) | `otisk-wasm` | **Stable** | Issue 489. The free sRGB document export: the free `render_document_pdf` and `OtiskEngine#renderDocumentPdf`. Output intent pinned to sRGB and conformance pinned to PDF/A-2b; neither is a parameter. **The published `@otisk/preview` package builds with it.** Must not imply `pdf-export`; the same gate fails if it does. |
| `raster-preview` | `otisk-wasm`, `engine` | **Stable** | Issue 297. The `tiny-skia` canvas-preview backend: `render_page_rgba` / `render_page_rgba_bounded` (GH #49) / `page_count` / `RasterResult` / `RasterDiagnostic` / `RasterFailure` (GH #49) on the WASM side, `Engine::render_page_rgba_bounded_with_failure_diagnostics` (and its deprecated siblings) on the native side. OFF by default so the default build and the `wasm_parity` byte-identity baselines are untouched. This flag plus `document-pdf`, with `--no-default-features`, is exactly what `@otisk/preview` ships. |
| `compressed-objstm` | `engine` | **Stable** | Opt-in `/ObjStm` + `/Type /XRef` post-process via lopdf (Issues 118 + 119). 20–40% file-size reduction on typical PDFs. The default build leaves it off so the WASM-parity baseline stays byte-identical; CI exercises both states. |
| `external-data` | `otisk-wasm`, `engine` | **Stable** | The build behind `@otisk/preview/slim`: leaves the large fonts, hyphenation patterns and the FOGRA39 profile out of a wasm module. The host supplies them (`supplyData`, `otisk::asset::data`), and a render that lacks one fails with its name. Which files a document names, and the files themselves, may change in any release. No effect on a native target. |
| `visual_regression` | `engine` | **Experimental** | Test-only. Pulls `pdfium-render` + `image_hasher` for the 51-fixture rasterised diff harness. The harness is gated because pdfium is a ~30 MB native dependency and the comparison policy is still evolving (Chrome / WeasyPrint reference renders, perceptual-hash baselines, etc.). |
| `wasm_parity` | `engine` | **Stable** | Test-only. Pulls `wasmtime` + `sha2` for the 52-fixture native ↔ WASM SHA-256 parity harness. The harness itself is load-bearing (a CI gate); the feature flag is stable but only callers writing in-tree integration tests should depend on it. |
| `verapdf` | `engine` | **Stable** | Test-only. Pure-test feature — pulls no extra deps; shells out to a `verapdf` binary on PATH and parses its XML output. Documents the dependency on an external tool. |
| `parity_export` | `otisk-wasm` | **Experimental** | Test-only. Builds a minimal wasm artefact (raw C-ABI `render_pdf_raw` export, no wasm-bindgen) so `wasmtime` can instantiate it without stubbing `__wbindgen_describe*` imports. Internal-use; documented for `tests/wasm_parity.rs` readers. |
| `parity_raster` | `otisk-wasm` | **Experimental** | Test-only. `parity_export` plus a raw export of a page's pixels, for `tests/wasm_slim.rs`. |

**Stable** means: the flag's name, its set of enabled
dependencies, and the symbols it gates are part of the SemVer
contract. Renaming the flag, removing it, or changing what it
enables requires a major bump.

**Experimental** means: the flag exists at the maintainer's
discretion. It MAY be renamed, removed, or have its semantics
changed in any release (patch / minor / major) with at least one
release's CHANGELOG notice but no major-version bump. Callers
should not depend on experimental flags from production code.

A flag's stability level can be **promoted** (Experimental →
Stable) without a major bump (it widens the contract — that's an
addition). **Demotion** (Stable → Experimental) is a breaking
change and requires a major bump.

---

## 6. Deprecation policy

When a public item is slated for removal, it is **deprecated**
first. The deprecation lifecycle is:

1. The item is annotated `#[deprecated(since = "x.y.0", note = "use ... instead")]`
   in the **minor** release that introduces the replacement. The
   item still compiles and behaves identically; the compiler emits
   a warning at every call site.
2. The CHANGELOG entry for that minor release lists the
   deprecation under `Deprecated` and points to the replacement.
3. The deprecation stays in place for **at least one minor cycle**
   (so callers have a full release window with both the old and
   the new surface available to migrate against).
4. The item is removed in a **major** release, listed under
   `Removed` in the CHANGELOG, and documented in the migration
   guide for that major release.

### 6.1 Exception: pre-1.0 surface changes

Before v1.0, the deprecation cycle is **opt-in**, not required.
Items can be renamed or removed in a `0.x` release without a
formal deprecation warning, with the CHANGELOG entry and migration
guide as the single signalling channel. This is the discount the
`0.x` line buys: faster iteration in exchange for a tighter
contract once v1.0 ships. The Issue 141 `RenderOptions::locale:
String → Locale` rename (documented in `docs/migration.md`) is the
canonical example.

Post-1.0, the deprecation cycle is mandatory.

---

## 7. CSS spec evolution

New CSS features ship as **opt-in additions**: a document opts in by
using the new property or value in its stylesheet. A document that
does not use it renders exactly as before. There is no Cargo feature
flag per CSS feature. A flag would keep the feature out of the
published builds (`@otisk/preview`, `otisk-server`), which are the
places consumers need it, and the stylesheet already is the opt-in.

In practice this means:

- A new CSS property or value (e.g. `text-wrap: balance`, Issue 491)
  ships as parser entry + cascade plumbing + layout or emit path,
  on by default. Output changes only for elements that set it.
- A value that was parsed but laid out as a fallback (as
  `text-wrap: balance` was laid out as `wrap` until Issue 491) may
  start being honoured in a minor release. The CHANGELOG entry
  says which documents change output.
- An existing CSS property's behaviour does not silently widen.
  Adding a new value (e.g. recognising `font-variant-caps:
  petite-caps` after only `small-caps` was supported) is allowed
  and is a minor-level addition, but the existing values keep
  their semantics.
- CSS errata that change a specified-in-the-engine behaviour are
  treated as bugs: a patch release ships the fix and the
  CHANGELOG calls out the visual-regression delta under `Fixed`.

Cargo feature flags (§5) gate dependencies and build surfaces, not
CSS features.

---

## 8. Hotfix and patch policy

Output that fails a print preflight (veraPDF / Acrobat Pro /
pdfaPilot) and crashes come first. There is no guaranteed response
time: otisk is open source and comes without a support contract.

Patch releases do not need an RC window; the gate is the CI green
+ visual-regression corpus + WASM-parity corpus.

---

## 9. Where to file issues

In [GitHub Issues](https://github.com/contember/otisk/issues). A bug
report needs the smallest HTML + CSS that shows the bug, the PDF you
got and what you expected instead, and the engine version. A fixed bug
gets a test, so it cannot come back silently.

A vulnerability does not go into an issue: [`SECURITY.md`](../SECURITY.md)
says how to report it privately.
