use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};

pub const DEFAULT_CONFIG_FILENAME: &str = "compact-runner.toml";

pub const DEFAULT_CONFIG_TOML: &str = include_str!("../compact-runner.toml");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
pub enum Algorithm {
    #[serde(rename = "XPRESS4K")]
    #[value(name = "XPRESS4K", alias = "xpress4k")]
    Xpress4k,
    #[serde(rename = "XPRESS8K")]
    #[value(name = "XPRESS8K", alias = "xpress8k")]
    Xpress8k,
    #[serde(rename = "XPRESS16K")]
    #[value(name = "XPRESS16K", alias = "xpress16k")]
    Xpress16k,
    #[serde(rename = "LZX")]
    #[value(name = "LZX", alias = "lzx")]
    Lzx,
}

impl Algorithm {
    pub const fn as_compact_arg(self) -> &'static str {
        match self {
            Self::Xpress4k => "XPRESS4K",
            Self::Xpress8k => "XPRESS8K",
            Self::Xpress16k => "XPRESS16K",
            Self::Lzx => "LZX",
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::Xpress4k => Self::Xpress8k,
            Self::Xpress8k => Self::Xpress16k,
            Self::Xpress16k => Self::Lzx,
            Self::Lzx => Self::Xpress4k,
        }
    }
}

impl fmt::Display for Algorithm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_compact_arg())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriveConfig {
    pub letter: String,
    pub algorithm: Algorithm,
    #[serde(default)]
    pub excludes: Vec<String>,
}

impl DriveConfig {
    /// Extracts a normalized uppercase ASCII drive letter (e.g. `"c:"` -> `'C'`).
    pub fn normalized_letter(&self) -> Result<char> {
        normalize_drive_letter(&self.letter)
    }
}

/// Regra específica para uma pasta individual na configuração (`[[folders]]`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FolderRule {
    pub path: PathBuf,
    pub algorithm: Algorithm,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default = "default_true")]
    pub auto_update: bool,
    #[serde(default = "default_update_repo")]
    pub update_repo: String,
    #[serde(default = "default_single_folder_alg")]
    pub default_single_folder_algorithm: Algorithm,
    #[serde(default = "default_global_excludes")]
    pub global_excludes: Vec<String>,
    #[serde(default = "default_true")]
    pub skip_reparse_points: bool,
    #[serde(default)]
    pub use_compact_os_for_windows: bool,
    pub drives: Vec<DriveConfig>,
    #[serde(default)]
    pub folders: Vec<FolderRule>,
}

fn default_update_repo() -> String {
    "Guilherme-Weber/compact-runner".to_owned()
}

const fn default_single_folder_alg() -> Algorithm {
    Algorithm::Lzx
}

fn default_global_excludes() -> Vec<String> {
    vec![
        "$Recycle.Bin".to_owned(),
        "System Volume Information".to_owned(),
        "Recovery".to_owned(),
        "Config.Msi".to_owned(),
        "MSOCache".to_owned(),
    ]
}

const fn default_true() -> bool {
    true
}

impl Default for AppConfig {
    fn default() -> Self {
        toml::from_str(DEFAULT_CONFIG_TOML).expect("built-in default TOML must be valid")
    }
}

/// Path to `compact-runner.toml` inside the executable's own directory.
pub fn exe_config_path() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(DEFAULT_CONFIG_FILENAME)))
}

impl AppConfig {
    /// Loads configuration from an explicit `--config` path or `<exe_dir>\compact-runner.toml`.
    ///
    /// When no explicit path is given and `<exe_dir>\compact-runner.toml` does not exist yet,
    /// the default file is automatically created next to the executable so the user can edit
    /// folders and exclusions directly in the exe's folder.
    pub fn load(explicit_path: Option<&Path>) -> Result<(Self, Option<PathBuf>)> {
        if let Some(path) = explicit_path {
            let cfg = Self::read_and_validate(path)?;
            return Ok((cfg, Some(path.to_path_buf())));
        }

        if let Some(exe_cfg) = exe_config_path() {
            if exe_cfg.is_file() {
                let cfg = Self::read_and_validate(&exe_cfg)?;
                return Ok((cfg, Some(exe_cfg)));
            }

            // Auto-create default config in the exe directory on first launch
            if Self::write_default_file(&exe_cfg).is_ok() {
                let cfg = Self::read_and_validate(&exe_cfg)?;
                return Ok((cfg, Some(exe_cfg)));
            }
        }

        // Fallback: CWD (useful if exe dir is read-only)
        let cwd_candidate = PathBuf::from(DEFAULT_CONFIG_FILENAME);
        if cwd_candidate.is_file() {
            let cfg = Self::read_and_validate(&cwd_candidate)?;
            return Ok((cfg, Some(cwd_candidate)));
        }

        Ok((Self::default(), None))
    }

