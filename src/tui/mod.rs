pub mod menu;
mod session;
#[cfg(test)]
mod shots;
pub mod state;
pub mod theme;
pub mod ui;
mod widgets;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use jiff::ZonedDateTime;
use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use tokio::time;

use crate::discovery::DrivePlan;
use crate::i18n::trf;
use crate::platform::{ChildJobObject, wait_console_stop};
use crate::report::FinalReport;
use crate::runner::{ActiveRun, CacheOptions, RunStep};
use crate::terminal::TaskbarProgress;

pub use self::session::TerminalSession;
use self::session::lower_code;
use self::state::{ActiveView, AppState};

/// Shortest time between two frames: events in between are drawn together.
const FRAME_INTERVAL: Duration = Duration::from_millis(33);

/// External effects requested by the pure keyboard controller (testable without a terminal).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UiEffect {
    CancelRun,
    Exit,
    CycleTheme,
    SetMouse(bool),
    SaveReport,
}

/// Pure keyboard controller: handles Caps Lock, the Esc ladder and shortcuts.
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

/// Pure mouse controller: a click focuses the drive box, the wheel scrolls the log under the cursor.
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

fn taskbar_progress(app: &AppState) -> TaskbarProgress {
    let percent = (app.overall_ratio() * 100.0) as u8;
    if app.all_done {
        TaskbarProgress::Hidden
    } else if app.cancelling {
        TaskbarProgress::Paused(percent)
    } else {
        TaskbarProgress::Normal(percent)
    }
}

/// Runs the full interactive Ratatui interface until completion and user exit.
pub async fn run_tui(
    session: &mut TerminalSession,
    plans: Vec<DrivePlan>,
    elevated: bool,
    job: Arc<ChildJobObject>,
    cache: &CacheOptions,
) -> Result<FinalReport> {
    let mut app = AppState::new(&plans, elevated);
    session.set_mouse(app.mouse_enabled);

    let mut run = ActiveRun::start(plans, elevated, &job, cache);

    let mut tick = time::interval(Duration::from_millis(120));
    tick.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    let mut next_frame = time::Instant::now();
    let mut dirty = true;
    let mut should_exit = false;
    let mut exit_when_done = false;

    let loop_res: Result<()> = async {
        loop {
            if should_exit {
                break;
            }

            let now = time::Instant::now();
            if dirty && now >= next_frame {
                dirty = false;
                next_frame = now + FRAME_INTERVAL;
                session.set_progress(taskbar_progress(&app));
                session.draw(|f, t| ui::render(f, &mut app, t))?;
            }

            tokio::select! {
                _ = time::sleep_until(next_frame), if dirty => {}

                _ = wait_console_stop() => {
                    if app.all_done || app.cancelling {
                        should_exit = true;
                    } else {
                        app.cancelling = true;
                        exit_when_done = true;
                        run.cancel();
                    }
                    dirty = true;
                }

                _ = tick.tick(), if !app.all_done => {
                    app.spinner_tick = app.spinner_tick.wrapping_add(1);
                    dirty = true;
                }

                step = run.next_step(), if !run.is_finished() => {
                    match step {
                        RunStep::Event(ev) => {
                            app.apply_event(*ev);
                            while let Some(next_ev) = run.try_recv_event() {
                                app.apply_event(next_ev);
                            }
                        }
                        RunStep::AllWorkersDone => {
                            while let Some(next_ev) = run.try_recv_event() {
                                app.apply_event(next_ev);
                            }
                            app.set_final_report(run.build_report(false));
                            if exit_when_done {
                                should_exit = true;
                            }
                        }
                    }
                    dirty = true;
                }

                maybe_term_event = session.next_event() => {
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
                                    UiEffect::CancelRun => run.cancel(),
                                    UiEffect::Exit => should_exit = true,
                                    UiEffect::CycleTheme => {
                                        session.cycle_theme();
                                        dirty = true;
                                    }
                                    UiEffect::SetMouse(on) => session.set_mouse(on),
                                    UiEffect::SaveReport => {
                                        if let Some(ref rep) = app.final_report {
                                            let filename = format!(
                                                "compact-report-{}.txt",
                                                ZonedDateTime::now().strftime("%Y%m%d-%H%M%S")
                                            );
                                            let path = PathBuf::from(&filename);
                                            app.status_notice = match rep.export_to_file(&path) {
                                                Ok(()) => Some(trf!("Saved to {0}", filename)),
                                                Err(err) => Some(trf!("Could not save: {0}", err)),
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

    if !run.is_finished() {
        run.abort_remaining();
    }
    loop_res?;

    if let Some(report) = app.final_report {
        return Ok(report);
    }

    Ok(run.build_report(true))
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
        AppState::new(&plans, true)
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
