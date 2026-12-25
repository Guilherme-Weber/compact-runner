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
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Result, bail};
use clap::Parser;
use jiff::ZonedDateTime;

use crate::cache::FileCache;
use crate::cli::{CliArgs, LaunchMode};
use crate::config::{AppConfig, DEFAULT_CONFIG_FILENAME, exe_config_path};
use crate::discovery::{DrivePlan, PlanRequest, RunMode, plan_run};
use crate::i18n::{tr, trf, yes_no};
use crate::platform::{
    ChildJobObject, ensure_elevated, harden_dll_search, install_console_ctrl_handler,
    reset_console_stop, wait_console_stop,
};
use crate::report::{FinalReport, FolderStatus, format_bytes, format_duration};
use crate::runner::{ActiveRun, CacheOptions, RunStep, RunnerEvent};
use crate::tui::TerminalSession;
use crate::tui::menu::MenuOutcome;

/// Cancelled run (the SIGINT convention).
const EXIT_CANCELLED: u8 = 130;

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

    let (plans, use_plain, mut session) = match args.resolve_launch_mode(interactive_tty) {
        LaunchMode::InitConfig => unreachable!("handled above"),
        LaunchMode::DryRun => {
            let plans = plan_run(plan_request_from_args(&args), &cfg)?;
            // --force and option [3] run `compact /S` on whole folders: no file lists.
            let cache_used = cfg.file_cache && !args.force && !args.uncompact_excluded;
            print_dry_run(&plans, cfg_source.as_deref(), elevated, cache_used);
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
        LaunchMode::DirectRun { use_plain } => {
            let plans = plan_run(plan_request_from_args(&args), &cfg)?;
            let session = if use_plain {
                None
            } else {
                Some(TerminalSession::enter()?)
            };
            (plans, use_plain, session)
        }
        LaunchMode::InteractiveMenu => {
            // Unelevated (tests), the terminal could not start this program back.
            if elevated && terminal::reopen_in_portable() {
                return Ok(ExitCode::SUCCESS);
            }
            let mut session = TerminalSession::enter()?;
            let menu_res = tui::menu::run_startup_menu(
                &mut session,
                &cfg,
                cfg_source.as_deref(),
                elevated,
                !args.no_update,
            )
            .await;
            let outcome = match menu_res {
                Ok(out) => out,
                Err(err) => {
                    session.close().await;
                    return Err(err);
                }
            };

            let plans_res = match outcome {
                MenuOutcome::RunAll => plan_run(plan_request_from_args(&args), &cfg),
                MenuOutcome::RunSingleFolder { path, algorithm } => plan_run(
                    PlanRequest::SingleFolder {
                        path: &path,
                        algorithm,
                        force: args.force,
                    },
                    &cfg,
                ),
                MenuOutcome::UncompactExcluded => plan_run(
                    PlanRequest::UncompactExcluded {
                        filter_drives: None,
                    },
                    &cfg,
                ),
                MenuOutcome::RestartForUpdate(pending) => {
                    session.close().await;
                    println!("{}", tr("Update finished — restarting compact-runner..."));
                    let status = pending.relaunch()?;
                    let code = u8::try_from(status.code().unwrap_or(0)).unwrap_or(1);
                    if in_own_window && code == EXIT_CANCELLED {
                        return Ok(ExitCode::SUCCESS);
                    }
                    return Ok(ExitCode::from(code));
                }
                MenuOutcome::Quit => {
                    session.close().await;
                    return Ok(ExitCode::SUCCESS);
                }
            };

            match plans_res {
                Ok(plans) => (plans, false, Some(session)),
                Err(err) => {
                    session.close().await;
                    return Err(err);
                }
            }
        }
    };

    if plans.is_empty() {
        if let Some(s) = session.take() {
            s.close().await;
        }
        bail!("{}", tr("No drive or folder selected to run."));
    }

    let mut plans = plans;
    let cache_path = cache::exe_cache_path().filter(|_| cfg.file_cache);
    if cache_path.as_deref().is_some_and(cache::needs_upgrade) {
        let notice = tr("Converting the file cache to a smaller layout (only once)...");
        match session.as_mut() {
            Some(s) => s.show_notice(notice)?,
            None => println!("{notice}"),
        }
    }
    let cache = open_file_cache(cache_path, &cfg, args.rescan, &mut plans).await;
    let job = Arc::new(ChildJobObject::new()?);

    let report = if use_plain {
        run_plain(plans, elevated, &job, &cache).await
    } else {
        let mut s = session.take().expect("TUI session initialized");
        let res = tui::run_tui(&mut s, plans, elevated, job, &cache).await;
        s.close().await;
        res?
    };

    // Always print the consolidated plain-text report to stdout when finished
    println!("\n{}", report.format_plain_text());

    if let Some(export_path) = &args.export {
        report.export_to_file(export_path)?;
        println!("{}", trf!("Report exported to: {0}", export_path.display()));
    }

    // Cancelled operations exit 130 (SIGINT convention) so chained scripts stop.
    if report.cancelled && !in_own_window {
        Ok(ExitCode::from(EXIT_CANCELLED))
    } else {
        Ok(ExitCode::SUCCESS)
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

fn print_dry_run(
    plans: &[DrivePlan],
    cfg_source: Option<&std::path::Path>,
    elevated: bool,
    file_cache: bool,
) {
    println!("================================================================================");
    println!(
        "{}",
        tr(" DRY RUN — compact-runner (no file will be changed)")
    );
    println!("================================================================================");
    println!(
        "{}",
        trf!(
            " Config: {0}  |  Admin: {1}",
            cfg_source.map_or_else(
                || tr("built-in default").to_owned(),
                |p| p.display().to_string()
            ),
            yes_no(elevated),
        )
    );
    if file_cache {
        println!(
            "{}",
            tr(
                " File cache: on. Each compress command below covers its folder, but only new or changed files go to compact.exe (as file lists)"
            )
        );
    }

    let mut total_folders = 0usize;
    for plan in plans {
        println!();
        if !plan.available {
            println!(
                "{}",
                trf!(
                    "Drive {0} [{1}] — UNAVAILABLE / NOT MOUNTED",
                    plan.label,
                    plan.mode
                )
            );
            continue;
        }
        total_folders += plan.tasks.len();
        let space_info = plan.initial_space.map_or_else(
            || tr("unknown space").to_owned(),
            |s| {
                trf!(
                    "free {0} / total {1}",
                    format_bytes(s.free_bytes),
                    format_bytes(s.total_bytes)
                )
            },
        );
        let action_verb = match plan.mode {
            RunMode::Compress(_) => tr("to compress"),
            RunMode::Uncompress => tr("to uncompress"),
        };

        println!(
            "{}",
            trf!(
                "Drive {0} [{1}] ({2}) — {3} folder(s) {4}",
                plan.label,
                plan.mode,
                space_info,
                plan.tasks.len(),
                action_verb
            )
        );
        for warning in &plan.warnings {
            println!("{}", trf!("  WARNING: {0}", warning));
        }
        if !plan.skipped_excluded.is_empty() {
            println!(
                "{}",
                trf!("  Excluded: {0}", plan.skipped_excluded.join(", "))
            );
        }
        if !plan.skipped_reparse.is_empty() {
            println!(
                "{}",
                trf!(
                    "  Junctions/symlinks skipped: {0}",
                    plan.skipped_reparse.join(", ")
                )
            );
        }
        if !plan.skipped_inaccessible.is_empty() {
            println!(
                "{}",
                trf!(
                    "  Inaccessible ({0}): {1}",
                    plan.skipped_inaccessible.len(),
                    plan.skipped_inaccessible
                        .iter()
                        .map(|(n, _)| n.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            );
        }
        for (i, task) in plan.tasks.iter().enumerate() {
            println!("  {:>2}. {}", i + 1, task.display_command());
        }
    }

    println!();
    println!(
        "{}",
        trf!(
            "Planned: {0} folder(s) on {1} drive(s) in parallel.",
            total_folders,
            plans.len()
        )
    );
    println!("================================================================================");
}

async fn run_plain(
    plans: Vec<DrivePlan>,
    elevated: bool,
    job: &Arc<ChildJobObject>,
    cache: &CacheOptions,
) -> FinalReport {
    println!(
        "{}",
        trf!(
            "[{0}] Starting parallel compression on {1} drive(s) (Admin: {2})...",
            ZonedDateTime::now().strftime("%H:%M:%S"),
            plans.len(),
            yes_no(elevated),
        )
    );

    for plan in &plans {
        for warning in &plan.warnings {
            eprintln!(
                "{}",
                trf!(
                    "[{0}] WARNING [{1}] {2}",
                    ZonedDateTime::now().strftime("%H:%M:%S"),
                    plan.label,
                    warning
                )
            );
        }
    }

    let mut run = ActiveRun::start(plans, elevated, job, cache);
    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);
    let mut ctrl_c_armed = true;

    loop {
        if run.is_finished() {
            while let Some(ev) = run.try_recv_event() {
                print_plain_event(&ev);
            }
            break;
        }

        tokio::select! {
            _ = &mut ctrl_c, if ctrl_c_armed => {
                ctrl_c_armed = false;
                println!("{}", trf!("[{0}] Ctrl+C received — cancelling compact.exe processes...", ZonedDateTime::now().strftime("%H:%M:%S")));
                run.cancel();
            }

            _ = wait_console_stop(), if !run.is_cancelled() => {
                println!("{}", trf!("[{0}] Shutdown signal received — cancelling compact.exe processes...", ZonedDateTime::now().strftime("%H:%M:%S")));
                run.cancel();
            }

            step = run.next_step() => {
                match step {
                    RunStep::Event(ev) => print_plain_event(&ev),
                    RunStep::AllWorkersDone => {
                        while let Some(ev) = run.try_recv_event() {
                            print_plain_event(&ev);
                        }
                        break;
                    }
                }
            }
        }
    }

    run.build_report(false)
}

fn print_plain_event(ev: &RunnerEvent) {
    let now = ZonedDateTime::now().strftime("%H:%M:%S");
    match ev {
        RunnerEvent::FolderStarted { path, .. } => {
            println!("{}", trf!("[{0}] >> Compressing: {1}", now, path));
        }
        RunnerEvent::FolderFinished { report, .. } => match &report.status {
            FolderStatus::Completed => {
                println!(
                    "{}",
                    trf!(
                        "[{0}] OK [{1}] {2} — {3} saved ({4}x, {5} files, {6} errors, {7})",
                        now,
                        report.drive_label,
                        report.folder_name,
                        format_bytes(report.saved_bytes),
                        format!("{:.2}", report.compression_ratio),
                        report.files_compressed,
                        report.error_count,
                        format_duration(report.duration_secs),
                    )
                );
            }
            FolderStatus::Failed(reason) => {
                eprintln!(
                    "{}",
                    trf!(
                        "[{0}] ERROR [{1}] {2} — {3}",
                        now,
                        report.drive_label,
                        report.folder_name,
                        reason
                    )
                );
            }
            FolderStatus::Cancelled => {
                println!(
                    "{}",
                    trf!(
                        "[{0}] CANCELLED [{1}] {2} ({3} saved)",
                        now,
                        report.drive_label,
                        report.folder_name,
                        format_bytes(report.saved_bytes),
                    )
                );
            }
        },
        RunnerEvent::DriveFinished { report, .. } => {
            if report.available {
                println!(
                    "{}",
                    trf!(
                        "[{0}] == [{1}] Done: {2}/{3} folders | {4} saved | {5}",
                        now,
                        report.label,
                        report.folders_completed,
                        report.folders_planned,
                        format_bytes(report.saved_bytes),
                        format_duration(report.duration_secs),
                    )
                );
            } else {
                println!(
                    "{}",
                    trf!("[{0}] -- [{1}] Drive unavailable", now, report.label)
                );
            }
        }
        RunnerEvent::Warning { message, .. } => {
            eprintln!(
                "{}",
                trf!("[{0}] WARNING {1}", now, crate::report::printable(message))
            );
        }
        RunnerEvent::DriveStarted { .. }
        | RunnerEvent::FolderDirCount { .. }
        | RunnerEvent::FolderProgress { .. } => {}
    }
}
