pub mod menu;
pub mod state;
pub mod theme;
pub mod ui;

use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use chrono::Local;
use futures::StreamExt;
use ratatui::crossterm::{
    event::{
        DisableMouseCapture, EnableMouseCapture, Event, EventStream, KeyCode, KeyEvent,
        KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    },
    execute,
    terminal::SetTitle,
};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time;
use tokio_util::sync::CancellationToken;

use crate::discovery::DrivePlan;
use crate::elevation::{ChildJobObject, console_stop_requested};
use crate::report::{DriveReport, FinalReport};
use crate::runner::{RunnerEvent, spawn_drive_workers};

use self::state::{ActiveView, AppState};

pub(super) type PanicHook = Arc<dyn Fn(&std::panic::PanicHookInfo<'_>) + Sync + Send + 'static>;

/// Restaura o panic hook original ao sair da TUI (sem empilhar wrappers).
pub(super) struct PanicHookGuard(pub(super) Option<PanicHook>);

impl Drop for PanicHookGuard {
    fn drop(&mut self) {
        if let Some(orig) = self.0.take() {
            std::panic::set_hook(Box::new(move |info| orig(info)));
        }
    }
}

/// Liga ou desliga a captura do mouse no terminal (sempre desativada ao sair ou em pânico).
fn set_mouse(on: bool) {
    let mut out = std::io::stdout();
    let _ = if on {
        execute!(out, EnableMouseCapture)
    } else {
        execute!(out, DisableMouseCapture)
    };
}

/// Efeitos externos solicitados pelo controlador puro de teclado (testável sem terminal).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UiEffect {
    CancelRun,
    Exit,
    CycleTheme,
    SetMouse(bool),
    SaveReport,
}

fn lower_code(code: KeyCode) -> KeyCode {
    match code {
        KeyCode::Char(c) => KeyCode::Char(c.to_ascii_lowercase()),
        other => other,
    }
}

/// Controlador puro de teclado: trata Caps Lock, escada do Esc e atalhos.
fn handle_key(app: &mut AppState, key: KeyEvent) -> (bool, Vec<UiEffect>) {
    if key.kind != KeyEventKind::Press {
        return (false, Vec::new());
    }

    let mut effects = Vec::new();
    let is_ctrl_c =
        lower_code(key.code) == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL);

    if is_ctrl_c {
        if app.all_done || app.cancelling {
            effects.push(UiEffect::Exit);
        } else {
            app.cancelling = true;
            effects.push(UiEffect::CancelRun);
        }
        return (true, effects);
    }

    if app.show_help {
        if matches!(
            lower_code(key.code),
            KeyCode::Esc | KeyCode::Char('?' | 'q')
        ) {
            app.show_help = false;
            return (true, effects);
        }
        return (false, effects);
    }

    // Preserve uppercase `G` (jump to bottom / follow) vs lowercase `g` (jump to top).
    if key.code == KeyCode::Char('G') {
        app.resume_follow();
        return (true, effects);
    }

    match lower_code(key.code) {
        KeyCode::Char('?') => app.show_help = true,
        KeyCode::Esc => {
            if app.zoomed {
                app.zoomed = false;
            } else if app.active_view == ActiveView::SummaryReport && !app.all_done {
                app.active_view = ActiveView::LiveBoxes;
            } else if app.all_done {
                effects.push(UiEffect::Exit);
            } else {
                return (false, effects);
            }
        }
        KeyCode::Char('q') => {
            if app.all_done || app.cancelling {
                effects.push(UiEffect::Exit);
            } else {
                app.cancelling = true;
                effects.push(UiEffect::CancelRun);
            }
        }
        KeyCode::Enter if app.all_done => effects.push(UiEffect::Exit),
        KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => app.focus_next(),
        KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => app.focus_prev(),
        KeyCode::Char(c @ '1'..='9') => {
            let idx = (c as usize) - ('1' as usize);
            app.focus_drive(idx);
        }
        KeyCode::Up | KeyCode::Char('k') => app.scroll_up(1),
        KeyCode::Down | KeyCode::Char('j') => app.scroll_down(1),
        KeyCode::PageUp => app.scroll_up(10),
        KeyCode::PageDown => app.scroll_down(10),
        KeyCode::Home | KeyCode::Char('g') => app.jump_top(),
        KeyCode::End | KeyCode::Char('f') => app.resume_follow(),
        KeyCode::Char('z') => app.toggle_zoom(),
        KeyCode::Char('r') => app.toggle_report_view(),
        KeyCode::Char('t') => effects.push(UiEffect::CycleTheme),
        KeyCode::Char('m') => {
            app.mouse_enabled = !app.mouse_enabled;
            effects.push(UiEffect::SetMouse(app.mouse_enabled));
        }
        KeyCode::Char('s') if app.all_done => effects.push(UiEffect::SaveReport),
        _ => return (false, effects),
    }

    (true, effects)
}

