# Changelog

**English** · [Português (Brasil)](CHANGELOG.pt-BR.md)

All notable changes to the project. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.6.0] - 2026-12-27

### Added

- Start menu option 5 creates a shortcut to the program in the Windows Start Menu.

## [0.5.2] - 2026-12-27

### Fixed

- Uncompressing the excluded folders (menu option 3, `--uncompact-excluded`) skips an `excludes` item
  made of dots, such as `"."` or `"Folder\\.."`. Windows opens the drive root through it, so the whole
  drive would be uncompressed. `scripts/uncompact-excluded.ps1` has the same check.

## [0.5.1] - 2026-12-27

### Changed

- The updated terminal is put in place only if it has exactly the files the new version expects.
  The updater refuses a package with a repeated terminal file and has lower limits for that folder.

### Fixed

- An error while drawing a frame no longer leaves half of it to go out with the next one, and
  leaving the program always ends a screen update left open.
- File cache: a cache that a newer version converts while this one waits for it is refused, not
  used with the wrong layout.

## [0.5.0] - 2026-12-25

### Added

- The final report lists the errors by reason, with the first files of each (up to 200 per folder
  and reason in the JSON, 15 per reason in the text).

### Fixed

- File cache: one file open for writing in another program made its whole batch lose the "already compressed" result, so those
  files went to `compact.exe` again on every run. Only the files with the failed name are retried.

## [0.4.1] - 2026-12-25

### Fixed

- Uncompressing the excluded folders (option `[3]`) could leave the drive when an `excludes` entry
  had a drive letter after a leading backslash (`\D:\Foo` under `C:`). Such entries are now ignored.

## [0.4.0] - 2026-12-25

### Added

