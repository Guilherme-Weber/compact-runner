use std::collections::VecDeque;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::discovery::{CompactMode, DrivePlan, FolderTask, count_subdirectories_incremental};
use crate::disk_info::{DiskSpaceSnapshot, query_disk_space};
use crate::elevation::{ChildJobObject, printable};
use crate::parser::{FolderParseAccumulator, ParsedLine};
use crate::report::{DriveReport, FolderReport, FolderStatus, free_space_delta};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Maximum buffered lines flushed per tick so huge folders never flood the UI channel.
const MAX_BATCH_LINES: usize = 64;

/// Semantic kind of a raw output line from `compact.exe` for per-drive log boxes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactLogKind {
    DirHeader,
    FileOk,
    FileErr,
    Summary,
    Info,
}

/// A single line destined for a drive's live log box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactLogLine {
    pub text: String,
    pub kind: CompactLogKind,
}

/// Real-time events emitted by per-drive workers to the TUI or plain-text printer.
#[derive(Debug, Clone)]
pub enum RunnerEvent {
    DriveStarted {
        drive_idx: usize,
    },
    FolderStarted {
        drive_idx: usize,
        folder_name: String,
        path: String,
        command: String,
    },
    /// Background directory count update for the currently running folder.
    FolderDirCount {
        drive_idx: usize,
        dirs_total: u64,
        counting_done: bool,
    },
    FolderProgress {
        drive_idx: usize,
        current_subdir: String,
        last_file: String,
        live_dirs_visited: u64,
        live_files: u64,
        live_saved_bytes: u64,
        live_errors: u64,
        log_lines: VecDeque<CompactLogLine>,
    },
    FolderFinished {
        drive_idx: usize,
        report: FolderReport,
    },
    DriveFinished {
        drive_idx: usize,
        report: DriveReport,
    },
}

/// Spawns one concurrent worker task per drive. Each worker runs folders sequentially.
pub fn spawn_drive_workers(
    plans: Vec<DrivePlan>,
    tx: &mpsc::UnboundedSender<RunnerEvent>,
    cancel: &CancellationToken,
    job: &Arc<ChildJobObject>,
) -> JoinSet<(usize, DriveReport)> {
    let mut set = JoinSet::new();

    for (drive_idx, plan) in plans.into_iter().enumerate() {
        let tx_clone = tx.clone();
        let cancel_clone = cancel.clone();
        let job_clone = Arc::clone(job);

        set.spawn(async move {
            let report = run_drive_worker(drive_idx, plan, tx_clone, cancel_clone, job_clone).await;
            (drive_idx, report)
        });
    }

    set
}

