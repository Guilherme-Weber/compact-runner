# Glossary

Domain terms used in the code, the configuration guide and the architecture notes. Names in
`code` are the Rust identifiers.

## Configuration

- **Drive policy** (`DriveConfig`): one `[[drives]]` entry in `compact-runner.toml`: the drive
  letter, its algorithm and its `excludes`.
- **Algorithm** (`Algorithm`): the WOF compression `compact.exe` applies with `/EXE:`:
  `XPRESS4K`, `XPRESS8K`, `XPRESS16K` or `LZX`.
- **Exclusion** (`excludes`, `global_excludes`): a folder the run never compresses, nested ones
  included. Menu option `[3]` uncompresses the exclusions. An exclusion beats a folder rule.
- **Folder rule** (`FolderRule`, `[[folders]]`): a different algorithm for one folder and its
  subfolders. The most specific rule wins, and a nested rule splits its parent folder.
- **Configuration** (`AppConfig`): the whole `compact-runner.toml`, next to the `.exe`.
  Unknown keys are an error (`deny_unknown_fields`).

## Planning

- **Plan** (`plan_run`, `plan_run_with_fs`): the pure step that turns the configuration and
  the file system into one drive plan per drive. It reads the disk only through `FsView`
  (`MemFs` in tests and fuzz).
- **Drive plan** (`DrivePlan`): what the run does on one drive: its mode, whether the drive is
  available, the folder tasks, and the folders skipped (excluded, reparse point, inaccessible)
  with the warnings.
- **Run mode** (`RunMode`): `Compress(algorithm)` or `Uncompress` (shown as `UNCOMPACT`) for a
  whole drive.
- **Folder task** (`FolderTask`): one `compact.exe` call in one folder. `recursive = false`
  compresses only the files directly in the folder (no `/S`), used around a nested folder rule.
- **Compact mode** (`CompactMode`): the `compact.exe` arguments of a task: `StandardExe`
  (`/C /S /A /I /EXE:<algorithm>`), `CompactOs` (`/CompactOS:always`) or `UncompressExe`
  (`/U /S /A /I /EXE`).
- **Unavailable drive**: a configured drive that does not exist or is not mounted. It is planned
  with no tasks, shown as `OFF` in the status panel, and gets no log box.
- **Dry run** (`--dry-run`): prints the plan and the commands, and compresses nothing.

## Running

- **Worker** (`DriveWorker`): the async task that runs one drive's folder tasks in order. One worker per drive, one `compact.exe` per drive at a time; drives
  run in parallel (ADR 0001).
- **Active run** (`ActiveRun`): the running workers, their cancellation token and the event
  stream.
- **Runner event** (`RunnerEvent`): what the workers send the interface: `DriveStarted`,
  `FolderStarted`, `FolderDirCount`, `FolderProgress`, `Warning`, `FolderFinished`,
  `DriveFinished`.
- **Subfolder count** (`count_subdirectories_incremental`): a background count of a folder's
  subfolders, started alongside `compact.exe`. Progress shows `visited/total · N left`.
- **Batch** (`MAX_BATCH_LINES`): output lines reach the interface in bounded batches per tick (64
  for stdout, 32 for stderr), so a folder with millions of files cannot flood the channel.
- **Job Object** (`ChildJobObject`): holds every `compact.exe` child with kill-on-close, so
  closing compact-runner ends them (ADR 0002).
- **System program path** (`system_program_path`): `compact.exe` is started by its System32 path,
  never by bare name (ADR 0003).

## File cache

- **File cache** (`FileCache`, `compact-runner.cache.sqlite`): per file, the size, last-write
  time, algorithm and outcome `compact.exe` left it with (ADR 0007).
- **Unchanged file** (`file_action` → `Action::Skip`): a file whose size, last-write time and
  algorithm match its cache entry. It is not sent to `compact.exe` again (`files_unchanged` in
  the report).
- **Recompress** (`Action::Recompress`): an unchanged file the cache says is compressed with
  another algorithm. It goes in its own batches with `/F`, because `compact.exe` skips a
  compressed file without it.
- **Outcome** (`Outcome`): `Compressed`, `Incompressible` (tried, did not shrink) or
  `AlreadyCompressed` (`compact.exe` printed nothing for it in a clean batch).
- **File-list batch** (`split_batches`): explicit paths for one `compact.exe` call, without
  `/S`, kept under `COMMAND_LINE_BUDGET` (30,000 UTF-16 units). One folder can take several.
- **Cache layout**: layout 2 stores each folder path once (`dirs`) and its files by name
  (`files`); a layout 1 file is converted when opened (ADR 0008).
- **Rescan** (`--rescan`): one run that ignores the cache and rewrites it.

## Reporting

- **Report** (`FinalReport`, `DriveReport`, `FolderReport`): the result of a run, per drive and
  per folder, exported as text or JSON.
- **Reported savings**: the bytes `compact.exe` says it saved, parsed from its localized output
  (`parser`).
- **Measured change**: the drive's free space after the run minus before it
  (`volume_free_delta_bytes`). It can differ from the reported savings, because other programs
  also write to the drive.
- **Printable text** (`printable`): text with control and escape characters removed before it
  reaches the terminal or a report.

## Interface

- **Start menu**: the screen shown without arguments: `[1]` all configured folders, `[2]` one
  folder, `[3]` uncompress the exclusions, `[4]` quit, `[5]` create a
  Start Menu shortcut.
- **Log box**: one drive's live `compact.exe` output in the run screen grid. A drive's box leaves
  the grid when the drive finishes, and an unavailable drive never gets one
  (`AppState::visible_drive_indices`). When the run ends, every available drive's box comes back.
- **Status panel**: the run screen panel that lists every drive, `OFF` ones included, with its
  progress and the space saved.
- **Terminal session** (`TerminalSession`): the only owner of the terminal: it opens the
  alternate screen, installs the panic hook and restores the terminal on exit.
- **Portable terminal** (`terminal`, `terminal\`): the locked-down Windows Terminal shipped with
  the program; the start menu moves there from the classic console (ADR 0009).
- **Translation key** (`tr`, `trf!`): the English text is the key into the pt-BR table (ADR
  0006).

## Updating

- **Update check**: at start, the program reads the latest GitHub release (5 s timeout). A
  network failure never blocks the run. `--no-update` or `auto_update = false` turn it off.
- **Swap**: the updater installs a new version by renaming `exe → .old` and `.new → exe`, with
  rollback. The `.old` file is removed at the next start. A new
  portable terminal waits in `terminal.new\` for that start.
