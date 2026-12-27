# Configuration

**English** · [Português (Brasil)](pt-BR/configuration.md)

`compact-runner` reads `compact-runner.toml` from the folder of `compact-runner.exe` (or the file given with `--config`). If the file does not exist, it is created with the defaults described below; `--init-config` writes it again and exits.

## Validation

The file is checked before anything runs:

- Unknown keys stop the program with an error. A typo such as `exludes` cannot silently empty an exclusion list and send `C:\Windows` to the queue.
- `[[folders]]` paths must be absolute with a drive letter, and the same path cannot appear twice.
- `update_repo` must have the form `owner/repository`.

## Top-level keys

| Key | Default | Meaning |
| --- | --- | --- |
| `language` | `"auto"` | Interface language: `auto` follows the Windows display language (Portuguese gives `pt-BR`, anything else `en-US`); `"en-US"` or `"pt-BR"` fixes it. `--language` overrides it for one run |
| `auto_update` | `true` | Check the latest GitHub Release on start (background thread, 5 s timeout) |
| `update_repo` | `"Guilherme-Weber/compact-runner"` | Repository used by the auto-updater |
| `default_single_folder_algorithm` | `"LZX"` | Algorithm for a folder chosen in the menu when its drive has no `[[drives]]` entry |
| `global_excludes` | `$Recycle.Bin`, `System Volume Information`, `Recovery`, `Config.Msi`, `MSOCache` | Folders skipped on every drive (case-insensitive) |
| `skip_reparse_points` | `true` | Skip symlinks and NTFS junctions (for example `C:\Documents and Settings`) |
| `file_cache` | `true` | Remember which files `compact.exe` already handled and send it only new or changed files ([File cache](#file-cache)) |
| `use_compact_os_for_windows` | `false` | Use `compact /CompactOS:always` for `C:\Windows` (same as `--compact-os`) |

Algorithms: `XPRESS4K`, `XPRESS8K`, `XPRESS16K`, `LZX`. XPRESS4K is the fastest to read back; LZX saves the most space and suits folders that are read more than written (games, installed programs, archives).

## `[[drives]]`

One entry per drive to compress.

```toml
[[drives]]
letter = "D"
algorithm = "LZX"
excludes = ["WindowsApps", "Program Files\\ModifiableWindowsApps"]
```

| Key | Meaning |
| --- | --- |
| `letter` | Drive letter (`"C"` or `"C:"`) |
| `algorithm` | Algorithm for every folder of the drive not covered by a `[[folders]]` rule |
| `excludes` | Folders to skip, relative to the drive root |

Each first-level folder of the drive becomes one task: `compact /C /S /A /I /EXE:<algorithm>` run inside that folder.

### Exclusions

An exclusion can be a first-level name (`"Windows"`) or a nested path relative to the drive (`"Program Files\\Windows Defender"`). When a folder contains excluded subfolders, `compact-runner` expands it: the loose files of the folder become a task without `/S`, and each subfolder that is not excluded becomes its own task. This is how the default configuration compresses third-party programs in `C:\Program Files` while leaving the Windows components there untouched.

Exclusions always win over `[[folders]]` rules.

## `[[folders]]`

A rule sets the algorithm of one folder and all its subfolders. The most specific rule wins when rules are nested.

```toml
[[folders]]
path = "C:\\Games"
algorithm = "LZX"
```

A rule inside a folder that is already in the plan splits that parent folder, the same way an exclusion does, so the inner rule is neither overwritten nor ignored. A rule can also point to a drive without a `[[drives]]` entry; then only that folder is compressed on that drive.

Rules for folders that do not exist, are excluded, or sit inside a junction produce a warning in the dry run and in the drive's log.

## Default configuration

| Drive or folder | Algorithm | Skipped |
| --- | --- | --- |
| `C:` | XPRESS4K | `Windows`, `PerfLogs`, `OneDriveTemp`, `TEMP`, and the Windows subfolders of `Program Files`, `Program Files (x86)`, and `ProgramData` |
| `D:` | LZX | `WindowsApps`, `Program Files\ModifiableWindowsApps` |
| `E:`, `F:` | LZX | |

There are no `[[folders]]` rules by default. Drives that do not exist on the machine are reported as unavailable and skipped. Run `compact-runner.exe --dry-run` to see the exact plan and commands for your machine.

## File cache

Without `/F`, `compact.exe` skips files that are already compressed. A file that does not compress (audio, video, pictures, archives, encrypted caches) stays uncompressed, though, so every run reads it and tries again.

`compact-runner.cache.sqlite`, next to the `.exe`, records each file `compact.exe` handled: its size, last-write time, algorithm and result. On the next run:

- A file with the same size, time and algorithm is not sent again. WOF compression does not change the last-write time.
- Only new or changed files go to `compact.exe`, as explicit paths in batches. Each drive still runs one `compact.exe` at a time.
- A file whose full path is longer than 259 characters is left out, with a warning in the drive's log: `compact.exe` cannot take such a path (it answers `Out of memory.` and stops). Without the cache, `compact /S` skips it silently.
- A file compressed with another algorithm (its folder's rule changed) is sent with `/F`. Without `/F`, `compact.exe` skips a file that is already compressed, whatever the algorithm.
- Deleted files leave the cache.

A cache written by 0.3.2 or older is converted to a smaller layout at the first run. Those versions do not read the new layout: they warn and run without the cache.

The drive's log shows how many files were skipped. The final report adds a `Cache:` line, and the JSON report has `files_unchanged`.

| To | Do |
| --- | --- |
| Send every file again once (the cache is rewritten) | `--rescan` |
| Turn the cache off | `file_cache = false` |
| Start over | Delete `compact-runner.cache.sqlite` |

`--force` (`/F`) and option `[3]` (`/U`) still run `compact /S` on the whole folder, then drop that folder from the cache. The cache cannot see a file whose compression another tool changed without writing to it: use `--rescan` after that. With the cache on, subfolders that are junctions follow `skip_reparse_points` as well; `compact /S` used to enter them. The decision record is [ADR 0007](adr/0007-file-cache.md).

## Undoing compression of excluded folders

`compact-runner.exe --uncompact-excluded` (menu option 3) runs `compact /U /S /A /I /EXE` in every folder listed in `excludes`, one process per drive, with the same log boxes as a normal run. It brings a disk back in line with the configuration after a folder was compressed by mistake or by another tool. `scripts/uncompact-excluded.ps1` does the same from PowerShell (`-DryRun` to preview). An item with a `.` or `..` component is skipped, because Windows would open the drive root or another folder through it.

## Start menu

Opened with a double click, the program shows the menu in the Windows Terminal that comes in `terminal\`. Delete that folder to stay in the classic console. The window has no tabs, shells or settings, because it runs as administrator; its `settings\settings.json` is rewritten at every start, so edits to it do not last. Selecting text with the mouse needs `Shift` while the mouse is on (`m`).

| Option | Action |
| --- | --- |
| `[1]` (default, `Enter`) | Compress every drive and folder in the configuration |
| `[2]` | Compress one folder: paste the path (`Ctrl+V`, `Win+V`, right click, `Shift+Ins`; quotes from Explorer's "Copy as path" are removed). The algorithm comes from the folder's drive; `Tab` cycles through the four algorithms |
| `[3]` | Decompress the excluded folders (same as `--uncompact-excluded`) |
| `[4]` | Quit |
| `[5]` | Create a Start Menu shortcut, so that Windows search finds the program. It belongs to the account that accepted the UAC prompt; pick the option again after moving the program, or delete the shortcut to remove it |

`↑` / `↓` (or `k` / `j`) and `Enter` choose an option, or press its number; `t` cycles the themes and `q` / `Esc` quit. In the folder field, `Ctrl+U` clears the path and `Esc` goes back to the menu.

When the update check finds a newer release, the menu asks whether to install it and restart (`y` / `n`; `Esc` or `Enter` also decline).

## TUI keys

The title of a drive's log box shows the drive's algorithm and the running folder; when a `[[folders]]` rule gives that folder another algorithm, the title adds it (`C: XPRESS4K RUN · Games · LZX`). The log box of a drive leaves the screen when that drive finishes, and the remaining drives take the space. A drive that is not available (`OFF`) never gets a box. The status panel keeps every drive, `OFF` ones included. When the run ends, the boxes of all available drives come back (`r`).

| Key | Action |
| --- | --- |
| `1`-`9` / `Tab` / `Shift+Tab` / `←` `→` / `h` `l` | Focus another drive box |
| `↑` / `↓` / `k` / `j` / `PgUp` / `PgDn` | Scroll the focused log (pauses follow and shows `▾ N new`) |
| `Home` / `g` | Jump to the top of the focused log |
| `f` / `G` / `End` | Resume following the end of the log |
| `z` | Zoom the focused box to full screen and back |
| `r` | Switch between the log boxes and the final report |
| `t` | Cycle themes (`default`, `nord`, `gruvbox`, `dracula`, `light`, `mono`); `NO_COLOR` forces `mono` |
| `m` | Toggle mouse capture (click focuses, wheel scrolls; turn off to select text) |
| `s` (after the run) | Save the report to `compact-report-YYYYMMDD-HHMMSS.txt` |
| `?` | Help popup |
| `Esc` | Close help, leave zoom, leave the report, or quit after the run |
| `Enter` (after the run) | Quit |
| `q` / `Ctrl+C` | Cancel: every child `compact.exe` is stopped through the Job Object (press twice to force exit) |

## Reports

At the end of a run the final report lists, per drive and per folder, the files processed, the space saved by `compact.exe`, the change in free space measured on the volume, errors, and duration. Errors are grouped by reason (the message of `compact.exe`, usually a file another program has open for writing) with the first files of each. `--export <file>` writes it as JSON when the extension is `.json` and as text otherwise. JSON timestamps are RFC 3339 with the local offset (`2026-12-10T14:03:11-03:00`).
