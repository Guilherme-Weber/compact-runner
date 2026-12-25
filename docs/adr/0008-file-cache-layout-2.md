# ADR 0008: The file cache stores each folder path once

- **Status:** accepted (changes the storage described in [ADR 0007](0007-file-cache.md); what the
  cache decides stays the same)
- **Date:** 2026-12-25

## Context

Layout 1 used the full normalized path of each file as the primary key, stored twice (table and
index), with the algorithm as text. A cache of 3.6 million files took 632 MB, and every run read
and wrote those paths. The runner also kept the whole list of a folder's files in memory, each
with its full path, before asking the cache about them.

## Decision

- **Layout 2:** `dirs(id, path)` holds each folder path once. `files(dir, name, size, mtime,
  algorithm, outcome)` is a `WITHOUT ROWID` table keyed by `(dir, name)`, with the algorithm as
  a small number.
- **The walk asks as it goes:** one folder is listed, compared with its rows and dropped before
  the next one. Only the files `compact.exe` must see stay in memory, and they share the path of
  their folder.
- **Conversion:** a layout 1 file is converted when it is opened, in one transaction, and then
  compacted. The program says so while it works. An interrupted conversion leaves layout 1 as it
  was, and the next start tries again.

## Consequences

- On that 3.6 million file cache the conversion took 17 s, once, and the file went from 632 MB
  to 221 MB.
- With 40,000 unchanged files in 400 folders, a run went from 0.68 s to 0.31 s, peak memory from
  33 MB to 15 MB, and the cache from 9.6 MB to 1.9 MB.
- Version 0.3.2 and older do not read layout 2. They warn, run without the cache and leave the
  file alone.

## When to revisit

- The cache needs a field that depends on the full path, such as a search by file name.
