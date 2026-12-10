//! Auto-updater via GitHub Releases usando WinHTTP (TLS nativo e proxy automático do Windows).
//!
//! Fluxo de verificação e atualização segura:
//! - Verifica `https://api.github.com/repos/<repo>/releases/latest` numa thread logo ao abrir,
//!   com timeout curto (5 s); falhas de rede não travam nem bloqueiam o programa.
//! - Baixa o asset `*-win64.zip` apenas sobre HTTPS, confere o SHA-256 oficial (`digest` da API
//!   do GitHub) e o cabeçalho PE (`MZ`), extraindo **apenas** `compact-runner.exe` (nunca
//!   sobrescreve o `compact-runner.toml` do usuário).
//! - Faz troca atômica (`compact-runner.exe` -> `.old`, `.new` -> `compact-runner.exe`) com
//!   rollback em caso de erro e limpeza automática de `.old` na próxima abertura.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::sync::oneshot;

use crate::config::validate_update_repo;

#[cfg(windows)]
use windows::{
    Win32::Networking::WinHttp::{
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_DISABLE_REDIRECTS, WINHTTP_FLAG_SECURE,
        WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_LOCATION,
        WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen,
        WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
        WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
    },
    core::PCWSTR,
};

const EXE_NAME_IN_ZIP: &str = "compact-runner.exe";
const OLD_SUFFIX: &str = ".compact-runner-old";
const MAX_API_JSON: usize = 512 << 10; // 512 KiB
const MAX_ZIP_BYTES: usize = 64 << 20; // 64 MiB
const MAX_EXE_BYTES: usize = 64 << 20; // 64 MiB descompactados (o exe tem ~3 MB)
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

/// Falha do auto-updater, classificada pela etapa em que ocorreu: a TUI mostra rede como
/// "offline" e destaca pacote rejeitado ou falha de instalação (que antes também apareciam
/// como "offline / sem release").
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateError {
    /// Sem conexão, timeout, status HTTP, redirecionamento ou URL recusada (só HTTPS).
    Network(String),
    /// Resposta da API do GitHub ilegível ou release sem os dados exigidos.
    Release(String),
    /// Pacote baixado rejeitado: tamanho, SHA-256, ZIP ou executável inválido.
    Integrity(String),
    /// Falha local ao gravar ou trocar o executável.
    Install(String),
}

impl UpdateError {
    /// `true` para falhas que só significam "não deu para consultar agora".
    pub const fn is_offline(&self) -> bool {
        matches!(self, Self::Network(_) | Self::Release(_))
    }
}

impl std::fmt::Display for UpdateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Network(msg) => write!(f, "rede: {msg}"),
            Self::Release(msg) => write!(f, "release: {msg}"),
            Self::Integrity(msg) => write!(f, "pacote rejeitado: {msg}"),
            Self::Install(msg) => write!(f, "instalação: {msg}"),
        }
    }
}

impl std::error::Error for UpdateError {}

#[derive(Debug, Clone)]
pub struct PendingRestart {
    pub exe: PathBuf,
}

impl PendingRestart {
    /// Reabre a versão recém-atualizada no mesmo console.
    pub fn relaunch(self) -> std::io::Result<std::process::ExitStatus> {
        std::process::Command::new(&self.exe).spawn()?.wait()
    }
}

/// Versão atual (em builds debug, `COMPACT_RUNNER_UPDATE_AS` permite simular versão antiga).
pub fn current_version() -> String {
    #[cfg(debug_assertions)]
    if let Ok(v) = std::env::var("COMPACT_RUNNER_UPDATE_AS") {
        return v;
    }
    env!("CARGO_PKG_VERSION").to_owned()
}

/// Remove cópias antigas (`*.compact-runner-old`) deixadas por atualizações anteriores.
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

/// Dispara a verificação de atualização em thread dedicada via `oneshot` (zero polling na TUI).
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

