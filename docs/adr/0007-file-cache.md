# ADR 0007: A file cache sends `compact.exe` only new or changed files

- **Status:** accepted
- **Date:** 2026-12-19

## Context

Without `/F`, `compact.exe` skips a file that is already compressed. A file it cannot shrink
stays uncompressed, though: audio, video, pictures, archives and encrypted data. The next run
reads that file and tries to compress it again, and so does every later run. On the user's
machine:

- `F:\Spotify\Official App` (Spotify's encrypted cache) has 14,219 files and 43.7 GB. In its
  folder `00`, 49 of 51 files are not compressed.
- `F:\Clone Hero Songs` has 15,066 files and 25.3 GB, mostly `.ogg`, `.png` and `.mp4`.

Most of those files had not changed in weeks, yet every run read them again.

Checked on 2026-12-19:

- WOF compression keeps the last-write time and the file ID.
- `compact.exe` accepts explicit file paths. It prints one `Compressing files in <folder>`
  line per path, then either the file's result line or nothing when it skipped the file as
  already compressed.
- `compact /S` follows directory junctions inside the folder.
- When piped, the output is UTF-8 on this machine.

## Decision

compact-runner keeps a SQLite cache next to the executable, named
`compact-runner.cache.sqlite`. It is portable, like the configuration. Each row records one
file: the normalized path, size, last-write time, the algorithm and what `compact.exe` did with
it. The outcome is one of three: it compressed the file, the file did not shrink, or it skipped
the file as already compressed.

For a `StandardExe` folder task without `/F`:

1. The runner walks the folder, listing hidden and system files too, which matches `/A`.
2. A file is unchanged when its size, time and algorithm match its row. Unchanged files are not
   sent to `compact.exe`.
3. The other files go to `compact.exe` as explicit paths, without `/S`, in batches that fit one
   command line (30,000 UTF-16 units). Every batch still runs on the drive's single worker,
   one `compact.exe` at a time (ADR 0001).
4. After each batch, the runner records each file from what `compact.exe` printed. A file it
   did not print counts as skipped (already compressed), but only after a clean batch: exit
   code 0, no `[ERR]` line, no stderr, not cancelled. Otherwise that file is not recorded, so
   it goes to `compact.exe` again next run.
5. Rows of files the walk no longer finds are deleted.

`/U` (option `[3]`), `/F` and `/CompactOS` run as before, as one `compact /S` call. After `/U`
or `/F`, the runner deletes the folder's rows, because both change the compression without
changing the last-write time.

If the cache cannot be opened, the run turns it off and shows a warning; the folders then go to
`compact /S` whole, as before the cache existed. That happens when the file belongs to another
program, has another layout version, or is locked. A walk or cache error in one folder sends
that folder to `compact /S` whole.

`file_cache = false` in the configuration turns the cache off. `--rescan` ignores the cache for
one run and rewrites it.

## Consequences

- A run that finds nothing changed reads only file metadata. On a 1 GB copy of both folders
  (218 files), the second run took 4.33 s without the cache and 0.04 s with it.
- The binary grows by about 2 MB (bundled SQLite) and gains the `rusqlite` dependency.
- A file whose compression changes without a write is not seen: for example, another tool
  uncompresses it. `--rescan`, or deleting the cache file, fixes that.
- With the cache, the walk follows `skip_reparse_points` for subfolders too. `compact /S`
  followed nested junctions even when that option was on.
- The progress count shows files sent to `compact.exe` instead of subfolders. The report adds
  how many unchanged files were not sent.

## When to revisit

Reopen this decision in any of these cases:

- `compact.exe` stops accepting file lists.
- `compact.exe` changes how it reports a file it skipped.
- A WOF change starts touching the last-write time.
- Compressing through the WOF API directly replaces `compact.exe`.
