// `unsafe` is limited to the Win32 adapters (`platform`, `winhttp`) and the fuzz crash hook.
#![deny(unsafe_code)]

mod cache;
mod cli;
mod config;
mod discovery;
/// `cargo fuzz` targets (not in the published binary).
#[cfg(any(test, fuzzing))]
#[doc(hidden)]
pub mod fuzz_api;
mod i18n;
mod parser;
mod plain;
#[expect(unsafe_code, reason = "Win32 adapters (FFI)")]
mod platform;
mod report;
mod runner;
mod terminal;
mod tui;
mod update;
#[cfg(windows)]
#[expect(unsafe_code, reason = "WinHTTP transport (FFI)")]
mod winhttp;

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Result, bail};
use clap::Parser;

use crate::cache::FileCache;
use crate::cli::{CliArgs, LaunchMode};
use crate::config::{AppConfig, DEFAULT_CONFIG_FILENAME, exe_config_path};
use crate::discovery::{DrivePlan, PlanRequest, plan_run};
use crate::i18n::{tr, trf};
use crate::platform::{
    ChildJobObject, ensure_elevated, harden_dll_search, install_console_ctrl_handler,
    reset_console_stop,
};
use crate::report::FinalReport;
use crate::runner::CacheOptions;
use crate::tui::TerminalSession;
use crate::tui::menu::MenuOutcome;
use crate::update::PendingRestart;

/// Cancelled run (the SIGINT convention).
const EXIT_CANCELLED: u8 = 130;

/// What the command line and the configuration settled before the mode is picked.
struct Launch<'a> {
    args: &'a CliArgs,
    cfg: &'a AppConfig,
    cfg_source: Option<&'a Path>,
    elevated: bool,
}

/// How the terminal session ended.
enum SessionEnd {
    Finished(FinalReport),
    RestartForUpdate(PendingRestart),
    Quit,
}

pub async fn run() -> Result<ExitCode> {
    harden_dll_search();
    reset_console_stop();
    install_console_ctrl_handler();
    update::remove_stale_old();

    let args = CliArgs::parse();
    // Before the configuration is read, so its errors already follow the choice: the flag, or
    // the Windows display language (the config file's `language` is applied right after).
    i18n::set(args.language.unwrap_or_default().resolve());

    if args.init_config {
        let target = args
            .config
            .or_else(exe_config_path)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_CONFIG_FILENAME));
        AppConfig::write_default_file(&target)?;
        println!(
            "{}",
            trf!("Default configuration written to: {0}", target.display())
        );
        return Ok(ExitCode::SUCCESS);
    }

    let (mut cfg, cfg_source) = AppConfig::load(args.config.as_deref())?;
    if args.language.is_none() {
        i18n::set(cfg.language.resolve());
    }
    if args.compact_os {
        cfg.use_compact_os_for_windows = true;
    }

    let elevated = ensure_elevated(args.allow_non_admin, args.dry_run)?;
    let interactive_tty = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();

    // In the portable terminal nobody reads the exit code, and one other than 0 keeps the window
    // open with a message: only a real error does that.
    let in_own_window = terminal::attach_to_host();

    let launch = Launch {
        args: &args,
        cfg: &cfg,
        cfg_source: cfg_source.as_deref(),
        elevated,
    };

    let report = match args.resolve_launch_mode(interactive_tty) {
        LaunchMode::InitConfig => unreachable!("handled above"),
        LaunchMode::DryRun => {
            let plans = plan_run(plan_request_from_args(&args), &cfg)?;
            // --force and option [3] run `compact /S` on whole folders: no file lists.
            let cache_used = cfg.file_cache && !args.force && !args.uncompact_excluded;
            plain::print_dry_run(&plans, cfg_source.as_deref(), elevated, cache_used);
            return Ok(ExitCode::SUCCESS);
        }
        LaunchMode::NonInteractiveError => {
            eprintln!(
                "{}",
                tr("error: stdin/stdout is not an interactive terminal for the menu")
            );
            eprintln!(
                "{}",
                tr(
                    "hint: pass --run-all --no-tui or --uncompact-excluded --no-tui for unattended runs"
                )
            );
            return Ok(ExitCode::from(2));
        }
        LaunchMode::DirectRun { use_plain: true } => {
            let mut plans = plan_run(plan_request_from_args(&args), &cfg)?;
            let (cache, job) = launch
                .prepare(&mut plans, |notice| {
                    println!("{notice}");
                    Ok(())
                })
                .await?;
            plain::run(plans, elevated, &job, &cache).await
        }
        mode @ (LaunchMode::DirectRun { use_plain: false } | LaunchMode::InteractiveMenu) => {
            let direct_plans = if mode == LaunchMode::InteractiveMenu {
                // Unelevated (tests), the terminal could not start this program back.
                if elevated && terminal::reopen_in_portable() {
                    return Ok(ExitCode::SUCCESS);
                }
                None
            } else {
                Some(plan_run(plan_request_from_args(&args), &cfg)?)
            };

            // The only place that opens and closes the session: whatever happens inside, the
            // terminal is back to normal before anything is printed.
            let mut session = TerminalSession::enter()?;
            let end = launch.run_in_session(&mut session, direct_plans).await;
            session.close().await;

            match end? {
                SessionEnd::Finished(report) => report,
                SessionEnd::Quit => return Ok(ExitCode::SUCCESS),
                SessionEnd::RestartForUpdate(pending) => {
                    println!("{}", tr("Update finished — restarting compact-runner..."));
                    let status = pending.relaunch()?;
                    let code = u8::try_from(status.code().unwrap_or(0)).unwrap_or(1);
                    return Ok(ExitCode::from(own_window_code(code, in_own_window)));
                }
            }
        }
    };

    // Always print the consolidated plain-text report to stdout when finished
    println!("\n{}", report.format_plain_text());

    if let Some(export_path) = &args.export {
        report.export_to_file(export_path)?;
        println!("{}", trf!("Report exported to: {0}", export_path.display()));
    }

    // Cancelled operations exit 130 (SIGINT convention) so chained scripts stop.
    let code = if report.cancelled { EXIT_CANCELLED } else { 0 };
    Ok(ExitCode::from(own_window_code(code, in_own_window)))
}

