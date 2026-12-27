//! Hardened portable Windows Terminal that hosts the start menu and the run screen (ADR 0009).
//!
//! The classic console (`conhost`) has no synchronized output and falls back to box glyphs for
//! braille, so a double-clicked `compact-runner.exe` reopens itself in the trimmed copy of Windows
//! Terminal shipped in `terminal\` next to it. This module is the single source of truth for the
//! pinned version, its SHA-256, the files taken from the official ZIP (`scripts/package.ps1` reads
//! them from here) and the locked-down `settings.json`: the window runs elevated, so no tab, shell,
//! settings page, link or menu may open from it.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde_json::json;

use crate::platform;

/// Pinned official `microsoft/terminal` release (read by `scripts/package.ps1`).
#[cfg(test)]
const WT_VERSION: &str = "1.25.3131.0";
/// SHA-256 of `Microsoft.WindowsTerminal_<WT_VERSION>_x64.zip` (read by `scripts/package.ps1`).
#[cfg(test)]
const WT_ZIP_SHA256: &str = "273d6f1502eca1b5bd95c43f5d4d7ec72cc503df340102f8659717e5bead3437";
/// Folder of the portable terminal, next to the executable and inside the release ZIP.
pub const TERMINAL_DIR: &str = "terminal";
/// Where the updater leaves a new copy: the running terminal cannot be replaced, so the next start
/// swaps the folders ([`activate_staged`]).
const STAGED_DIR: &str = "terminal.new";
const RETIRED_DIR: &str = "terminal.old";
const TERMINAL_EXE: &str = "WindowsTerminal.exe";
/// Marker that makes Windows Terminal keep its settings in its own folder.
const PORTABLE_MARKER: &str = ".portable";
/// Version stamp written by the packaging script.
const VERSION_FILE: &str = "VERSION";
const PROFILE_GUID: &str = "{7d1f0c52-3b8e-4a51-9d43-7c0000000002}";
/// Set on the relaunched process: it never tries to relaunch again.
const RELAUNCH_ENV: &str = "COMPACT_RUNNER_RELAUNCHED";

/// Files taken from the official ZIP. Left out on purpose: the settings editor, the Markdown
/// viewer, `elevate-shim.exe`, the shell extension and `wt.exe`.
const WT_ZIP_ALLOWLIST: &[&str] = &[
    "CascadiaMono.ttf",
    "CascadiaMonoItalic.ttf",
    "Microsoft.Terminal.Control.dll",
    "Microsoft.Terminal.Settings.Model.dll",
    "Microsoft.Terminal.UI.dll",
    "Microsoft.UI.Xaml.dll",
    "Microsoft.UI.Xaml/Assets/NoiseAsset_256x256_PNG.png",
    "NOTICE.html",
    "OpenConsole.exe",
    "OpenConsoleProxy.dll",
    "TerminalApp.dll",
    "TerminalConnection.dll",
    "TerminalThemeHelpers.dll",
    "WindowsTerminal.exe",
    "defaults.json",
    "resources.pri",
];

/// Default key bindings that open tabs, windows, panes, the command palette, settings or menus,
/// all unbound.
const DISABLED_KEYS: &[&str] = &[
    "ctrl+,",
    "ctrl+shift+,",
    "ctrl+alt+,",
    "ctrl+shift+p",
    "ctrl+shift+f",
    "ctrl+shift+space",
    "ctrl+shift+period",
    "win+sc(41)",
    "alt+space",
    "menu",
    "ctrl+shift+t",
    "ctrl+shift+n",
    "ctrl+shift+d",
    "ctrl+shift+w",
    "ctrl+shift+1",
    "ctrl+shift+2",
    "ctrl+shift+3",
    "ctrl+shift+4",
    "ctrl+shift+5",
    "ctrl+shift+6",
    "ctrl+shift+7",
    "ctrl+shift+8",
    "ctrl+shift+9",
    "ctrl+tab",
    "ctrl+shift+tab",
    "ctrl+alt+1",
    "ctrl+alt+2",
    "ctrl+alt+3",
    "ctrl+alt+4",
    "ctrl+alt+5",
    "ctrl+alt+6",
    "ctrl+alt+7",
    "ctrl+alt+8",
    "ctrl+alt+9",
    "alt+shift+-",
    "alt+shift+plus",
    "alt+shift+up",
    "alt+shift+down",
    "alt+shift+left",
    "alt+shift+right",
    "alt+up",
    "alt+down",
    "alt+left",
    "alt+right",
    "ctrl+alt+left",
    // The start menu reads the clipboard itself: a paste made by the terminal arrives as typed
    // keys, and a digit in the pasted path would pick a menu option.
    "ctrl+v",
    "ctrl+shift+v",
    "shift+insert",
];

