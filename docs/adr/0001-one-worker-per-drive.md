# ADR 0001: One worker per drive, one `compact.exe` per drive at a time

- **Status:** accepted
- **Date:** 2026-11-28 (recorded 2026-12-11)

## Context

`compact.exe` compresses one folder tree at a time and is disk-bound: it reads each file and
writes it back compressed. The machine it was written for has four drives (`C:`, `D:`, `E:`,
`F:`). Running drives one after another leaves three disks idle; running several folders of the
same disk at once makes two compressions compete for the same disk.

## Decision

The planner builds one `DrivePlan` per drive, and the runner starts one async worker per drive
(`runner::spawn_drive_workers`). Drives run in parallel. Inside a worker, folders run one after
another, so a disk never has more than one `compact.exe` working on it. This is a user
requirement, listed as such in the project notes.

Rejected: a global pool of N folders regardless of drive (two jobs can land on the same disk),
and one sequential queue for all drives (idle disks).

## Consequences

- Total time is bounded by the slowest drive, not by the sum of all drives.
- The TUI has one box per drive, and the report one section per drive, with free space measured
  before and after each drive.
- Two partitions of the same physical disk count as two drives and do run in parallel; the
  program does not map volumes to physical disks.

## When to revisit

Reopen if partitions of one physical disk become common in the configured drives (then group by
physical disk instead of drive letter), or if measurements show an SSD gains from more than one
`compact.exe` at a time.
