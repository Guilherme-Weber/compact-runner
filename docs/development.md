# Development

The Rust toolchain is pinned in [rust-toolchain.toml](../rust-toolchain.toml); the fuzz toolchain (nightly) in [fuzz/rust-toolchain.toml](../fuzz/rust-toolchain.toml). The scripts in `scripts/` need PowerShell 7 (`pwsh`).

## Checks before every commit

```powershell
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
cargo audit
cargo audit -f fuzz/Cargo.lock
cargo llvm-cov --locked --summary-only   # coverage (cargo-llvm-cov, llvm-tools component)
```

The same checks run in CI on every push and pull request (`ci.yml`), plus once a day so a new RustSec advisory shows up without a code change.

- **Tests** cover planning (with a fake file system), the `compact.exe` output parser, the runner (real child processes, cancellation driven by events), report export, the updater (ZIP, digest, atomic swap with rollback), and TUI rendering through `ratatui`'s `TestBackend`. Property tests (`proptest`, in a `properties` module next to each pure function) cover path keys and rules, localized numbers, versions, text sanitizing, placeholders and the menu input window; a failing case is saved in `proptest-regressions/` and replayed first on later runs (commit that file). `PROPTEST_CASES=5000 cargo test properties` runs a longer pass. They run in a regular terminal: the `requireAdministrator` manifest applies only to the binary (`[[bin]] test = false`).
- **Coverage:** CI runs `cargo llvm-cov` and writes the per-file summary to the job summary. There is no fixed target; a drop in a module a change touches is a reason to look at that change. `lib.rs` (the run orchestration), `winhttp.rs` (network), `tui/menu/mod.rs` (the terminal loop) and `tui/shots.rs` (screenshot tests, ignored by default) are expected at or near 0%. `llvm-tools` is in `rust-toolchain.toml`; install `cargo-llvm-cov` from its [releases](https://github.com/taiki-e/cargo-llvm-cov/releases).
- **`cargo audit`** fails on any advisory, including yanked and unmaintained crates (`[output] deny = ["warnings"]` in `.cargo/audit.toml`). There is no allowlist.
- **Dependency cooldown:** `.cargo/config.toml` sets `[registry] global-min-publish-age = "7 days"`, so `cargo update` and `cargo add` (here and in `fuzz/`) skip versions published less than 7 days ago; a malicious or broken release is usually yanked within that window. A full `cargo update` also *downgrades* anything in `Cargo.lock` newer than the window, so update one package at a time (`cargo update -p <crate>`) and read the `Cargo.lock` diff. To take a version inside the window on purpose (a security fix, for example): `cargo update -p <crate> --config resolver.incompatible-publish-age='"allow"'`. Builds with `--locked` never re-resolve, so the window applies only when the lock changes.
- **Control characters:** the versioned [`.githooks/pre-commit`](../.githooks/pre-commit) rejects a commit whose staged `.rs`, `.md`, `.ps1`, `.toml`, `.json`, `.yml` or `.txt` files contain control characters other than tab and line ends, which is what a backslash turns into when an edit goes through a shell (`C:\temp` becomes a TAB). Enable it once per clone with `git config core.hooksPath .githooks`. CI runs the same check for clones without the hook. A fuzz seed that needs control characters goes in a `.bin` file.

## Architecture rules enforced by the compiler

Rules that used to live in comments are checks now. When one of them fails, the error message says what to use instead.

| Rule | Enforced by |
| --- | --- |
| `unsafe` only in the Win32 adapters (`platform`, `winhttp`) | `#![deny(unsafe_code)]` + `#[expect(unsafe_code, reason = ...)]` on those two modules |
| Child processes only through the runner (Job Object) | `clippy.toml` `disallowed-methods`: `std::process::Command::new`, `tokio::process::Command::new` |
| Terminal opened and restored only by `TerminalSession` | `ratatui::init`, `try_init`, `restore`, `try_restore` disallowed |
| One panic hook, no `process::exit`, no `thread::sleep` | `std::panic::set_hook`, `take_hook`, `std::process::exit`, `std::thread::sleep` disallowed |
| DLLs only from `System32` | `LoadLibraryW`, `LoadLibraryA`, `LoadLibraryExA` disallowed |

Each authorized call site has an `#[expect(clippy::disallowed_methods, reason = ...)]`. `expect` (not `allow`) also fails when the call is removed and the exception becomes stale.

## Interface text (English and pt-BR)

Visible text is written in English and wrapped in `tr("...")` (plain) or `trf!("... {0} ...", arg)` (with positional placeholders); the English text is the key into the `PT_BR` table in `src/i18n.rs`. Tests in that module scan `src/` and fail when a marked text has no pt-BR entry, when an entry is no longer used, or when the two sides have different placeholders. Tests run in English by default; `i18n::with_language(Lang::PtBr, ...)` switches one test thread. Raw `compact.exe` output, the status tags (`RUN`, `DONE`, `[OK]`...), CLI help and JSON keys are not translated.

## Fuzzing

Every parser of external data is a `cargo-fuzz` target (libFuzzer with AddressSanitizer). The invariants live in `src/fuzz_api.rs`.

| Target | Input |
| --- | --- |
| `compact_output` | `compact.exe` output lines |
| `localized_number` | Numbers with thousands separators |
| `release_json` | GitHub releases API response |
| `update_zip` | Updater ZIP package |
| `config_toml` | `compact-runner.toml` |
| `path_rules` | `[[folders]]` rules and exclusions |
| `printable_text` | Text sanitized for the TUI |

```powershell
# Once: the nightly pinned in fuzz/rust-toolchain.toml and cargo-fuzz
rustup toolchain install nightly-2026-12-10 --profile minimal --component rustfmt
cargo install cargo-fuzz --version 0.13.2 --locked

# All targets for 60 s each (finds the MSVC ASan runtime; no elevation needed)
.\scripts\fuzz.ps1
.\scripts\fuzz.ps1 -Seconds 600 -Target compact_output
```

A crash writes the input to `fuzz/artifacts/<target>/`. Copied to `fuzz/seeds/<target>/`, it becomes a regression test: the seeds also run in `cargo test`. On Windows the targets install a panic hook that exits through the CRT `abort()`, so libFuzzer catches the failure and saves the input. `fuzz.yml` runs 5 minutes per target every week and on demand. To build the targets with plain `cargo check` inside `fuzz/`, set `RUSTFLAGS="--cfg fuzzing"`.

## Regression against the last release

`scripts/regression.ps1` builds the current tree and a published tag side by side (in a temporary worktree, without the UAC manifest) and compares, after normalizing paths and timestamps: exit codes, the dry run with the real configuration, `--init-config`, and a real LZX compression of test data with its JSON report. It needs no elevation and writes only to a temporary folder.

```powershell
pwsh -File scripts/regression.ps1                    # against the tag before HEAD
pwsh -File scripts/regression.ps1 -Baseline v0.1.3
```

## Screenshots

`docs/images/run.png` and `docs/images/menu.png` (English, used by `README.md`) and their `.pt-BR.png` versions (used by `README.pt-BR.md`) are generated from test fixtures, never from the local machine:

```powershell
pwsh -File scripts/screenshots.ps1
```

The ignored tests `documentation_screenshot_*` draw each screen into a `TestBackend` and write HTML (Cascadia Mono, default theme); the script opens it in headless Chrome or Edge at 2x DPI and saves the PNG.

## Release

1. Update `CHANGELOG.md` and `CHANGELOG.pt-BR.md` (move `[Unreleased]` / `[Não lançado]` to the new version; `package.ps1 -RequireNotes` fails if either lacks the section) and bump `version` in `Cargo.toml`.
2. `cargo update -w` and `cargo update -w --manifest-path fuzz/Cargo.toml` so both lock files carry the new version.
3. `pwsh -File scripts/regression.ps1` against the previous tag; investigate any difference.
4. `pwsh -File scripts/package.ps1` builds the portable `compact-runner.exe` (static CRT, `--remap-path-prefix`) and `dist\compact-runner-<version>-win64.zip` with its `.sha256` and release notes. The portable Windows Terminal in it comes from the official ZIP (cached in `target\wt-cache`), checked against the SHA-256 in `src/terminal.rs` and Microsoft's signature. To update it, change `WT_VERSION` and `WT_ZIP_SHA256`, compare `defaults.json` with `DISABLED_KEYS`, and check that the window's system menu still has no `Settings`.
5. Commit on a branch and open a pull request; `main` accepts changes only through a pull request with the `check` job green. Merge it, then push a `v<version>` tag on the merged release commit. `release.yml` runs CI, builds the package from a clean checkout, adds a build provenance attestation, and creates a draft release; publish it after checking the assets.

Release tags are protected by a ruleset (no update or deletion). `main` cannot be force pushed or deleted, and takes changes only through a pull request (merge commit) whose `check` job is green. Neither ruleset has bypass actors.