    fn read_and_validate(path: &Path) -> Result<Self> {
        let content = fs::read_to_string(path)
            .with_context(|| format!("Falha ao ler configuração em {}", path.display()))?;
        let cfg: Self = toml::from_str(&content)
            .with_context(|| format!("Erro de sintaxe TOML em {}", path.display()))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<()> {
        if self.drives.is_empty() && self.folders.is_empty() {
            bail!(
                "A configuração precisa definir ao menos um disco em [[drives]] ou pasta em [[folders]]."
            );
        }
        let mut seen = Vec::with_capacity(self.drives.len());
        for drive in &self.drives {
            let letter = drive.normalized_letter()?;
            if seen.contains(&letter) {
                bail!("Disco duplicado na configuração: {letter}:");
            }
            seen.push(letter);
        }
        Ok(())
    }

    pub fn write_default_file(path: &Path) -> Result<()> {
        fs::write(path, DEFAULT_CONFIG_TOML)
            .with_context(|| format!("Falha ao escrever arquivo padrão em {}", path.display()))
    }

    /// Resolves the preferred compression algorithm for an arbitrary folder path:
    /// 1. Explicit rule in `[[folders]]` (exact or parent match)
    /// 2. Matching drive letter in `[[drives]]` (e.g. `C:\...` -> `XPRESS4K`, `D:\...` -> `LZX`)
    /// 3. `default_single_folder_algorithm`
    pub fn algorithm_for_path(&self, path: &Path) -> Algorithm {
        let norm_input = path
            .to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_ascii_lowercase();

        for rule in &self.folders {
            let norm_rule = rule
                .path
                .to_string_lossy()
                .trim_end_matches(['\\', '/'])
                .to_ascii_lowercase();
            if !norm_rule.is_empty() && norm_input == norm_rule {
                return rule.algorithm;
            }
        }

        if let Some(letter) = drive_letter_from_path(path) {
            for d in &self.drives {
                if d.normalized_letter().ok() == Some(letter) {
                    return d.algorithm;
                }
            }
        }

        self.default_single_folder_algorithm
    }
}

pub fn drive_letter_from_path(path: &Path) -> Option<char> {
    let raw = path.to_string_lossy();
    let s = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let mut chars = s.chars();
    let ch = chars.next()?;
    (ch.is_ascii_alphabetic() && chars.next() == Some(':')).then(|| ch.to_ascii_uppercase())
}

pub fn normalize_drive_letter(raw: &str) -> Result<char> {
    let trimmed = raw.trim().trim_end_matches(['\\', '/', ':']);
    let mut chars = trimmed.chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) if ch.is_ascii_alphabetic() => Ok(ch.to_ascii_uppercase()),
        _ => bail!("Letra de unidade inválida: '{raw}' (use ex.: C, D, E, F)"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_parses_with_expected_drives_and_updater() {
        let cfg = AppConfig::default();
        assert!(cfg.auto_update);
        assert_eq!(cfg.drives.len(), 4);
        assert_eq!(cfg.drives[0].normalized_letter().unwrap(), 'C');
        assert_eq!(cfg.drives[0].algorithm, Algorithm::Xpress4k);
        assert!(cfg.drives[0].excludes.iter().any(|e| e == "Windows"));
        // Modding, Programs e SteamGames saem das exclusões e vão para LZX via [[folders]].
        for name in ["Modding", "Programs", "SteamGames"] {
            assert!(!cfg.drives[0].excludes.iter().any(|e| e == name));
            assert_eq!(
                cfg.algorithm_for_path(&Path::new(r"C:\").join(name)),
                Algorithm::Lzx
            );
        }
        assert_eq!(
            cfg.algorithm_for_path(Path::new(r"C:\Users")),
            Algorithm::Xpress4k
        );
        assert_eq!(cfg.drives[1].algorithm, Algorithm::Lzx);
        assert_eq!(cfg.drives[2].algorithm, Algorithm::Lzx);
        assert_eq!(cfg.drives[3].algorithm, Algorithm::Lzx);
    }

    #[test]
    fn algorithm_for_path_matches_drive_and_custom_folder_rules() {
        let mut cfg = AppConfig::default();
        cfg.folders.push(FolderRule {
            path: PathBuf::from(r"C:\SteamGames\Special"),
            algorithm: Algorithm::Lzx,
        });

        assert_eq!(
            cfg.algorithm_for_path(Path::new(r"C:\Users\Demo")),
            Algorithm::Xpress4k
        );
        assert_eq!(
            cfg.algorithm_for_path(Path::new(r"D:\Games\Teste")),
            Algorithm::Lzx
        );
        assert_eq!(
            cfg.algorithm_for_path(Path::new(r"C:\SteamGames\Special")),
            Algorithm::Lzx
        );
        assert_eq!(
            cfg.algorithm_for_path(Path::new(r"Z:\Other")),
            Algorithm::Lzx
        );
    }

    #[test]
    fn normalize_drive_letter_handles_variants() {
        assert_eq!(normalize_drive_letter("c").unwrap(), 'C');
        assert_eq!(normalize_drive_letter("D:\\").unwrap(), 'D');
        assert_eq!(normalize_drive_letter(" e: ").unwrap(), 'E');
        assert!(normalize_drive_letter("CD").is_err());
        assert!(normalize_drive_letter("1:").is_err());
    }
}
