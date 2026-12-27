<div align="center">
  <h1>compact-runner</h1>
  <p><strong>Parallel, per-drive NTFS compression for Windows: runs <code>compact.exe</code> folder by folder with a live TUI and a space-savings report.</strong></p>

  <p>
    <a href="https://github.com/Guilherme-Weber/compact-runner/releases/latest"><img src="https://img.shields.io/github/v/release/Guilherme-Weber/compact-runner?style=flat-square" alt="Latest release" /></a>
    <a href="https://github.com/Guilherme-Weber/compact-runner/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/Guilherme-Weber/compact-runner/ci.yml?branch=main&style=flat-square&label=CI" alt="CI status" /></a>
    <a href="LICENSE"><img src="https://img.shields.io/github/license/Guilherme-Weber/compact-runner?style=flat-square" alt="MIT license" /></a>
    <img src="https://img.shields.io/badge/platform-Windows%2010%2F11%20x64-0078D4?style=flat-square" alt="Windows 10/11 x64" />
    <img src="https://img.shields.io/badge/rust-1.100%2B-orange?style=flat-square" alt="Rust 1.100+" />
  </p>

  <p>
    <strong>English</strong> · <a href="README.pt-BR.md">Português (Brasil)</a>
  </p>
</div>

<p align="center">
  <img src="docs/images/run.png" alt="compact-runner run screen: one live log box per drive (C: XPRESS4K, D:, E:, F: LZX) and the run status panel with per-drive progress and space saved" width="100%" />
</p>

`compact-runner` compresses whole drives with the Windows built-in `compact.exe` (WOF: XPRESS4K, XPRESS8K, XPRESS16K, LZX) without touching the folders Windows needs uncompressed. It keeps one `compact.exe` running per drive in parallel, shows a live log box per drive, and ends with a report of the space saved, exportable as text or JSON. The interface is in English or Brazilian Portuguese (it follows the Windows display language; `language` in the configuration or `--language` picks one).

<details>
<summary><strong>Start menu screenshot</strong></summary>

<p>The start menu shows the loaded configuration and the update check, then offers: compress everything, compress one folder (paste a path; <code>Tab</code> switches the algorithm), decompress the excluded folders, create a Start Menu shortcut, or quit.</p>
<p><img src="docs/images/menu.png" alt="compact-runner start menu" width="100%" /></p>

</details>

## Why compact-runner

`compact /C /S` on a drive root also compresses `C:\Windows`, Windows Store packages, and other folders where compression slows the system down or breaks updates. Running it by hand, folder by folder and drive by drive, takes hours and gives no summary.

| Capability | `compact-runner` | `compact.exe` by hand |
| --- | --- | --- |
| Whole drive with nested exclusions (`Program Files\Windows Defender`) | Yes | One command per folder |
| Different algorithm per drive and per folder (`[[folders]]`) | Yes | One command per folder |
| Drives processed in parallel | Yes, one `compact.exe` per drive | One console per drive |
| Skips junctions and symlinks (`skip_reparse_points`) | Yes | Manual |
| Does not resend unchanged files that do not compress (file cache) | Yes | Reads and retries them every run |
| Live progress per drive and final report (text/JSON) | Yes | Raw console output |
| Decompress exactly what the config excludes | Yes (`--uncompact-excluded`) | Manual |
| Scriptable (`--run-all --no-tui --export`) | Yes | Yes |

## Safety and verification

- **Child processes are contained:** every `compact.exe` joins a Windows Job Object with kill-on-close, so cancelling (`q`, `Ctrl+C`, closing the console) or a crash stops them. If a running child cannot join the job, the TUI and `--no-tui` output show a warning.
- **Hardened elevated process:** UAC `requireAdministrator` manifest, `SetDefaultDllDirectories(SYSTEM32)`, `/DEPENDENTLOADFLAG:0x800`, static CRT, `--remap-path-prefix` (no local paths in the binary), and `compact.exe` started by its absolute `System32` path. `unsafe` code is denied by the compiler outside the two Win32 adapter modules.
- **Verified updates:** the auto-updater downloads over HTTPS (WinHTTP, native TLS), checks the SHA-256 digest published by GitHub and the PE header, replaces only `compact-runner.exe` and the files in `terminal\` (never your `compact-runner.toml`), and rolls back on error.
- **Tested:** 163 tests (21 of them property tests with `proptest`), 7 `cargo-fuzz` targets for every parser of external data (fuzzed weekly in CI), daily `cargo audit` that also fails on yanked or unmaintained crates, and a regression script that compares each change with the last release.
- **Size:** a portable `compact-runner.exe` of about 5 MB plus an optional 28 MB `terminal\` folder, no runtime dependencies.

Details in [docs/architecture.md](docs/architecture.md) and [docs/development.md](docs/development.md).

## Installation

1. Download `compact-runner-<version>-win64.zip` from the [latest release](https://github.com/Guilherme-Weber/compact-runner/releases/latest).
2. Extract it to a folder you keep (for example `C:\Tools\compact-runner`). The ZIP contains `compact-runner.exe`, the default `compact-runner.toml`, `terminal\` (a trimmed Windows Terminal, used when you double-click the `.exe`), and the license, the READMEs and changelogs (English and Brazilian Portuguese), and the security policy.
3. Review `compact-runner.toml`, then run `compact-runner.exe`. Windows asks for administrator rights.

> [!NOTE]
> `compact-runner.exe` has no Authenticode certificate, so SmartScreen may show an unknown publisher warning. Verify the download first:

<details>
<summary><strong>Verify SHA-256 hash and GitHub build attestation</strong></summary>

```powershell
# Compare with the .sha256 file attached to the release
(Get-FileHash compact-runner-<version>-win64.zip -Algorithm SHA256).Hash