async fn run_drive_worker(
    drive_idx: usize,
    plan: DrivePlan,
    tx: mpsc::UnboundedSender<RunnerEvent>,
    cancel: CancellationToken,
    job: Arc<ChildJobObject>,
) -> DriveReport {
    let drive_start = Instant::now();
    let alg_label = plan.mode.to_string();

    if !plan.available {
        let report = DriveReport {
            label: plan.label,
            algorithm: alg_label,
            available: false,
            folders_planned: 0,
            folders_completed: 0,
            folders_failed: 0,
            folders_cancelled: 0,
            skipped_excluded: plan.skipped_excluded,
            skipped_reparse: plan.skipped_reparse,
            files_compressed: 0,
            original_bytes: 0,
            compressed_bytes: 0,
            saved_bytes: 0,
            error_count: 0,
            initial_space: None,
            final_space: None,
            volume_free_delta_bytes: None,
            duration_secs: 0.0,
            folders: Vec::new(),
        };
        let _ = tx.send(RunnerEvent::DriveFinished {
            drive_idx,
            report: report.clone(),
        });
        return report;
    }

    let _ = tx.send(RunnerEvent::DriveStarted { drive_idx });

    let folders_planned = plan.tasks.len();
    let mut folder_reports = Vec::with_capacity(folders_planned);
    let mut folders_completed = 0usize;
    let mut folders_failed = 0usize;
    let mut folders_cancelled = 0usize;
    let mut total_files = 0u64;
    let mut total_orig = 0u64;
    let mut total_comp = 0u64;
    let mut total_saved = 0u64;
    let mut total_errors = 0u64;

    for (folder_idx, task) in plan.tasks.iter().enumerate() {
        if cancel.is_cancelled() {
            folders_cancelled += folders_planned.saturating_sub(folder_idx);
            break;
        }

        let _ = tx.send(RunnerEvent::FolderStarted {
            drive_idx,
            folder_name: task.name.clone(),
            path: task.path.display().to_string(),
            command: task.display_command(),
        });

        let folder_report = run_single_folder(drive_idx, task, &tx, &cancel, &job).await;

        match &folder_report.status {
            FolderStatus::Completed => folders_completed += 1,
            FolderStatus::Failed(_) => folders_failed += 1,
            FolderStatus::Cancelled => folders_cancelled += 1,
        }

        total_files = total_files.saturating_add(folder_report.files_compressed);
        total_orig = total_orig.saturating_add(folder_report.original_bytes);
        total_comp = total_comp.saturating_add(folder_report.compressed_bytes);
        total_saved = total_saved.saturating_add(folder_report.saved_bytes);
        total_errors = total_errors.saturating_add(folder_report.error_count);

        let _ = tx.send(RunnerEvent::FolderFinished {
            drive_idx,
            report: folder_report.clone(),
        });
        folder_reports.push(folder_report);

        if cancel.is_cancelled() {
            let remaining = folders_planned.saturating_sub(folder_idx + 1);
            folders_cancelled += remaining;
            break;
        }
    }

    let final_space: Option<DiskSpaceSnapshot> = query_disk_space(&plan.root_path);
    let volume_free_delta_bytes = match (plan.initial_space, final_space) {
        (Some(init), Some(fin)) => Some(free_space_delta(init.free_bytes, fin.free_bytes)),
        _ => None,
    };

    let report = DriveReport {
        label: plan.label,
        algorithm: alg_label,
        available: true,
        folders_planned,
        folders_completed,
        folders_failed,
        folders_cancelled,
        skipped_excluded: plan.skipped_excluded,
        skipped_reparse: plan.skipped_reparse,
        files_compressed: total_files,
        original_bytes: total_orig,
        compressed_bytes: total_comp,
        saved_bytes: total_saved,
        error_count: total_errors,
        initial_space: plan.initial_space,
        final_space,
        volume_free_delta_bytes,
        duration_secs: drive_start.elapsed().as_secs_f64(),
        folders: folder_reports,
    };

    let _ = tx.send(RunnerEvent::DriveFinished {
        drive_idx,
        report: report.clone(),
    });

    report
}

