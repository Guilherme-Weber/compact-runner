// `unsafe` fica restrito aos adaptadores Win32 (`platform`, `winhttp`) e ao hook de crash do fuzz.
#![deny(unsafe_code)]

mod cli;
mod config;
mod discovery;
/// Alvos do `cargo fuzz` (fora do binário publicado).
#[cfg(any(test, fuzzing))]
#[doc(hidden)]
pub mod fuzz_api;
mod parser;
#[expect(unsafe_code, reason = "adaptadores Win32 (FFI)")]
mod platform;
mod report;
mod runner;
mod tui;
mod update;
#[cfg(windows)]
#[expect(unsafe_code, reason = "transporte WinHTTP (FFI)")]
mod winhttp;

use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Result, bail};
use clap::Parser;
use jiff::ZonedDateTime;

use crate::cli::{CliArgs, LaunchMode};
use crate::config::{AppConfig, DEFAULT_CONFIG_FILENAME, exe_config_path};
use crate::discovery::{DrivePlan, PlanRequest, RunMode, plan_run};
use crate::platform::{
    ChildJobObject, ensure_elevated, harden_dll_search, install_console_ctrl_handler,
    reset_console_stop, wait_console_stop,
};
use crate::report::{FinalReport, FolderStatus, format_bytes, format_duration};
use crate::runner::{ActiveRun, RunStep, RunnerEvent};
use crate::tui::TerminalSession;
use crate::tui::menu::MenuOutcome;

