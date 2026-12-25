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
use ratatui::crossterm::event::Event;
use tokio::time;

use crate::discovery::DrivePlan;
use crate::i18n::trf;
use crate::platform::{ChildJobObject, wait_console_stop};
use crate::report::FinalReport;
use crate::runner::{ActiveRun, CacheOptions, RunStep};
use crate::terminal::TaskbarProgress;

pub use self::session::TerminalSession;
use self::state::{AppState, UiEffect};

/// Shortest time between two frames: events in between are drawn together.
const FRAME_INTERVAL: Duration = Duration::from_millis(33);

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
                    if app.request_stop() == UiEffect::CancelRun {
                        exit_when_done = true;
                        run.cancel();
                    } else {
                        should_exit = true;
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
                            dirty |= app.handle_mouse(m);
                        }
                        Some(Event::Key(key)) => {
                            let (changed, effect) = app.handle_key(key);
                            dirty |= changed;
                            match effect {
                                UiEffect::None => {}
                                UiEffect::CancelRun => run.cancel(),
                                UiEffect::Exit => should_exit = true,
                                UiEffect::CycleTheme => {
                                    session.cycle_theme();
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