/// Dispara download, verificação SHA-256 e troca atômica do executável via `oneshot`.
pub fn spawn_apply(release: ReleaseInfo) -> oneshot::Receiver<Result<PendingRestart, UpdateError>> {
    let (tx, rx) = oneshot::channel();
    let _ = std::thread::Builder::new()
        .name("compact-runner-update-apply".into())
        .spawn(move || {
            let res = std::panic::catch_unwind(|| apply_update(&release)).unwrap_or_else(|_| {
                Err(UpdateError::Install(
                    "falha inesperada ao aplicar atualização".to_owned(),
                ))
            });
            let _ = tx.send(res);
        });
    rx
}

// Os passos internos devolvem a mensagem em `String`; cada um pertence a uma única etapa, então
// a categoria do `UpdateError` é dada aqui, na fronteira.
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
    validate_update_repo(repo).map_err(|_| {
        UpdateError::Release("repositório de atualização não configurado".to_owned())
    })?;
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let body = fetch(&url, MAX_API_JSON, CHECK_TIMEOUT, true).map_err(UpdateError::Network)?;
    let json = std::str::from_utf8(&body)
        .map_err(|_| UpdateError::Release("resposta inválida do GitHub (UTF-8)".to_owned()))?;
    parse_release_json(json, current).map_err(UpdateError::Release)
}

fn apply_update(release: &ReleaseInfo) -> Result<PendingRestart, UpdateError> {
    let exe = std::env::current_exe()
        .map_err(|e| UpdateError::Install(format!("local do .exe desconhecido: {e}")))?;
    let dir = exe
        .parent()
        .ok_or_else(|| UpdateError::Install("diretório do .exe desconhecido".to_owned()))?;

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
    let new_exe_bytes = extract_exe_from_zip(&zip_bytes).map_err(UpdateError::Integrity)?;
    swap_executable(dir, target_exe, &new_exe_bytes).map_err(UpdateError::Install)?;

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
        .map_err(|_| "não foi possível ler a resposta do GitHub".to_owned())?;
    let tag = value["tag_name"]
        .as_str()
        .ok_or_else(|| "release sem tag_name".to_owned())?;
    let latest = parse_version(tag).ok_or_else(|| format!("versão inválida na release: {tag}"))?;
    let running =
        parse_version(current).ok_or_else(|| format!("versão local inválida: {current}"))?;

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
        .ok_or_else(|| "release sem pacote *-win64.zip".to_owned())?;

    let zip_url = asset["browser_download_url"]
        .as_str()
        .filter(|u| u.starts_with("https://"))
        .ok_or_else(|| "asset sem URL HTTPS".to_owned())?;

    let sha256 = asset["digest"]
        .as_str()
        .and_then(|d| d.strip_prefix("sha256:"))
        .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| "asset sem checksum sha256 publicado pelo GitHub".to_owned())?;

    Ok(Some(ReleaseInfo {
        version: format!("{}.{}.{}", latest.0, latest.1, latest.2),
        html_url: value["html_url"].as_str().unwrap_or_default().to_owned(),
        zip_url: zip_url.to_owned(),
        zip_size: asset["size"].as_u64().unwrap_or(0),
        sha256: sha256.to_ascii_lowercase(),
    }))
}

fn verify_sha256(bytes: &[u8], release: &ReleaseInfo) -> Result<(), String> {
    if release.zip_size != 0 && bytes.len() as u64 != release.zip_size {
        return Err(format!(
            "download incompleto ({} de {} bytes)",
            bytes.len(),
            release.zip_size
        ));
    }
    let digest = Sha256::digest(bytes);
    let mut hex_str = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(hex_str, "{b:02x}");
    }
    if hex_str != release.sha256 {
        return Err("checksum SHA-256 do pacote não confere com a release".to_owned());
    }
    Ok(())
}

