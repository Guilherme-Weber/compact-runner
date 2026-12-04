use std::path::PathBuf;

use clap::Parser;

use crate::config::{Algorithm, normalize_drive_letter};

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

/// Utilitário paralelo por disco para executar `compact.exe` no Windows com TUI e relatório final.
#[derive(Debug, Parser)]
#[command(name = "compact-runner", version, about)]
pub struct CliArgs {
    /// Caminho para o arquivo de configuração TOML (padrão: `compact-runner.toml` na pasta do .exe).
    #[arg(short, long)]
    pub config: Option<PathBuf>,

    /// Gera/recria o arquivo `compact-runner.toml` padrão na pasta do .exe (ou em --config) e sai.
    #[arg(long)]
    pub init_config: bool,

    /// Filtra quais discos configurados executar (ex.: --drives C,D).
    #[arg(short, long, value_delimiter = ',', value_parser = parse_drive_letter)]
    pub drives: Option<Vec<char>>,

    /// Pula o menu inicial e inicia diretamente a compactação de todas as pastas configuradas.
    #[arg(long)]
    pub run_all: bool,

    /// Pula o menu inicial e descompacta (`compact /U /S /A /I /EXE`) as pastas listadas em `excludes`.
    #[arg(long)]
    pub uncompact_excluded: bool,

    /// Apenas lista as pastas e comandos que seriam executados, sem compactar nada.
    #[arg(short = 'n', long)]
    pub dry_run: bool,

    /// Passa a flag /F para forçar recompactação de arquivos já compactados.
    #[arg(short, long)]
    pub force: bool,

    /// Desativa a interface TUI e exibe saída linear no terminal.
    #[arg(long)]
    pub no_tui: bool,

    /// Desativa a verificação automática de atualização ao abrir.
    #[arg(long)]
    pub no_update: bool,

    /// Exporta o relatório final para arquivo (.json para JSON, outra extensão para texto).
    #[arg(long)]
    pub export: Option<PathBuf>,

    /// Usa `compact /CompactOS:always` para a pasta C:\Windows.
    #[arg(long)]
    pub compact_os: bool,

    /// Permite execução mesmo sem privilégios de Administrador (útil para testes).
    #[arg(long)]
    pub allow_non_admin: bool,

    /// Executa apenas nas subpastas de 1º nível de um diretório específico (modo de teste/alvo único).
    #[arg(long)]
    pub target_dir: Option<PathBuf>,

    /// Algoritmo usado em conjunto com --target-dir.
    #[arg(long, value_enum, default_value_t = Algorithm::Xpress4k)]
    pub algorithm: Algorithm,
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
