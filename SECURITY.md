# Security policy

`compact-runner` runs `compact.exe` as administrator on Windows (UAC manifest
`requireAdministrator`). Flaws that allow privilege escalation, unexpected DLL loading, tampering
with the automatic update, or running outside the configured scope are handled first.

## Supported versions

Only the latest version published in
[releases](https://github.com/Guilherme-Weber/compact-runner/releases) receives fixes.

## Reporting a vulnerability

Do not open a public issue. Use GitHub private reporting: the repository's **Security** tab,
**Report a vulnerability** button. Include the version (`compact-runner --version`), the Windows
version, the steps to reproduce and the impact you observed.

Receipt is confirmed within 7 days. The fix ships in a new version, crediting the reporter if
they wish, once the fix is available.

## Scope

- The `compact-runner.exe` executable, the automatic update mechanism (`src/update.rs`) and the
  scripts in `scripts/`.
- Out of scope: internal behavior of `compact.exe` or of the Windows NTFS file system, and
  actions that already require administrator rights.
