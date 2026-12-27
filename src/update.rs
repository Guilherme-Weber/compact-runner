//! Auto-updater through GitHub Releases using WinHTTP (native TLS and Windows automatic proxy).
//!
//! Safe check and update flow:
//! - Checks `https://api.github.com/repos/<repo>/releases/latest` on a thread right at start,
//!   with a short timeout (5 s); network failures never hang or block the program.
//! - Downloads the `*-win64.zip` asset over HTTPS only, checks the official SHA-256 (`digest`
//!   from the GitHub API) and the PE header (`MZ`), extracting **only** `compact-runner.exe` and
//!   the files of `terminal\` (never overwrites the user's `compact-runner.toml`).
//! - Swaps atomically (`compact-runner.exe` -> `.old`, `.new` -> `compact-runner.exe`) with
//!   rollback on error and automatic removal of `.old` at the next start. A new portable terminal
//!   is left in `terminal.new\`: the next start puts it in place (`crate::terminal`).

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::sync::oneshot;

use crate::config::validate_update_repo;
use crate::i18n::{tr, trf};
use crate::terminal;
use crate::winhttp::HttpResponse;

const EXE_NAME_IN_ZIP: &str = "compact-runner.exe";
const OLD_SUFFIX: &str = ".compact-runner-old";
const MAX_API_JSON: usize = 512 << 10; // 512 KiB
const MAX_ZIP_BYTES: usize = 64 << 20; // 64 MiB
const MAX_EXE_BYTES: usize = 64 << 20; // 64 MiB uncompressed (the exe is ~3 MB)
const MAX_TERMINAL_BYTES: usize = 64 << 20; // 64 MiB uncompressed (~28 MB today)
/// 18 today. Not the exact list: a later version may ship other files, and checks them itself when it
/// puts the copy in place (`terminal::activate_staged`).
const MAX_TERMINAL_FILES: usize = 32;
const CHECK_TIMEOUT: Duration = Duration::from_secs(5);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: String,
    pub html_url: String,
    pub zip_url: String,
    pub zip_size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckOutcome {
    UpToDate,
    Available(ReleaseInfo),
    Unavailable(UpdateError),
}

/// Auto-updater failure, classified by the step where it happened: the TUI shows network
/// failures as "offline" and highlights a rejected package or a failed install (which used to
/// show as "offline / no release" too).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateError {
    /// No connection, timeout, HTTP status, redirect or rejected URL (HTTPS only).
    Network(String),
    /// Unreadable GitHub API response or a release without the required data.
    Release(String),
    /// Downloaded package rejected: size, SHA-256, ZIP or invalid executable.
    Integrity(String),
    /// Local failure writing or swapping the executable.
    Install(String),
}

impl UpdateError {
    /// `true` for failures that only mean "could not check right now".
    pub const fn is_offline(&self) -> bool {
        matches!(self, Self::Network(_) | Self::Release(_))
    }
}

impl std::fmt::Display for UpdateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Network(msg) => f.write_str(&trf!("network: {0}", msg)),
            Self::Release(msg) => f.write_str(&trf!("release: {0}", msg)),
            Self::Integrity(msg) => f.write_str(&trf!("package rejected: {0}", msg)),
            Self::Install(msg) => f.write_str(&trf!("install: {0}", msg)),
        }
    }
}

impl std::error::Error for UpdateError {}

#[derive(Debug, Clone)]
pub struct PendingRestart {
    pub exe: PathBuf,
}

impl PendingRestart {
    /// Restarts the freshly updated version in the same console.
    #[expect(
        clippy::disallowed_methods,
        reason = "restart of the updated version; the current process only waits and exits"
    )]
    pub fn relaunch(self) -> std::io::Result<std::process::ExitStatus> {
        std::process::Command::new(&self.exe).spawn()?.wait()
    }
}

/// Current version (in debug builds `COMPACT_RUNNER_UPDATE_AS` can simulate an older one).
pub fn current_version() -> String {
    #[cfg(debug_assertions)]
    if let Ok(v) = std::env::var("COMPACT_RUNNER_UPDATE_AS") {
        return v;
    }
    env!("CARGO_PKG_VERSION").to_owned()
}