/// A cancelled run is no error in the portable terminal's own window: 0 lets it close.
const fn own_window_code(code: u8, in_own_window: bool) -> u8 {
    if in_own_window && code == EXIT_CANCELLED {
        0
    } else {
        code
    }
}

impl Launch<'_> {
    /// Everything that happens on the session's screens: the start menu, unless the plans are
    /// already known, and the run. Never closes the session.
    async fn run_in_session(
        &self,
        session: &mut TerminalSession,
        direct_plans: Option<Vec<DrivePlan>>,
    ) -> Result<SessionEnd> {
        let mut plans = if let Some(plans) = direct_plans {
            plans
        } else {
            let outcome = tui::menu::run_startup_menu(
                session,
                self.cfg,
                self.cfg_source,
                self.elevated,
                !self.args.no_update,
            )
            .await?;
            let folder;
            let request = match outcome {
                MenuOutcome::RestartForUpdate(pending) => {
                    return Ok(SessionEnd::RestartForUpdate(pending));
                }
                MenuOutcome::Quit => return Ok(SessionEnd::Quit),
                MenuOutcome::RunAll => plan_request_from_args(self.args),
                MenuOutcome::RunSingleFolder { path, algorithm } => {
                    folder = path;
                    PlanRequest::SingleFolder {
                        path: &folder,
                        algorithm,
                        force: self.args.force,
                    }
                }
                MenuOutcome::UncompactExcluded => PlanRequest::UncompactExcluded {
                    filter_drives: None,
                },
            };
            plan_run(request, self.cfg)?
        };
        let (cache, job) = self
            .prepare(&mut plans, |notice| Ok(session.show_notice(notice)?))
            .await?;
        tui::run_tui(session, plans, self.elevated, job, &cache)
            .await
            .map(SessionEnd::Finished)
    }

    /// Opens what a run needs. `notify` shows the one wait that can be long.
    async fn prepare(
        &self,
        plans: &mut [DrivePlan],
        notify: impl FnOnce(&str) -> Result<()>,
    ) -> Result<(CacheOptions, Arc<ChildJobObject>)> {
        if plans.is_empty() {
            bail!("{}", tr("No drive or folder selected to run."));
        }
        let cache_path = cache::exe_cache_path().filter(|_| self.cfg.file_cache);
        if cache_path.as_deref().is_some_and(cache::needs_upgrade) {
            notify(tr(
                "Converting the file cache to a smaller layout (only once)...",
            ))?;
        }
        let cache = open_file_cache(cache_path, self.cfg, self.args.rescan, plans).await;
        Ok((cache, Arc::new(ChildJobObject::new()?)))
    }
}

/// Opens the file cache next to the executable (ADR 0007). A cache that cannot be opened
/// (another program's file, another layout, locked) turns it off for this run with a warning on
/// the first available drive: the run itself goes on as before the cache existed.
async fn open_file_cache(
    path: Option<PathBuf>,
    cfg: &AppConfig,
    rescan: bool,
    plans: &mut [DrivePlan],
) -> CacheOptions {
    let mut options = CacheOptions {
        cache: None,
        rescan,
        skip_reparse: cfg.skip_reparse_points,
    };
    let Some(path) = path else {
        return options;
    };
    let opening = {
        let path = path.clone();
        tokio::task::spawn_blocking(move || FileCache::open(&path))
    };
    match opening.await.expect("opening the cache does not panic") {
        Ok(store) => options.cache = Some(Arc::new(store)),
        Err(err) => {
            if let Some(plan) = plans.iter_mut().find(|p| p.available) {
                plan.warnings.push(trf!(
                    "File cache off for this run ({0}: {1}): folders go to compact.exe whole",
                    path.display(),
                    err
                ));
            }
        }
    }
    options
}

fn plan_request_from_args(args: &CliArgs) -> PlanRequest<'_> {
    if let Some(target_dir) = &args.target_dir {
        return PlanRequest::TargetDir {
            path: target_dir,
            algorithm: args.algorithm,
            force: args.force,
        };
    }
    if args.uncompact_excluded {
        return PlanRequest::UncompactExcluded {
            filter_drives: args.drives.as_deref(),
        };
    }
    PlanRequest::All {
        filter_drives: args.drives.as_deref(),
        force: args.force,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_cancelled_run_in_the_own_window_hides_its_code() {
        assert_eq!(own_window_code(EXIT_CANCELLED, true), 0);
        assert_eq!(own_window_code(EXIT_CANCELLED, false), EXIT_CANCELLED);
        assert_eq!(own_window_code(1, true), 1);
        assert_eq!(own_window_code(0, false), 0);
    }
}
