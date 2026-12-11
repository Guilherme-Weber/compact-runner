# ADR 0004: Strict, portable configuration; an exclusion beats a folder rule

- **Status:** accepted
- **Date:** 2026-11-28 (recorded 2026-12-11)

## Context

`compact-runner.toml` decides which folders an elevated process compresses and with which
algorithm. Before 0.1.2:

- A misspelled key (`exludes`) would have been ignored, and the folders it meant to protect
  compressed.
- A `[[folders]]` rule and an `excludes` entry could cover the same folder, with no defined
  winner.
- Folders compressed with `LZX` on purpose (`C:\Modding`, `C:\Programs`, `C:\SteamGames`) were
  listed in `excludes`, so option `[3]` (uncompress the exclusions) would have uncompressed them.

## Decision

- Every configuration struct has `#[serde(deny_unknown_fields)]`: an unknown key stops the
  program with an error naming it.
- An exclusion beats a `[[folders]]` rule. The rule is not applied and becomes a warning in the
  dry run, the text output and the drive log. Exclusions protect the Windows folders and keep
  option `[3]` consistent with what was skipped.
- A `[[folders]]` rule applies to its subfolders (the most specific rule wins), and a nested rule
  splits its parent folder. Folders that need a different algorithm use `[[folders]]`, never
  `excludes`.
- Paths must be absolute with a drive letter, without duplicates; `update_repo` must be
  `owner/repository`.
- The file lives next to the `.exe` (portable), and the updater never touches it.

## Consequences

- A typo cannot silently change what an elevated process compresses.
- An older version rejects a configuration written for a newer one: 0.1.5 refuses the `language`
  key added later. The changelog has to say when a new key appears, and the user has to update
  the program before using it.
- Defaults come from the repository's `compact-runner.toml` (`include_str!`), so `--init-config`
  writes exactly what the code expects.

## When to revisit

Reopen if configurations need to move between versions in both directions (then unknown keys
could become warnings), or if a second configuration location is needed (for example per-user
settings).
