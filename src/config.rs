use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};

use crate::i18n::{LanguageSetting, tr, trf};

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
#[serde(deny_unknown_fields)]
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

/// Rule for one specific folder in the configuration (`[[folders]]`).
///
/// Applies to the folder and all its subfolders; among nested rules the most specific wins.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FolderRule {
    pub path: PathBuf,
    pub algorithm: Algorithm,
}

/// Unknown keys are rejected (`deny_unknown_fields`): a typo such as `exludes` cannot
/// silently empty the exclusions and queue `C:\Windows`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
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
    /// File cache (ADR 0007): only new or changed files go to `compact.exe`.
    #[serde(default = "default_true")]
    pub file_cache: bool,
    #[serde(default)]
    pub use_compact_os_for_windows: bool,
    pub drives: Vec<DriveConfig>,
    #[serde(default)]
    pub folders: Vec<FolderRule>,
    /// Interface language: `auto` (Windows display language), `en-US` or `pt-BR`.
    #[serde(default)]
    pub language: LanguageSetting,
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
            .with_context(|| trf!("Could not read the configuration at {0}", path.display()))?;
        let cfg: Self = toml::from_str(&content)
            .with_context(|| trf!("Invalid configuration at {0}", path.display()))?;
        cfg.validate()
            .with_context(|| trf!("Invalid configuration at {0}", path.display()))?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<()> {
        if self.drives.is_empty() && self.folders.is_empty() {
            bail!(
                "{}",
                tr(
                    "The configuration must define at least one drive in [[drives]] or folder in [[folders]]."
                )
            );
        }
        let mut seen = Vec::with_capacity(self.drives.len());
        for drive in &self.drives {
            let letter = drive.normalized_letter()?;
            if seen.contains(&letter) {
                bail!(
                    "{}",
                    trf!("Duplicate drive in the configuration: {0}:", letter)
                );
            }
            seen.push(letter);
        }

        let mut seen_rules: Vec<String> = Vec::with_capacity(self.folders.len());
        for rule in &self.folders {
            let shown = rule.path.display();
            let key = normalize_path_key(&rule.path.to_string_lossy());
            let Some(letter) = drive_letter_from_path(&rule.path) else {
                bail!(
                    "{}",
                    trf!(
                        "[[folders]] rule without a drive letter: '{0}' (e.g. C:\\Games)",
                        shown
                    )
                );
            };
            let root = format!("{}:", letter.to_ascii_lowercase());
            if key != root && !key.starts_with(&format!("{root}\\")) {
                bail!(
                    "{}",
                    trf!(
                        "[[folders]] rule with a drive-relative path: '{0}' (e.g. C:\\Games)",
                        shown
                    )
                );
            }
            if seen_rules.contains(&key) {
                bail!("{}", trf!("Duplicate [[folders]] rule: '{0}'", shown));
            }
            seen_rules.push(key);
        }

        validate_update_repo(&self.update_repo)?;
        Ok(())
    }

    pub fn write_default_file(path: &Path) -> Result<()> {
        fs::write(path, DEFAULT_CONFIG_TOML)
            .with_context(|| trf!("Could not write the default file at {0}", path.display()))
    }

    /// Resolves the preferred compression algorithm for an arbitrary folder path:
    /// 1. Rule in `[[folders]]` for the path itself or one of its parents (the most specific,
    ///    i.e. longest, matching rule wins)
    /// 2. Matching drive letter in `[[drives]]` (e.g. `C:\...` -> `XPRESS4K`, `D:\...` -> `LZX`)
    /// 3. `default_single_folder_algorithm`
    pub fn algorithm_for_path(&self, path: &Path) -> Algorithm {
        if let Some(rule) = self.folder_rule_for(path) {
            return rule.algorithm;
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

    /// The most specific `[[folders]]` rule covering `path` (the path itself or a parent).
    pub fn folder_rule_for(&self, path: &Path) -> Option<&FolderRule> {
        let key = normalize_path_key(&path.to_string_lossy());
        self.folders
            .iter()
            .filter_map(|rule| {
                let rule_key = normalize_path_key(&rule.path.to_string_lossy());
                path_is_within(&key, &rule_key).then_some((rule_key.len(), rule))
            })
            .max_by_key(|(len, _)| *len)
            .map(|(_, rule)| rule)
    }
}

/// Comparison key for Windows paths: no `\\?\` prefix, `\` separators, no trailing separator,
/// no trailing spaces in any component (Win32 drops them, so `C:\Foo \Bar` is `C:\Foo\Bar`),
/// ASCII lowercase (NTFS is case-insensitive). `C:\` becomes `c:`.
pub fn normalize_path_key(raw: &str) -> String {
    let trimmed = raw.trim();
    let unprefixed = trimmed.strip_prefix(r"\\?\").unwrap_or(trimmed);
    unprefixed
        .replace('/', "\\")
        .split('\\')
        .map(|part| part.trim_end_matches(' '))
        .collect::<Vec<_>>()
        .join("\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

/// `true` when `path_key` is `ancestor_key` itself or lies below it (on a component boundary,
/// so `c:\programs2` is not inside `c:\programs`). Both must come from [`normalize_path_key`].
pub fn path_is_within(path_key: &str, ancestor_key: &str) -> bool {
    !ancestor_key.is_empty()
        && path_key
            .strip_prefix(ancestor_key)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('\\'))
}

/// `update_repo` must look like `owner/repo` (GitHub's allowed characters): it ends up in the
/// URL the elevated updater downloads from.
pub fn validate_update_repo(repo: &str) -> Result<()> {
    let valid_part = |part: &str| {
        !part.is_empty()
            && part != "."
            && part != ".."
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    match repo.split_once('/') {
        Some((owner, name)) if valid_part(owner) && valid_part(name) => Ok(()),
        _ => bail!(
            "{}",
            trf!(
                "Invalid update_repo: '{0}' (use the owner/repository format)",
                repo
            )
        ),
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
        _ => bail!(
            "{}",
            trf!("Invalid drive letter: '{0}' (e.g. C, D, E, F)", raw)
        ),
    }
}

pub fn drive_root(letter: char) -> PathBuf {
    PathBuf::from(format!("{letter}:\\"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_parses_with_expected_drives_and_updater() {
        let cfg = AppConfig::default();
        cfg.validate().unwrap();
        assert!(cfg.auto_update);
        assert_eq!(cfg.drives.len(), 4);
        assert_eq!(cfg.drives[0].normalized_letter().unwrap(), 'C');
        assert_eq!(cfg.drives[0].algorithm, Algorithm::Xpress4k);
        assert!(cfg.drives[0].excludes.iter().any(|e| e == "Windows"));
        // Modding, Programs and SteamGames left the exclusions and use LZX through [[folders]].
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
    fn folder_rules_cover_subfolders_and_most_specific_rule_wins() {
        let mut cfg = AppConfig::default();
        cfg.folders.push(FolderRule {
            path: PathBuf::from(r"C:\Programs\Leve"),
            algorithm: Algorithm::Xpress8k,
        });

        // A subfolder of C:\Programs inherits LZX from the parent rule (it used to fall back to the drive's XPRESS4K).
        assert_eq!(
            cfg.algorithm_for_path(Path::new(r"C:\Programs\Sub\Mais")),
            Algorithm::Lzx
        );
        // The most specific rule wins, for its descendants too.
        assert_eq!(
            cfg.algorithm_for_path(Path::new(r"c:/programs/leve/x/")),
            Algorithm::Xpress8k
        );
        assert_eq!(
            cfg.algorithm_for_path(Path::new(r"\\?\C:\Programs\Leve")),
            Algorithm::Xpress8k
        );
        // Matches only on a component boundary: C:\Programs2 is not inside C:\Programs.
        assert_eq!(
            cfg.algorithm_for_path(Path::new(r"C:\Programs2")),
            Algorithm::Xpress4k
        );
    }

    #[test]
    fn path_is_within_respects_component_boundaries() {
        assert!(path_is_within(r"c:\a\b", r"c:\a"));
        assert!(path_is_within(r"c:\a", r"c:\a"));
        assert!(path_is_within(r"c:\a", "c:"));
        assert!(!path_is_within(r"c:\ab", r"c:\a"));
        assert!(!path_is_within(r"c:\a", r"c:\a\b"));
        assert!(!path_is_within(r"c:\a", ""));
        assert_eq!(normalize_path_key(r" \\?\C:\Jogos\ "), r"c:\jogos");
        assert_eq!(normalize_path_key("C:/"), "c:");
        assert_eq!(
            normalize_path_key(r"C:\Programs \Foo \"),
            r"c:\programs\foo"
        );
    }

    #[test]
    fn unknown_keys_are_rejected_instead_of_silently_ignored() {
        // `exludes` (a typo) used to leave the exclusions empty and C:\Windows queued.
        let typo =
            "[[drives]]\nletter = \"C\"\nalgorithm = \"XPRESS4K\"\nexludes = [\"Windows\"]\n";
        let err = toml::from_str::<AppConfig>(typo).unwrap_err().to_string();
        assert!(err.contains("exludes"), "{err}");

        let top_level = "auto_updat = false\n[[drives]]\nletter = \"C\"\nalgorithm = \"LZX\"\n";
        assert!(toml::from_str::<AppConfig>(top_level).is_err());

        let rule = "[[folders]]\npath = 'C:\\x'\nalgoritm = 'LZX'\nalgorithm = 'LZX'\n";
        assert!(toml::from_str::<AppConfig>(rule).is_err());
    }

    #[test]
    fn validate_rejects_bad_folder_rules_and_update_repo() {
        let with_rule = |path: &str| {
            let mut cfg = AppConfig::default();
            cfg.folders.push(FolderRule {
                path: PathBuf::from(path),
                algorithm: Algorithm::Lzx,
            });
            cfg.validate()
        };
        assert!(with_rule(r"D:\Jogos").is_ok());
        assert!(with_rule("E:").is_ok());
        assert!(with_rule(r"Jogos\Steam").is_err());
        assert!(with_rule(r"C:Jogos").is_err());
        // Duplicate of C:\Programs (already in the defaults), spelled differently.
        assert!(with_rule(r"c:/programs/").is_err());

        for (repo, ok) in [
            ("Guilherme-Weber/compact-runner", true),
            ("dono/repo.rs", true),
            ("dono", false),
            ("dono/repo/extra", false),
            ("../repo", false),
            ("dono/repo?x=1", false),
            ("", false),
        ] {
            let cfg = AppConfig {
                update_repo: repo.to_owned(),
                ..AppConfig::default()
            };
            assert_eq!(cfg.validate().is_ok(), ok, "{repo}");
        }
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

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::{normalize_drive_letter, normalize_path_key, path_is_within, validate_update_repo};

    /// One path component as Windows folders are usually named.
    fn component() -> impl Strategy<Value = String> {
        "[A-Za-z0-9_][A-Za-z0-9 _.-]{0,11}[A-Za-z0-9_]?"
    }

    /// `C:\a\b` with `parts` components, in random case.
    fn windows_path_with(parts: std::ops::Range<usize>) -> impl Strategy<Value = String> {
        ("[A-Za-z]", prop::collection::vec(component(), parts))
            .prop_map(|(letter, parts)| format!("{letter}:\\{}", parts.join("\\")))
    }

    fn windows_path() -> impl Strategy<Value = String> {
        windows_path_with(0..4)
    }

    /// `owner/name` with GitHub's characters, never `.` or `..`.
    fn repo_part() -> impl Strategy<Value = String> {
        "[A-Za-z0-9_-][A-Za-z0-9_.-]{0,15}"
    }

    proptest! {
        #[test]
        fn path_key_ignores_case_separators_prefix_and_trailing_slash(path in windows_path()) {
            let key = normalize_path_key(&path);
            prop_assert_eq!(&normalize_path_key(&key), &key);
            prop_assert_eq!(&normalize_path_key(&path.to_ascii_uppercase()), &key);
            prop_assert_eq!(&normalize_path_key(&path.replace('\\', "/")), &key);
            prop_assert_eq!(&normalize_path_key(&format!("{path}\\")), &key);
            prop_assert_eq!(&normalize_path_key(&format!(r"\\?\{path}")), &key);
        }

        #[test]
        fn a_path_is_within_itself_and_its_ancestors(
            base in windows_path(),
            rest in prop::collection::vec(component(), 1..4),
        ) {
            let base_key = normalize_path_key(&base);
            let child_key = normalize_path_key(&format!("{base}\\{}", rest.join("\\")));
            prop_assert!(path_is_within(&base_key, &base_key));
            prop_assert!(path_is_within(&child_key, &base_key));
            prop_assert!(!path_is_within(&base_key, &child_key));
        }

        #[test]
        fn a_longer_sibling_name_is_not_within(base in windows_path_with(1..4), suffix in "[a-z0-9]{1,4}") {
            let base_key = normalize_path_key(&base);
            let sibling_key = normalize_path_key(&format!("{base}{suffix}"));
            prop_assert!(!path_is_within(&sibling_key, &base_key));
        }

        #[test]
        fn drive_letter_accepts_any_decoration(
            letter in "[A-Za-z]",
            tail in prop::sample::select(vec!["", ":", ":\\", ":/", "\\", " "]),
            pad in " {0,2}",
        ) {
            let parsed = normalize_drive_letter(&format!("{pad}{letter}{tail}{pad}")).unwrap();
            prop_assert_eq!(parsed, letter.chars().next().unwrap().to_ascii_uppercase());
        }

        #[test]
        fn update_repo_accepts_owner_slash_name(owner in repo_part(), name in repo_part()) {
            let repo = format!("{owner}/{name}");
            prop_assert!(validate_update_repo(&repo).is_ok());
        }

        #[test]
        fn update_repo_rejects_characters_outside_the_github_set(
            owner in repo_part(),
            name in repo_part(),
            bad in prop::sample::select(vec!['/', ':', '?', '#', '@', ' ', '%', '\\', '\u{e9}']),
            at in any::<prop::sample::Index>(),
        ) {
            let mut chars: Vec<char> = name.chars().collect();
            chars.insert(at.index(chars.len() + 1), bad);
            let name: String = chars.into_iter().collect();
            let repo = format!("{owner}/{name}");
            prop_assert!(validate_update_repo(&repo).is_err());
        }
    }
}
