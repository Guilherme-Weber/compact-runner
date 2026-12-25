# ADR 0009: The start menu runs in a locked-down portable Windows Terminal

- **Status:** accepted
- **Date:** 2026-12-25

## Context

`compact-runner.exe` is usually double-clicked, so Windows picks its console. In the classic
console (`conhost`) there is no synchronized output, so a busy run screen tears, and braille
characters depend on the font. Windows Terminal draws both well, but it is not on every machine, and
an installed copy brings the user's own profiles. The program runs elevated: any shell or tab opened
from its window would be elevated too.

## Decision

- **A trimmed copy of the official build** ships in `terminal\` inside the release ZIP. The version
  and its SHA-256 are pinned in `src/terminal.rs`. `scripts/package.ps1` checks that hash and
  Microsoft's Authenticode signature, and copies only the listed files: no settings editor, no
  `wt.exe`, no shell extension.
- **Only the start menu moves.** Opened in the classic console, the program starts itself again in
  that terminal and ends. A run started with a direct action (`--run-all`, `--target-dir`...) stays
  where it is, because a script may be waiting for its exit code.
- **Lockdown.** Before each launch the program rewrites `terminal\settings\settings.json`: no tabs,
  no other profile, no links or context menu, and no key binding that opens a tab, a shell, the
  command palette or the settings. It also removes the `Settings` item from the window's system
  menu. The terminal's paste keys are off, because the start menu reads the clipboard itself.
- **Fail to the console, never to an open terminal.** If a file is missing, the settings cannot be
  written, or the command line has a character the terminal would change (`;`, `%`, `"`), the program
  stays in the console it is in.
- **Updates.** The updater leaves a new terminal in `terminal.new\`, and the next start swaps the
  folders. The running terminal cannot be replaced.

## Consequences

- The ZIP grows from 2.5 MB to about 12 MB. Security fixes in Windows Terminal need a new
  compact-runner release.
- Without the `terminal\` folder the program works as before. The updater of 0.3.2 and older
  replaces only the `.exe`, so those users must extract the ZIP once to get the terminal.
- Anyone who can write to the program's folder can replace the terminal. They could already replace
  `compact-runner.exe`, which also runs elevated.
- In its own window a cancelled run exits 0, so the window closes. An error keeps it open.

## When to revisit

- A new Windows Terminal version changes the settings names, or the ID of the `Settings` item.
- `conhost` gains synchronized output.