pub async fn run() -> Result<ExitCode> {
    harden_dll_search();
    reset_console_stop();
    install_console_ctrl_handler();
    update::remove_stale_old();

    let args = CliArgs::parse();

    if args.init_config {
        let target = args
            .config
            .or_else(exe_config_path)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_CONFIG_FILENAME));
        AppConfig::write_default_file(&target)?;
        println!("Configuração padrão criada em: {}", target.display());
        return Ok(ExitCode::SUCCESS);
    }

    let (mut cfg, cfg_source) = AppConfig::load(args.config.as_deref())?;
    if args.compact_os {
        cfg.use_compact_os_for_windows = true;
    }

    let elevated = ensure_elevated(args.allow_non_admin, args.dry_run)?;
    let interactive_tty = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();

    let (plans, use_plain, mut session) = match args.resolve_launch_mode(interactive_tty) {
        LaunchMode::InitConfig => unreachable!("tratado acima"),
        LaunchMode::DryRun => {
            let plans = plan_run(plan_request_from_args(&args), &cfg)?;
            print_dry_run(&plans, cfg_source.as_deref(), elevated);
            return Ok(ExitCode::SUCCESS);
        }
        LaunchMode::NonInteractiveError => {
            eprintln!("error: stdin/stdout não é um terminal interativo para exibir o menu");
            eprintln!(
                "hint: passe --run-all --no-tui ou --uncompact-excluded --no-tui para execução automatizada"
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
                    println!("Atualização concluída — reiniciando compact-runner...");
                    let status = pending.relaunch()?;
                    let code = u8::try_from(status.code().unwrap_or(0)).unwrap_or(1);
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
        bail!("Nenhum disco ou pasta selecionado para execução.");
    }

    let job = Arc::new(ChildJobObject::new()?);

    let report = if use_plain {
        run_plain(plans, elevated, &job).await
    } else {
        let mut s = session.take().expect("TUI session initialized");
        let res = tui::run_tui(&mut s, plans, elevated, job).await;
        s.close().await;
        res?
    };

    // Always print the consolidated plain-text report to stdout when finished
    println!("\n{}", report.format_plain_text());

    if let Some(export_path) = &args.export {
        report.export_to_file(export_path)?;
        println!("Relatório exportado para: {}", export_path.display());
    }

    // Cancelled operations exit 130 (SIGINT convention) so chained scripts stop.
    if report.cancelled {
        Ok(ExitCode::from(130))
    } else {
        Ok(ExitCode::SUCCESS)
    }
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

fn print_dry_run(plans: &[DrivePlan], cfg_source: Option<&std::path::Path>, elevated: bool) {
    println!("================================================================================");
    println!(" DRY-RUN — compact-runner (nenhum arquivo será modificado)");
    println!("================================================================================");
    println!(
        " Config: {}  |  Admin: {}",
        cfg_source.map_or_else(|| "padrão embutido".to_owned(), |p| p.display().to_string()),
        if elevated { "Sim" } else { "Não" },
    );

    let mut total_folders = 0usize;
    for plan in plans {
        println!();
        if !plan.available {
            println!(
                "Disco {} [{}] — INDISPONÍVEL / NÃO MONTADO",
                plan.label, plan.mode
            );
            continue;
        }
        total_folders += plan.tasks.len();
        let space_info = plan.initial_space.map_or_else(
            || "espaço desconhecido".to_owned(),
            |s| {
                format!(
                    "livre {} / total {}",
                    format_bytes(s.free_bytes),
                    format_bytes(s.total_bytes)
                )
            },
        );
        let action_verb = match plan.mode {
            RunMode::Compress(_) => "para compactar",
            RunMode::Uncompress => "para descompactar",
        };

        println!(
            "Disco {} [{}] ({}) — {} pasta(s) {action_verb}",
            plan.label,
            plan.mode,
            space_info,
            plan.tasks.len()
        );
        for warning in &plan.warnings {
            println!("  AVISO: {warning}");
        }
        if !plan.skipped_excluded.is_empty() {
            println!("  Excluídas: {}", plan.skipped_excluded.join(", "));
        }
        if !plan.skipped_reparse.is_empty() {
            println!(
                "  Junctions/Symlinks ignorados: {}",
                plan.skipped_reparse.join(", ")
            );
        }
        if !plan.skipped_inaccessible.is_empty() {
            println!(
                "  Inacessíveis ({}): {}",
                plan.skipped_inaccessible.len(),
                plan.skipped_inaccessible
                    .iter()
                    .map(|(n, _)| n.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        for (i, task) in plan.tasks.iter().enumerate() {
            println!("  {:>2}. {}", i + 1, task.display_command());
        }
    }

    println!();
    println!(
        "Total planejado: {total_folders} pasta(s) em {} disco(s) em paralelo.",
        plans.len()
    );
    println!("================================================================================");
}

async fn run_plain(
    plans: Vec<DrivePlan>,
    elevated: bool,
    job: &Arc<ChildJobObject>,
) -> FinalReport {
    println!(
        "[{}] Iniciando compactação paralela em {} disco(s) (Admin: {})...",
        ZonedDateTime::now().strftime("%H:%M:%S"),
        plans.len(),
        if elevated { "Sim" } else { "Não" },
    );

    for plan in &plans {
        for warning in &plan.warnings {
            eprintln!(
                "[{}] AVISO [{}] {warning}",
                ZonedDateTime::now().strftime("%H:%M:%S"),
                plan.label
            );
        }
    }

    let mut run = ActiveRun::start(plans, elevated, job);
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
                println!("[{}] Ctrl+C recebido — cancelando processos compact.exe...", ZonedDateTime::now().strftime("%H:%M:%S"));
                run.cancel();
            }

            _ = wait_console_stop(), if !run.is_cancelled() => {
                println!("[{}] Sinal de encerramento recebido — cancelando processos compact.exe...", ZonedDateTime::now().strftime("%H:%M:%S"));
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
            println!("[{now}] >> Compactando: {path}");
        }
        RunnerEvent::FolderFinished { report, .. } => match &report.status {
            FolderStatus::Completed => {
                println!(
                    "[{now}] OK [{}] {} — {} salvos ({:.2}x, {} arqs, {} erros, {})",
                    report.drive_label,
                    report.folder_name,
                    format_bytes(report.saved_bytes),
                    report.compression_ratio,
                    report.files_compressed,
                    report.error_count,
                    format_duration(report.duration_secs),
                );
            }
            FolderStatus::Failed(reason) => {
                eprintln!(
                    "[{now}] ERRO [{}] {} — {}",
                    report.drive_label, report.folder_name, reason
                );
            }
            FolderStatus::Cancelled => {
                println!(
                    "[{now}] CANCELADO [{}] {} ({} salvos)",
                    report.drive_label,
                    report.folder_name,
                    format_bytes(report.saved_bytes),
                );
            }
        },
        RunnerEvent::DriveFinished { report, .. } => {
            if report.available {
                println!(
                    "[{now}] == [{}] Concluído: {}/{} pastas | {} salvos | {}",
                    report.label,
                    report.folders_completed,
                    report.folders_planned,
                    format_bytes(report.saved_bytes),
                    format_duration(report.duration_secs),
                );
            } else {
                println!("[{now}] -- [{}] Unidade indisponível", report.label);
            }
        }
        RunnerEvent::Warning { message, .. } => {
            eprintln!("[{now}] AVISO {}", crate::report::printable(message));
        }
        RunnerEvent::DriveStarted { .. }
        | RunnerEvent::FolderDirCount { .. }
        | RunnerEvent::FolderProgress { .. } => {}
    }
}