/// Removes old copies (`*.compact-runner-old`) left by earlier updates.
pub fn remove_stale_old() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(dir) = exe.parent() else {
        return;
    };
    remove_stale_old_in(dir);
}

fn remove_stale_old_in(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().ends_with(OLD_SUFFIX) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Starts the update check on a dedicated thread through `oneshot` (no polling in the TUI).
pub fn spawn_check(repo: String) -> oneshot::Receiver<UpdateCheckOutcome> {
    let (tx, rx) = oneshot::channel();
    let _ = std::thread::Builder::new()
        .name("compact-runner-update-check".into())
        .spawn(move || {
            let outcome = match check_latest(&repo, &current_version()) {
                Ok(Some(rel)) => UpdateCheckOutcome::Available(rel),
                Ok(None) => UpdateCheckOutcome::UpToDate,
                Err(err) => UpdateCheckOutcome::Unavailable(err),
            };
            let _ = tx.send(outcome);
        });
    rx
}

/// Starts the download, SHA-256 check and atomic swap of the executable through `oneshot`.
pub fn spawn_apply(release: ReleaseInfo) -> oneshot::Receiver<Result<PendingRestart, UpdateError>> {
    let (tx, rx) = oneshot::channel();
    let _ = std::thread::Builder::new()
        .name("compact-runner-update-apply".into())
        .spawn(move || {
            let res = std::panic::catch_unwind(|| apply_update(&release)).unwrap_or_else(|_| {
                Err(UpdateError::Install(
                    tr("unexpected failure while applying the update").to_owned(),
                ))
            });
            let _ = tx.send(res);
        });
    rx
}

// The inner steps return the message as a `String`; each belongs to a single stage, so the
// `UpdateError` category is assigned here, at the boundary.
fn check_latest(repo: &str, current: &str) -> Result<Option<ReleaseInfo>, UpdateError> {
    check_latest_with(repo, current, http_get)
}

fn check_latest_with<F>(
    repo: &str,
    current: &str,
    mut fetch: F,
) -> Result<Option<ReleaseInfo>, UpdateError>
where
    F: FnMut(&str, usize, Duration, bool) -> Result<Vec<u8>, String>,
{
    let repo = repo.trim();
    validate_update_repo(repo)
        .map_err(|_| UpdateError::Release(tr("update repository not configured").to_owned()))?;
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let body = fetch(&url, MAX_API_JSON, CHECK_TIMEOUT, true).map_err(UpdateError::Network)?;
    let json = std::str::from_utf8(&body)
        .map_err(|_| UpdateError::Release(tr("invalid response from GitHub (UTF-8)").to_owned()))?;
    parse_release_json(json, current).map_err(UpdateError::Release)
}

fn apply_update(release: &ReleaseInfo) -> Result<PendingRestart, UpdateError> {
    let exe = std::env::current_exe()
        .map_err(|e| UpdateError::Install(trf!("unknown .exe location: {0}", e)))?;
    let dir = exe
        .parent()
        .ok_or_else(|| UpdateError::Install(tr("unknown .exe folder").to_owned()))?;

    apply_update_with(release, dir, &exe, http_get)
}

fn apply_update_with<F>(
    release: &ReleaseInfo,
    dir: &Path,
    target_exe: &Path,
    mut fetch: F,
) -> Result<PendingRestart, UpdateError>
where
    F: FnMut(&str, usize, Duration, bool) -> Result<Vec<u8>, String>,
{
    let zip_bytes = fetch(&release.zip_url, MAX_ZIP_BYTES, DOWNLOAD_TIMEOUT, false)
        .map_err(UpdateError::Network)?;
    verify_sha256(&zip_bytes, release).map_err(UpdateError::Integrity)?;
    let package = read_package(&zip_bytes).map_err(UpdateError::Integrity)?;
    swap_executable(dir, target_exe, &package.exe).map_err(UpdateError::Install)?;
    // After the swap: the old program must not open a terminal its lockdown was not checked
    // with. Best effort: without the terminal the program works in the console it is in.
    terminal::stage(dir, &package.terminal);

    Ok(PendingRestart {
        exe: target_exe.to_path_buf(),
    })
}

pub(crate) fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let clean = text.trim().trim_start_matches(['v', 'V']);
    let mut parts = clean.split('.').map(|p| p.parse::<u64>().ok());
    let v = (
        parts.next()??,
        parts.next().unwrap_or(Some(0))?,
        parts.next().unwrap_or(Some(0))?,
    );
    parts.next().is_none().then_some(v)
}