const DISABLED_PROFILE_SOURCES: &[&str] = &[
    "Windows.Terminal.Wsl",
    "Windows.Terminal.Azure",
    "Windows.Terminal.PowershellCore",
    "Windows.Terminal.SSH",
    "Windows.Terminal.VisualStudio",
];

/// Windows PowerShell and Command Prompt, hidden.
const HIDDEN_BUILTIN_PROFILES: &[&str] = &[
    "{61c54bbd-c2c6-5271-96e7-009a87ff44bf}",
    "{0caa0dad-35be-5f56-a8ff-afceeeaa6101}",
];

/// The locked-down `settings.json`. Every launch gives the program on the command line; the
/// default profile only runs when someone starts `WindowsTerminal.exe` by hand, unelevated, and
/// then opens the program through UAC.
fn settings_json(exe: &Path) -> String {
    let mut profiles = vec![json!({
        "guid": PROFILE_GUID,
        "name": "compact-runner",
        "commandline": format!(
            "%SystemRoot%\\System32\\cmd.exe /c start \"\" \"{}\"",
            exe.display()
        ),
        "hidden": false,
    })];
    profiles.extend(
        HIDDEN_BUILTIN_PROFILES
            .iter()
            .map(|guid| json!({ "guid": guid, "hidden": true })),
    );
    let keybindings: Vec<_> = DISABLED_KEYS
        .iter()
        .map(|keys| json!({ "keys": keys, "id": null }))
        .collect();
    let settings = json!({
        "$schema": "https://aka.ms/terminal-profiles-schema",
        "defaultProfile": PROFILE_GUID,
        "showTabsInTitlebar": false,
        "alwaysShowTabs": false,
        "showTabsFullscreen": false,
        "showTerminalTitleInTitlebar": true,
        "disableAnimations": true,
        "warning.confirmCloseAllTabs": false,
        "experimental.detectURLs": false,
        "experimental.rightClickContextMenu": false,
        "launchMode": "default",
        "initialCols": 130,
        "initialRows": 36,
        "newTabMenu": [],
        "disabledProfileSources": DISABLED_PROFILE_SOURCES,
        "profiles": {
            "defaults": {
                "hidden": true,
                "historySize": 0,
                // Closes on exit code 0; an error message stays on screen.
                "closeOnExit": "graceful",
                "font": { "face": "Cascadia Mono", "size": 10 },
                "padding": "0",
                "suppressApplicationTitle": true,
            },
            "list": profiles,
        },
        "actions": [],
        "keybindings": keybindings,
    });
    format!("{settings:#}\n")
}

/// `true` when `dir` holds every file the terminal needs to start in portable mode.
fn is_complete(dir: &Path) -> bool {
    WT_ZIP_ALLOWLIST
        .iter()
        .chain(&[PORTABLE_MARKER, VERSION_FILE])
        .all(|rel| dir.join(rel).is_file())
}

