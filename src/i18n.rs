//! Interface language: American English by default, Brazilian Portuguese as an option.
//!
//! Visible text is written in English and marked with `tr` (plain text) or
//! `trf!` (text with `{0}`, `{1}`... placeholders). The English text is the key
//! into `PT_BR`. `tests::every_marked_text_is_translated` scans the sources and fails when a
//! marked text has no pt-BR entry; `tests::no_unused_translation` fails on stale entries.
//!
//! The language is process-wide (set once at start, before any thread is spawned); tests
//! override it per thread with `with_language`.

use std::collections::HashMap;
use std::fmt::{self, Display};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

use serde::{Deserialize, Serialize};

/// The `language` setting (`compact-runner.toml`, `--language`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
pub enum LanguageSetting {
    /// Follow the Windows display language (Portuguese -> pt-BR, anything else -> English).
    #[default]
    #[serde(rename = "auto")]
    #[value(name = "auto")]
    Auto,
    #[serde(rename = "en-US")]
    #[value(name = "en-US")]
    English,
    #[serde(rename = "pt-BR")]
    #[value(name = "pt-BR")]
    Portuguese,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    En,
    PtBr,
}

impl Display for Lang {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::En => "en-US",
            Self::PtBr => "pt-BR",
        })
    }
}

impl LanguageSetting {
    pub fn resolve(self) -> Lang {
        match self {
            Self::English => Lang::En,
            Self::Portuguese => Lang::PtBr,
            Self::Auto => {
                if crate::platform::windows_ui_is_portuguese() {
                    Lang::PtBr
                } else {
                    Lang::En
                }
            }
        }
    }
}

static LANG: AtomicU8 = AtomicU8::new(0);

#[cfg(test)]
thread_local! {
    static TEST_LANG: std::cell::Cell<Option<Lang>> = const { std::cell::Cell::new(None) };
}

/// Sets the process-wide language. Call once, before the TUI or any worker starts.
pub fn set(lang: Lang) {
    LANG.store(u8::from(lang == Lang::PtBr), Ordering::Relaxed);
}

pub fn current() -> Lang {
    #[cfg(test)]
    if let Some(lang) = TEST_LANG.with(std::cell::Cell::get) {
        return lang;
    }
    if LANG.load(Ordering::Relaxed) == 1 {
        Lang::PtBr
    } else {
        Lang::En
    }
}

/// Runs `f` with `lang` as this thread's language (tests only).
#[cfg(test)]
pub fn with_language<R>(lang: Lang, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<Lang>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_LANG.with(|c| c.set(self.0));
        }
    }
    let _reset = Reset(TEST_LANG.with(|c| c.replace(Some(lang))));
    f()
}

/// Translates a marked English text into the current language.
pub fn tr(en: &'static str) -> &'static str {
    match current() {
        Lang::En => en,
        Lang::PtBr => table().get(en).copied().unwrap_or(en),
    }
}

/// `"Yes"`/`"No"` in the current language.
pub fn yes_no(value: bool) -> &'static str {
    if value { tr("Yes") } else { tr("No") }
}

