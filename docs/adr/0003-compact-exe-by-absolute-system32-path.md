# ADR 0003: `compact.exe` is started by its absolute System32 path

- **Status:** accepted
- **Date:** 2026-12-10 (recorded 2026-12-11)

## Context

Until 0.1.4 the runner started `compact.exe` by its bare name. Windows resolves a bare name by
searching the folder of the running executable before `System32`. `compact-runner.exe` is
portable and runs elevated, so a `compact.exe` placed next to it (in Downloads, for example) would
run as administrator. This was checked with a fake `compact.exe` next to the binary.

## Decision

The runner starts `platform::system_program_path("compact.exe")`: the system directory from
`GetSystemDirectoryW` joined with the file name. The path comes from the API, not from
`%SystemRoot%` or `%windir%`, because an environment variable can be changed by whoever starts the
process and the API result cannot.

This sits with the other measures for an elevated binary: `SetDefaultDllDirectories(
LOAD_LIBRARY_SEARCH_SYSTEM32)` at start, `/DEPENDENTLOADFLAG:0x800` at link time, static CRT, and
`LoadLibrary*` disallowed by clippy.

## Consequences

- A planted `compact.exe` next to the binary or in the working directory is ignored.
- Any new external program is started the same way; a bare program name is a bug.
- A test checks that the path is absolute and inside `System32`.

## When to revisit

Reopen if the program has to run a tool that does not live in the system directory; that tool
then needs its own trusted-path rule.
