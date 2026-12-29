# Contributing

How to build, test and push is in the README's
[Development](./README.md#development) section. This file holds the
conventions a reviewer will hold a change to.

A bug goes into [GitHub Issues](https://github.com/contember/otisk/issues), a
vulnerability does not: see [`SECURITY.md`](./SECURITY.md).

## Comments and docs

A comment explains the code as it is now. It says what the code does and
why it is shaped that way, and cites the spec it implements
(CSS 2.1 §10.3.7, ISO 32000-1 §7.5.7, …).

History does not go in comments. `git log`, `git blame` and the issue
tracker already record who changed what and when; a comment that narrates
it is out of date the day the code moves again. So:

- No "Issue 123 added X", "GH #45 fixed Y", "since #67", "pre-Issue-89
  behaviour" narration. If the reason for a design is that an alternative
  failed, say why it fails ("`lopdf` pulls a PDF editor into the preview
  bundle"), not when someone found out.
- No "Phase N" status talk ("Phase 1 only ships …", "lands in a later
  phase", "will be added in Issue N"). Describe what exists. A known gap is
  stated as a gap ("`X` is not supported"), linking an issue only if
  one is open.
- When code changes, fix the comments that describe it in the same change.
  A wrong comment is worse than none.

Keep what a future reader cannot get from the code itself: the spec
citation, the invariant a block relies on, the reason something that looks
wrong is deliberate.

The same applies to `Cargo.toml` comments and crate docs (`//!`). Release
notes are the place for history: they live in `CHANGELOG.md`.

### References you can't follow

otisk was developed in a private repository before it was published, and
this repository starts from a single commit. Older comments, tests and
changelog entries still cite things that stayed behind:

- `Issue 123`, `GH #45`, `#67`, `Phase 6`: the old issue trackers and
  milestones. The numbers have nothing to do with the issues and pull
  requests here.
- `SPECIFICATION.md`, `DEVIATIONS`, `.plans/`, `docs/phaseN-report.md`,
  "spike": internal design notes. What a user needs from them is in
  `docs/`.

Don't add new ones, and drop them from a comment when you change it.

## License of contributions

otisk is under the [Apache License 2.0](./LICENSE). Unless you say
otherwise, what you submit for inclusion is under the same license, as its
section 5 says.

A new font, image, ICC profile or other data file needs a license that
allows redistribution. Put the license text beside the file and say where
the file comes from. What gets compiled into the binaries also belongs in
`THIRD-PARTY-NOTICES.md`; `cargo test -p otisk --test third_party_licenses`
tells you when it is missing.
