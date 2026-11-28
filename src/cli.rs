use std::path::PathBuf;

use clap::Parser;

use crate::config::Algorithm;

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
    #[arg(short, long, value_delimiter = ',')]
    pub drives: Option<Vec<String>>,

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