/// Controlador puro de mouse: clique foca a caixa do disco, rodinha rola o log sob o cursor.
fn handle_mouse(app: &mut AppState, m: MouseEvent) -> bool {
    if app.show_help {
        return false;
    }

    match m.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            if app.active_view == ActiveView::LiveBoxes
                && let Some(idx) = app.drive_at(m.column, m.row)
            {
                app.focus_drive(idx);
                return true;
            }
            false
        }
        MouseEventKind::ScrollUp => {
            if app.active_view == ActiveView::LiveBoxes {
                if let Some(idx) = app.drive_at(m.column, m.row) {
                    app.focus_drive(idx);
                }
                app.scroll_up(3);
            } else {
                app.scroll_up(3);
            }
            true
        }
        MouseEventKind::ScrollDown => {
            if app.active_view == ActiveView::LiveBoxes {
                if let Some(idx) = app.drive_at(m.column, m.row) {
                    app.focus_drive(idx);
                }
                app.scroll_down(3);
            } else {
                app.scroll_down(3);
            }
            true
        }
        _ => false,
    }
}

/// Dedicated cancellable input reader so it always stops before `ratatui::restore()`.
fn spawn_input_reader(tx: mpsc::UnboundedSender<Event>, stop: CancellationToken) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut events = EventStream::new();
        loop {
            tokio::select! {
                _ = stop.cancelled() => break,
                next = events.next() => match next {
                    Some(Ok(ev)) => {
                        if tx.send(ev).is_err() {
                            break;
                        }
                    }
                    _ => break,
                },
            }
        }
    })
}

