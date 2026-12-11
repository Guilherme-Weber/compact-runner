# ADR 0002: Child processes live in a kill-on-close Job Object

- **Status:** accepted
- **Date:** 2026-11-28 (recorded 2026-12-11)

## Context

The program runs elevated and starts one `compact.exe` per drive. If `compact-runner` ends
without stopping them (a crash, a panic, the console window closed, the process killed from Task
Manager), the children keep compressing as administrator with nobody watching, and a later run
would start a second compression on the same drive (against ADR 0001). Cleanup code in `Drop` or
in a console handler does not run in all of those cases.

## Decision

Every `compact.exe` is assigned to one Job Object created with
`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` (`platform::ChildJobObject`). When the last handle to the job
closes, which Windows does even when the process dies abnormally, the kernel terminates every
child. Cancelling from the TUI also kills each running child directly.

Processes are started only through the runner: `std::process::Command::new` and
`tokio::process::Command::new` are in `clippy.toml` `disallowed-methods`, with one authorized call
site. If a child cannot join the job while it is still running, the runner emits
`RunnerEvent::Warning` (drive log in the TUI, `AVISO` in `--no-tui`) instead of failing silently.

## Consequences

- No orphaned elevated `compact.exe` after any exit path of `compact-runner`.
- A new way of starting processes has to go through the runner, or the lint fails the build.
- `compact.exe` cannot be left running in the background on purpose; that is not a goal.

## When to revisit

Reopen if the program needs a child that outlives it (for example a detached post-run step), or
if Windows changes Job Object semantics for elevated or nested jobs.