async fn run_single_folder(
    drive_idx: usize,
    task: &FolderTask,
    tx: &mpsc::UnboundedSender<RunnerEvent>,
    cancel: &CancellationToken,
    job: &Arc<ChildJobObject>,
) -> FolderReport {
    let start = Instant::now();
    let alg_name = match task.mode {
        CompactMode::StandardExe(alg) => alg.to_string(),
        CompactMode::CompactOs => "CompactOS".to_owned(),
        CompactMode::UncompressExe => "UNCOMPACT".to_owned(),
    };

    // Count subdirectories concurrently so compact.exe starts immediately with zero delay.
    let count_cancel = cancel.child_token();
    let walks_tree = matches!(
        task.mode,
        CompactMode::StandardExe(_) | CompactMode::UncompressExe
    );
    if walks_tree && !task.recursive {
        // Sem `/S` o compact.exe só passa pela própria pasta.
        let _ = tx.send(RunnerEvent::FolderDirCount {
            drive_idx,
            dirs_total: 1,
            counting_done: true,
        });
    }
    let counter_handle = if walks_tree && task.recursive {
        let count_path = task.path.clone();
        let count_tx = tx.clone();
        let token = count_cancel.clone();
        Some(tokio::task::spawn_blocking(move || {
            let final_count = count_subdirectories_incremental(&count_path, &token, |so_far| {
                if !token.is_cancelled() {
                    let _ = count_tx.send(RunnerEvent::FolderDirCount {
                        drive_idx,
                        dirs_total: so_far,
                        counting_done: false,
                    });
                }
            });
            if !token.is_cancelled() {
                let _ = count_tx.send(RunnerEvent::FolderDirCount {
                    drive_idx,
                    dirs_total: final_count,
                    counting_done: true,
                });
            }
        }))
    } else {
        None
    };

    let mut cmd = Command::new("compact.exe");
    cmd.args(task.compact_args())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    if matches!(
        task.mode,
        CompactMode::StandardExe(_) | CompactMode::UncompressExe
    ) {
        cmd.current_dir(&task.path);
    }

    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            count_cancel.cancel();
            if let Some(h) = counter_handle {
                let _ = h.await;
            }
            return FolderReport {
                drive_label: task.drive_label.clone(),
                folder_name: task.name.clone(),
                path: task.path.clone(),
                algorithm: alg_name,
                files_compressed: 0,
                directories_scanned: 0,
                original_bytes: 0,
                compressed_bytes: 0,
                saved_bytes: 0,
                compression_ratio: 1.0,
                error_count: 1,
                duration_secs: start.elapsed().as_secs_f64(),
                status: FolderStatus::Failed(format!("Falha ao iniciar compact.exe: {err}")),
            };
        }
    };

    if let Some(pid) = child.id() {
        // Best-effort assignment: process may already have exited very quickly on empty dirs.
        let _ = job.assign_pid(pid);
    }

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    // Drain stderr concurrently so the child can never block on a full pipe,
    // and collect error messages to surface inside the drive's log box.
    let stderr_handle = tokio::spawn(async move {
        let mut err_count = 0u64;
        let mut err_lines = Vec::new();
        if let Some(err_pipe) = stderr {
            let mut reader = BufReader::new(err_pipe);
            let mut buf = Vec::with_capacity(256);
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let text = String::from_utf8_lossy(&buf);
                        let trimmed = printable(text.trim());
                        if !trimmed.is_empty() {
                            err_count = err_count.saturating_add(1);
                            if err_lines.len() < 32 {
                                err_lines.push(CompactLogLine {
                                    text: format!("[ERR] {trimmed}"),
                                    kind: CompactLogKind::FileErr,
                                });
                            }
                        }
                    }
                }
            }
        }
        (err_count, err_lines)
    });

    let mut acc = FolderParseAccumulator::default();
    let mut was_cancelled = false;
    let mut last_emit = Instant::now() - Duration::from_secs(1);
    let emit_interval = Duration::from_millis(60);
    let mut pending_logs: VecDeque<CompactLogLine> = VecDeque::with_capacity(MAX_BATCH_LINES);

    if let Some(out_pipe) = stdout {
        let mut reader = BufReader::new(out_pipe);
        let mut buf = Vec::with_capacity(512);
        loop {
            buf.clear();
            tokio::select! {
                _ = cancel.cancelled() => {
                    was_cancelled = true;
                    let _ = child.kill().await;
                    break;
                }
                read_res = reader.read_until(b'\n', &mut buf) => {
                    match read_res {
                        Ok(0) => break,
                        Ok(_) => {
                            let text = String::from_utf8_lossy(&buf);
                            let trimmed = printable(text.trim());
                            if trimmed.is_empty() {
                                continue;
                            }
                            let parsed = acc.ingest(&trimmed);
                            let kind = classify_log_kind(&parsed);

                            if pending_logs.len() >= MAX_BATCH_LINES {
                                // O(1) drop from front via VecDeque instead of O(n) Vec::remove(0)
                                pending_logs.pop_front();
                            }
                            pending_logs.push_back(CompactLogLine {
                                text: trimmed.into_owned(),
                                kind,
                            });

                            let should_flush = matches!(
                                parsed,
                                ParsedLine::EnteringDir(_)
                                    | ParsedLine::FileError(_)
                                    | ParsedLine::SummaryRatio(_)
                            ) || last_emit.elapsed() >= emit_interval;

                            if should_flush {
                                last_emit = Instant::now();
                                let _ = tx.send(RunnerEvent::FolderProgress {
                                    drive_idx,
                                    current_subdir: acc.current_subdir.clone(),
                                    last_file: acc.last_file.clone(),
                                    live_dirs_visited: acc.live_dirs_visited,
                                    live_files: acc.effective_files(),
                                    live_saved_bytes: acc.effective_saved_bytes(),
                                    live_errors: acc.error_count,
                                    log_lines: std::mem::take(&mut pending_logs),
                                });
                            }
                        }
                        Err(_) => break,
                    }
                }
            }
        }
    }

    let exit_status = if was_cancelled {
        let _ = child.wait().await;
        None
    } else {
        tokio::select! {
            _ = cancel.cancelled() => {
                was_cancelled = true;
                let _ = child.kill().await;
                let _ = child.wait().await;
                None
            }
            status = child.wait() => status.ok(),
        }
    };

    // Stop the background directory counter immediately once compact.exe finishes.
    count_cancel.cancel();
    if let Some(h) = counter_handle {
        let _ = h.await;
    }

    let (stderr_errors, stderr_lines) = stderr_handle.await.unwrap_or((0, Vec::new()));
    acc.error_count = acc.error_count.saturating_add(stderr_errors);
    pending_logs.extend(stderr_lines);

    if !pending_logs.is_empty() {
        let _ = tx.send(RunnerEvent::FolderProgress {
            drive_idx,
            current_subdir: acc.current_subdir.clone(),
            last_file: acc.last_file.clone(),
            live_dirs_visited: acc.live_dirs_visited,
            live_files: acc.effective_files(),
            live_saved_bytes: acc.effective_saved_bytes(),
            live_errors: acc.error_count,
            log_lines: pending_logs,
        });
    }

    let status = if was_cancelled {
        FolderStatus::Cancelled
    } else {
        match exit_status {
            // compact.exe with /I may exit non-zero if locked files were skipped while others succeeded.
            Some(st) if st.success() || acc.summary_files.is_some() => FolderStatus::Completed,
            Some(st) => {
                FolderStatus::Failed(format!("compact.exe retornou código {:?}", st.code()))
            }
            None => FolderStatus::Failed("Falha ao aguardar compact.exe".to_owned()),
        }
    };

    FolderReport {
        drive_label: task.drive_label.clone(),
        folder_name: task.name.clone(),
        path: task.path.clone(),
        algorithm: alg_name,
        files_compressed: acc.effective_files(),
        directories_scanned: acc.effective_directories(),
        original_bytes: acc.effective_original_bytes(),
        compressed_bytes: acc.effective_compressed_bytes(),
        saved_bytes: acc.effective_saved_bytes(),
        compression_ratio: acc.effective_ratio(),
        error_count: acc.error_count,
        duration_secs: start.elapsed().as_secs_f64(),
        status,
    }
}

