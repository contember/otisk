# Security policy

## Reporting a vulnerability

Please report it privately, not in a public issue or pull request:
[**Report a vulnerability**](https://github.com/contember/otisk/security/advisories/new)
(also under the repository's **Security** tab). You need a GitHub account.
Only you and the maintainers see the report.

Say which version you use, what an attacker can do, and add the smallest
HTML, CSS or image that shows it.

otisk is open source without a support contract, so there is no guaranteed
response time. When a fix is out, we publish an advisory and credit you if
you want.

## Supported versions

Fixes go into the latest release. Older versions do not get them.

## What to expect from otisk

- The engine runs no JavaScript and does not touch the network on its own. It
  reads only what you give it: through an asset resolver or a font folder.
- **`otisk-server` has no authentication.** Keep it on a private network or
  behind your own gateway.
- **The default limits are not enough for untrusted input.** Memory is not
  measured, and the time limit does not interrupt an SVG while it is
  converted. Render the documents of strangers in a process of their own, with
  memory and time limits from outside.

A document that gets around one of the limits the
[documentation](./docs/api-reference.md) describes, reads a file or an address
it should not, or crashes the process is worth a report.