pub(crate) fn extract_exe_from_zip(zip_bytes: &[u8]) -> Result<Vec<u8>, String> {
    let cursor = std::io::Cursor::new(zip_bytes);
    let mut archive = zip::ZipArchive::new(cursor)
        .map_err(|_| "arquivo baixado não é um ZIP válido".to_owned())?;

    for idx in 0..archive.len() {
        let mut entry = archive
            .by_index(idx)
            .map_err(|e| format!("falha ao ler entrada do ZIP: {e}"))?;
        if entry.is_dir() {
            continue;
        }
        let name = entry
            .name()
            .map_err(|e| format!("nome de entrada inválido no ZIP: {e}"))?
            .into_owned();
        let file_name = name.rsplit(['/', '\\']).next().unwrap_or(&name);
        if file_name.eq_ignore_ascii_case(EXE_NAME_IN_ZIP) {
            // O tamanho do cabeçalho do ZIP não é confiável (o fuzz achou malloc de 4 GB):
            // reserva e lê no máximo MAX_EXE_BYTES, e recusa o que passar disso (zip bomb).
            let declared = usize::try_from(entry.size()).unwrap_or(usize::MAX);
            let mut out = Vec::with_capacity(declared.min(MAX_EXE_BYTES));
            (&mut entry)
                .take(MAX_EXE_BYTES as u64 + 1)
                .read_to_end(&mut out)
                .map_err(|e| format!("falha ao extrair executável: {e}"))?;
            if out.len() > MAX_EXE_BYTES {
                return Err("executável dentro do pacote excede o tamanho máximo".to_owned());
            }
            if !out.starts_with(b"MZ") {
                return Err("arquivo extraído não é um executável Windows válido (MZ)".to_owned());
            }
            return Ok(out);
        }
    }

    Err(format!(
        "{EXE_NAME_IN_ZIP} não encontrado dentro do pacote da release"
    ))
}

fn swap_executable(dir: &Path, target_exe: &Path, new_bytes: &[u8]) -> Result<(), String> {
    let file_name = target_exe
        .file_name()
        .ok_or_else(|| "nome do executável inválido".to_owned())?
        .to_string_lossy();
    let staged = dir.join(format!("{file_name}.new"));
    let old = dir.join(format!("{file_name}{OLD_SUFFIX}"));

    std::fs::write(&staged, new_bytes)
        .map_err(|e| format!("falha ao gravar {}: {e}", staged.display()))?;

    let _ = std::fs::remove_file(&old);
    if let Err(err) = std::fs::rename(target_exe, &old) {
        let _ = std::fs::remove_file(&staged);
        return Err(format!("falha ao mover executável atual: {err}"));
    }

    if let Err(err) = std::fs::rename(&staged, target_exe) {
        // Rollback para nunca deixar o usuário sem o .exe
        let _ = std::fs::rename(&old, target_exe);
        let _ = std::fs::remove_file(&staged);
        return Err(format!("falha ao ativar novo executável: {err}"));
    }

    let _ = std::fs::remove_file(&old);
    Ok(())
}

// -----------------------------------------------------------------------------
// WinHTTP (HTTPS-only, manual redirect loop up to 5 hops)

fn split_https_url(url: &str) -> Result<(&str, &str), String> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| format!("URL não é HTTPS: {url}"))?;
    let (host, path) = rest.find('/').map_or((rest, "/"), |i| rest.split_at(i));
    if host.is_empty() || host.contains(['@', ':']) {
        return Err(format!("host inválido em {url}"));
    }
    Ok((host, path))
}

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
struct WinHttpHandle(*mut core::ffi::c_void);

#[cfg(windows)]
impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Handle opened by WinHTTP and closed exactly once.
            let _ = unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}

struct HttpResponse {
    status: u32,
    location: Option<String>,
    body: Vec<u8>,
}

fn follow_redirects<F>(
    url: &str,
    max_bytes: usize,
    timeout: Duration,
    github_api_headers: bool,
    mut fetch_once: F,
) -> Result<Vec<u8>, String>
where
    F: FnMut(&str, usize, Duration, bool) -> Result<HttpResponse, String>,
{
    let mut current = url.to_owned();
    for hop in 0..=5 {
        let resp = fetch_once(&current, max_bytes, timeout, github_api_headers && hop == 0)?;
        match resp.status {
            200 => return Ok(resp.body),
            300..=399 => {
                current = resp
                    .location
                    .ok_or_else(|| "redirecionamento sem cabeçalho Location".to_owned())?;
            }
            code => return Err(format!("HTTP {code}")),
        }
    }
    Err("muitos redirecionamentos HTTP".to_owned())
}