const fn classify_log_kind(parsed: &ParsedLine) -> CompactLogKind {
    match parsed {
        ParsedLine::EnteringDir(_) => CompactLogKind::DirHeader,
        ParsedLine::FileCompressed { .. } | ParsedLine::FileUncompressed(_) => {
            CompactLogKind::FileOk
        }
        ParsedLine::FileError(_) => CompactLogKind::FileErr,
        ParsedLine::SummaryFiles { .. }
        | ParsedLine::SummaryBytes { .. }
        | ParsedLine::SummaryRatio(_) => CompactLogKind::Summary,
        ParsedLine::Other => CompactLogKind::Info,
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::fs;

    use crate::config::{Algorithm, AppConfig};
    use crate::discovery::discover_target_dir_plan;

    use super::*;

    #[tokio::test]
    async fn parallel_workers_emit_per_drive_logs_and_save_space() {
        let base = std::env::temp_dir().join(format!("compact_runner_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);

        let drive_a = base.join("DriveA");
        let drive_b = base.join("DriveB");
        fs::create_dir_all(drive_a.join("Pasta1")).unwrap();
        fs::create_dir_all(drive_b.join("Pasta2")).unwrap();

        let payload = "Compactacao NTFS paralela em Rust! ".repeat(4_000);
        fs::write(drive_a.join("Pasta1").join("a.txt"), &payload).unwrap();
        fs::write(drive_b.join("Pasta2").join("b.txt"), &payload).unwrap();

        let cfg = AppConfig::default();
        let plans = vec![
            discover_target_dir_plan(&drive_a, Algorithm::Xpress4k, &cfg, false),
            discover_target_dir_plan(&drive_b, Algorithm::Lzx, &cfg, false),
        ];

        let (tx, mut rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let job = Arc::new(ChildJobObject::new().unwrap());

        let mut workers = spawn_drive_workers(plans, &tx, &cancel, &job);
        let mut reports = Vec::new();
        while let Some(res) = workers.join_next().await {
            reports.push(res.unwrap());
        }

        let mut log_counts = [0usize; 2];
        while let Ok(ev) = rx.try_recv() {
            if let RunnerEvent::FolderProgress {
                drive_idx,
                log_lines,
                ..
            } = ev
            {
                log_counts[drive_idx] += log_lines.len();
            }
        }

        let _ = fs::remove_dir_all(&base);

        assert_eq!(reports.len(), 2);
        assert!(log_counts[0] > 0, "expected live log lines for drive 0");
        assert!(log_counts[1] > 0, "expected live log lines for drive 1");
        for (_, rep) in reports {
            assert_eq!(rep.folders_completed, 1);
            assert_eq!(rep.files_compressed, 1);
            assert!(rep.saved_bytes > 0);
        }
    }
}
