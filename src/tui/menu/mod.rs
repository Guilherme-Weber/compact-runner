//! Interactive start screen (menu + path input with paste support + auto-updater modal).
//!
//! - `mod.rs`: thin async loop dispatching actions to `TerminalSession`, the clipboard and `update`;
//! - `state.rs`: encapsulated state (`MenuState`) and pure transitions;
//! - `render.rs`: pure drawing of the screens and modals (no disk I/O).

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use ratatui::crossterm::event::Event;
use tokio::sync::oneshot;
use tokio::time;

use crate::config::{Algorithm, AppConfig, validate_update_repo};
use crate::platform::{create_start_menu_shortcut, read_clipboard_text_async, wait_console_stop};
use crate::update::{self, PendingRestart, UpdateError};

use super::session::TerminalSession;

mod render;
mod state;

use render::render_menu;
use state::{MenuAction, MenuState};

/// The user's choice on the start screen.
#[derive(Debug)]
pub enum MenuOutcome {
    RunAll,
    RunSingleFolder { path: PathBuf, algorithm: Algorithm },
    UncompactExcluded,
    RestartForUpdate(PendingRestart),
    Quit,
}

type ApplyRx = oneshot::Receiver<Result<PendingRestart, UpdateError>>;

/// Runs the action from the keyboard or the mouse; `Some` closes the menu with that choice.
async fn dispatch_action(
    action: MenuAction,
    session: &mut TerminalSession,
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
            let text = read_clipboard_text_async().await;
            st.apply_clipboard_result(text, cfg);
            None
        }
        MenuAction::CreateShortcut => {
            st.apply_shortcut_result(create_start_menu_shortcut().await);
            None
        }
        MenuAction::StartUpdate(rel) => {
            *apply_rx = Some(update::spawn_apply(rel));
            None
        }
        MenuAction::CycleTheme => {
            session.cycle_theme();
            None
        }
        MenuAction::Quit => Some(MenuOutcome::Quit),
    }
}

/// Awaits an optional `oneshot`; without a receiver it never resolves (the `select!` branch stays idle).
async fn recv_opt<T>(
    rx: &mut Option<oneshot::Receiver<T>>,
) -> Result<T, oneshot::error::RecvError> {
    match rx.as_mut() {
        Some(rx) => rx.await,
        None => std::future::pending().await,
    }
}

/// Shows the start menu in the TUI with the auto-updater in the background and returns the user's decision.
pub async fn run_startup_menu(
    session: &mut TerminalSession,
    cfg: &AppConfig,
    config_path: Option<&Path>,
    elevated: bool,
    enable_auto_update: bool,
) -> Result<MenuOutcome> {
    let mut check_rx = if enable_auto_update
        && cfg.auto_update
        && validate_update_repo(&cfg.update_repo).is_ok()
    {
        Some(update::spawn_check(cfg.update_repo.clone()))
    } else {
        None
    };

    let mut st = MenuState::new(cfg, config_path, elevated, check_rx.is_some());

    session.set_mouse(true);
    session.set_bracketed_paste(true);

    let mut tick = time::interval(Duration::from_millis(120));
    let mut apply_rx: Option<ApplyRx> = None;
    let mut dirty = true;

    let outcome_res: Result<MenuOutcome> = async {
        loop {
            if std::mem::take(&mut dirty) {
                session.draw(|f, t| render_menu(f, &mut st, t))?;
            }

            let animating = check_rx.is_some() || apply_rx.is_some();

            tokio::select! {
                _ = wait_console_stop() => {
                    return Ok(MenuOutcome::Quit);
                }

                _ = tick.tick(), if animating => {
                    st.tick_spinner();
                    dirty = true;
                }

                check_res = recv_opt(&mut check_rx), if check_rx.is_some() => {
                    check_rx = None;
                    st.apply_update_check(check_res);
                    dirty = true;
                }

                apply_res = recv_opt(&mut apply_rx), if apply_rx.is_some() => {
                    apply_rx = None;
                    if let Some(pending) = st.apply_update_result(apply_res) {
                        return Ok(MenuOutcome::RestartForUpdate(pending));
                    }
                    dirty = true;
                }

                maybe_ev = session.next_event() => {
                    let action = match maybe_ev {
                        None => return Ok(MenuOutcome::Quit),
                        Some(Event::Resize(_, _)) => {
                            dirty = true;
                            MenuAction::None
                        }
                        Some(Event::Paste(text)) => {
                            dirty |= st.handle_paste(&text, cfg);
                            MenuAction::None
                        }
                        Some(Event::Mouse(m)) => {
                            let (changed, action) = st.handle_mouse(m);
                            dirty |= changed;
                            action
                        }
                        Some(Event::Key(key)) => {
                            let (changed, action) = st.handle_key(key, cfg);
                            dirty |= changed;
                            action
                        }
                        Some(_) => MenuAction::None,
                    };
                    if action != MenuAction::None {
                        dirty = true;
                    }
                    if let Some(outcome) = dispatch_action(action, session, &mut st, cfg, &mut apply_rx).await {
                        return Ok(outcome);
                    }
                }
            }
        }
    }
    .await;

    session.set_bracketed_paste(false);
    outcome_res
}