/// `true` when `dir` holds nothing but the files this version ships. Checked on a staged copy by the
/// new version, with its own list: the updater of an older version cannot know a file added later.
fn has_only_known_files(dir: &Path) -> bool {
    fn walk(dir: &Path, prefix: &str) -> bool {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        entries.into_iter().all(|entry| {
            let Ok(entry) = entry else { return false };
            let Ok(kind) = entry.file_type() else {
                return false;
            };
            let rel = format!("{prefix}{}", entry.file_name().to_string_lossy());
            if kind.is_dir() {
                let below = format!("{rel}/");
                WT_ZIP_ALLOWLIST
                    .iter()
                    .any(|known| known.starts_with(&below))
                    && walk(&entry.path(), &below)
            } else {
                kind.is_file()
                    && (WT_ZIP_ALLOWLIST.contains(&rel.as_str())
                        || [PORTABLE_MARKER, VERSION_FILE].contains(&rel.as_str()))
            }
        })
    }
    walk(dir, "")
}

/// `true` when the terminal in `app_dir` is complete and its `VERSION` is `version`.
fn is_installed(app_dir: &Path, version: &str) -> bool {
    let dir = app_dir.join(TERMINAL_DIR);
    is_complete(&dir)
        && std::fs::read_to_string(dir.join(VERSION_FILE))
            .is_ok_and(|found| found.trim() == version.trim())
}

/// Writes a new portable terminal to `terminal.new\`, unless the same version is already in use.
pub fn stage(dir: &Path, files: &[(String, Vec<u8>)]) {
    let Some((_, version)) = files.iter().find(|(rel, _)| rel == VERSION_FILE) else {
        return;
    };
    if is_installed(dir, &String::from_utf8_lossy(version)) {
        return;
    }
    let staged = dir.join(STAGED_DIR);
    let _ = std::fs::remove_dir_all(&staged);
    let write_all = || -> std::io::Result<()> {
        for (rel, bytes) in files {
            let path = staged.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(path, bytes)?;
        }
        Ok(())
    };
    if write_all().is_err() {
        let _ = std::fs::remove_dir_all(&staged);
    }
}

/// Puts in place the terminal a past update left in [`STAGED_DIR`]. A folder in use (another
/// window still open) cannot be renamed: the old terminal stays and the next start tries again.
fn activate_staged(app_dir: &Path) {
    let live = app_dir.join(TERMINAL_DIR);
    let staged = app_dir.join(STAGED_DIR);
    let retired = app_dir.join(RETIRED_DIR);
    let _ = std::fs::remove_dir_all(&retired);
    if !staged.is_dir() {
        return;
    }
    if !is_complete(&staged) || !has_only_known_files(&staged) {
        let _ = std::fs::remove_dir_all(&staged);
        return;
    }
    if live.exists() && std::fs::rename(&live, &retired).is_err() {
        return;
    }
    if std::fs::rename(&staged, &live).is_err() {
        // The retired copy may be the only one left.
        let _ = std::fs::rename(&retired, &live);
        return;
    }
    let _ = std::fs::remove_dir_all(&retired);
}

/// Arguments the terminal passes on unchanged. It splits its command line on `;`, expands `%VAR%`
/// and quotes an argument only when it has a space, so anything else keeps the program in the
/// console it is in.
fn passes_through(arg: &str) -> bool {
    !arg.is_empty()
        && !arg.contains([';', '%', '"', '\t', '\n', '\r'])
        && !(arg.contains(' ') && arg.ends_with('\\'))
}

/// Command line for `WindowsTerminal.exe`: a new window, in `cwd`, running `exe` with `args`.
/// `None` when a piece would not reach the program unchanged.
fn launch_args(exe: &Path, args: &[OsString], cwd: &Path) -> Option<Vec<String>> {
    let forwarded: Vec<String> = std::iter::once(exe.as_os_str())
        .chain(args.iter().map(OsString::as_os_str))
        .map(|arg| {
            arg.to_str()
                .filter(|a| passes_through(a))
                .map(str::to_owned)
        })
        .collect::<Option<_>>()?;
    let cwd = cwd.to_str().filter(|c| !c.contains([';', '%', '"']))?;
    let mut out: Vec<String> = ["-w", "new", "-d", cwd, "--title", "compact-runner"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    out.push("--suppressApplicationTitle".to_owned());
    out.push("--".to_owned());
    out.extend(forwarded);
    Some(out)
}

fn app_paths() -> Option<(PathBuf, PathBuf)> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?.to_path_buf();
    Some((exe, dir))
}

