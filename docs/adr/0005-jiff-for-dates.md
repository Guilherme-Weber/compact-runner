# ADR 0005: `jiff` replaces `chrono` for dates

- **Status:** accepted
- **Date:** 2026-11-28, done in 0.1.4 on 2026-12-10 (recorded 2026-12-11)

## Context

The report needs local timestamps (start and end of a run) in text and in the exported JSON.
`chrono` was flagged as unmaintained (RUSTSEC-2026-0543). The audit policy denies warnings
(`.cargo/audit.toml`), so an unmaintained crate fails CI.

## Decision

Use `jiff` 1.x with only the features local time needs: `std`, `tz-system` and
`tzdb-bundle-platform`. On Windows the system time zone is mapped to an IANA zone through the
bundled tzdb; without it, times would fall back to UTC. The JSON keeps RFC 3339 dates with an
offset (`2026-11-28T10:00:00-03:00`) through the `report::rfc3339_offset` serde module, without
the bracketed time zone annotation `jiff` writes by default, so existing readers of the report
keep working.

Rejected: keeping `chrono` with an audit exception; the audit policy has no allowlist.

## Consequences

- `cargo audit` is clean with no exception.
- The executable grew by about 0.23 MB for the bundled tzdb.
- The regression script compares the JSON report against the previous release, so a format change
  shows up before a release.

## When to revisit

Reopen if `jiff` is flagged by RustSec, or if the report stops needing local time (then UTC from
`std::time` would be enough and the tzdb could go).