pub(crate) fn parse_release_json(json: &str, current: &str) -> Result<Option<ReleaseInfo>, String> {
    let value: serde_json::Value = serde_json::from_str(json)
        .map_err(|_| tr("could not read the GitHub response").to_owned())?;
    let tag = value["tag_name"]
        .as_str()
        .ok_or_else(|| tr("release without tag_name").to_owned())?;
    let latest =
        parse_version(tag).ok_or_else(|| trf!("invalid version in the release: {0}", tag))?;
    let running =
        parse_version(current).ok_or_else(|| trf!("invalid local version: {0}", current))?;

    if latest <= running {
        return Ok(None);
    }

    let asset = value["assets"]
        .as_array()
        .and_then(|assets| {
            assets.iter().find(|a| {
                a["name"]
                    .as_str()
                    .is_some_and(|n| n.to_ascii_lowercase().ends_with("-win64.zip"))
            })
        })
        .ok_or_else(|| tr("release without a *-win64.zip package").to_owned())?;

    let zip_url = asset["browser_download_url"]
        .as_str()
        .filter(|u| u.starts_with("https://"))
        .ok_or_else(|| tr("asset without an HTTPS URL").to_owned())?;

    let sha256 = asset["digest"]
        .as_str()
        .and_then(|d| d.strip_prefix("sha256:"))
        .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| tr("asset without a sha256 checksum published by GitHub").to_owned())?;

    Ok(Some(ReleaseInfo {
        version: format!("{}.{}.{}", latest.0, latest.1, latest.2),
        html_url: value["html_url"].as_str().unwrap_or_default().to_owned(),
        zip_url: zip_url.to_owned(),
        zip_size: asset["size"].as_u64().unwrap_or(0),
        sha256: sha256.to_ascii_lowercase(),
    }))
}

/// SHA-256 in lowercase hex, the format of the `digest` field in the GitHub API.
fn sha256_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut hex, b| {
            let _ = write!(hex, "{b:02x}");
            hex
        })
}

fn verify_sha256(bytes: &[u8], release: &ReleaseInfo) -> Result<(), String> {
    if release.zip_size != 0 && bytes.len() as u64 != release.zip_size {
        return Err(trf!(
            "incomplete download ({0} of {1} bytes)",
            bytes.len(),
            release.zip_size
        ));
    }
    if sha256_hex(bytes) != release.sha256 {
        return Err(tr("the package's SHA-256 checksum does not match the release").to_owned());
    }
    Ok(())
}

/// What the updater takes from a release ZIP.
#[derive(Debug, Default)]
pub(crate) struct Package {
    pub(crate) exe: Vec<u8>,
    /// Files of the portable terminal: path below `terminal/` and contents. Empty when the
    /// package has none.
    pub(crate) terminal: Vec<(String, Vec<u8>)>,
}