#[cfg(windows)]
fn http_get_once(
    url: &str,
    max_bytes: usize,
    timeout: Duration,
    github_api_headers: bool,
) -> Result<HttpResponse, String> {
    let (host, path) = split_https_url(url)?;
    let ms = i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX);
    let agent = wide(concat!("compact-runner/", env!("CARGO_PKG_VERSION")));
    let (h, p, get) = (wide(host), wide(path), wide("GET"));

    // SAFETY: Null-terminated UTF-16 agent; returned handle is owned by WinHttpHandle.
    let session = WinHttpHandle(unsafe {
        WinHttpOpen(
            PCWSTR(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    });
    if session.0.is_null() {
        return Err(format!(
            "WinHttpOpen: {}",
            windows::core::Error::from_thread()
        ));
    }

    // SAFETY: `session.0` is a valid WinHTTP session handle.
    unsafe { WinHttpSetTimeouts(session.0, ms, ms, ms, ms) }.map_err(|e| e.to_string())?;

    // SAFETY: `session.0` is valid and `h` is null-terminated UTF-16.
    let conn = WinHttpHandle(unsafe { WinHttpConnect(session.0, PCWSTR(h.as_ptr()), 443, 0) });
    if conn.0.is_null() {
        return Err(format!("{host}: {}", windows::core::Error::from_thread()));
    }

    // SAFETY: `conn.0` is valid and strings are null-terminated UTF-16.
    let req = WinHttpHandle(unsafe {
        WinHttpOpenRequest(
            conn.0,
            PCWSTR(get.as_ptr()),
            PCWSTR(p.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        )
    });
    if req.0.is_null() {
        return Err(format!("{url}: {}", windows::core::Error::from_thread()));
    }

    let disable_redirects = WINHTTP_DISABLE_REDIRECTS.to_le_bytes();
    // SAFETY: `req.0` is valid and buffer length matches DWORD option size.
    unsafe {
        WinHttpSetOption(
            Some(req.0),
            WINHTTP_OPTION_DISABLE_FEATURE,
            Some(&disable_redirects),
        )
    }
    .map_err(|e| e.to_string())?;

    let extra_headers = if github_api_headers {
        Some(wide(
            "Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2022-11-28\r\n",
        ))
    } else {
        None
    };

    // SAFETY: `req.0` is valid; header slice (when present) excludes trailing null via slice len.
    unsafe {
        WinHttpSendRequest(
            req.0,
            extra_headers.as_deref().map(|v| &v[..v.len() - 1]),
            None,
            0,
            0,
            0,
        )
    }
    .map_err(|e| format!("{host}: {e}"))?;

    // SAFETY: `req.0` has been sent.
    unsafe { WinHttpReceiveResponse(req.0, std::ptr::null_mut()) }
        .map_err(|e| format!("{host}: {e}"))?;

    let mut status = 0u32;
    let mut len = 4u32;
    // SAFETY: `req.0` has received headers; local u32 buffer matches NUMBER flag.
    unsafe {
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&raw mut status).cast()),
            &raw mut len,
            std::ptr::null_mut(),
        )
    }
    .map_err(|e| e.to_string())?;

    if (300..400).contains(&status) {
        let mut buf = vec![0u16; 2048];
        let mut bytes = (buf.len() * 2) as u32;
        // SAFETY: `req.0` is valid and `buf` byte length is passed in `bytes`.
        let location = if unsafe {
            WinHttpQueryHeaders(
                req.0,
                WINHTTP_QUERY_LOCATION,
                PCWSTR::null(),
                Some(buf.as_mut_ptr().cast()),
                &raw mut bytes,
                std::ptr::null_mut(),
            )
        }
        .is_ok()
        {
            Some(String::from_utf16_lossy(
                &buf[..(bytes as usize / 2).min(buf.len())],
            ))
        } else {
            None
        };
        return Ok(HttpResponse {
            status,
            location,
            body: Vec::new(),
        });
    }

    if status != 200 {
        return Ok(HttpResponse {
            status,
            location: None,
            body: Vec::new(),
        });
    }

    let mut body = Vec::new();
    let mut chunk = vec![0u8; 64 << 10];
    loop {
        let mut read = 0u32;
        // SAFETY: `req.0` is valid and `chunk` length matches `chunk.len() as u32`.
        unsafe {
            WinHttpReadData(
                req.0,
                chunk.as_mut_ptr().cast(),
                chunk.len() as u32,
                &raw mut read,
            )
        }
        .map_err(|e| format!("{host}: {e}"))?;
        if read == 0 {
            break;
        }
        if body.len().saturating_add(read as usize) > max_bytes {
            return Err(format!("resposta excedeu limite de {max_bytes} bytes"));
        }
        body.extend_from_slice(&chunk[..read as usize]);
    }

    Ok(HttpResponse {
        status,
        location: None,
        body,
    })
}