/// Reopens the program in the portable terminal when it is in the classic console, and returns
/// `true`: this process then has nothing left to do. `false` keeps it where it is: already in
/// another terminal, no `terminal\` folder, or anything that failed on the way.
///
/// Only for the start menu, which nobody waits on: a run started with a direct action keeps its
/// console and its exit code.
#[expect(
    clippy::disallowed_methods,
    reason = "opens the terminal window that hosts this program; it must outlive this process, so it does not join the Job Object"
)]
pub fn reopen_in_portable() -> bool {
    if std::env::var_os(RELAUNCH_ENV).is_some() || !platform::is_classic_console() {
        return false;
    }
    let Some((exe, app_dir)) = app_paths() else {
        return false;
    };
    activate_staged(&app_dir);
    let terminal = app_dir.join(TERMINAL_DIR);
    if !is_complete(&terminal) {
        return false;
    }
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let Ok(cwd) = std::env::current_dir() else {
        return false;
    };
    let Some(launch) = launch_args(&exe, &args, &cwd) else {
        return false;
    };
    // Without the lockdown the window does not open: it would be a full elevated terminal.
    if write_settings(&terminal, &exe).is_err() {
        return false;
    }
    std::process::Command::new(terminal.join(TERMINAL_EXE))
        .args(launch)
        .env(RELAUNCH_ENV, "1")
        .spawn()
        .is_ok()
}

fn write_settings(terminal: &Path, exe: &Path) -> std::io::Result<()> {
    let dir = terminal.join("settings");
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("settings.json"), settings_json(exe))
}

/// `true` when this process runs in the portable terminal next to it. Also takes the `Settings`
/// item out of the window's system menu, the one way to the settings page no key binding covers.
pub fn attach_to_host() -> bool {
    app_paths().is_some_and(|(_, dir)| {
        platform::harden_host_window(&dir.join(TERMINAL_DIR).join(TERMINAL_EXE))
    })
}

/// Windows taskbar progress (`OSC 9;4`), drawn on the terminal's button. Terminals without it
/// ignore the sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskbarProgress {
    Hidden,
    Normal(u8),
    /// Yellow: cancelled.
    Paused(u8),
}

impl TaskbarProgress {
    pub fn sequence(self) -> String {
        let (state, percent) = match self {
            Self::Hidden => (0, 0),
            Self::Normal(p) => (1, p.min(100)),
            Self::Paused(p) => (4, p.min(100)),
        };
        format!("\x1b]9;4;{state};{percent}\x1b\\")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fill(dir: &Path, version: &str) {
        for rel in WT_ZIP_ALLOWLIST.iter().chain(&[PORTABLE_MARKER]) {
            let path = dir.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"x").unwrap();
        }
        std::fs::write(dir.join(VERSION_FILE), format!("{version}\n")).unwrap();
    }