pub(crate) fn read_package(zip_bytes: &[u8]) -> Result<Package, String> {
    let cursor = std::io::Cursor::new(zip_bytes);
    let mut archive = zip::ZipArchive::new(cursor)
        .map_err(|_| tr("the downloaded file is not a valid ZIP").to_owned())?;
    let mut package = Package::default();
    let mut terminal_bytes = 0usize;

    for idx in 0..archive.len() {
        let mut entry = archive
            .by_index(idx)
            .map_err(|e| trf!("could not read a ZIP entry: {0}", e))?;
        if entry.is_dir() {
            continue;
        }
        let name = entry
            .name()
            .map_err(|e| trf!("invalid entry name in the ZIP: {0}", e))?
            .into_owned();
        if let Some(rel) = terminal_rel_path(&name) {
            let room = MAX_TERMINAL_BYTES - terminal_bytes;
            let bytes = read_capped(&mut entry, room)?;
            terminal_bytes += bytes.len();
            if package.terminal.len() == MAX_TERMINAL_FILES {
                return Err(tr("a file inside the package exceeds the maximum size").to_owned());
            }
            // Windows ignores case: the second file would replace the first.
            if package
                .terminal
                .iter()
                .any(|(seen, _)| seen.eq_ignore_ascii_case(rel))
            {
                return Err(trf!("repeated file inside the package: {0}", rel));
            }
            package.terminal.push((rel.to_owned(), bytes));
        } else if package.exe.is_empty()
            && name
                .rsplit(['/', '\\'])
                .next()
                .is_some_and(|file| file.eq_ignore_ascii_case(EXE_NAME_IN_ZIP))
        {
            package.exe = read_capped(&mut entry, MAX_EXE_BYTES)?;
            if !package.exe.starts_with(b"MZ") {
                return Err(
                    tr("the extracted file is not a valid Windows executable (MZ)").to_owned(),
                );
            }
        }
    }

    if package.exe.is_empty() {
        return Err(trf!(
            "{0} not found inside the release package",
            EXE_NAME_IN_ZIP
        ));
    }
    Ok(package)
}

/// Contents of a ZIP entry. The size in its header is not trusted (fuzzing found a 4 GB malloc):
/// reserves and reads at most `max` bytes and rejects anything larger (zip bomb).
fn read_capped<R: Read>(
    entry: &mut zip::read::ZipFile<'_, R>,
    max: usize,
) -> Result<Vec<u8>, String> {
    let declared = usize::try_from(entry.size()).unwrap_or(usize::MAX);
    let mut out = Vec::with_capacity(declared.min(max));
    entry
        .take(max as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|e| trf!("could not extract the package: {0}", e))?;
    if out.len() > max {
        return Err(tr("a file inside the package exceeds the maximum size").to_owned());
    }
    Ok(out)
}

/// Path below `terminal/` of a ZIP entry (`<package folder>/terminal/<path>`), or `None` for any
/// other entry and for a path that could leave the folder. `settings/` is written by the program.
fn terminal_rel_path(name: &str) -> Option<&str> {
    let (_, inside) = name.split_once('/')?;
    let rel = inside
        .strip_prefix(terminal::TERMINAL_DIR)?
        .strip_prefix('/')?;
    let safe = !rel.contains(['\\', ':'])
        && rel
            .split('/')
            .all(|part| !part.is_empty() && !part.ends_with(['.', ' ']));
    let settings = rel
        .split('/')
        .next()
        .is_some_and(|first| first.eq_ignore_ascii_case("settings"));
    (safe && !settings).then_some(rel)
}

fn swap_executable(dir: &Path, target_exe: &Path, new_bytes: &[u8]) -> Result<(), String> {
    let file_name = target_exe
        .file_name()
        .ok_or_else(|| tr("invalid executable name").to_owned())?
        .to_string_lossy();
    let staged = dir.join(format!("{file_name}.new"));
    let old = dir.join(format!("{file_name}{OLD_SUFFIX}"));

    std::fs::write(&staged, new_bytes)
        .map_err(|e| trf!("could not write {0}: {1}", staged.display(), e))?;

    let _ = std::fs::remove_file(&old);
    if let Err(err) = std::fs::rename(target_exe, &old) {
        let _ = std::fs::remove_file(&staged);
        return Err(trf!("could not move the current executable: {0}", err));
    }

    if let Err(err) = std::fs::rename(&staged, target_exe) {
        // Roll back so the user is never left without the .exe
        let _ = std::fs::rename(&old, target_exe);
        let _ = std::fs::remove_file(&staged);
        return Err(trf!("could not activate the new executable: {0}", err));
    }

    let _ = std::fs::remove_file(&old);
    Ok(())
}

// -----------------------------------------------------------------------------
// HTTPS-only, manual redirect loop up to 5 hops (transport in `crate::winhttp`)