- **Portable terminal:** the ZIP now includes a trimmed, locked-down Windows Terminal in
  `terminal\`. A double-clicked `compact-runner.exe` opens its start menu there instead of in the
  classic console. Runs started with a direct action keep their console and exit code. **From
  0.3.2 or older, extract the ZIP once:** the updater of those versions replaces only the `.exe`.
- Progress of the whole run on the taskbar button.
- `light` theme, for terminals with a light background.

### Changed

- **New look:** gradient progress bars that grow with the window, highlighted menu row, quieter
  borders, and log lines where the file name stands out from the numbers.
- **File cache:** each folder path is stored once. A cache of 3.6 million files went from 632 MB to
  221 MB, and checking 40,000 unchanged files takes half the time and memory. The existing cache is
  converted once, at the first run (17 s for that one). Older versions do not read the new layout.
- The screen is drawn at most 30 times per second, each frame in one write, and a drive's
  events are grouped: a folder with many small files no longer redraws the screen for each one.
- The log shows a folder's header once instead of once per file.

### Fixed

- The message after saving a report and the mouse `on`/`off` state were not translated.

## [0.3.2] - 2026-12-20

### Fixed

- File cache: a file whose path is longer than 259 characters made `compact.exe` print
  `Out of memory.` and stop, so the rest of that batch was not compressed and the folder failed.
  Such files are now left out of the file lists, with a warning in the drive's log
  (`compact /S` skipped them silently before 0.3.0).
- A failed folder showed `compact.exe returned code Some(1)`; it now shows `code 1`.
- A drive's log box showed only the drive's algorithm, so a folder compressed with `LZX` by a
  `[[folders]]` rule looked like `XPRESS4K` on `C:`. The title now adds the folder's algorithm
  when it differs (`C: XPRESS4K [RUN] · Games · LZX`).

## [0.3.1] - 2026-12-20

### Fixed

- File cache: when a folder's algorithm changed (a new `[[folders]]` rule, for example), files
  already compressed with the old algorithm were sent to `compact.exe` without `/F`, so it
  skipped them and the cache recorded the new algorithm anyway. They now go with `/F` and are
  recompressed. Files recorded wrongly by 0.3.0 need one `--force` run (`--rescan`
  does not help: it also runs without `/F`).
- The dry run no longer says the file cache is on for `--force` and `--uncompact-excluded`,
  which run `compact /S` on whole folders.

### Changed

- The default configuration no longer has `[[folders]]` rules: the three folders it listed
  were specific to one machine and now use the `C:` algorithm (`XPRESS4K`). An existing
  `compact-runner.toml` is not changed; add the rules back there to keep `LZX` for them.

## [0.3.0] - 2026-12-19

### Added

- File cache: `compact-runner.cache.sqlite` next to the `.exe` records what `compact.exe` did
  with each file. The next run sends it only new or changed files, so files that do not
  compress (audio, video, pictures, encrypted caches) are no longer read and retried every
  run. On a 1 GB sample of audio, pictures, video and an encrypted cache (218 files), a run with nothing
  new went from 4.33 s to 0.04 s. `file_cache = false` turns it off; `--rescan` ignores it for
  one run. The report counts the unchanged files (`Cache:` line, `files_unchanged` in JSON).
  ADR 0007.
- `GLOSSARY.md`: the domain terms used in the code and the docs (drive plan, folder task,
  worker, log box, measured change...), linked from the READMEs and `CONTRIBUTING.md`.
- The configuration and controls guide is also in Portuguese
  ([docs/pt-BR/configuration.md](docs/pt-BR/configuration.md)), linked from `README.pt-BR.md`.

### Changed

- An unavailable drive (`OFF`) no longer gets a log box in the grid, during or after the run;
  the status panel and the report still list it. The boxes of the available drives get the
  space.

### Fixed

- The Portuguese interface translates the right side of a drive box title: `PAUSED ▾ N new`,
  `PAUSED` and `FOLLOW` read `PAUSADO ▾ N novas`, `PAUSADO` and `SEGUINDO`.
- The configuration guide now lists every key the program accepts: `h` / `l` to change the
  focused drive, `Home` / `g` to jump to the top of a log, `Enter` to quit after the run, and the
  start menu's navigation, theme and folder-field keys.

## [0.2.0] - 2026-12-11

### Added

- English (default) or Brazilian Portuguese interface: `language` key in `compact-runner.toml`
  (`"auto"`, `"en-US"`, `"pt-BR"`) and the `--language` option. `auto` follows the Windows display
  language (Portuguese → pt-BR, anything else → English). Covers the menu, the TUI, `--no-tui`
  output, the dry run, the text report and error messages.
- Tests that fail when a marked text has no pt-BR translation, when a translation is no longer
  used, or when the `{0}` placeholders differ between the languages.
- `docs/images/*.pt-BR.png` screenshots for `README.pt-BR.md`.
- Versioned `.githooks/pre-commit` (enable with `git config core.hooksPath .githooks`): rejects
  staged text files with control characters, the same check CI runs.
- Test coverage summary in CI (`cargo llvm-cov`, written to the job summary; no fixed target).
- `main` accepts changes only through a pull request with green CI (repository ruleset); the
  release steps in `docs/development.md` say so.
- Architecture decision records in `docs/adr/` for the main choices already made (one worker per
  drive, Job Object, System32 path, strict configuration, `jiff`, translation keys).
- Dependency cooldown: `cargo update` and `cargo add` skip versions published less than 7 days
  ago (`global-min-publish-age` in `.cargo/config.toml`).
- `CONTRIBUTING.md`: setup, checks before a commit, rules for a change, commits and pull
  requests.
- Property tests (`proptest`) for path keys and folder rules, localized numbers, versions, text
  sanitizing, placeholders and the menu input window.

### Changed

- Comments of the default `compact-runner.toml` and the command line help (`--help`) in English.
- A configuration with `language` cannot be read by versions up to 0.1.5 (unknown key).
- Code comments, workflows, scripts, `clippy.toml` and `SECURITY.md` in English, as well as the
  release notes written by `scripts/package.ps1` (install and verify).
- Changelog in English (`CHANGELOG.md`) with a Portuguese version (`CHANGELOG.pt-BR.md`, also in
  the ZIP); release notes come from the English version and link to the Portuguese one.

### Fixed

- The missing administrator rights message follows the chosen language (it was always Portuguese).
- A space at the end of a folder name in a configured path (`C:\Apps \Foo`) no longer stops
  the rule or exclusion from matching the real folder; Windows drops those spaces. Found by the
  new property tests.

## [0.1.5] - 2026-12-10

### Added

- `scripts/regression.ps1`: regression check against a published version (dry run with the
  configuration, `--init-config` and a real LZX compression with a JSON report, compared side by
  side).
- Warning in the TUI and in `--no-tui` mode when a running `compact.exe` fails to join the Job
  Object (it would outlive an abrupt exit of compact-runner).
- README in English (`README.md`) with a Portuguese version (`README.pt-BR.md`), TUI screenshots
  and documentation in `docs/` (configuration, architecture and development).
- `scripts/screenshots.ps1`: generates `docs/images/run.png` and `menu.png` from the fixed data of
  the interface tests (headless browser at 2x DPI).

### Changed

- Architecture rules became checks: `#![deny(unsafe_code)]` with exceptions only in `platform`
  and in the new `winhttp` module (auto-updater transport), and `clippy.toml` with
  `disallowed-methods` for child processes, the terminal, the panic hook, `process::exit`,
  `thread::sleep` and `LoadLibrary*`.
- `cargo audit` also fails on warnings (`.cargo/audit.toml`), audits `fuzz/Cargo.lock` and runs
  daily in CI, besides every push.
- `scripts/package.ps1` requires PowerShell 7 (`#Requires`), and the fuzz toolchain includes
  `rustfmt`.
- The release ZIP also includes `README.pt-BR.md`.
- `siphasher` 1.0.4 → 1.0.5 (patch).
- SHA-256 hex in a single `sha256_hex`, tested against known vectors (FIPS 180-2).
- The runner cancellation test is event-driven, with no `sleep`.

### Removed

- Unused clone (`shown`) in the `[[folders]]` planner.

### Security

- `compact.exe` is started by its absolute path in the system directory (`GetSystemDirectoryW`).
  With a bare name, Windows searched the folder of `compact-runner.exe` first, and a
  `compact.exe` placed next to it would run as administrator.

## [0.1.4] - 2026-12-10

### Changed

- `chrono` (unmaintained, RUSTSEC-2026-0543) replaced by `jiff` 1.x. The exported JSON report
  keeps RFC 3339 dates with an offset (e.g. `2026-11-28T10:00:00-03:00`), without the time zone
  annotation.
- Dependencies updated to their latest versions: `windows` 0.101, `toml` 1.x, `sha2` 0.11,
  `serde_json` 1.0.157 and other compatible updates.
- Rust toolchain 1.100.1 and fuzz nightly `nightly-2026-12-10`.
- CI: `cargo-audit` 0.23.0, `taiki-e/install-action` 2.90.18 and the publish job on
  `ubuntu-26.04`.

### Security

- `serde_json` 1.0.157 fixes RUSTSEC-2026-0649, RUSTSEC-2026-0650 (stack overflow when reading
  untrusted JSON, such as the releases API response used by the auto-updater) and
  RUSTSEC-2026-0659.
- `cargo audit` with no allowed warning.

## [0.1.3] - 2026-12-03

### Added

- Larger unit test suite (from 71 to 86 tests), covering the CLI launch matrix, `CompactOs`,
  reparse points, inaccessible folders, configurations with only `[[folders]]`,
  `--uncompact-excluded`, the `runner` stream engine (cancellation, `/I`, batching and stderr),
  redirects/headers and the atomic swap/rollback in the auto-updater.

### Changed

- A single terminal session (`TerminalSession`) with the theme passed explicitly to the screens,
  avoiding flicker between the start menu and the run.
- Start menu reorganized into `tui/menu/{mod,state,render}.rs` with encapsulated state
  (`PathInput` with an existence cache) and fully pure rendering (no `is_dir()` per frame).
- Planner unified in `discovery::plan_run` with an internal read *seam* (`FsView`/`MemFs`)
  shared by the unit tests and the `path_rules` fuzz target.
- `ActiveRun` coordinator shared by the TUI and `--no-tui` modes, and a stream engine separate
  from the `compact.exe` spawn in `runner`.
- Win32 adapters consolidated in `platform.rs` (replacing `elevation.rs` and `disk_info.rs`),
  `printable` moved to `report.rs`, mode parsing/resolution concentrated in `cli.rs`, and a
  single `update_repo` validator.

### Fixed

- The theme chosen with `t` in the start menu is now kept when the compression starts in the TUI.
- Configurations with only `[[folders]]` (or with `[[folders]]` rules on drives outside
  `[[drives]]`) now build plans correctly instead of failing with an empty plan.
- `--uncompact-excluded` uses the same `excludes` normalization as the planner, ignoring paths on
  other drives.
- `--no-tui` mode now responds to `CTRL_BREAK_EVENT` and `CTRL_CLOSE_EVENT` by cancelling the child
  `compact.exe` processes.
- Cancelled runs report the directories already visited (`live_dirs_visited`) instead of `0`.

## [0.1.2] - 2026-11-28

### Added

- Fuzzing with `cargo-fuzz` (libFuzzer + AddressSanitizer) on seven targets: `compact.exe`
  output, localized numbers, the releases API JSON, the auto-updater ZIP, `compact-runner.toml`,
  `[[folders]]` rules and exclusions, and TUI text sanitizing. Script `scripts/fuzz.ps1`, weekly
  `fuzz.yml` workflow and seeds in `fuzz/seeds/` also checked by `cargo test`.
- Warnings in the dry run, in text mode and in the drive log for `[[folders]]` rules that were not
  applied (missing folder, excluded, inside a junction or inaccessible).
- Configuration validation: absolute path with a drive letter and no duplicates in
  `[[folders]]`, and `update_repo` in the `owner/repository` format.
- `dependabot.yml` for the actions, and a `release` environment (only `v*` tags) on the job that
  publishes the release.
- Tests for the final report (text and JSON), for building plans from the command line and for
  the menu.

### Changed

- Default `compact-runner.toml`: three folders on `C:` compressed with LZX through `[[folders]]`
  rules (they left the `C:` exclusions); the rest of `C:` stays on XPRESS4K.
- `[[folders]]` rules also apply to subfolders, and the most specific one wins (only the exact
  path used to match, and option `[2]` used the drive's algorithm on a subfolder of an LZX folder).
- A rule inside another folder of the plan splits the parent folder: its own files become a task
  without `/S` and each subfolder is planned separately. The rule used to go to the end of the
  queue and have no effect, because the parent folder had already compressed everything with its
  own algorithm.
- Unknown keys in `compact-runner.toml` are rejected with an error. A typo such as `exludes` used
  to be ignored and leave the exclusions empty, putting `C:\Windows` in the queue.
- An integrity or install failure during an update shows in the menu header as "update failed"
  instead of "offline / no release".

### Fixed

- A compression ratio line with a huge number no longer becomes an infinite ratio (`inf`) in the
  report.
- Executable extraction in the auto-updater caps the reserved and read memory at 64 MiB instead of
  trusting the size declared in the ZIP header (fuzzing found a 4 GB allocation).
- The free space change in the report is computed without overflow in the `u64 -> i64` cast.
- Panics in the fuzz targets now save the input to `fuzz/artifacts/` on Windows.

## [0.1.1] - 2026-11-28

### Changed

- A drive's log box leaves the TUI grid as soon as its compression ends (finished or cancelled),
  and the drives still running take the freed space. Focus moves to the next active box, and the
  status panel still lists every drive. At the end of the run every box comes back so the logs
  can be read (`r` key).

## [0.1.0] - 2026-11-28

### Added

- Parallel `compact.exe` runs folder by folder as Administrator, with 1 active worker per drive
  (`C:`, `D:`, `E:`, `F:`) and safe shutdown of child processes through a Windows Job Object.
- Portable `compact-runner.toml` configuration loaded or generated automatically in the
  executable's folder, with per-drive rules, per-folder rules (`[[folders]]`), first-level
  exclusions and nested exclusions (automatic expansion around excluded Windows folders in
  `Program Files`, `Program Files (x86)` and `ProgramData`).
- Interactive start menu in the TUI:
  - `[1]` compress every configured folder (default with `Enter`);
  - `[2]` compress one folder, with path paste support (`Ctrl+V`, `Win+V`, `Shift+Ins`, right
    click), automatic detection of the drive's algorithm and horizontal scrolling of the field;
  - `[3]` uncompress (`compact /U /S /A /I /EXE`) every excluded folder following the
    configuration (`--uncompact-excluded`);
  - `[4]` quit.
- TUI with 1 live log box per running drive, the run status panel below, a background count of
  remaining subfolders (`visited/total · N left`), 5 color themes (`t` key, `NO_COLOR` support),
  zoom (`z`), mouse (`m`), help (`?`) and a final report exportable as text or JSON.
- Automatic update through GitHub Releases using WinHTTP (native Windows TLS), mandatory SHA-256
  and PE header (`MZ`) checks, and an atomic swap that keeps `compact-runner.toml`.
- Helper script `scripts/uncompact-excluded.ps1` for uncompressing in line with
  `compact-runner.toml` (with `-DryRun` support).
- Elevated process hardening: UAC `requireAdministrator` manifest, `/DEPENDENTLOADFLAG:0x800`,
  `SetDefaultDllDirectories(SYSTEM32)`, static CRT (`+crt-static`) and a deterministic build that
  does not leak local paths.
