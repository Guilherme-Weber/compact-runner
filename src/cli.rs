use std::path::PathBuf;

use clap::Parser;

use crate::config::{Algorithm, normalize_drive_letter};
use crate::i18n::LanguageSetting;

fn parse_drive_letter(raw: &str) -> std::result::Result<char, String> {
    normalize_drive_letter(raw).map_err(|e| e.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchMode {
    InitConfig,
    DryRun,
    NonInteractiveError,
    InteractiveMenu,
    DirectRun { use_plain: bool },
}

/// Runs `compact.exe` on Windows in parallel per drive, with a TUI and a final report.
#[derive(Debug, Parser)]
#[command(name = "compact-runner", version, about)]
pub struct CliArgs {
    /// Path of the TOML configuration file (default: `compact-runner.toml` next to the .exe).
    #[arg(short, long)]
    pub config: Option<PathBuf>,

    /// Writes the default `compact-runner.toml` next to the .exe (or at --config) and exits.
    #[arg(long)]
    pub init_config: bool,

    /// Runs only these configured drives (e.g. --drives C,D).
    #[arg(short, long, value_delimiter = ',', value_parser = parse_drive_letter)]
    pub drives: Option<Vec<char>>,

    /// Skips the start menu and compresses every configured folder.
    #[arg(long)]
    pub run_all: bool,

    /// Skips the start menu and uncompresses (`compact /U /S /A /I /EXE`) the folders in `excludes`.
    #[arg(long)]
    pub uncompact_excluded: bool,

    /// Only lists the folders and commands that would run; compresses nothing.
    #[arg(short = 'n', long)]
    pub dry_run: bool,

    /// Ignores the file cache for this run: every file goes to compact.exe (the cache is rewritten).
    #[arg(long)]
    pub rescan: bool,

    /// Passes /F to recompress files that are already compressed.
    #[arg(short, long)]
    pub force: bool,

    /// Plain line output instead of the TUI.
    #[arg(long)]
    pub no_tui: bool,

    /// Skips the update check at start.
    #[arg(long)]
    pub no_update: bool,

    /// Exports the final report (.json for JSON, any other extension for text).
    #[arg(long)]
    pub export: Option<PathBuf>,

    /// Uses `compact /CompactOS:always` for C:\Windows.
    #[arg(long)]
    pub compact_os: bool,

    /// Runs without administrator rights (for tests).
    #[arg(long)]
    pub allow_non_admin: bool,

    /// Runs only on the first-level subfolders of one folder (single target / tests).
    #[arg(long)]
    pub target_dir: Option<PathBuf>,

    /// Algorithm used with --target-dir.
    #[arg(long, value_enum, default_value_t = Algorithm::Xpress4k)]
    pub algorithm: Algorithm,

    /// Interface language (overrides `language` in the configuration).
    #[arg(long, value_enum)]
    pub language: Option<LanguageSetting>,
}

impl CliArgs {
    pub fn resolve_launch_mode(&self, interactive_tty: bool) -> LaunchMode {
        if self.init_config {
            return LaunchMode::InitConfig;
        }
        if self.dry_run {
            return LaunchMode::DryRun;
        }

        let has_direct_action = self.run_all
            || self.uncompact_excluded
            || self.target_dir.is_some()
            || self.drives.is_some();

        if !interactive_tty && !self.no_tui && !has_direct_action {
            return LaunchMode::NonInteractiveError;
        }

        let use_plain = self.no_tui || !interactive_tty;
        if use_plain || has_direct_action {
            LaunchMode::DirectRun { use_plain }
        } else {
            LaunchMode::InteractiveMenu
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::{CommandFactory, Parser};

    use super::*;

    fn args(list: &[&str]) -> CliArgs {
        CliArgs::try_parse_from(std::iter::once("compact-runner").chain(list.iter().copied()))
            .unwrap()
    }

    #[test]
    fn cli_definition_is_consistent_and_parses_lists_and_aliases() {
        CliArgs::command().debug_assert();
        let a = args(&["--drives", "c,D:", "--algorithm", "lzx", "-n", "--force"]);
        assert_eq!(a.drives.as_deref(), Some(&['C', 'D'][..]));
        assert_eq!(a.algorithm, Algorithm::Lzx);
        assert!(a.dry_run && a.force);
        assert_eq!(args(&[]).algorithm, Algorithm::Xpress4k);
        assert!(CliArgs::try_parse_from(["compact-runner", "--algorithm", "zip"]).is_err());
        assert!(CliArgs::try_parse_from(["compact-runner", "--drives", "12"]).is_err());
    }

    #[test]
    fn resolve_launch_mode_covers_interactive_and_headless_combinations() {
        assert_eq!(
            args(&["--init-config", "--dry-run"]).resolve_launch_mode(false),
            LaunchMode::InitConfig
        );
        assert_eq!(
            args(&["--dry-run"]).resolve_launch_mode(false),
            LaunchMode::DryRun
        );
        assert_eq!(
            args(&[]).resolve_launch_mode(false),
            LaunchMode::NonInteractiveError
        );
        assert_eq!(
            args(&[]).resolve_launch_mode(true),
            LaunchMode::InteractiveMenu
        );
        assert_eq!(
            args(&["--no-tui"]).resolve_launch_mode(true),
            LaunchMode::DirectRun { use_plain: true }
        );
        assert_eq!(
            args(&["--no-tui"]).resolve_launch_mode(false),
            LaunchMode::DirectRun { use_plain: true }
        );
        assert_eq!(
            args(&["--run-all"]).resolve_launch_mode(true),
            LaunchMode::DirectRun { use_plain: false }
        );
        assert_eq!(
            args(&["--run-all"]).resolve_launch_mode(false),
            LaunchMode::DirectRun { use_plain: true }
        );
        assert_eq!(
            args(&["--drives", "C"]).resolve_launch_mode(true),
            LaunchMode::DirectRun { use_plain: false }
        );
        assert_eq!(
            args(&["--uncompact-excluded"]).resolve_launch_mode(false),
            LaunchMode::DirectRun { use_plain: true }
        );
        assert_eq!(
            args(&["--target-dir", "."]).resolve_launch_mode(true),
            LaunchMode::DirectRun { use_plain: false }
        );
    }
}