fn split_https_url(url: &str) -> Result<(&str, &str), String> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| trf!("URL is not HTTPS: {0}", url))?;
    let (host, path) = rest.find('/').map_or((rest, "/"), |i| rest.split_at(i));
    if host.is_empty() || host.contains(['@', ':']) {
        return Err(trf!("invalid host in {0}", url));
    }
    Ok((host, path))
}

/// `fetch_once` gets the host and the path of a URL already checked here, on every hop.
fn follow_redirects<F>(
    url: &str,
    max_bytes: usize,
    timeout: Duration,
    github_api_headers: bool,
    mut fetch_once: F,
) -> Result<Vec<u8>, String>
where
    F: FnMut(&str, &str, usize, Duration, bool) -> Result<HttpResponse, String>,
{
    let mut current = url.to_owned();
    for hop in 0..=5 {
        let (host, path) = split_https_url(&current)?;
        let resp = fetch_once(
            host,
            path,
            max_bytes,
            timeout,
            github_api_headers && hop == 0,
        )?;
        match resp.status {
            200 => return Ok(resp.body),
            300..=399 => {
                current = resp
                    .location
                    .ok_or_else(|| tr("redirect without a Location header").to_owned())?;
            }
            code => return Err(format!("HTTP {code}")),
        }
    }
    Err(tr("too many HTTP redirects").to_owned())
}

#[cfg(windows)]
fn http_get(
    url: &str,
    max_bytes: usize,
    timeout: Duration,
    github_api_headers: bool,
) -> Result<Vec<u8>, String> {
    follow_redirects(
        url,
        max_bytes,
        timeout,
        github_api_headers,
        crate::winhttp::get_once,
    )
}

