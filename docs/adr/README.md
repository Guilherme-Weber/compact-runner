# Architecture decision records

Decisions that shape `compact-runner` and would be expensive to reverse, with the context they
were made in and the trigger for reopening them. An accepted record is not edited; a new record
supersedes it and says so in its status line. Records 0001 to 0006 were written on 2026-12-11
for decisions taken earlier; each gives the date the decision was taken.

| Record | Decision |
| --- | --- |
| [0001](0001-one-worker-per-drive.md) | One worker per drive, one `compact.exe` per drive at a time |
| [0002](0002-child-processes-in-a-kill-on-close-job-object.md) | Child processes live in a kill-on-close Job Object |
| [0003](0003-compact-exe-by-absolute-system32-path.md) | `compact.exe` is started by its absolute System32 path |
| [0004](0004-strict-portable-configuration.md) | Strict, portable configuration; an exclusion beats a folder rule |
| [0005](0005-jiff-for-dates.md) | `jiff` replaces `chrono` for dates |
| [0006](0006-english-text-as-translation-key.md) | English interface text is the translation key; pt-BR is a table |
| [0007](0007-file-cache.md) | A file cache sends `compact.exe` only new or changed files |
| [0008](0008-file-cache-layout-2.md) | The file cache stores each folder path once |
| [0009](0009-portable-windows-terminal.md) | The start menu runs in a locked-down portable Windows Terminal |

New record: copy the headings of an existing one, take the next number, and add it to this table.
