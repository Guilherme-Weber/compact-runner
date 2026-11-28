//! Tela inicial interativa (menu + entrada de caminho com suporte a colar + modal do auto-updater).
//!
//! - `mod.rs`: estado (`MenuState`) e o loop de eventos de `run_startup_menu`;
//! - `input.rs`: teclado, mouse e colagem -> `MenuAction`;
//! - `render.rs`: desenho das telas e modais.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use futures::StreamExt;
use ratatui::{
    crossterm::{
        event::{
            DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
            Event, EventStream,
        },
        execute,
        terminal::SetTitle,
    },
    layout::Rect,
};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time;
use tokio_util::sync::CancellationToken;

use crate::config::{Algorithm, AppConfig};
use crate::elevation::{console_stop_requested, printable};
use crate::update::{self, PendingRestart, ReleaseInfo, UpdateCheckOutcome, UpdateError};

use super::theme;
use super::{PanicHook, PanicHookGuard};

mod input;
mod render;

use input::{
    MenuAction, char_to_byte_idx, handle_menu_key, handle_menu_mouse, handle_menu_paste,
    paste_clipboard_into_menu, sanitize_pasted_path, strip_surrounding_quotes,
};
use render::render_menu;

/// Escolha feita pelo usuário na tela inicial.
#[derive(Debug)]
pub enum MenuOutcome {
    RunAll,
    RunSingleFolder { path: PathBuf, algorithm: Algorithm },
    UncompactExcluded,
    RestartForUpdate(PendingRestart),
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateBanner {
    Disabled,
    Checking,
    UpToDate,
    Offer(ReleaseInfo),
    Applying(String),
    /// Verificação ou atualização falhou; `UpdateError::is_offline` decide como aparece.
    Failed(UpdateError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuMode {
    MainMenu,
    SingleFolderInput,
}

pub struct MenuState {
    pub mode: MenuMode,
    pub selected: usize,
    pub option_rects: Vec<(usize, Rect)>,
    pub input: String,
    pub cursor_chars: usize,
    pub selected_algorithm: Algorithm,
    pub algorithm_overridden: bool,
    pub input_error: Option<String>,
    pub config_path_display: String,
    pub config_summary: Vec<String>,
    pub elevated: bool,
    pub theme_name: &'static str,
    pub update_banner: UpdateBanner,
    pub spinner_tick: usize,
}

impl MenuState {
    pub fn new(
        cfg: &AppConfig,
        config_path: Option<&Path>,
        elevated: bool,
        theme_name: &'static str,
        checking_updates: bool,
    ) -> Self {
        let config_path_display = config_path.map_or_else(
            || "padrão embutido".to_owned(),
            |p| printable(&p.display().to_string()).into_owned(),
        );

        let mut config_summary = Vec::new();
        for d in &cfg.drives {
            let letter = d
                .normalized_letter()
                .map_or_else(|_| d.letter.clone(), |c| format!("{c}:"));
            let exc = if d.excludes.is_empty() {
                String::new()
            } else if d.excludes.len() <= 4 {
                format!(" (exceto: {})", d.excludes.join(", "))
            } else {
                let preview = d.excludes[..3].join(", ");
                format!(" ({} exclusões: {preview}, ...)", d.excludes.len())
            };
            config_summary.push(format!("{letter} -> {}{exc}", d.algorithm));
        }
        for f in &cfg.folders {
            config_summary.push(format!("Pasta: {} -> {}", f.path.display(), f.algorithm));
        }

        Self {
            mode: MenuMode::MainMenu,
            selected: 0, // Padrão: [1] Compactar todas as pastas
            option_rects: Vec::new(),
            input: String::new(),
            cursor_chars: 0,
            selected_algorithm: cfg.default_single_folder_algorithm,
            algorithm_overridden: false,
            input_error: None,
            config_path_display,
            config_summary,
            elevated,
            theme_name,
            update_banner: if checking_updates {
                UpdateBanner::Checking
            } else {
                UpdateBanner::Disabled
            },
            spinner_tick: 0,
        }
    }

    pub fn spinner_char(&self) -> &'static str {
        const FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        FRAMES[self.spinner_tick % FRAMES.len()]
    }

    fn insert_text(&mut self, raw: &str, cfg: &AppConfig) {
        let cleaned = sanitize_pasted_path(raw);
        if cleaned.is_empty() {
            return;
        }
        let byte_pos = char_to_byte_idx(&self.input, self.cursor_chars);
        self.input.insert_str(byte_pos, &cleaned);
        self.cursor_chars += cleaned.chars().count();
        self.refresh_input_state(cfg);
    }

    fn refresh_input_state(&mut self, cfg: &AppConfig) {
        // Strip outer quotes automatically if user typed or pasted `"C:\Foo Bar"`
        let trimmed = strip_surrounding_quotes(self.input.trim());
        if trimmed.len() != self.input.len() && self.input.starts_with(['"', '\'']) {
            self.input = trimmed.to_owned();
            self.cursor_chars = self.input.chars().count();
        }
        self.input_error = None;
        if !self.algorithm_overridden {
            let p = Path::new(self.input.trim());
            if !p.as_os_str().is_empty() {
                self.selected_algorithm = cfg.algorithm_for_path(p);
            }
        }
    }

    pub fn current_input_path(&self) -> Option<PathBuf> {
        let cleaned = strip_surrounding_quotes(self.input.trim());
        if cleaned.is_empty() {
            None
        } else {
            Some(PathBuf::from(cleaned))
        }
    }
}

fn enable_menu_modes() {
    let mut out = std::io::stdout();
    let _ = execute!(out, EnableMouseCapture, EnableBracketedPaste);
}

fn disable_menu_modes() {
    let mut out = std::io::stdout();
    let _ = execute!(out, DisableBracketedPaste, DisableMouseCapture);
}

type ApplyRx = oneshot::Receiver<Result<PendingRestart, UpdateError>>;

/// Banner depois da verificação de atualização (canal fechado = thread morreu: some o banner).
fn banner_after_check(res: Result<UpdateCheckOutcome, oneshot::error::RecvError>) -> UpdateBanner {
    match res {
        Ok(UpdateCheckOutcome::Available(rel)) => UpdateBanner::Offer(rel),
        Ok(UpdateCheckOutcome::UpToDate) => UpdateBanner::UpToDate,
        Ok(UpdateCheckOutcome::Unavailable(err)) => UpdateBanner::Failed(err),
        Err(_) => UpdateBanner::Disabled,
    }
}

/// Resultado da atualização: `Ok` reinicia; falha vira banner.
fn after_apply(
    res: Result<Result<PendingRestart, UpdateError>, oneshot::error::RecvError>,
) -> Result<PendingRestart, UpdateBanner> {
    match res {
        Ok(Ok(pending)) => Ok(pending),
        Ok(Err(err)) => Err(UpdateBanner::Failed(err)),
        Err(_) => Err(UpdateBanner::Failed(UpdateError::Install(
            "thread de atualização encerrada".to_owned(),
        ))),
    }
}

/// Executa a ação vinda do teclado ou do mouse; `Some` encerra o menu com essa escolha.
async fn dispatch_action(
    action: MenuAction,
    st: &mut MenuState,
    cfg: &AppConfig,
    apply_rx: &mut Option<ApplyRx>,
) -> Option<MenuOutcome> {
    match action {
        MenuAction::None => None,
        MenuAction::RunAll => Some(MenuOutcome::RunAll),
        MenuAction::RunSingleFolder { path, algorithm } => {
            Some(MenuOutcome::RunSingleFolder { path, algorithm })
        }
        MenuAction::UncompactExcluded => Some(MenuOutcome::UncompactExcluded),
        MenuAction::PasteFromClipboard => {
            paste_clipboard_into_menu(st, cfg).await;
            None
        }
        MenuAction::StartUpdate(rel) => {
            *apply_rx = Some(update::spawn_apply(rel));
            None
        }
        MenuAction::CycleTheme => {
            let next = theme::next_theme(st.theme_name);
            theme::set(next);
            st.theme_name = next.name;
            None
        }
        MenuAction::Quit => Some(MenuOutcome::Quit),
    }
}

/// Encadeia o hook de panic do ratatui (restaura o terminal) só para a thread da UI; o guard
/// devolve o hook original ao sair.
fn install_menu_panic_hook() -> PanicHookGuard {
    let orig_hook: PanicHook = std::sync::Arc::from(std::panic::take_hook());
    let orig_for_ratatui = std::sync::Arc::clone(&orig_hook);
    std::panic::set_hook(Box::new(move |info| orig_for_ratatui(info)));
    PanicHookGuard(Some(orig_hook))
}

fn chain_ui_panic_hook() {
    let ratatui_hook = std::panic::take_hook();
    let ui_thread = std::thread::current().id();
    std::panic::set_hook(Box::new(move |info| {
        if std::thread::current().id() == ui_thread {
            disable_menu_modes();
            ratatui_hook(info);
        }
    }));
}

/// Lê eventos do terminal numa task própria até `stop` ser cancelado.
fn spawn_input_reader(stop: CancellationToken) -> (mpsc::UnboundedReceiver<Event>, JoinHandle<()>) {
    let (input_tx, input_rx) = mpsc::unbounded_channel::<Event>();
    let handle = tokio::spawn(async move {
        let mut events = EventStream::new();
        loop {
            tokio::select! {
                _ = stop.cancelled() => break,
                next = events.next() => match next {
                    Some(Ok(ev)) => {
                        if input_tx.send(ev).is_err() {
                            break;
                        }
                    }
                    _ => break,
                },
            }
        }
    });
    (input_rx, handle)
}

/// Espera um `oneshot` opcional; sem receptor, nunca resolve (o ramo do `select!` fica parado).
async fn recv_opt<T>(
    rx: &mut Option<oneshot::Receiver<T>>,
) -> Result<T, oneshot::error::RecvError> {
    match rx.as_mut() {
        Some(rx) => rx.await,
        None => std::future::pending().await,
    }
}

/// Exibe o menu inicial na TUI com auto-updater em segundo plano e devolve a decisão do usuário.
pub async fn run_startup_menu(
    cfg: &AppConfig,
    config_path: Option<&Path>,
    elevated: bool,
    enable_auto_update: bool,
) -> Result<MenuOutcome> {
    let initial_theme = theme::init_from_env();
    let mut check_rx =
        if enable_auto_update && cfg.auto_update && !cfg.update_repo.trim().is_empty() {
            Some(update::spawn_check(cfg.update_repo.clone()))
        } else {
            None
        };

    let mut st = MenuState::new(
        cfg,
        config_path,
        elevated,
        initial_theme,
        check_rx.is_some(),
    );

    if std::io::stdout().is_terminal() {
        let _ = execute!(std::io::stdout(), SetTitle("compact-runner"));
    }

    let _hook_guard = install_menu_panic_hook();
    let mut terminal = ratatui::try_init()?;
    chain_ui_panic_hook();
    enable_menu_modes();

    let input_stop = CancellationToken::new();
    let (mut input_rx, input_handle) = spawn_input_reader(input_stop.clone());

    let mut tick = time::interval(Duration::from_millis(120));
    let mut apply_rx: Option<ApplyRx> = None;
    let mut dirty = true;

    let outcome_res: Result<MenuOutcome> = async {
        loop {
            if std::mem::take(&mut dirty) {
                terminal.draw(|f| render_menu(f, &mut st))?;
            }

            let animating = check_rx.is_some() || apply_rx.is_some();

            tokio::select! {
                _ = tick.tick() => {
                    if console_stop_requested() {
                        return Ok(MenuOutcome::Quit);
                    }
                    if animating {
                        st.spinner_tick = st.spinner_tick.wrapping_add(1);
                        dirty = true;
                    }
                }

                check_res = recv_opt(&mut check_rx), if check_rx.is_some() => {
                    check_rx = None;
                    st.update_banner = banner_after_check(check_res);
                    dirty = true;
                }

                apply_res = recv_opt(&mut apply_rx), if apply_rx.is_some() => {
                    apply_rx = None;
                    match after_apply(apply_res) {
                        Ok(pending) => return Ok(MenuOutcome::RestartForUpdate(pending)),
                        Err(banner) => st.update_banner = banner,
                    }
                    dirty = true;
                }

                maybe_ev = input_rx.recv() => {
                    let action = match maybe_ev {
                        None => return Ok(MenuOutcome::Quit),
                        Some(Event::Resize(_, _)) => {
                            dirty = true;
                            MenuAction::None
                        }
                        Some(Event::Paste(text)) => {
                            dirty |= handle_menu_paste(&mut st, &text, cfg);
                            MenuAction::None
                        }
                        Some(Event::Mouse(m)) => {
                            let (changed, action) = handle_menu_mouse(&mut st, m);
                            dirty |= changed;
                            action
                        }
                        Some(Event::Key(key)) => {
                            let (changed, action) = handle_menu_key(&mut st, key, cfg);
                            dirty |= changed;
                            action
                        }
                        Some(_) => MenuAction::None,
                    };
                    if action != MenuAction::None {
                        dirty = true;
                    }
                    if let Some(outcome) = dispatch_action(action, &mut st, cfg, &mut apply_rx).await {
                        return Ok(outcome);
                    }
                }
            }
        }
    }
    .await;

    input_stop.cancel();
    let _ = input_handle.await;
    disable_menu_modes();
    ratatui::restore();
    outcome_res
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release() -> ReleaseInfo {
        ReleaseInfo {
            version: "9.9.9".to_owned(),
            html_url: String::new(),
            zip_url: "https://example.com/a.zip".to_owned(),
            zip_size: 1,
            sha256: "a".repeat(64),
        }
    }

    #[test]
    fn check_and_apply_results_map_to_banners() {
        assert_eq!(
            banner_after_check(Ok(UpdateCheckOutcome::Available(release()))),
            UpdateBanner::Offer(release())
        );
        assert_eq!(
            banner_after_check(Ok(UpdateCheckOutcome::UpToDate)),
            UpdateBanner::UpToDate
        );
        let offline = UpdateError::Network("timeout".to_owned());
        assert_eq!(
            banner_after_check(Ok(UpdateCheckOutcome::Unavailable(offline.clone()))),
            UpdateBanner::Failed(offline)
        );

        let rejected = UpdateError::Integrity("checksum".to_owned());
        assert_eq!(
            after_apply(Ok(Err(rejected.clone()))).unwrap_err(),
            UpdateBanner::Failed(rejected)
        );
        assert!(
            after_apply(Ok(Ok(PendingRestart {
                exe: PathBuf::from("x.exe")
            })))
            .is_ok()
        );
    }

    #[tokio::test]
    async fn dispatch_maps_actions_to_outcomes_and_side_effects() {
        let cfg = AppConfig::default();
        let mut st = MenuState::new(&cfg, None, true, "default", false);
        let mut apply_rx = None;
        assert!(matches!(
            dispatch_action(MenuAction::RunAll, &mut st, &cfg, &mut apply_rx).await,
            Some(MenuOutcome::RunAll)
        ));
        assert!(matches!(
            dispatch_action(MenuAction::Quit, &mut st, &cfg, &mut apply_rx).await,
            Some(MenuOutcome::Quit)
        ));
        assert!(
            dispatch_action(MenuAction::None, &mut st, &cfg, &mut apply_rx)
                .await
                .is_none()
        );
        assert!(apply_rx.is_none());
    }
}