#[cfg(not(windows))]
fn http_get(
    _url: &str,
    _max_bytes: usize,
    _timeout: Duration,
    _github_api_headers: bool,
) -> Result<Vec<u8>, String> {
    Err(tr("the auto-updater is only available on Windows").to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_github_release_json_and_compares_versions() {
        let json = r#"{
            "tag_name": "v0.2.0",
            "html_url": "https://github.com/Guilherme-Weber/compact-runner/releases/tag/v0.2.0",
            "assets": [
                {
                    "name": "compact-runner-0.2.0-win64.zip",
                    "size": 123456,
                    "browser_download_url": "https://github.com/Guilherme-Weber/compact-runner/releases/download/v0.2.0/compact-runner-0.2.0-win64.zip",
                    "digest": "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
                }
            ]
        }"#;

        let rel = parse_release_json(json, "0.1.0").unwrap().unwrap();
        assert_eq!(rel.version, "0.2.0");
        assert_eq!(rel.zip_size, 123_456);

        // Same or older version yields None
        assert!(parse_release_json(json, "0.2.0").unwrap().is_none());
        assert!(parse_release_json(json, "0.3.0").unwrap().is_none());
    }

    #[test]
    fn update_errors_classify_stage_for_the_tui() {
        assert!(UpdateError::Network("timeout".to_owned()).is_offline());
        assert!(UpdateError::Release("release without tag_name".to_owned()).is_offline());
        let bad = UpdateError::Integrity("SHA-256 checksum mismatch".to_owned());
        assert!(!bad.is_offline());
        assert_eq!(
            bad.to_string(),
            "package rejected: SHA-256 checksum mismatch"
        );
        assert!(!UpdateError::Install("x".to_owned()).is_offline());
        // An empty repository counts as no release, without touching the network.
        assert!(matches!(
            check_latest(" / ", "0.1.0"),
            Err(UpdateError::Release(_))
        ));
    }

    #[test]
    fn rejects_non_https_urls() {
        assert_eq!(
            split_https_url("https://api.github.com/repos/a/b").unwrap(),
            ("api.github.com", "/repos/a/b")
        );
        assert!(split_https_url("http://github.com/a").is_err());
        assert!(split_https_url("https://user@evil/a").is_err());
    }

    #[test]
    fn sha256_hex_matches_known_vectors() {
        // FIPS 180-2: independent of the sha2 crate, catches any change in digest or hex format.
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn verifies_sha256_and_extracts_mz_exe_from_zip() {
        use std::io::Write as _;

        let mut zip_buf = Vec::new();
        {
            let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut zip_buf));
            let opts = zip::write::SimpleFileOptions::default();
            writer.start_file("compact-runner.exe", opts).unwrap();
            writer.write_all(b"MZfake-pe-binary").unwrap();
            writer.start_file("compact-runner.toml", opts).unwrap();
            writer.write_all(b"should_not_overwrite = true").unwrap();
            for name in [
                "pkg/terminal/VERSION",
                "pkg/terminal/a/b.png",
                "pkg/terminal/../evil.dll",
                "pkg/terminal/c:evil.dll",
                "pkg/terminal/settings/settings.json",
                "pkg/terminal/Settings/state.json",
                "pkg/terminal/settings",
            ] {
                writer.start_file(name, opts).unwrap();
                writer.write_all(b"9.9").unwrap();
            }
            writer.finish().unwrap();
        }

        let hex = sha256_hex(&zip_buf);

        let rel = ReleaseInfo {
            version: "0.2.0".to_owned(),
            html_url: String::new(),
            zip_url: "https://example.com/a.zip".to_owned(),
            zip_size: zip_buf.len() as u64,
            sha256: hex,
        };

        verify_sha256(&zip_buf, &rel).unwrap();
        let package = read_package(&zip_buf).unwrap();
        assert_eq!(package.exe, b"MZfake-pe-binary");
        let names: Vec<&str> = package.terminal.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["VERSION", "a/b.png"]);

        let dir = std::env::temp_dir().join(format!("compact_stage_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        terminal::stage(&dir, &package.terminal);
        let staged = dir.join("terminal.new");
        assert_eq!(
            std::fs::read(staged.join("a").join("b.png")).unwrap(),
            b"9.9"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_package_with_repeated_or_too_many_terminal_files_is_refused() {
        use std::io::Write as _;

        let read = |names: &[String]| {
            let mut zip_buf = Vec::new();
            let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut zip_buf));
            let opts = zip::write::SimpleFileOptions::default();
            writer.start_file("compact-runner.exe", opts).unwrap();
            writer.write_all(b"MZ").unwrap();
            for name in names {
                writer
                    .start_file(format!("pkg/terminal/{name}"), opts)
                    .unwrap();
            }
            writer.finish().unwrap();
            read_package(&zip_buf).map(|p| p.terminal.len())
        };
        let numbered = |n: usize| (0..n).map(|i| format!("{i}.dll")).collect::<Vec<_>>();
        assert_eq!(read(&numbered(MAX_TERMINAL_FILES)), Ok(MAX_TERMINAL_FILES));
        assert!(read(&numbered(MAX_TERMINAL_FILES + 1)).is_err());
        let repeated = ["TerminalApp.dll", "terminalapp.DLL"].map(str::to_owned);
        assert!(read(&repeated).unwrap_err().contains("terminalapp.DLL"));
    }

    fn make_zip_and_release(exe_bytes: &[u8]) -> (Vec<u8>, ReleaseInfo) {
        use std::io::Write as _;

        let mut zip_buf = Vec::new();
        {
            let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut zip_buf));
            let opts = zip::write::SimpleFileOptions::default();
            writer.start_file("compact-runner.exe", opts).unwrap();
            writer.write_all(exe_bytes).unwrap();
            writer.finish().unwrap();
        }
        let hex = sha256_hex(&zip_buf);
        let rel = ReleaseInfo {
            version: "0.9.0".to_owned(),
            html_url: String::new(),
            zip_url: "https://example.com/compact-runner-0.9.0-win64.zip".to_owned(),
            zip_size: zip_buf.len() as u64,
            sha256: hex,
        };
        (zip_buf, rel)
    }

    #[test]
    fn follow_redirects_strips_github_headers_on_hop_1_and_guards_errors() {
        let mut seen = Vec::new();
        let body = follow_redirects(
            "https://api.github.com/repos/a/b/releases/latest",
            1024,
            CHECK_TIMEOUT,
            true,
            |host, path, _, _, gh_headers| {
                seen.push((format!("{host}{path}"), gh_headers));
                if seen.len() == 1 {
                    Ok(HttpResponse {
                        status: 302,
                        location: Some("https://objects.githubusercontent.com/pkg.zip".to_owned()),
                        body: Vec::new(),
                    })
                } else {
                    Ok(HttpResponse {
                        status: 200,
                        location: None,
                        body: b"ok".to_vec(),
                    })
                }
            },
        )
        .unwrap();
        assert_eq!(body, b"ok");
        assert_eq!(
            seen,
            vec![
                ("api.github.com/repos/a/b/releases/latest".to_owned(), true),
                ("objects.githubusercontent.com/pkg.zip".to_owned(), false),
            ]
        );

        let downgrade =
            follow_redirects("https://a/b", 64, CHECK_TIMEOUT, false, |_, _, _, _, _| {
                Ok(HttpResponse {
                    status: 302,
                    location: Some("http://a/b".to_owned()),
                    body: Vec::new(),
                })
            })
            .unwrap_err();
        assert!(downgrade.contains("not HTTPS"), "{downgrade}");

        let missing_loc =
            follow_redirects("https://a/b", 64, CHECK_TIMEOUT, false, |_, _, _, _, _| {
                Ok(HttpResponse {
                    status: 301,
                    location: None,
                    body: Vec::new(),
                })
            })
            .unwrap_err();
        assert!(missing_loc.contains("Location"));

        let too_many =
            follow_redirects("https://a/b", 64, CHECK_TIMEOUT, false, |_, _, _, _, _| {
                Ok(HttpResponse {
                    status: 302,
                    location: Some("https://a/next".to_owned()),
                    body: Vec::new(),
                })
            })
            .unwrap_err();
        assert!(too_many.contains("redirects"));

        let http_err =
            follow_redirects("https://a/b", 64, CHECK_TIMEOUT, false, |_, _, _, _, _| {
                Ok(HttpResponse {
                    status: 404,
                    location: None,
                    body: Vec::new(),
                })
            })
            .unwrap_err();
        assert_eq!(http_err, "HTTP 404");
    }

    #[test]
    fn check_latest_with_classifies_repo_network_utf8_and_newer_release() {
        assert!(matches!(
            check_latest_with("invalido", "0.1.0", |_, _, _, _| unreachable!()),
            Err(UpdateError::Release(_))
        ));
        assert!(matches!(
            check_latest_with("a/b", "0.1.0", |_, _, _, _| Err("timeout".to_owned())),
            Err(UpdateError::Network(_))
        ));
        assert!(matches!(
            check_latest_with("a/b", "0.1.0", |_, _, _, _| Ok(vec![0xFF, 0xFE])),
            Err(UpdateError::Release(_))
        ));

        let json = br#"{
            "tag_name": "v0.9.0",
            "assets": [{
                "name": "compact-runner-0.9.0-win64.zip",
                "size": 10,
                "browser_download_url": "https://example.com/a.zip",
                "digest": "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
            }]
        }"#;
        let rel = check_latest_with("a/b", "0.1.0", |url, _, _, gh| {
            assert!(url.contains("/repos/a/b/releases/latest"));
            assert!(gh);
            Ok(json.to_vec())
        })
        .unwrap()
        .unwrap();
        assert_eq!(rel.version, "0.9.0");
    }

    #[test]
    fn apply_update_with_swaps_exe_preserves_toml_and_rejects_bad_packages() {
        let dir = std::env::temp_dir().join(format!("compact_update_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let exe_path = dir.join("compact-runner.exe");
        let cfg_path = dir.join("compact-runner.toml");
        std::fs::write(&exe_path, b"MZold-exe").unwrap();
        std::fs::write(&cfg_path, "auto_update = true\n").unwrap();

        let (zip_buf, rel) = make_zip_and_release(b"MZnew-exe");

        // Network failure leaves existing exe intact
        let err_net =
            apply_update_with(
                &rel,
                &dir,
                &exe_path,
                |_, _, _, _| Err("offline".to_owned()),
            )
            .unwrap_err();
        assert!(matches!(err_net, UpdateError::Network(_)));
        assert_eq!(std::fs::read(&exe_path).unwrap(), b"MZold-exe");

        // Integrity failure (SHA mismatch or non-MZ) leaves existing exe intact
        let mut bad_rel = rel.clone();
        bad_rel.sha256 = "0".repeat(64);
        let err_sha =
            apply_update_with(&bad_rel, &dir, &exe_path, |_, _, _, _| Ok(zip_buf.clone()))
                .unwrap_err();
        assert!(matches!(err_sha, UpdateError::Integrity(_)));
        assert_eq!(std::fs::read(&exe_path).unwrap(), b"MZold-exe");

        let (bad_mz_zip, bad_mz_rel) = make_zip_and_release(b"NOT_MZ");
        let err_mz = apply_update_with(&bad_mz_rel, &dir, &exe_path, |_, _, _, _| {
            Ok(bad_mz_zip.clone())
        })
        .unwrap_err();
        assert!(matches!(err_mz, UpdateError::Integrity(_)));
        assert_eq!(std::fs::read(&exe_path).unwrap(), b"MZold-exe");

        // Happy path replaces exe, removes .old, and preserves compact-runner.toml
        let pending =
            apply_update_with(&rel, &dir, &exe_path, |_, _, _, _| Ok(zip_buf.clone())).unwrap();
        assert_eq!(pending.exe, exe_path);
        assert_eq!(std::fs::read(&exe_path).unwrap(), b"MZnew-exe");
        assert_eq!(
            std::fs::read_to_string(&cfg_path).unwrap(),
            "auto_update = true\n"
        );
        assert!(!dir.join(format!("compact-runner.exe{OLD_SUFFIX}")).exists());
        assert!(!dir.join("compact-runner.exe.new").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn swap_executable_cleans_staged_on_missing_target_and_remove_stale_old_keeps_live_files() {
        let dir = std::env::temp_dir().join(format!("compact_stale_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let missing_exe = dir.join("missing.exe");
        assert!(swap_executable(&dir, &missing_exe, b"MZnew").is_err());
        assert!(!dir.join("missing.exe.new").exists());

        let live_exe = dir.join("compact-runner.exe");
        let cfg = dir.join("compact-runner.toml");
        let stale = dir.join(format!("compact-runner.exe{OLD_SUFFIX}"));
        std::fs::write(&live_exe, b"MZ").unwrap();
        std::fs::write(&cfg, "auto_update = true\n").unwrap();
        std::fs::write(&stale, b"old").unwrap();

        remove_stale_old_in(&dir);
        assert!(!stale.exists());
        assert!(live_exe.exists());
        assert!(cfg.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::parse_version;

    proptest! {
        #[test]
        fn versions_parse_with_or_without_v_and_missing_parts(
            major in any::<u64>(),
            minor in any::<u64>(),
            patch in any::<u64>(),
            prefix in prop::sample::select(vec!["", "v", "V", " v"]),
        ) {
            prop_assert_eq!(parse_version(&format!("{prefix}{major}.{minor}.{patch}")), Some((major, minor, patch)));
            prop_assert_eq!(parse_version(&format!("{prefix}{major}.{minor}")), Some((major, minor, 0)));
            prop_assert_eq!(parse_version(&format!("{prefix}{major}")), Some((major, 0, 0)));
            prop_assert_eq!(parse_version(&format!("{major}.{minor}.{patch}.1")), None);
        }

        #[test]
        fn version_order_is_numeric_not_textual(a in (0u64..1000, 0u64..1000, 0u64..1000), b in (0u64..1000, 0u64..1000, 0u64..1000)) {
            let pa = parse_version(&format!("{}.{}.{}", a.0, a.1, a.2)).unwrap();
            let pb = parse_version(&format!("{}.{}.{}", b.0, b.1, b.2)).unwrap();
            prop_assert_eq!(pa.cmp(&pb), a.cmp(&b));
        }
    }
}