#[cfg(windows)]
fn http_get(
    url: &str,
    max_bytes: usize,
    timeout: Duration,
    github_api_headers: bool,
) -> Result<Vec<u8>, String> {
    follow_redirects(url, max_bytes, timeout, github_api_headers, http_get_once)
}

#[cfg(not(windows))]
fn http_get(
    _url: &str,
    _max_bytes: usize,
    _timeout: Duration,
    _github_api_headers: bool,
) -> Result<Vec<u8>, String> {
    Err("auto-updater disponível apenas no Windows".to_owned())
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
        assert!(UpdateError::Release("release sem tag_name".to_owned()).is_offline());
        let bad = UpdateError::Integrity("checksum SHA-256 não confere".to_owned());
        assert!(!bad.is_offline());
        assert_eq!(
            bad.to_string(),
            "pacote rejeitado: checksum SHA-256 não confere"
        );
        assert!(!UpdateError::Install("x".to_owned()).is_offline());
        // Repositório vazio cai como release indisponível, sem tocar a rede.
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
            writer.finish().unwrap();
        }

        let digest = Sha256::digest(&zip_buf);
        let mut hex = String::new();
        for b in digest {
            use std::fmt::Write as _;
            let _ = write!(hex, "{b:02x}");
        }

        let rel = ReleaseInfo {
            version: "0.2.0".to_owned(),
            html_url: String::new(),
            zip_url: "https://example.com/a.zip".to_owned(),
            zip_size: zip_buf.len() as u64,
            sha256: hex,
        };

        verify_sha256(&zip_buf, &rel).unwrap();
        let exe = extract_exe_from_zip(&zip_buf).unwrap();
        assert_eq!(exe, b"MZfake-pe-binary");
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
        let digest = Sha256::digest(&zip_buf);
        let mut hex = String::with_capacity(64);
        for b in digest {
            use std::fmt::Write as _;
            let _ = write!(hex, "{b:02x}");
        }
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
            |url, _, _, gh_headers| {
                seen.push((url.to_owned(), gh_headers));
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
                (
                    "https://api.github.com/repos/a/b/releases/latest".to_owned(),
                    true
                ),
                (
                    "https://objects.githubusercontent.com/pkg.zip".to_owned(),
                    false
                ),
            ]
        );

        let missing_loc =
            follow_redirects("https://a/b", 64, CHECK_TIMEOUT, false, |_, _, _, _| {
                Ok(HttpResponse {
                    status: 301,
                    location: None,
                    body: Vec::new(),
                })
            })
            .unwrap_err();
        assert!(missing_loc.contains("Location"));

        let too_many = follow_redirects("https://a/b", 64, CHECK_TIMEOUT, false, |_, _, _, _| {
            Ok(HttpResponse {
                status: 302,
                location: Some("https://a/next".to_owned()),
                body: Vec::new(),
            })
        })
        .unwrap_err();
        assert!(too_many.contains("redirecionamentos"));

        let http_err = follow_redirects("https://a/b", 64, CHECK_TIMEOUT, false, |_, _, _, _| {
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