/// Replaces `{0}`, `{1}`... in `template` with `args`. Unknown or malformed placeholders are
/// kept as written; arguments are formatted beforehand when they need precision or padding.
pub fn fill(template: &str, args: &[&dyn Display]) -> String {
    let mut out = String::with_capacity(template.len() + 16 * args.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let index = after
            .find('}')
            .and_then(|end| after[..end].parse::<usize>().ok().map(|i| (i, end)));
        if let Some((arg, end)) = index.and_then(|(i, end)| args.get(i).map(|arg| (arg, end))) {
            use std::fmt::Write as _;
            let _ = write!(out, "{arg}");
            rest = &after[end + 1..];
        } else {
            out.push('{');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// `trf!` with a literal and arguments: translated text with positional placeholders.
macro_rules! trf {
    ($text:literal $(, $arg:expr)* $(,)?) => {
        $crate::i18n::fill($crate::i18n::tr($text), &[$(&$arg as &dyn ::std::fmt::Display),*])
    };
}
pub(crate) use trf;

fn table() -> &'static HashMap<&'static str, &'static str> {
    static TABLE: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    TABLE.get_or_init(|| PT_BR.iter().copied().collect())
}

/// English text -> Brazilian Portuguese. Keep the placeholders (`{0}`...) of each entry.
const PT_BR: &[(&str, &str)] = &[
    // Shared words
    ("Yes", "Sim"),
    ("on", "ligado"),
    ("off", "desligado"),
    ("Saved to {0}", "Salvo em {0}"),
    ("Could not save: {0}", "Erro ao salvar: {0}"),
    (
        "Converting the file cache to a smaller layout (only once)...",
        "Convertendo o cache de arquivos para um formato menor (só uma vez)...",
    ),
    ("No", "Não"),
    ("built-in default", "padrão embutido"),
    // lib.rs: plain output, dry run, errors
    (
        "Default configuration written to: {0}",
        "Configuração padrão criada em: {0}",
    ),
    (
        "error: stdin/stdout is not an interactive terminal for the menu",
        "erro: stdin/stdout não é um terminal interativo para exibir o menu",
    ),
    (
        "hint: pass --run-all --no-tui or --uncompact-excluded --no-tui for unattended runs",
        "dica: passe --run-all --no-tui ou --uncompact-excluded --no-tui para execução automatizada",
    ),
    (
        "Update finished — restarting compact-runner...",
        "Atualização concluída — reiniciando compact-runner...",
    ),
    (
        "No drive or folder selected to run.",
        "Nenhum disco ou pasta selecionado para execução.",
    ),
    ("Report exported to: {0}", "Relatório exportado para: {0}"),
    (
        " DRY RUN — compact-runner (no file will be changed)",
        " DRY-RUN — compact-runner (nenhum arquivo será modificado)",
    ),
    (" Config: {0}  |  Admin: {1}", " Config: {0}  |  Admin: {1}"),
    (
        "Drive {0} [{1}] — UNAVAILABLE / NOT MOUNTED",
        "Disco {0} [{1}] — INDISPONÍVEL / NÃO MONTADO",
    ),
    ("unknown space", "espaço desconhecido"),
    ("free {0} / total {1}", "livre {0} / total {1}"),
    ("to compress", "para compactar"),
    ("to uncompress", "para descompactar"),
    (
        "Drive {0} [{1}] ({2}) — {3} folder(s) {4}",
        "Disco {0} [{1}] ({2}) — {3} pasta(s) {4}",
    ),
    ("  WARNING: {0}", "  AVISO: {0}"),
    ("  Excluded: {0}", "  Excluídas: {0}"),
    (
        "  Junctions/symlinks skipped: {0}",
        "  Junctions/Symlinks ignorados: {0}",
    ),
    ("  Inaccessible ({0}): {1}", "  Inacessíveis ({0}): {1}"),
    (
        "Planned: {0} folder(s) on {1} drive(s) in parallel.",
        "Total planejado: {0} pasta(s) em {1} disco(s) em paralelo.",
    ),
    (
        "[{0}] Starting parallel compression on {1} drive(s) (Admin: {2})...",
        "[{0}] Iniciando compactação paralela em {1} disco(s) (Admin: {2})...",
    ),
    ("[{0}] WARNING [{1}] {2}", "[{0}] AVISO [{1}] {2}"),
    (
        "[{0}] Ctrl+C received — cancelling compact.exe processes...",
        "[{0}] Ctrl+C recebido — cancelando processos compact.exe...",
    ),
    (
        "[{0}] Shutdown signal received — cancelling compact.exe processes...",
        "[{0}] Sinal de encerramento recebido — cancelando processos compact.exe...",
    ),
    ("[{0}] >> Compressing: {1}", "[{0}] >> Compactando: {1}"),
    (
        "[{0}] OK [{1}] {2} — {3} saved ({4}x, {5} files, {6} errors, {7})",
        "[{0}] OK [{1}] {2} — {3} salvos ({4}x, {5} arqs, {6} erros, {7})",
    ),
    ("[{0}] ERROR [{1}] {2} — {3}", "[{0}] ERRO [{1}] {2} — {3}"),
    (
        "[{0}] CANCELLED [{1}] {2} ({3} saved)",
        "[{0}] CANCELADO [{1}] {2} ({3} salvos)",
    ),
    (
        "[{0}] == [{1}] Done: {2}/{3} folders | {4} saved | {5}",
        "[{0}] == [{1}] Concluído: {2}/{3} pastas | {4} salvos | {5}",
    ),
    (
        "[{0}] -- [{1}] Drive unavailable",
        "[{0}] -- [{1}] Unidade indisponível",
    ),
    ("[{0}] WARNING {1}", "[{0}] AVISO {1}"),
    // config.rs
    (
        "Could not read the configuration at {0}",
        "Falha ao ler configuração em {0}",
    ),
    (
        "Invalid configuration at {0}",
        "Configuração inválida em {0}",
    ),
    (
        "The configuration must define at least one drive in [[drives]] or folder in [[folders]].",
        "A configuração precisa definir ao menos um disco em [[drives]] ou pasta em [[folders]].",
    ),
    (
        "Duplicate drive in the configuration: {0}:",
        "Disco duplicado na configuração: {0}:",
    ),
    (
        "[[folders]] rule without a drive letter: '{0}' (e.g. C:\\Games)",
        "Regra [[folders]] sem letra de unidade: '{0}' (use ex.: C:\\Jogos)",
    ),
    (
        "[[folders]] rule with a drive-relative path: '{0}' (e.g. C:\\Games)",
        "Regra [[folders]] com caminho relativo à unidade: '{0}' (use ex.: C:\\Jogos)",
    ),
    (
        "Duplicate [[folders]] rule: '{0}'",
        "Regra [[folders]] duplicada: '{0}'",
    ),
    (
        "Invalid update_repo: '{0}' (use the owner/repository format)",
        "update_repo inválido: '{0}' (use o formato dono/repositorio)",
    ),
    (
        "Invalid drive letter: '{0}' (e.g. C, D, E, F)",
        "Letra de unidade inválida: '{0}' (use ex.: C, D, E, F)",
    ),
    (
        "Could not write the default file at {0}",
        "Falha ao escrever arquivo padrão em {0}",
    ),
    // discovery.rs
    ("path not found", "caminho não encontrado"),
    ("not a directory", "não é um diretório"),
    ("directory not found", "diretório não encontrado"),
    (
        "The folder given in --target-dir does not exist: {0}",
        "O diretório informado em --target-dir não existe: {0}",
    ),
    (
        "None of the requested drives ({0}) is configured in [[drives]] or [[folders]].",
        "Nenhum dos discos solicitados ({0}) está configurado em [[drives]] ou [[folders]].",
    ),
    ("{0} (files in the folder)", "{0} (arquivos da pasta)"),
    ("Folder", "Pasta"),
    (
        "[[folders]] rule skipped: {0} is inside an excluded folder, a junction or an inaccessible folder.",
        "Regra [[folders]] ignorada: {0} fica em pasta excluída, junction ou pasta inacessível.",
    ),
    (
        "[[folders]] rule skipped: {0} does not exist (or is not a folder).",
        "Regra [[folders]] ignorada: {0} não existe (ou não é uma pasta).",
    ),
    // runner.rs
    (
        "Could not start compact.exe: {0}",
        "Falha ao iniciar compact.exe: {0}",
    ),
    (
        "File cache off for this run ({0}: {1}): folders go to compact.exe whole",
        "Cache de arquivos desligado nesta execução ({0}: {1}): as pastas vão inteiras para o compact.exe",
    ),
    ("File cache: {0}", "Cache de arquivos: {0}"),
    (
        " File cache: on. Each compress command below covers its folder, but only new or changed files go to compact.exe (as file lists)",
        " Cache de arquivos: ligado. Cada comando de compactação abaixo cobre a sua pasta, mas só os arquivos novos ou alterados vão para o compact.exe (em listas de arquivos)",
    ),
    (
        " Cache:   {0} unchanged file(s) not sent to compact.exe",
        " Cache:   {0} arquivo(s) sem mudança não enviado(s) ao compact.exe",
    ),
    (
        "File cache: {0} unchanged file(s) skipped, {1} to compact",
        "Cache de arquivos: {0} arquivo(s) sem mudança pulado(s), {1} para compactar",
    ),
    (
        "File cache: {0} unchanged file(s) skipped, {1} to compact, {2} to recompress with {3} (/F)",
        "Cache de arquivos: {0} arquivo(s) sem mudança pulado(s), {1} para compactar, {2} para recompactar com {3} (/F)",
    ),
    (
        "compact.exe (PID {0}) outside the Job Object: it will not be ended if compact-runner closes ({1})",
        "compact.exe (PID {0}) fora do Job Object: não será encerrado se o compact-runner fechar ({1})",
    ),
    (
        "{0} file(s) not compressed: compact.exe cannot take a path longer than 259 characters (first: {1})",
        "{0} arquivo(s) não compactado(s): o compact.exe não aceita caminho com mais de 259 caracteres (primeiro: {1})",
    ),
    (
        "compact.exe returned code {0}",
        "compact.exe retornou código {0}",
    ),
    (
        "Could not wait for compact.exe",
        "Falha ao aguardar compact.exe",
    ),
    // report.rs
    ("CANCELLED BY THE USER", "CANCELADO PELO USUÁRIO"),
    ("DONE", "CONCLUÍDO"),
    (
        " FINAL REPORT — compact-runner ({0})",
        " RELATÓRIO FINAL — compact-runner ({0})",
    ),
    (
        " Start:   {0}  |  End: {1}  |  Duration: {2}",
        " Início:  {0}  |  Fim: {1}  |  Duração: {2}",
    ),
    (
        " Admin:   {0}  |  Folders: {1}/{2}  |  Files compressed: {3}  |  Errors: {4}",
        " Admin:   {0}  |  Pastas: {1}/{2}  |  Arquivos compactados: {3}  |  Erros: {4}",
    ),
    (
        " Total:   {0} -> {1}  |  SPACE SAVED: {2} ({3}x)",
        " Total:   {0} -> {1}  |  ESPAÇO SALVO: {2} ({3}x)",
    ),
    ("DRIVE", "DISCO"),
    ("ALGORITHM", "ALGORITMO"),
    ("FOLDERS", "PASTAS"),
    ("FILES", "ARQUIVOS"),
    ("SAVED (CMD)", "SALVO (CMD)"),
    ("FREE DELTA", "DELTA LIVRE"),
    ("TIME", "TEMPO"),
    (
        "(drive unavailable / not mounted)",
        "(unidade indisponível / não montada)",
    ),
    (
        " TOP FOLDERS BY SPACE SAVED:",
        " TOP PASTAS COM MAIOR ECONOMIA DE ESPAÇO:",
    ),
    (" ERRORS BY REASON:", " ERROS POR MOTIVO:"),
    ("... and {0} more", "... e mais {0}"),
    ("({0}x, {1} files, {2})", "({0}x, {1} arqs, {2})"),
    (
        "Could not serialize the report as JSON",
        "Falha ao serializar relatório em JSON",
    ),
    (
        "Could not save the report to {0}",
        "Falha ao salvar relatório em {0}",
    ),
    // update.rs
    ("network: {0}", "rede: {0}"),
    ("release: {0}", "release: {0}"),
    ("package rejected: {0}", "pacote rejeitado: {0}"),
    ("install: {0}", "instalação: {0}"),
    (
        "unexpected failure while applying the update",
        "falha inesperada ao aplicar atualização",
    ),
    (
        "update repository not configured",
        "repositório de atualização não configurado",
    ),
    (
        "invalid response from GitHub (UTF-8)",
        "resposta inválida do GitHub (UTF-8)",
    ),
    (
        "unknown .exe location: {0}",
        "local do .exe desconhecido: {0}",
    ),
    ("unknown .exe folder", "diretório do .exe desconhecido"),
    (
        "could not read the GitHub response",
        "não foi possível ler a resposta do GitHub",
    ),
    ("release without tag_name", "release sem tag_name"),
    (
        "invalid version in the release: {0}",
        "versão inválida na release: {0}",
    ),
    ("invalid local version: {0}", "versão local inválida: {0}"),
    (
        "release without a *-win64.zip package",
        "release sem pacote *-win64.zip",
    ),
    ("asset without an HTTPS URL", "asset sem URL HTTPS"),
    (
        "asset without a sha256 checksum published by GitHub",
        "asset sem checksum sha256 publicado pelo GitHub",
    ),
    (
        "incomplete download ({0} of {1} bytes)",
        "download incompleto ({0} de {1} bytes)",
    ),
    (
        "the package's SHA-256 checksum does not match the release",
        "checksum SHA-256 do pacote não confere com a release",
    ),
    (
        "the downloaded file is not a valid ZIP",
        "arquivo baixado não é um ZIP válido",
    ),
    (
        "could not read a ZIP entry: {0}",
        "falha ao ler entrada do ZIP: {0}",
    ),
    (
        "invalid entry name in the ZIP: {0}",
        "nome de entrada inválido no ZIP: {0}",
    ),
    (
        "could not extract the package: {0}",
        "falha ao extrair o pacote: {0}",
    ),
    (
        "a file inside the package exceeds the maximum size",
        "um arquivo dentro do pacote excede o tamanho máximo",
    ),
    (
        "repeated file inside the package: {0}",
        "arquivo repetido dentro do pacote: {0}",
    ),
    (
        "the extracted file is not a valid Windows executable (MZ)",
        "arquivo extraído não é um executável Windows válido (MZ)",
    ),
    (
        "{0} not found inside the release package",
        "{0} não encontrado dentro do pacote da release",
    ),
    ("invalid executable name", "nome do executável inválido"),
    ("could not write {0}: {1}", "falha ao gravar {0}: {1}"),
    (
        "could not move the current executable: {0}",
        "falha ao mover executável atual: {0}",
    ),
    (
        "could not activate the new executable: {0}",
        "falha ao ativar novo executável: {0}",
    ),
    ("URL is not HTTPS: {0}", "URL não é HTTPS: {0}"),
    ("invalid host in {0}", "host inválido em {0}"),
    (
        "redirect without a Location header",
        "redirecionamento sem cabeçalho Location",
    ),
    ("too many HTTP redirects", "muitos redirecionamentos HTTP"),
    (
        "the auto-updater is only available on Windows",
        "auto-updater disponível apenas no Windows",
    ),
    ("update thread ended", "thread de atualização encerrada"),
    // winhttp.rs
    (
        "response exceeded the {0}-byte limit",
        "resposta excedeu limite de {0} bytes",
    ),
    // platform.rs
    (
        "This program must run as Administrator to compress system folders (e.g. C:\\Windows).\nOpen the terminal as Administrator or run the .exe directly (UAC). For tests without elevation, use --allow-non-admin.",
        "Este programa precisa ser executado como Administrador para compactar pastas do sistema (ex.: C:\\Windows).\nAbra o terminal como Administrador ou execute o .exe diretamente (UAC). Para testes sem elevação, use --allow-non-admin.",
    ),
    (
        "the system folder path exceeds MAX_PATH",
        "caminho do diretório do sistema excede MAX_PATH",
    ),
    (
        "Could not create the Windows Job Object",
        "Falha ao criar Windows Job Object",
    ),
    (
        "Could not set KILL_ON_JOB_CLOSE on the Job Object",
        "Falha ao configurar KILL_ON_JOB_CLOSE no Job Object",
    ),
    (
        "Could not open child process PID {0}",
        "Falha ao abrir processo filho PID {0}",
    ),
    (
        "Could not assign PID {0} to the Windows Job Object",
        "Falha ao associar PID {0} ao Windows Job Object",
    ),
    // tui/session.rs
    ("terminal too small", "terminal muito pequeno"),
    (
        "minimum: {0}x{1}  |  current: {2}x{3}",
        "mínimo: {0}x{1}  |  atual: {2}x{3}",
    ),
    // tui/menu
    (
        " [Enter] Confirm  [↑/↓ or 1-5] Choose  [Ctrl+V] Paste folder  [t] Theme  [q/Esc] Quit ",
        " [Enter] Confirmar  [↑/↓ ou 1-5] Escolher  [Ctrl+V] Colar pasta direto  [t] Tema  [q/Esc] Sair ",
    ),
    (
        " [Enter] Start compression  [Tab] Change algorithm  [Ctrl+V] Paste path  [Ctrl+U] Clear  [Esc] Back ",
        " [Enter] Iniciar compactação  [Tab] Trocar algoritmo  [Ctrl+V] Colar caminho  [Ctrl+U] Limpar  [Esc] Voltar ",
    ),
    (
        " {0} checking for updates... ",
        " {0} verificando updates... ",
    ),
    (" ✓ v{0} (up to date) ", " ✓ v{0} (atualizada) "),
    (" ! new version v{0} ", " ! nova versão v{0} "),
    (
        " {0} updating to v{1}... ",
        " {0} atualizando para v{1}... ",
    ),
    (
        " v{0} (offline / no release) ",
        " v{0} (offline / sem release) ",
    ),
    (" ✗ update failed: {0} ", " ✗ atualização falhou: {0} "),
    (" What do you want to do? ", " O que você deseja fazer? "),
    (
        "[1] Compress all folders (default)",
        "[1] Compactar todas as pastas (padrão)",
    ),
    (
        "Runs every drive and rule of compact-runner.toml in parallel (1 compact per drive).",
        "Executa todos os discos e regras do compact-runner.toml em paralelo (1 compact por disco).",
    ),
    (
        "[2] Compress one folder",
        "[2] Compactar uma pasta específica",
    ),
    (
        "Paste (Ctrl+V / Win+V / right click) or type the path of a folder.",
        "Cole (Ctrl+V / Win+V / botão direito) ou digite o caminho de uma pasta.",
    ),
    (
        "[3] Uncompress excluded folders (follow config)",
        "[3] Descompactar pastas excluídas (seguir config)",
    ),
    (
        "Runs compact /U /S /A /I /EXE on every folder in excludes (Windows, etc.) in parallel per drive.",
        "Roda compact /U /S /A /I /EXE em todas as pastas de excludes (Windows, etc.) em paralelo por disco.",
    ),
    ("[4] Quit", "[4] Sair"),
    ("Closes compact-runner.", "Encerra o compact-runner."),
    (
        "[5] Create a Start Menu shortcut",
        "[5] Criar atalho no Menu Iniciar",
    ),
    (
        "Finds compact-runner in Windows search; pick it again if you move the program.",
        "Permite achar o compact-runner na busca do Windows; escolha de novo se mudar o programa de pasta.",
    ),
    ("✓ Shortcut created: {0}", "✓ Atalho criado: {0}"),
    ("✗ Shortcut not created: {0}", "✗ Atalho não criado: {0}"),
    (" Compress one folder ", " Compactar uma pasta específica "),
    (
        "Paste (Ctrl+V / Win+V / right click / Shift+Ins) or type the folder path and press Enter:",
        "Cole (Ctrl+V / Win+V / botão direito / Shift+Ins) ou digite o caminho da pasta e pressione Enter:",
    ),
    ("✓ Folder found: {0}", "✓ Pasta encontrada: {0}"),
    (
        "! Folder not found yet (check the path)",
        "! Pasta ainda não encontrada (verifique o caminho)",
    ),
    (
        "Example: D:\\Games\\Cyberpunk 2077  or  \"C:\\Users\\YourUser\\Downloads\"",
        "Exemplo: D:\\Games\\Cyberpunk 2077  ou  \"C:\\Users\\SeuUsuario\\Downloads\"",
    ),
    ("Algorithm: ", "Algoritmo: "),
    (
        "  (press Tab to switch between XPRESS4K / XPRESS8K / XPRESS16K / LZX)",
        "  (pressione Tab para alternar entre XPRESS4K / XPRESS8K / XPRESS16K / LZX)",
    ),
    ("New version available: ", "Nova versão disponível: "),
    ("  (current: v{0})", "  (atual: v{0})"),
    (
        "The package will be downloaded from GitHub, checked with SHA-256, and your compact-runner.toml will be kept.",
        "O pacote será baixado do GitHub, verificado via SHA-256 e seu compact-runner.toml será preservado.",
    ),
    (
        "Update now and restart    ",
        "Atualizar agora e reiniciar    ",
    ),
    ("Continue without updating", "Continuar sem atualizar"),
    (
        " Auto-Updater — New Release ",
        " Auto-Updater — Nova Release ",
    ),
    (
        " {0} Downloading v{1}, checking SHA-256 and replacing the executable...",
        " {0} Baixando v{1}, verificando SHA-256 e substituindo executável...",
    ),
    (
        "   Please wait — the program will restart automatically.",
        "   Aguarde — o programa será reiniciado automaticamente.",
    ),
    (" Updating compact-runner ", " Atualizando compact-runner "),
    (" (except: {0})", " (exceto: {0})"),
    (" ({0} exclusions: {1}, ...)", " ({0} exclusões: {1}, ...)"),
    ("Folder: {0} -> {1}", "Pasta: {0} -> {1}"),
    (
        "Clipboard empty or without text.",
        "Área de transferência vazia ou sem texto.",
    ),
    (
        "Paste or type the path of a folder.",
        "Cole ou digite o caminho de uma pasta.",
    ),
    ("Folder not found: {0}", "Pasta não encontrada: {0}"),
    // tui/state.rs
    (
        "Queue: {0} folder(s) [{1}] | {2} excluded, {3} junction(s) skipped.",
        "Fila: {0} pasta(s) [{1}] | {2} excluída(s), {3} junction(s) ignorada(s).",
    ),
    ("WARNING: {0}", "AVISO: {0}"),
    (
        "Drive unavailable or not mounted.",
        "Unidade indisponível ou não montada.",
    ),
    ("counting subfolders...", "contando subpastas..."),
    // Right side of a drive box title: following the log or paused with unseen lines.
    (" FOLLOW ", " SEGUINDO "),
    (" PAUSED ", " PAUSADO "),
    (" PAUSED ▾ {0} new ", " PAUSADO ▾ {0} novas "),
    ("{0}/{1}+ counting...", "{0}/{1}+ contando..."),
    ("{0}/{1} · {2} left", "{0}/{1} · faltam {2}"),
    ("warning: {0}", "aviso: {0}"),
    (
        "[OK] {0} — {1} saved ({2}x, {3} files, {4})",
        "[OK] {0} — {1} salvos ({2}x, {3} arqs, {4})",
    ),
    (
        "[STOP] {0} — cancelled ({1} saved)",
        "[STOP] {0} — cancelado ({1} salvos)",
    ),
    (
        "=== Done: {0}/{1} folders | {2} saved | {3} ===",
        "=== Concluído: {0}/{1} pastas | {2} salvos | {3} ===",
    ),
    // tui/ui.rs
    (
        "resize the window or press q to quit",
        "redimensione a janela ou pressione q para sair",
    ),
    ("No drive configured.", "Nenhum disco configurado."),
    (" CANCELLED ", " CANCELADO "),
    (" DONE ", " CONCLUÍDO "),
    (" CANCELLING... ", " CANCELANDO... "),
    (" {0} RUNNING ({1} active) ", " {0} RODANDO ({1} ativos) "),
    (" Run status ", " Status da Run "),
    (" theme: {0} │ mouse: {1} ", " tema: {0} │ mouse: {1} "),
    ("Total: ", "Total: "),
    ("{0}/{1} folders", "{0}/{1} pastas"),
    ("  │  Saved: ", "  │  Salvo: "),
    ("  │  Files: ", "  │  Arqs: "),
    ("  │  Errors: ", "  │  Erros: "),
    ("  │  Time: ", "  │  Tempo: "),
    ("Folder: {0} ({1})", "Pasta: {0} ({1})"),
    ("Folder: {0}", "Pasta: {0}"),
    ("Done", "Concluído"),
    ("Unavailable", "Indisponível"),
    ("Cancelled", "Cancelado"),
    ("Waiting", "Aguardando"),
    ("Drive", "Disco"),
    ("Algorithm", "Algoritmo"),
    ("Folders", "Pastas"),
    ("Files", "Arquivos"),
    ("Saved (cmd)", "Salvo (cmd)"),
    ("Free delta", "Delta Livre"),
    ("Errors", "Erros"),
    ("Time", "Tempo"),
    ("running", "em curso"),
    (" Final report per drive ", " Relatório Final por Disco "),
    (" Top folders by savings ", " Top Pastas por Economia "),
    (
        "No extra bytes were saved in this run (files were already compressed or gained nothing).",
        "Nenhum byte adicional foi economizado nesta execução (arquivos já estavam compactados ou sem ganho).",
    ),
    ("Saved", "Salvo"),
    ("Ratio", "Taxa"),
    (
        " Top folders by space saved ({0}) ",
        " Top Pastas por Espaço Salvo ({0}) ",
    ),
    (
        " Top folders by space saved ",
        " Top Pastas por Espaço Salvo ",
    ),
    (
        "Waiting for the drives to finish to build the final ranking...",
        "Aguardando conclusão dos discos para consolidar o ranking final...",
    ),
    (
        "Switch the focused drive box",
        "Trocar caixa de disco focada",
    ),
    ("↑/↓  or  k/j", "↑/↓  ou  k/j"),
    (
        "Scroll the focused box's log (pauses follow)",
        "Rolar log da caixa focada (pausa follow)",
    ),
    (
        "Scroll a page / top or end of the log",
        "Rolar página / topo ou fim do log",
    ),
    (
        "Resume automatic follow at the end of the log",
        "Retomar follow automático no fim do log",
    ),
    (
        "Zoom (maximize/restore the focused box)",
        "Zoom (maximizar/restaurar caixa focada)",
    ),
    (
        "Switch between log boxes and report",
        "Alternar entre Caixas de Log e Relatório",
    ),
    (
        "Change color palette (default/nord/gruvbox/dracula/light/mono)",
        "Trocar paleta de cores (default/nord/gruvbox/dracula/light/mono)",
    ),
    (
        "Turn mouse capture on/off (text selection)",
        "Ligar/desligar captura de mouse (seleção de texto)",
    ),
    (
        "Save .txt report (when finished)",
        "Salvar relatório .txt (quando concluído)",
    ),
    (
        "Help / close overlay or leave zoom",
        "Ajuda / fechar overlay ou sair do zoom",
    ),
    (
        "Cancel safely (twice forces exit)",
        "Cancelar com segurança (2x força saída)",
    ),
    (
        " Shortcuts — compact-runner (Esc or ? to close) ",
        " Atalhos — compact-runner (Esc ou ? para fechar) ",
    ),
    (" [Esc/?] Close help ", " [Esc/?] Fechar ajuda "),
    (
        " [r] Logs/Report  [s] Save .txt  [1-9/Tab] Box  [t] Theme  [m] Mouse  [?] Help  [q/Enter] Quit ",
        " [r] Logs/Relatório  [s] Salvar .txt  [1-9/Tab] Caixa  [t] Tema  [m] Mouse  [?] Ajuda  [q/Enter] Sair ",
    ),
    (
        " Ending compact.exe processes... (press q or Ctrl+C again to exit immediately) ",
        " Encerrando processos compact.exe... (pressione q ou Ctrl+C novamente para saída imediata) ",
    ),
    (
        " [1-9/Tab] Focus  [↑/↓] Scroll  [f] Follow  [z] Zoom  [r] Report  [t] Theme  [m] Mouse  [?] Help  [q] Cancel ",
        " [1-9/Tab] Foco  [↑/↓] Rolar  [f] Follow  [z] Zoom  [r] Relatório  [t] Tema  [m] Mouse  [?] Ajuda  [q] Cancelar ",
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Every text marked with `tr("...")` or `trf!("...")` in `src/` (all literals, one per
    /// call) collected with its file and line.
    fn marked_texts() -> Vec<(String, usize, String)> {
        let mut found = Vec::new();
        let mut stack = vec![std::path::PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src"
        ))];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).expect("src folder") {
                let path = entry.expect("dir entry").path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                if path.extension().is_none_or(|e| e != "rs") {
                    continue;
                }
                let mut source = std::fs::read_to_string(&path).expect("source file");
                if path.ends_with("i18n.rs") {
                    // Only the helpers above the table (`yes_no`); the tests use samples.
                    source.truncate(source.find("const PT_BR").expect("PT_BR table"));
                }
                for (text, line) in scan(&source) {
                    found.push((path.display().to_string(), line, text));
                }
            }
        }
        found
    }

    /// Finds `tr(` / `trf!(` (not part of a longer name) followed by a string literal.
    fn scan(source: &str) -> Vec<(String, usize)> {
        let bytes = source.as_bytes();
        let mut out = Vec::new();
        for marker in ["tr(", "trf!("] {
            let mut from = 0;
            while let Some(pos) = source[from..].find(marker) {
                let at = from + pos;
                from = at + marker.len();
                let preceded =
                    at > 0 && (bytes[at - 1].is_ascii_alphanumeric() || bytes[at - 1] == b'_');
                if preceded {
                    continue;
                }
                let rest = source[from..].trim_start();
                if let Some(literal) = rest.strip_prefix('"') {
                    let line = source[..at].matches('\n').count() + 1;
                    out.push((unescape(literal), line));
                }
            }
        }
        out
    }

    /// Reads a Rust string literal body up to its closing quote (`\"`, `\\` and `\n` only).
    fn unescape(body: &str) -> String {
        let mut text = String::new();
        let mut chars = body.chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => break,
                '\\' => match chars.next() {
                    Some('n') => text.push('\n'),
                    Some(other) => text.push(other),
                    None => break,
                },
                _ => text.push(c),
            }
        }
        text
    }

    #[test]
    fn every_marked_text_is_translated() {
        let missing: Vec<String> = marked_texts()
            .into_iter()
            .filter(|(_, _, text)| !table().contains_key(text.as_str()))
            .map(|(file, line, text)| format!("{file}:{line}: {text:?}"))
            .collect();
        assert!(
            missing.is_empty(),
            "texts without a pt-BR entry in PT_BR:\n{}",
            missing.join("\n")
        );
    }

    #[test]
    fn no_unused_translation() {
        let used: std::collections::HashSet<String> = marked_texts()
            .into_iter()
            .map(|(_, _, text)| text)
            .collect();
        let unused: Vec<&str> = PT_BR
            .iter()
            .map(|(en, _)| *en)
            .filter(|en| !used.contains(*en))
            .collect();
        assert!(
            unused.is_empty(),
            "PT_BR entries no code uses:\n{}",
            unused.join("\n")
        );
    }

    #[test]
    fn translations_keep_their_placeholders() {
        for (en, pt) in PT_BR {
            for i in 0..10 {
                let placeholder = format!("{{{i}}}");
                assert_eq!(
                    en.contains(&placeholder),
                    pt.contains(&placeholder),
                    "{placeholder} differs between {en:?} and {pt:?}"
                );
            }
        }
    }

    #[test]
    fn no_duplicate_keys() {
        let mut seen = std::collections::HashSet::new();
        for (en, _) in PT_BR {
            assert!(seen.insert(*en), "duplicate PT_BR key: {en:?}");
        }
    }

    #[test]
    fn fill_replaces_positional_placeholders() {
        assert_eq!(fill("{1} of {0}", &[&"a", &2]), "2 of a");
        assert_eq!(fill("{x} {9} {", &[&1]), "{x} {9} {");
        assert_eq!(fill("no args", &[]), "no args");
    }

    #[test]
    fn tr_follows_the_thread_language() {
        with_language(Lang::PtBr, || {
            assert_eq!(tr("Yes"), "Sim");
            assert_eq!(trf!("{0}/{1} · {2} left", 3, 10, 7), "3/10 · faltam 7");
            assert_eq!(tr("not in the table"), "not in the table");
        });
        with_language(Lang::En, || assert_eq!(tr("Yes"), "Yes"));
    }

    #[test]
    fn language_setting_parses_from_toml() {
        #[derive(Deserialize)]
        struct S {
            language: LanguageSetting,
        }
        let parse =
            |v: &str| toml::from_str::<S>(&format!("language = \"{v}\"")).map(|s| s.language);
        assert_eq!(parse("auto").unwrap(), LanguageSetting::Auto);
        assert_eq!(parse("en-US").unwrap(), LanguageSetting::English);
        assert_eq!(parse("pt-BR").unwrap(), LanguageSetting::Portuguese);
        assert!(parse("pt").is_err());
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::fill;

    proptest! {
        #[test]
        fn text_without_braces_is_unchanged(text in "[^{}]*", arg in any::<u32>()) {
            prop_assert_eq!(fill(&text, &[&arg]), text);
        }

        #[test]
        fn placeholders_are_replaced_in_any_order(
            before in "[^{}]{0,8}",
            middle in "[^{}]{0,8}",
            a in any::<i64>(),
            b in "[^{}]{0,8}",
        ) {
            let out = fill(&format!("{before}{{1}}{middle}{{0}}"), &[&a, &b]);
            prop_assert_eq!(out, format!("{before}{b}{middle}{a}"));
        }

        #[test]
        fn unknown_placeholders_are_kept(text in "[^{}]{0,8}", index in 1usize..50) {
            let template = format!("{text}{{{index}}}");
            prop_assert_eq!(fill(&template, &[&"only"]), template);
        }
    }
}