/// Runs the full interactive Ratatui interface until completion and user exit.
pub async fn run_tui(
    plans: Vec<DrivePlan>,
    elevated: bool,
    job: Arc<ChildJobObject>,
) -> Result<FinalReport> {
    let started_at_wall = Local::now();
    let initial_theme = theme::init_from_env();
    let mut app = AppState::new(&plans, elevated, initial_theme);
    let drive_count = plans.len();

    if std::io::stdout().is_terminal() {
        let _ = execute!(std::io::stdout(), SetTitle("compact-runner"));
    }

    // Guarda o hook original e isola o hook do ratatui para a thread da UI.
    let orig_hook: PanicHook = Arc::from(std::panic::take_hook());
    let orig_for_ratatui = Arc::clone(&orig_hook);
    std::panic::set_hook(Box::new(move |info| orig_for_ratatui(info)));
    let _hook_guard = PanicHookGuard(Some(orig_hook));

    let mut terminal = ratatui::try_init()?;
    let ratatui_hook = std::panic::take_hook();
    let ui_thread = std::thread::current().id();
    std::panic::set_hook(Box::new(move |info| {
        if std::thread::current().id() == ui_thread {
            set_mouse(false);
            ratatui_hook(info);
        }
    }));

    set_mouse(app.mouse_enabled);

    let (tx, mut rx) = mpsc::unbounded_channel::<RunnerEvent>();
    let cancel = CancellationToken::new();
    let mut workers = spawn_drive_workers(plans, &tx, &cancel, &job);

    let (input_tx, mut input_rx) = mpsc::unbounded_channel::<Event>();
    let input_stop = CancellationToken::new();
    let input_handle = spawn_input_reader(input_tx, input_stop.clone());

    let mut tick = time::interval(Duration::from_millis(120));
    let mut collected_reports: Vec<Option<DriveReport>> = vec![None; drive_count];
    let mut workers_finished = false;
    let mut dirty = true;
    let mut should_exit = false;

    let loop_res: Result<()> = async {
        loop {
            if std::mem::take(&mut dirty) {
                terminal.draw(|f| ui::render(f, &mut app))?;
            }

            if should_exit {
                break;
            }

            tokio::select! {
                _ = tick.tick() => {
                    if console_stop_requested() {
                        if app.all_done || app.cancelling {
                            should_exit = true;
                        } else {
                            app.cancelling = true;
                            cancel.cancel();
                        }
                        dirty = true;
                    } else if !app.all_done {
                        app.spinner_tick = app.spinner_tick.wrapping_add(1);
                        dirty = true;
                    }
                }

                maybe_runner_event = rx.recv(), if !workers_finished => {
                    if let Some(ev) = maybe_runner_event {
                        app.apply_event(ev);
                        while let Ok(next_ev) = rx.try_recv() {
                            app.apply_event(next_ev);
                        }
                        dirty = true;
                    }
                }

                Some(join_res) = workers.join_next(), if !workers_finished => {
                    if let Ok((idx, report)) = join_res
                        && let Some(slot) = collected_reports.get_mut(idx)
                    {
                        *slot = Some(report);
                    }
                    if workers.is_empty() {
                        workers_finished = true;
                        while let Ok(next_ev) = rx.try_recv() {
                            app.apply_event(next_ev);
                        }
                        let final_drives: Vec<DriveReport> = collected_reports
                            .iter()
                            .filter_map(Clone::clone)
                            .collect();
                        let final_report = FinalReport {
                            started_at: started_at_wall,
                            finished_at: Local::now(),
                            total_duration_secs: app.started_at.elapsed().as_secs_f64(),
                            cancelled: cancel.is_cancelled(),
                            elevated,
                            drives: final_drives,
                        };
                        app.set_final_report(final_report);
                    }
                    dirty = true;
                }

                maybe_term_event = input_rx.recv() => {
                    match maybe_term_event {
                        None => break,
                        Some(Event::Resize(_, _)) => {
                            dirty = true;
                        }
                        Some(Event::Mouse(m)) => {
                            if handle_mouse(&mut app, m) {
                                dirty = true;
                            }
                        }
                        Some(Event::Key(key)) => {
                            let (changed, effects) = handle_key(&mut app, key);
                            dirty |= changed;
                            for eff in effects {
                                match eff {
                                    UiEffect::CancelRun => cancel.cancel(),
                                    UiEffect::Exit => should_exit = true,
                                    UiEffect::CycleTheme => {
                                        let next = theme::next_theme(app.theme_name);
                                        theme::set(next);
                                        app.theme_name = next.name;
                                        dirty = true;
                                    }
                                    UiEffect::SetMouse(on) => set_mouse(on),
                                    UiEffect::SaveReport => {
                                        if let Some(ref rep) = app.final_report {
                                            let filename = format!(
                                                "compact-report-{}.txt",
                                                Local::now().format("%Y%m%d-%H%M%S")
                                            );
                                            let path = PathBuf::from(&filename);
                                            app.status_notice = match rep.export_to_file(&path) {
                                                Ok(()) => Some(format!("Salvo em {filename}")),
                                                Err(err) => Some(format!("Erro ao salvar: {err}")),
                                            };
                                            dirty = true;
                                        }
                                    }
                                }
                            }
                        }
                        Some(_) => {}
                    }
                }
            }
        }
        Ok(())
    }
    .await;

    // Encerra leitura de entrada e cancela workers antes de restaurar terminal e mouse.
    input_stop.cancel();
    let _ = input_handle.await;
    if !workers_finished {
        cancel.cancel();
        workers.abort_all();
    }
    set_mouse(false);
    ratatui::restore();
    loop_res?;

    if let Some(report) = app.final_report {
        return Ok(report);
    }

    let drives: Vec<DriveReport> = collected_reports.into_iter().flatten().collect();
    Ok(FinalReport {
        started_at: started_at_wall,
        finished_at: Local::now(),
        total_duration_secs: app.started_at.elapsed().as_secs_f64(),
        cancelled: true,
        elevated,
        drives,
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use ratatui::layout::Rect;

    use crate::config::Algorithm;
    use crate::discovery::{DrivePlan, RunMode};

    use super::*;

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn make_state() -> AppState {
        let plans = ["C", "D"]
            .into_iter()
            .map(|l| DrivePlan {
                label: format!("{l}:"),
                root_path: PathBuf::from(format!("{l}:\\")),
                mode: RunMode::Compress(Algorithm::Lzx),
                available: true,
                initial_space: None,
                tasks: vec![],
                skipped_excluded: vec![],
                skipped_reparse: vec![],
                skipped_inaccessible: vec![],
                warnings: vec![],
            })
            .collect::<Vec<_>>();
        AppState::new(&plans, true, "default")
    }

    #[test]
    fn key_controller_handles_caps_lock_and_quit_ladder() {
        let mut app = make_state();

        // Caps Lock 'Z' toggles zoom; Esc exits zoom before quitting
        let (dirty, eff) = handle_key(&mut app, press(KeyCode::Char('Z')));
        assert!(dirty);
        assert!(eff.is_empty());
        assert!(app.zoomed);

        let (dirty, eff) = handle_key(&mut app, press(KeyCode::Esc));
        assert!(dirty);
        assert!(eff.is_empty());
        assert!(!app.zoomed);

        // First 'Q' cancels; second 'Q' exits immediately
        let (_, eff1) = handle_key(&mut app, press(KeyCode::Char('Q')));
        assert_eq!(eff1, vec![UiEffect::CancelRun]);
        assert!(app.cancelling);

        let (_, eff2) = handle_key(&mut app, press(KeyCode::Char('q')));
        assert_eq!(eff2, vec![UiEffect::Exit]);
    }

    #[test]
    fn key_controller_switches_theme_and_toggles_mouse() {
        let mut app = make_state();
        let (_, eff) = handle_key(&mut app, press(KeyCode::Char('t')));
        assert_eq!(eff, vec![UiEffect::CycleTheme]);

        let (_, eff_m) = handle_key(&mut app, press(KeyCode::Char('m')));
        assert_eq!(eff_m, vec![UiEffect::SetMouse(false)]);
        assert!(!app.mouse_enabled);
    }

    #[test]
    fn mouse_click_focuses_drive_box_under_cursor() {
        let mut app = make_state();
        app.drive_rects = vec![(0, Rect::new(0, 0, 40, 10)), (1, Rect::new(40, 0, 40, 10))];
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 50,
            row: 3,
            modifiers: KeyModifiers::NONE,
        };
        assert!(handle_mouse(&mut app, click));
        assert_eq!(app.focused_drive, 1);
    }
}
