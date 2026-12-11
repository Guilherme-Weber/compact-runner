# ADR 0006: English interface text is the translation key; pt-BR is a table

- **Status:** accepted
- **Date:** 2026-12-11 (recorded 2026-12-11)

## Context

The interface was written in Portuguese only. The repository is public and the development
method moved repository content to English, with a pt-BR option for everything the end user sees.
A translation layer had to be added without making the code harder to read or letting a new text
ship untranslated.

## Decision

- Visible text is written in English inside `tr("...")` or `trf!("... {0}", x)`; the English text
  itself is the key into the `PT_BR` table in `src/i18n.rs`. There are no separate message IDs.
- The language comes from `--language`, else `language` in the configuration; `auto` (the
  default) follows the Windows display language (`GetUserDefaultUILanguage`).
- Tests scan `src/` and fail on a marked text with no pt-BR entry, on an entry no longer used, and
  on placeholders that differ between the two sides.
- Not translated: raw `compact.exe` output, status tags (`RUN`, `DONE`, `[OK]`), CLI help and JSON
  keys.

Rejected: an external catalog format (Fluent, gettext), which adds a dependency and a build step
for two languages, and message IDs, which make the code harder to read than the English text.

## Consequences

- Reading the code shows the English text the user sees.
- Changing an English text changes its key, so its pt-BR entry has to move with it; the tests
  point at both sides.
- The scanner reads string literals with only `\"`, `\\` and `\n` escapes; a literal with a line
  continuation is not found.

## When to revisit

Reopen when a third language is needed, or when translators who do not read Rust need to work on
the texts; a catalog format would then pay for itself.