# Verify GitHub Actions build provenance (requires GitHub CLI)
gh attestation verify compact-runner-<version>-win64.zip -R Guilherme-Weber/compact-runner
```

</details>

## Requirements

- Windows 10 or 11 x64, NTFS volumes.
- Administrator rights (the executable requests them; `--allow-non-admin` exists for tests).
- `compact.exe`, included in Windows.

## Usage

On start, `compact-runner` checks for updates in the background and opens the start menu. Press `Enter` to compress every drive and folder in the configuration.

```powershell
.\compact-runner.exe                          # start menu + TUI
.\compact-runner.exe --dry-run                # list folders and exact commands, change nothing
.\compact-runner.exe --run-all                # skip the menu and compress everything
.\compact-runner.exe --run-all --drives C,D   # only some drives
.\compact-runner.exe --uncompact-excluded     # decompress the folders listed in excludes
.\compact-runner.exe --run-all --no-tui --export report.json   # plain output for Task Scheduler
```

| Option | Effect |
| --- | --- |
| `-c, --config <file>` | Configuration file (default: `compact-runner.toml` next to the `.exe`) |
| `--init-config` | Write the default configuration and exit |
| `-n, --dry-run` | Print the plan and the `compact.exe` commands without running them |
| `-d, --drives C,D` | Run only these configured drives |
| `--run-all` / `--uncompact-excluded` | Skip the menu: compress everything / decompress the excluded folders |
| `--target-dir <dir>` + `--algorithm` | Compress only the first-level subfolders of one directory |
| `-f, --force` | Pass `/F` to recompress already compressed files |
| `--rescan` | Ignore the file cache for this run: every file goes to `compact.exe` again |
| `--compact-os` | Use `compact /CompactOS:always` for `C:\Windows` |
| `--no-tui` / `--no-update` | Plain line output / skip the update check |
| `--export <file>` | Save the final report (`.json` for JSON, any other extension for text) |
| `--language auto\|en-US\|pt-BR` | Interface language for this run (overrides `language` in the configuration) |

TUI keys: `1`-`9`/`Tab` focus a drive, `↑`/`↓` scroll its log, `z` zoom, `r` final report, `t` theme, `m` mouse, `?` help, `q` cancel safely (twice forces exit). The full list is in [docs/configuration.md](docs/configuration.md#tui-keys).

## Configuration

`compact-runner.toml` lives next to the executable and is created with safe defaults on first run. Each `[[drives]]` entry sets the algorithm and the exclusions for a drive; `[[folders]]` rules override the algorithm for one folder and its subfolders. Unknown keys are rejected, so a typo never silently empties an exclusion list.

```toml
language = "auto"   # or "en-US" / "pt-BR"

[[drives]]
letter = "C"
algorithm = "XPRESS4K"
excludes = ["Windows", "Program Files\\WindowsApps"]

[[folders]]
path = "C:\\Games"
algorithm = "LZX"
```

See [docs/configuration.md](docs/configuration.md) for every key, the exclusion rules, and how nested `[[folders]]` rules split a parent folder.

## Documentation

| Document | Contents |
| --- | --- |
| [docs/configuration.md](docs/configuration.md) | `compact-runner.toml` schema, defaults, exclusions, `[[folders]]` rules, start menu, and TUI keys |
| [docs/architecture.md](docs/architecture.md) | Planning, per-drive runners, Job Object, TUI session, auto-updater, and the security model |
| [docs/adr/](docs/adr/README.md) | Architecture decision records: why each major choice was made and when to reopen it |
| [GLOSSARY.md](GLOSSARY.md) | Domain terms used in the code and the docs (drive plan, folder task, worker, log box...) |
| [docs/development.md](docs/development.md) | Build, tests, fuzzing, regression script, architecture lints, screenshots, and release flow |
| [CONTRIBUTING.md](CONTRIBUTING.md) | Setup, checks before a commit, rules for a change, commits and pull requests |
| [SECURITY.md](SECURITY.md) | Supported versions, scope, and private vulnerability reporting |
| [CHANGELOG.md](CHANGELOG.md) | Release history |

## Building from source

The Rust toolchain is pinned in [rust-toolchain.toml](rust-toolchain.toml).

```powershell
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
pwsh -File scripts/package.ps1     # compact-runner.exe + ZIP and .sha256 in dist\
```

Unit tests run in a regular terminal: the `requireAdministrator` manifest applies only to the binary (`[[bin]] test = false`).

## License

`compact-runner` is distributed under the [MIT License](LICENSE).
