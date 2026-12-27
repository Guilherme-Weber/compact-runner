# Architecture

`compact-runner` is a single Rust binary (`src/main.rs` calls `compact_runner::run()`). The library is split so that planning, parsing, and rendering are pure and testable, and every Windows API call goes through two small adapter modules. The reasons behind the main choices (one worker per drive, the Job Object, the System32 path, the strict configuration) are in the [architecture decision records](adr/README.md).

## Modules

| Module | Role |
| --- | --- |
| `cli` | Command-line options (`clap`) |
| `i18n` | Interface language: English text marked with `tr`/`trf!` is the key into the pt-BR table; set once at start from `--language` or `language` |
| `config` | `compact-runner.toml` schema, defaults, and validation (`deny_unknown_fields`) |
| `discovery` | Builds one `DrivePlan` per drive: first-level folders, nested exclusions, `[[folders]]` splits, junctions, warnings. File system access goes through a trait, so planning is tested without touching disks |
| `runner` | One async worker per drive (`DriveWorker`, which owns the event channel, cancellation, Job Object and cache of its drive); spawns `compact.exe`, counts subfolders for the progress bar, streams `RunnerEvent`s, builds the `FinalReport` |
| `cache` | File cache (ADR 0007, ADR 0008): SQLite next to the `.exe`, the folder walk, which files are unchanged, command-line batches, and what `compact.exe` did with each file |
| `plain` | Line output without the TUI (`--no-tui`) and the dry run: pure text, then one place that prints |
| `parser` | Parses `compact.exe` output lines, including localized numbers (`1.048.576`, `2,0 to 1`); adds up the batches of one folder |
| `report` | Report types, text and JSON export, byte and duration formatting |
| `update` | Auto-updater policy: release JSON, URL and size limits, SHA-256, ZIP extraction, atomic swap |
| `winhttp` | HTTPS transport for the updater (WinHTTP, one GET per call) |
| `terminal` | Portable Windows Terminal (ADR 0009): pinned version and files, locked-down settings, relaunch from the classic console, swap after an update |
| `platform` | Win32 adapters: Job Object, free space, DLL search order, elevation check, console and terminal window |
| `tui::session` | The one terminal session: raw mode, panic hook, event reader, theme |
| `tui::widgets` | Panels, gradient meter, spinner and shortcut line shared by both screens |
| `tui::menu` | Start menu: `state` (pure transitions), `render` (pure drawing), `mod` (thin async loop) |
| `tui::state`, `tui::ui` | Run screen: `state` (runner events, keys and mouse; asks the loop for a `UiEffect`) and `ui` (drawing) |
| `fuzz_api` | Fuzz entry points, compiled only for tests and `cargo fuzz` |

## Run flow

1. `run()` parses the CLI, sets the interface language, loads or creates the configuration, and checks elevation.
2. Unless `--no-update` or `auto_update = false`, the update check starts on a background thread with a 5 s timeout. A network failure never blocks the program.
3. When the start menu is about to open in the classic console, the program starts itself again in `terminal\WindowsTerminal.exe` and ends. The start menu (or `--run-all`, `--uncompact-excluded`, `--dry-run`) picks the mode, and `discovery::plan_run` builds the plans.
4. `runner` starts one worker per drive. Each worker runs its folders in order, one `compact.exe` at a time, so drives run in parallel and a single disk never has two compressions competing for it.
5. For every folder, a background count of subfolders feeds the `96/412 · 316 left` progress, while `compact.exe` output is parsed line by line. Lines are flushed to the UI in bounded batches, at most one every 60 ms per drive, and the run screen draws at most every 33 ms, each frame in one synchronized write.
   With the file cache (`file_cache = true`, the default) a compress task without `/F` first walks the folder, asks the cache which files are unchanged (a file still compressed with another algorithm goes in separate batches with `/F`, since `compact.exe` skips a compressed file without it), and runs `compact.exe` on the rest as explicit paths, in batches that fit one command line. The progress then counts files sent. After each batch the runner records each file. A file `compact.exe` did not print counts as already compressed, but only when the call ended with exit 0, was not cancelled, and every error names a file of the batch; the files with a failed name are not recorded and go again next run. `/U`, `/F` and `/CompactOS` still run one `compact /S` and then drop the folder from the cache. If the walk or the cache fails, the folder goes to `compact /S` whole.
6. Free space is read before and after each drive (`GetDiskFreeSpaceExW`). The final report shows both the savings reported by `compact.exe` and the measured change in free space.

## Child processes and cancellation

All `compact.exe` children are assigned to one Job Object created with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`. If `compact-runner` exits for any reason, including a crash or closing the console window, Windows terminates the children when the job handle closes. Cancelling from the TUI also kills each running child directly.

If a child cannot be assigned to the job while it is still running, the runner emits `RunnerEvent::Warning`. The TUI shows it in the drive's log and `--no-tui` prints it as `AVISO`.

## Security model

The binary runs elevated (`requireAdministrator` manifest), so it is hardened against code planted next to it or in the working directory:

- `SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32)` at start, and `/DEPENDENTLOADFLAG:0x800` at link time, restrict DLL loading to `System32`.
- The portable terminal opens only after its locked-down `settings.json` is written: no tabs, shells, settings, command palette or links in an elevated window.
- Static CRT (`+crt-static`): no `vcruntime` DLL to hijack.
- `compact.exe` is started by its absolute path from `GetSystemDirectoryW`. A bare program name would make Windows search the folder of `compact-runner.exe` before `System32`, so a `compact.exe` planted next to the binary would run elevated.
- Release builds use `--remap-path-prefix`, so local paths do not end up in the binary.
- `#![deny(unsafe_code)]` for the crate. Only `platform` and `winhttp` are allowed `unsafe`, each with an `#[expect(unsafe_code)]` and a reason.
- `clippy.toml` `disallowed-methods` lists process spawning, terminal init and restore, panic hooks, `process::exit`, `thread::sleep`, and `LoadLibrary*`. The single authorized call site of each carries an `#[expect(clippy::disallowed_methods)]` with its reason, so a second one fails CI.

## Auto-updater

1. `GET https://api.github.com/repos/<update_repo>/releases/latest` (JSON capped at 512 KiB).
2. Picks the `*-win64.zip` asset and requires the `sha256:` digest that GitHub publishes for it.
3. Downloads the ZIP over HTTPS only (64 MiB cap; up to 5 redirects, each validated by `update` as HTTPS), checks the SHA-256, and extracts only `compact-runner.exe` and the files under `terminal/` (64 MiB cap for each against ZIP bombs; paths that could leave the folder are ignored; a repeated or a 33rd terminal file refuses the package). The file must start with the PE `MZ` header.
4. Swaps atomically: `compact-runner.exe` → `.old`, `.new` → `compact-runner.exe`, with rollback on error. The `.old` file is removed on the next start. `compact-runner.toml` is never touched.
5. Writes a changed terminal to `terminal.new\`; the next start swaps the folders. The new version checks that copy against its own file list and drops it if a file is missing or unknown.

The release workflow also publishes a `.sha256` file and a GitHub build provenance attestation for manual verification (see the README).
