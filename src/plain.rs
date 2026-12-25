//! Line output for terminals without the TUI (`--no-tui`) and the dry run.

use std::fmt::Write as _;
use std::path::Path;
use std::sync::Arc;

use jiff::ZonedDateTime;

use crate::discovery::{DrivePlan, RunMode};
use crate::i18n::{tr, trf, yes_no};
use crate::platform::{ChildJobObject, wait_console_stop};
use crate::report::{FinalReport, FolderStatus, format_bytes, format_duration, printable};
use crate::runner::{ActiveRun, CacheOptions, RunStep, RunnerEvent};

/// A finished line and the stream it goes to.
#[derive(Debug, PartialEq, Eq)]
enum Line {
    Out(String),
    Err(String),
}

fn now() -> String {
    ZonedDateTime::now().strftime("%H:%M:%S").to_string()
}

pub fn print_dry_run(
    plans: &[DrivePlan],
    cfg_source: Option<&Path>,
    elevated: bool,
    file_cache: bool,
) {
    print!("{}", dry_run_text(plans, cfg_source, elevated, file_cache));
}

fn dry_run_text(
    plans: &[DrivePlan],
    cfg_source: Option<&Path>,
    elevated: bool,
    file_cache: bool,
) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "================================================================================"
    );
    let _ = writeln!(
        out,
        "{}",
        tr(" DRY RUN — compact-runner (no file will be changed)")
    );
    let _ = writeln!(
        out,
        "================================================================================"
    );
    let _ = writeln!(
        out,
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
        let _ = writeln!(
            out,
            "{}",
            tr(
                " File cache: on. Each compress command below covers its folder, but only new or changed files go to compact.exe (as file lists)"
            )
        );
    }

    let mut total_folders = 0usize;
    for plan in plans {
        out.push('\n');
        if !plan.available {
            let _ = writeln!(
                out,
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

        let _ = writeln!(
            out,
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
            let _ = writeln!(out, "{}", trf!("  WARNING: {0}", warning));
        }
        if !plan.skipped_excluded.is_empty() {
            let _ = writeln!(
                out,
                "{}",
                trf!("  Excluded: {0}", plan.skipped_excluded.join(", "))
            );
        }
        if !plan.skipped_reparse.is_empty() {
            let _ = writeln!(
                out,
                "{}",
                trf!(
                    "  Junctions/symlinks skipped: {0}",
                    plan.skipped_reparse.join(", ")
                )
            );
        }
        if !plan.skipped_inaccessible.is_empty() {
            let _ = writeln!(
                out,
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
            let _ = writeln!(out, "  {:>2}. {}", i + 1, task.display_command());
        }
    }

    out.push('\n');
    let _ = writeln!(
        out,
        "{}",
        trf!(
            "Planned: {0} folder(s) on {1} drive(s) in parallel.",
            total_folders,
            plans.len()
        )
    );
    let _ = writeln!(
        out,
        "================================================================================"
    );
    out
}

/// Runs the plans printing one line per folder and drive.
pub async fn run(
    plans: Vec<DrivePlan>,
    elevated: bool,
    job: &Arc<ChildJobObject>,
    cache: &CacheOptions,
) -> FinalReport {
    println!(
        "{}",
        trf!(
            "[{0}] Starting parallel compression on {1} drive(s) (Admin: {2})...",
            now(),
            plans.len(),
            yes_no(elevated),
        )
    );

    for plan in &plans {
        for warning in &plan.warnings {
            eprintln!(
                "{}",
                trf!("[{0}] WARNING [{1}] {2}", now(), plan.label, warning)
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
                print_event(&ev);
            }
            break;
        }

        tokio::select! {
            _ = &mut ctrl_c, if ctrl_c_armed => {
                ctrl_c_armed = false;
                println!("{}", trf!("[{0}] Ctrl+C received — cancelling compact.exe processes...", now()));
                run.cancel();
            }

            _ = wait_console_stop(), if !run.is_cancelled() => {
                println!("{}", trf!("[{0}] Shutdown signal received — cancelling compact.exe processes...", now()));
                run.cancel();
            }

            step = run.next_step() => {
                match step {
                    RunStep::Event(ev) => print_event(&ev),
                    RunStep::AllWorkersDone => {
                        while let Some(ev) = run.try_recv_event() {
                            print_event(&ev);
                        }
                        break;
                    }
                }
            }
        }
    }

    run.build_report(false)
}

fn print_event(ev: &RunnerEvent) {
    match event_line(ev, &now()) {
        Some(Line::Out(text)) => println!("{text}"),
        Some(Line::Err(text)) => eprintln!("{text}"),
        None => {}
    }
}

/// `None` for the events only the TUI shows.
fn event_line(ev: &RunnerEvent, now: &str) -> Option<Line> {
    Some(match ev {
        RunnerEvent::FolderStarted { path, .. } => {
            Line::Out(trf!("[{0}] >> Compressing: {1}", now, path))
        }
        RunnerEvent::FolderFinished { report, .. } => match &report.status {
            FolderStatus::Completed => Line::Out(trf!(
                "[{0}] OK [{1}] {2} — {3} saved ({4}x, {5} files, {6} errors, {7})",
                now,
                report.drive_label,
                report.folder_name,
                format_bytes(report.saved_bytes),
                format!("{:.2}", report.compression_ratio),
                report.files_compressed,
                report.error_count,
                format_duration(report.duration_secs),
            )),
            FolderStatus::Failed(reason) => Line::Err(trf!(
                "[{0}] ERROR [{1}] {2} — {3}",
                now,
                report.drive_label,
                report.folder_name,
                reason
            )),
            FolderStatus::Cancelled => Line::Out(trf!(
                "[{0}] CANCELLED [{1}] {2} ({3} saved)",
                now,
                report.drive_label,
                report.folder_name,
                format_bytes(report.saved_bytes),
            )),
        },
        RunnerEvent::DriveFinished { report, .. } => {
            if report.available {
                Line::Out(trf!(
                    "[{0}] == [{1}] Done: {2}/{3} folders | {4} saved | {5}",
                    now,
                    report.label,
                    report.folders_completed,
                    report.folders_planned,
                    format_bytes(report.saved_bytes),
                    format_duration(report.duration_secs),
                ))
            } else {
                Line::Out(trf!("[{0}] -- [{1}] Drive unavailable", now, report.label))
            }
        }
        RunnerEvent::Warning { message, .. } => {
            Line::Err(trf!("[{0}] WARNING {1}", now, printable(message)))
        }
        RunnerEvent::DriveStarted { .. }
        | RunnerEvent::FolderDirCount { .. }
        | RunnerEvent::FolderProgress { .. } => return None,
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::config::Algorithm;
    use crate::discovery::{CompactMode, FolderTask};
    use crate::report::{DriveReport, FolderReport};

    fn plan() -> DrivePlan {
        DrivePlan {
            label: "D:".to_owned(),
            root_path: PathBuf::from(r"D:\"),
            mode: RunMode::Compress(Algorithm::Lzx),
            available: true,
            initial_space: None,
            tasks: vec![FolderTask {
                drive_label: "D:".to_owned(),
                path: PathBuf::from(r"D:\Demo"),
                name: "Demo".to_owned(),
                mode: CompactMode::StandardExe(Algorithm::Lzx),
                force: false,
                recursive: true,
            }],
            skipped_excluded: vec!["WindowsApps".to_owned()],
            skipped_reparse: Vec::new(),
            skipped_inaccessible: Vec::new(),
            warnings: vec!["odd rule".to_owned()],
        }
    }

    fn folder(status: FolderStatus) -> RunnerEvent {
        RunnerEvent::FolderFinished {
            drive_idx: 0,
            report: FolderReport {
                drive_label: "D:".to_owned(),
                folder_name: "Demo".to_owned(),
                path: PathBuf::from(r"D:\Demo"),
                algorithm: "LZX".to_owned(),
                files_compressed: 3,
                files_unchanged: 0,
                directories_scanned: 1,
                original_bytes: 4096,
                compressed_bytes: 2048,
                saved_bytes: 2048,
                compression_ratio: 2.0,
                error_count: 1,
                duration_secs: 5.0,
                status,
            },
        }
    }

    #[test]
    fn dry_run_lists_commands_and_what_was_left_out() {
        let mut off = plan();
        off.available = false;
        off.label = "F:".to_owned();
        let text = dry_run_text(&[plan(), off], None, true, true);
        for part in [
            "Config: built-in default  |  Admin: Yes",
            "File cache: on",
            "Drive D: [LZX] (unknown space) \u{2014} 1 folder(s) to compress",
            "  WARNING: odd rule",
            "  Excluded: WindowsApps",
            "   1. ",
            "Drive F: [LZX] \u{2014} UNAVAILABLE",
            "Planned: 1 folder(s) on 2 drive(s)",
        ] {
            assert!(text.contains(part), "missing {part:?} in:\n{text}");
        }
        assert!(!dry_run_text(&[plan()], None, true, false).contains("File cache"));
    }

    #[test]
    fn failures_and_warnings_go_to_stderr() {
        let ok = event_line(&folder(FolderStatus::Completed), "10:00:00");
        assert!(matches!(ok, Some(Line::Out(t))
            if t.starts_with("[10:00:00] OK [D:] Demo") && t.contains("(2.00x, 3 files, 1 errors")));
        let failed = event_line(
            &folder(FolderStatus::Failed("code 5".to_owned())),
            "10:00:00",
        );
        assert!(matches!(failed, Some(Line::Err(t)) if t.ends_with("code 5")));
        let warning = RunnerEvent::Warning {
            drive_idx: 0,
            message: "a\u{1b}[2Jb".to_owned(),
        };
        assert!(matches!(event_line(&warning, "x"), Some(Line::Err(t)) if !t.contains('\u{1b}')));
        assert_eq!(
            event_line(&RunnerEvent::DriveStarted { drive_idx: 0 }, "x"),
            None
        );
    }

    #[test]
    fn unavailable_drive_has_its_own_line() {
        let ev = RunnerEvent::DriveFinished {
            drive_idx: 0,
            report: DriveReport {
                label: "F:".to_owned(),
                ..DriveReport::default()
            },
        };
        assert!(matches!(event_line(&ev, "x"), Some(Line::Out(t)) if t.contains("unavailable")));
    }
}
