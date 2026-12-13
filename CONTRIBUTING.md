# Contributing

Thanks for your interest in `compact-runner`. This file covers the workflow and the rules a change must follow. Build details, fuzzing, the regression script and the release flow are in [docs/development.md](docs/development.md); the design is in [docs/architecture.md](docs/architecture.md).

Security issues go through private reporting, never a public issue: see [SECURITY.md](SECURITY.md).

## Setup

Windows only. The Rust toolchain is pinned in [rust-toolchain.toml](rust-toolchain.toml); the scripts in `scripts/` need PowerShell 7 (`pwsh`).

```powershell
git clone https://github.com/Guilherme-Weber/compact-runner
cd compact-runner
rustup toolchain install               # the pinned toolchain and its components
git config core.hooksPath .githooks    # once per clone: control-character check before each commit
cargo test --locked                    # no elevation needed
```

Tests run in a regular terminal: the `requireAdministrator` manifest is only on the binary, not on the test executable. The binary itself asks for UAC when it starts; to try it unelevated, set `$env:__COMPAT_LAYER = 'RunAsInvoker'` in that terminal and pass `--allow-non-admin`, with `--dry-run` or with `--target-dir` on a test folder, never on your real data.

## Before every commit

```powershell
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
cargo audit
cargo audit -f fuzz/Cargo.lock
```

CI runs the same checks, plus coverage, the release package build and the control-character check. For a change in behavior, also run a dry run (`compact-runner.exe --dry-run`) or `pwsh -File scripts/regression.ps1` and explain any difference in the pull request.

## Rules for a change

- **Architecture rules are compiler checks.** `unsafe` only in `platform` and `winhttp`; child processes only through the runner; the terminal only through `TerminalSession`; no `process::exit` or `thread::sleep`. When a lint fails, its message says what to use. An authorized exception carries `#[expect(..., reason = "...")]`, never `allow`. The full table is in [docs/development.md](docs/development.md#architecture-rules-enforced-by-the-compiler).
- **Planning, parsing and rendering stay pure.** File system access in `discovery` goes through `FsView` (`MemFs` in tests); `tui/menu/render.rs` does no I/O.
- **Interface text in English and pt-BR.** Wrap visible text in `tr("...")` or `trf!("... {0}", x)` and add the pt-BR entry to `src/i18n.rs`; the tests fail on a missing, unused or mismatched entry.
- **Tests with the change.** A unit test for the case you fixed or added; a property test (`proptest`, in the module's `properties` block) when the logic is pure and has an invariant; a fuzz seed in `fuzz/seeds/<target>/` for a parser crash.
- **Documentation in the same commit.** A behavior change updates `README.md`, `README.pt-BR.md` and the file in `docs/` that owns the topic.
- **Shared vocabulary.** Name things as [GLOSSARY.md](GLOSSARY.md) does; a new domain term gets an entry there.
- **Changelog in both languages.** Add the entry under `[Unreleased]` in `CHANGELOG.md` and under `[Não lançado]` in `CHANGELOG.pt-BR.md`, written for users.
- **Dependencies.** Only versions published at least 7 days ago: `cargo update` enforces it through `.cargo/config.toml`. Update one package at a time (`cargo update -p <crate>`) and check the `Cargo.lock` diff. `cargo audit` allows no warning (yanked, unmaintained or unsound crates fail).
- **Decisions on record.** A change that goes against an [architecture decision record](docs/adr/README.md) needs its trigger to have fired and a new record that supersedes the old one; an accepted record is not edited.
- **English in the repository.** Code, comments, commit messages and docs are in American English; user-facing text also has its pt-BR version.

## Commits and pull requests

- [Conventional Commits](https://www.conventionalcommits.org/): `type(scope): summary` with `feat`, `fix`, `perf`, `refactor`, `test`, `docs`, `build`, `ci` or `chore`; imperative summary, no final period. The body says why, and what was checked.
- One logical change per commit, on a branch; open a pull request against `main`. A ruleset enforces it: `main` takes changes only through a pull request whose CI (`check`) is green, merged with a merge commit.
- `main` cannot be force pushed or deleted, and release tags (`v*`) are immutable.