    #[test]
    fn settings_lock_the_window_down() {
        let exe = Path::new(r"C:\Tools\compact runner\compact-runner.exe");
        let v: serde_json::Value = serde_json::from_str(&settings_json(exe)).unwrap();
        for off in [
            "showTabsInTitlebar",
            "alwaysShowTabs",
            "showTabsFullscreen",
            "warning.confirmCloseAllTabs",
            "experimental.detectURLs",
            "experimental.rightClickContextMenu",
        ] {
            assert_eq!(v[off], false, "{off}");
        }
        assert_eq!(v["newTabMenu"], json!([]));
        assert_eq!(v["profiles"]["defaults"]["hidden"], true);
        let list = v["profiles"]["list"].as_array().unwrap();
        assert_eq!(list.iter().filter(|p| p["hidden"] == false).count(), 1);
        assert_eq!(v["defaultProfile"], list[0]["guid"]);
        assert!(
            list[0]["commandline"]
                .as_str()
                .unwrap()
                .ends_with(r#"/c start "" "C:\Tools\compact runner\compact-runner.exe""#)
        );
        let keys = v["keybindings"].as_array().unwrap();
        assert_eq!(keys.len(), DISABLED_KEYS.len());
        assert!(keys.iter().all(|k| k["id"].is_null()));
        for key in ["ctrl+shift+p", "ctrl+,", "ctrl+shift+t", "ctrl+v"] {
            assert!(DISABLED_KEYS.contains(&key), "{key}");
        }
    }

    #[test]
    fn pinned_package_is_well_formed() {
        assert_eq!(WT_ZIP_SHA256.len(), 64);
        assert!(WT_VERSION.split('.').all(|p| p.parse::<u32>().is_ok()));
        for left_out in ["wt.exe", "elevate-shim.exe", "WindowsTerminalShellExt.dll"] {
            assert!(!WT_ZIP_ALLOWLIST.contains(&left_out), "{left_out}");
        }
        assert!(!WT_ZIP_ALLOWLIST.iter().any(|f| f.contains("Editor")));
    }

    #[test]
    fn launch_forwards_arguments_or_gives_up() {
        let exe = Path::new(r"C:\My Tools\compact-runner.exe");
        let args = [OsString::from("--config"), OsString::from(r"D:\a b\c.toml")];
        let got = launch_args(exe, &args, Path::new(r"C:\My Tools")).unwrap();
        assert_eq!(got[..4], ["-w", "new", "-d", r"C:\My Tools"]);
        let split = got.iter().position(|a| a == "--").unwrap();
        assert_eq!(
            got[split + 1..],
            [
                r"C:\My Tools\compact-runner.exe",
                "--config",
                r"D:\a b\c.toml"
            ]
        );
        for bad in ["a;b", "%TEMP%", "say \"x\"", "", "a b\\"] {
            assert!(
                launch_args(exe, &[OsString::from(bad)], Path::new("C:\\")).is_none(),
                "{bad}"
            );
        }
        assert!(launch_args(Path::new(r"C:\a;b\x.exe"), &[], Path::new("C:\\")).is_none());
    }

    #[test]
    fn staged_terminal_replaces_the_live_one_only_when_complete() {
        let app = std::env::temp_dir().join(format!("compact_term_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&app);
        let (live, staged) = (app.join(TERMINAL_DIR), app.join(STAGED_DIR));
        fill(&live, "1.0");
        assert!(is_installed(&app, "1.0"));

        fill(&staged, "2.0");
        std::fs::remove_file(staged.join(TERMINAL_EXE)).unwrap();
        activate_staged(&app);
        assert!(!staged.exists(), "an incomplete copy is dropped");

        for extra in ["version.dll", "Microsoft.UI.Xaml/evil.dll", "other/a.txt"] {
            fill(&staged, "2.0");
            let path = staged.join(extra);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
            activate_staged(&app);
            assert!(!staged.exists(), "a copy with {extra} is dropped");
        }
        assert!(is_installed(&app, "1.0"));

        fill(&staged, "2.0");
        activate_staged(&app);
        assert!(is_installed(&app, "2.0") && !is_installed(&app, "1.0"));
        assert!(!staged.exists() && !app.join(RETIRED_DIR).exists());

        std::fs::remove_dir_all(&live).unwrap();
        fill(&staged, "3.0");
        activate_staged(&app);
        assert!(
            is_installed(&app, "3.0"),
            "first install, nothing to retire"
        );
        let _ = std::fs::remove_dir_all(&app);
    }

    #[test]
    fn taskbar_sequences() {
        assert_eq!(TaskbarProgress::Hidden.sequence(), "\x1b]9;4;0;0\x1b\\");
        assert_eq!(
            TaskbarProgress::Normal(250).sequence(),
            "\x1b]9;4;1;100\x1b\\"
        );
        assert_eq!(TaskbarProgress::Paused(7).sequence(), "\x1b]9;4;4;7\x1b\\");
    }
}
