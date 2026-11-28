mod cli;
mod config;
mod discovery;
mod disk_info;
mod elevation;
/// Alvos do `cargo fuzz` (fora do binário publicado).
#[cfg(any(test, fuzzing))]
#[doc(hidden)]
pub mod fuzz_api;
mod parser;
mod report;
mod runner;
mod tui;
mod update;

use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Result, bail};
use chrono::Local;
use clap::Parser;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::cli::CliArgs;
use crate::config::{AppConfig, DEFAULT_CONFIG_FILENAME, exe_config_path, normalize_drive_letter};
use crate::discovery::{
    DrivePlan, RunMode, discover_drive_plan, discover_excluded_uncompress_plans,
    discover_single_folder_plan, discover_target_dir_plan,
};
use crate::elevation::{
    ChildJobObject, ensure_elevated, harden_dll_search, install_console_ctrl_handler,
    reset_console_stop,
};
use crate::report::{DriveReport, FinalReport, FolderStatus, format_bytes, format_duration};
use crate::runner::{RunnerEvent, spawn_drive_workers};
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

    if args.dry_run {
        let plans = build_plans(&args, &cfg)?;
        print_dry_run(&plans, cfg_source.as_deref(), elevated);
        return Ok(ExitCode::SUCCESS);
    }

    let interactive_tty = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    let use_plain = args.no_tui || !interactive_tty;

    let skip_menu = use_plain
        || args.run_all
        || args.uncompact_excluded
        || args.target_dir.is_some()
        || args.drives.is_some();

    if !interactive_tty
        && !args.run_all
        && !args.uncompact_excluded
        && !args.no_tui
        && args.target_dir.is_none()
        && args.drives.is_none()
    {
        eprintln!("error: stdin/stdout não é um terminal interativo para exibir o menu");
        eprintln!(
            "hint: passe --run-all --no-tui ou --uncompact-excluded --no-tui para execução automatizada"
        );
        return Ok(ExitCode::from(2));
    }

    let plans = if skip_menu {
        build_plans(&args, &cfg)?
    } else {
        match tui::menu::run_startup_menu(&cfg, cfg_source.as_deref(), elevated, !args.no_update)
            .await?
        {
            MenuOutcome::RunAll => build_plans(&args, &cfg)?,
            MenuOutcome::RunSingleFolder { path, algorithm } => {
                vec![discover_single_folder_plan(&path, algorithm, args.force)]
            }
            MenuOutcome::UncompactExcluded => discover_excluded_uncompress_plans(&cfg, None),
            MenuOutcome::RestartForUpdate(pending) => {
                println!("Atualização concluída — reiniciando compact-runner...");
                let status = pending.relaunch()?;
                let code = u8::try_from(status.code().unwrap_or(0)).unwrap_or(1);
                return Ok(ExitCode::from(code));
            }
            MenuOutcome::Quit => return Ok(ExitCode::SUCCESS),
        }
    };

    if plans.is_empty() {
        bail!("Nenhum disco ou pasta selecionado para execução.");
    }

    let job = Arc::new(ChildJobObject::new()?);

    let report = if use_plain {
        run_plain(plans, elevated, job).await?
    } else {
        tui::run_tui(plans, elevated, job).await?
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

fn build_plans(args: &CliArgs, cfg: &AppConfig) -> Result<Vec<DrivePlan>> {
    if let Some(target_dir) = &args.target_dir {
        if !target_dir.is_dir() {
            bail!(
                "O diretório informado em --target-dir não existe: {}",
                target_dir.display()
            );
        }
        return Ok(vec![discover_target_dir_plan(
            target_dir,
            args.algorithm,
            cfg,
            args.force,
        )]);
    }

    let filter_letters: Option<Vec<char>> = match &args.drives {
        Some(list) => {
            let mut letters = Vec::with_capacity(list.len());
            for raw in list {
                letters.push(normalize_drive_letter(raw)?);
            }
            Some(letters)
        }
        None => None,
    };

    if args.uncompact_excluded {
        return Ok(discover_excluded_uncompress_plans(
            cfg,
            filter_letters.as_deref(),
        ));
    }

    let mut plans = Vec::new();
    for drive_cfg in &cfg.drives {
        let letter = drive_cfg.normalized_letter()?;
        if let Some(ref allowed) = filter_letters
            && !allowed.contains(&letter)
        {
            continue;
        }
        plans.push(discover_drive_plan(drive_cfg, cfg, args.force)?);
    }

    if plans.is_empty()
        && let Some(allowed) = filter_letters
    {
        bail!(
            "Nenhum dos discos solicitados ({}) está configurado em [[drives]].",
            allowed
                .iter()
                .map(|c| format!("{c}:"))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }

    Ok(plans)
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
    job: Arc<ChildJobObject>,
) -> Result<FinalReport> {
    let started_at_wall = Local::now();
    let started_instant = Instant::now();
    let drive_count = plans.len();

    println!(
        "[{}] Iniciando compactação paralela em {} disco(s) (Admin: {})...",
        started_at_wall.format("%H:%M:%S"),
        drive_count,
        if elevated { "Sim" } else { "Não" },
    );

    for plan in &plans {
        for warning in &plan.warnings {
            eprintln!(
                "[{}] AVISO [{}] {warning}",
                Local::now().format("%H:%M:%S"),
                plan.label
            );
        }
    }

    let (tx, mut rx) = mpsc::unbounded_channel::<RunnerEvent>();
    let cancel = CancellationToken::new();
    let mut workers = spawn_drive_workers(plans, &tx, &cancel, &job);
    let mut collected: Vec<Option<DriveReport>> = vec![None; drive_count];

    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);
    let mut ctrl_c_armed = true;

    loop {
        tokio::select! {
            _ = &mut ctrl_c, if ctrl_c_armed => {
                ctrl_c_armed = false;
                println!("[{}] Ctrl+C recebido — cancelando processos compact.exe...", Local::now().format("%H:%M:%S"));
                cancel.cancel();
            }

            maybe_ev = rx.recv() => {
                if let Some(ev) = maybe_ev {
                    print_plain_event(&ev);
                }
            }

            Some(join_res) = workers.join_next() => {
                if let Ok((idx, report)) = join_res
                    && let Some(slot) = collected.get_mut(idx)
                {
                    *slot = Some(report);
                }
                if workers.is_empty() {
                    while let Ok(ev) = rx.try_recv() {
                        print_plain_event(&ev);
                    }
                    break;
                }
            }
        }
    }

    let drives: Vec<DriveReport> = collected.into_iter().flatten().collect();
    Ok(FinalReport {
        started_at: started_at_wall,
        finished_at: Local::now(),
        total_duration_secs: started_instant.elapsed().as_secs_f64(),
        cancelled: cancel.is_cancelled(),
        elevated,
        drives,
    })
}

fn print_plain_event(ev: &RunnerEvent) {
    let now = Local::now().format("%H:%M:%S");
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
        RunnerEvent::DriveStarted { .. }
        | RunnerEvent::FolderDirCount { .. }
        | RunnerEvent::FolderProgress { .. } => {}
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use clap::{CommandFactory, Parser};

    use super::*;
    use crate::config::Algorithm;
    use crate::discovery::CompactMode;

    fn args(list: &[&str]) -> CliArgs {
        CliArgs::try_parse_from(std::iter::once("compact-runner").chain(list.iter().copied()))
            .unwrap()
    }

    /// Config com um único disco que não existe nesta máquina (nenhum teste varre disco real).
    fn cfg_only(letter: char) -> AppConfig {
        toml::from_str(&format!(
            "[[drives]]\nletter = \"{letter}\"\nalgorithm = \"LZX\"\nexcludes = [\"Windows\"]\n"
        ))
        .unwrap()
    }

    #[test]
    fn cli_definition_is_consistent_and_parses_lists_and_aliases() {
        CliArgs::command().debug_assert();
        let a = args(&["--drives", "c,D:", "--algorithm", "lzx", "-n", "--force"]);
        assert_eq!(
            a.drives.as_deref(),
            Some(&["c".to_owned(), "D:".to_owned()][..])
        );
        assert_eq!(a.algorithm, Algorithm::Lzx);
        assert!(a.dry_run && a.force);
        assert_eq!(args(&[]).algorithm, Algorithm::Xpress4k);
        assert!(CliArgs::try_parse_from(["compact-runner", "--algorithm", "zip"]).is_err());
    }

    #[test]
    fn build_plans_rejects_unknown_or_invalid_drive_filters() {
        let cfg = cfg_only('Y');
        let err = build_plans(&args(&["--drives", "Z"]), &cfg).unwrap_err();
        assert!(err.to_string().contains("Z:"), "{err}");
        assert!(build_plans(&args(&["--drives", "12"]), &cfg).is_err());
        // Descompactar com filtro sem disco correspondente só resulta em plano vazio.
        let plans = build_plans(&args(&["--uncompact-excluded", "--drives", "Z"]), &cfg).unwrap();
        assert!(plans.is_empty());
    }

    #[test]
    fn build_plans_marks_missing_drive_unavailable() {
        if Path::new(r"Y:\").exists() {
            return;
        }
        let plans = build_plans(&args(&["--drives", "y"]), &cfg_only('Y')).unwrap();
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].label, "Y:");
        assert!(!plans[0].available);
        assert!(plans[0].tasks.is_empty());
    }

    #[test]
    fn build_plans_target_dir_uses_cli_algorithm_and_force() {
        let cfg = cfg_only('Y');
        let missing = std::env::temp_dir().join("compact_target_missing_dir_xyz");
        let missing_arg = missing.to_string_lossy().into_owned();
        assert!(build_plans(&args(&["--target-dir", &missing_arg]), &cfg).is_err());

        let base = std::env::temp_dir().join(format!("compact_target_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("b")).unwrap();
        fs::create_dir_all(base.join("a")).unwrap();
        let base_arg = base.to_string_lossy().into_owned();
        let plans = build_plans(
            &args(&[
                "--target-dir",
                &base_arg,
                "--algorithm",
                "XPRESS16K",
                "--force",
            ]),
            &cfg,
        )
        .unwrap();
        let _ = fs::remove_dir_all(&base);

        assert_eq!(plans.len(), 1);
        let names: Vec<&str> = plans[0].tasks.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["a", "b"]);
        for task in &plans[0].tasks {
            assert_eq!(task.mode, CompactMode::StandardExe(Algorithm::Xpress16k));
            assert!(task.force && task.recursive);
        }
    }
}
