use std::collections::VecDeque;
use std::future::Future;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use jiff::ZonedDateTime;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::discovery::{CompactMode, DrivePlan, FolderTask, count_subdirectories_incremental};
use crate::i18n::{tr, trf};
use crate::parser::{FolderParseAccumulator, ParsedLine};
use crate::platform::{ChildJobObject, DiskSpaceSnapshot, query_disk_space, system_program_path};
use crate::report::{
    DriveReport, FinalReport, FolderReport, FolderStatus, free_space_delta, printable,
};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Maximum buffered lines flushed per tick so huge folders never flood the UI channel.
const MAX_BATCH_LINES: usize = 64;
const MAX_STDERR_LINES: usize = 32;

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
    /// Non-fatal problem worth showing to the user (TUI log box and `--no-tui` output).
    Warning {
        drive_idx: usize,
        message: String,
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

#[derive(Debug)]
pub enum RunStep {
    Event(Box<RunnerEvent>),
    AllWorkersDone,
}

/// Coordinates per-drive worker tasks, cancellation, event streaming, and `FinalReport` assembly
/// for both `--no-tui` (`run_plain`) and interactive TUI (`run_tui`).
pub struct ActiveRun {
    started_at_wall: ZonedDateTime,
    started_instant: Instant,
    elevated: bool,
    rx: mpsc::UnboundedReceiver<RunnerEvent>,
    rx_closed: bool,
    cancel: CancellationToken,
    workers: JoinSet<(usize, DriveReport)>,
    collected: Vec<Option<DriveReport>>,
    workers_finished: bool,
}

impl ActiveRun {
    pub fn start(plans: Vec<DrivePlan>, elevated: bool, job: &Arc<ChildJobObject>) -> Self {
        let drive_count = plans.len();
        let (tx, rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let workers = spawn_drive_workers(plans, &tx, &cancel, job);

        Self {
            started_at_wall: ZonedDateTime::now(),
            started_instant: Instant::now(),
            elevated,
            rx,
            rx_closed: false,
            cancel,
            workers,
            collected: vec![None; drive_count],
            workers_finished: drive_count == 0,
        }
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    pub const fn is_finished(&self) -> bool {
        self.workers_finished
    }

    pub fn try_recv_event(&mut self) -> Option<RunnerEvent> {
        self.rx.try_recv().ok()
    }

    /// Advances the run by yielding the next worker event or signaling once all workers finish.
    pub async fn next_step(&mut self) -> RunStep {
        if self.workers_finished {
            return RunStep::AllWorkersDone;
        }
        loop {
            tokio::select! {
                maybe_ev = self.rx.recv(), if !self.rx_closed => {
                    match maybe_ev {
                        Some(ev) => return RunStep::Event(Box::new(ev)),
                        None => self.rx_closed = true,
                    }
                }
                Some(res) = self.workers.join_next() => {
                    if let Ok((idx, report)) = res
                        && let Some(slot) = self.collected.get_mut(idx)
                    {
                        *slot = Some(report);
                    }
                    if self.workers.is_empty() {
                        self.workers_finished = true;
                        return RunStep::AllWorkersDone;
                    }
                }
            }
        }
    }

    pub fn build_report(&self, force_cancelled: bool) -> FinalReport {
        let drives: Vec<DriveReport> = self.collected.iter().flatten().cloned().collect();
        FinalReport {
            started_at: self.started_at_wall.clone(),
            finished_at: ZonedDateTime::now(),
            total_duration_secs: self.started_instant.elapsed().as_secs_f64(),
            cancelled: force_cancelled || self.cancel.is_cancelled(),
            elevated: self.elevated,
            drives,
        }
    }

    pub fn abort_remaining(&mut self) {
        self.cancel.cancel();
        self.workers.abort_all();
        self.workers_finished = true;
    }
}

/// Spawns one concurrent worker task per drive. Each worker runs folders sequentially.
fn spawn_drive_workers(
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProcessExit {
    Success,
    Code(Option<i32>),
    WaitFailed,
}

#[expect(
    clippy::disallowed_methods,
    reason = "the only compact.exe spawn; the child joins the Job Object right after"
)]
async fn run_single_folder(
    drive_idx: usize,
    task: &FolderTask,
    tx: &mpsc::UnboundedSender<RunnerEvent>,
    cancel: &CancellationToken,
    job: &Arc<ChildJobObject>,
) -> FolderReport {
    let start = Instant::now();
    let alg_name = task.mode.to_string();

    // Count subdirectories concurrently so compact.exe starts immediately with zero delay.
    let count_cancel = cancel.child_token();
    let walks_tree = matches!(
        task.mode,
        CompactMode::StandardExe(_) | CompactMode::UncompressExe
    );
    if walks_tree && !task.recursive {
        // Without `/S` compact.exe only goes through the folder itself.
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

    // Absolute System32 path: a bare name would also search the folder of compact-runner.exe.
    let spawned = system_program_path("compact.exe").and_then(|program| {
        let mut cmd = Command::new(program);
        cmd.args(task.compact_args())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        if walks_tree {
            cmd.current_dir(&task.path);
        }

        #[cfg(windows)]
        {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        cmd.spawn()
    });

    let mut child = match spawned {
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
                status: FolderStatus::Failed(trf!("Could not start compact.exe: {0}", err)),
            };
        }
    };

    // A child that already exited (empty folder) also fails to join the job: warn only when
    // compact.exe is still running, because then it would outlive a crashed compact-runner.
    if let Some(pid) = child.id()
        && let Err(err) = job.assign_pid(pid)
        && matches!(child.try_wait(), Ok(None))
    {
        let _ = tx.send(RunnerEvent::Warning {
            drive_idx,
            message: trf!(
                "compact.exe (PID {0}) outside the Job Object: it will not be ended if compact-runner closes ({1})",
                pid,
                format!("{err:#}")
            ),
        });
    }

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    execute_folder_streams(
        drive_idx,
        task,
        stdout,
        stderr,
        tx,
        cancel,
        start,
        move |mut was_cancelled| async move {
            let exit = if was_cancelled {
                let _ = child.kill().await;
                let _ = child.wait().await;
                ProcessExit::WaitFailed
            } else {
                tokio::select! {
                    _ = cancel.cancelled() => {
                        was_cancelled = true;
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                        ProcessExit::WaitFailed
                    }
                    status = child.wait() => match status {
                        Ok(st) if st.success() => ProcessExit::Success,
                        Ok(st) => ProcessExit::Code(st.code()),
                        Err(_) => ProcessExit::WaitFailed,
                    }
                }
            };

            // Stop the background directory counter immediately once compact.exe finishes.
            count_cancel.cancel();
            if let Some(h) = counter_handle {
                let _ = h.await;
            }

            (was_cancelled, exit)
        },
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal stream-driven folder runner separating process launch from parsing/batching"
)]
async fn execute_folder_streams<O, E, F, Fut>(
    drive_idx: usize,
    task: &FolderTask,
    stdout: Option<O>,
    stderr: Option<E>,
    tx: &mpsc::UnboundedSender<RunnerEvent>,
    cancel: &CancellationToken,
    start: Instant,
    finish_process: F,
) -> FolderReport
where
    O: AsyncRead + Unpin,
    E: AsyncRead + Unpin + Send + 'static,
    F: FnOnce(bool) -> Fut,
    Fut: Future<Output = (bool, ProcessExit)>,
{
    let alg_name = task.mode.to_string();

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
                            if err_lines.len() < MAX_STDERR_LINES {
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
                    break;
                }
                read_res = reader.read_until(b'\n', &mut buf) => {
                    match read_res {
                        Ok(0) | Err(_) => break,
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
                    }
                }
            }
        }
    }

    let (was_cancelled, exit_status) = finish_process(was_cancelled).await;

    let (stderr_errors, stderr_lines) = stderr_handle.await.unwrap_or((0, Vec::new()));
    acc.add_external_errors(stderr_errors);
    for line in stderr_lines {
        if pending_logs.len() >= MAX_BATCH_LINES {
            pending_logs.pop_front();
        }
        pending_logs.push_back(line);
    }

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
            ProcessExit::Success => FolderStatus::Completed,
            ProcessExit::Code(_) if acc.summary_files.is_some() => FolderStatus::Completed,
            ProcessExit::Code(code) => {
                FolderStatus::Failed(trf!("compact.exe returned code {0}", format!("{code:?}")))
            }
            ProcessExit::WaitFailed => {
                FolderStatus::Failed(tr("Could not wait for compact.exe").to_owned())
            }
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

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::path::PathBuf;

    use tokio::io::AsyncWriteExt;

    use crate::config::Algorithm;
    use crate::discovery::RunMode;

    use super::*;

    fn sample_task(name: &str) -> FolderTask {
        FolderTask {
            drive_label: "C:".to_owned(),
            path: PathBuf::from(format!(r"C:\{name}")),
            name: name.to_owned(),
            mode: CompactMode::StandardExe(Algorithm::Lzx),
            force: false,
            recursive: true,
        }
    }

    #[tokio::test]
    async fn stream_runner_parses_progress_and_completes() {
        let stdout_data = b"\
 Compressing files in C:\\Demo\\
big.bin  1048576 : 524288 = 2.0 to 1 [OK]
1 files within 1 directories were compressed.
1.048.576 total bytes of data are stored in 524.288 bytes.
The compression ratio is 2,0 to 1.
";
        let (tx, mut rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let task = sample_task("Demo");

        let report = execute_folder_streams(
            0,
            &task,
            Some(Cursor::new(stdout_data.as_slice())),
            Some(Cursor::new(b"" as &[u8])),
            &tx,
            &cancel,
            Instant::now(),
            |was_cancelled| async move { (was_cancelled, ProcessExit::Success) },
        )
        .await;

        assert_eq!(report.status, FolderStatus::Completed);
        assert_eq!(report.files_compressed, 1);
        assert_eq!(report.directories_scanned, 1);
        assert_eq!(report.saved_bytes, 524_288);

        let mut saw_progress = false;
        while let Ok(ev) = rx.try_recv() {
            if matches!(ev, RunnerEvent::FolderProgress { .. }) {
                saw_progress = true;
            }
        }
        assert!(saw_progress);
    }

    #[tokio::test]
    async fn stream_runner_treats_nonzero_exit_with_summary_as_completed_and_without_as_failed() {
        let with_summary = b"1 files within 1 directories were compressed.\n";
        let (tx, _rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let task = sample_task("SlashI");

        let ok_rep = execute_folder_streams(
            0,
            &task,
            Some(Cursor::new(with_summary.as_slice())),
            Some(tokio::io::empty()),
            &tx,
            &cancel,
            Instant::now(),
            |c| async move { (c, ProcessExit::Code(Some(1))) },
        )
        .await;
        assert_eq!(ok_rep.status, FolderStatus::Completed);

        let fail_rep = execute_folder_streams(
            0,
            &task,
            Some(Cursor::new(b"Access is denied.\n".as_slice())),
            Some(tokio::io::empty()),
            &tx,
            &cancel,
            Instant::now(),
            |c| async move { (c, ProcessExit::Code(Some(5))) },
        )
        .await;
        assert!(matches!(fail_rep.status, FolderStatus::Failed(ref m) if m.contains("Some(5)")));
    }

    #[tokio::test]
    async fn stream_runner_merges_stderr_errors_and_caps_logged_lines_at_32() {
        let mut err_buf = String::new();
        for i in 0..40 {
            use std::fmt::Write as _;
            let _ = writeln!(err_buf, "stderr err {i}");
        }
        let (tx, mut rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let task = sample_task("StderrCap");

        let report = execute_folder_streams(
            0,
            &task,
            Some(tokio::io::empty()),
            Some(Cursor::new(err_buf.into_bytes())),
            &tx,
            &cancel,
            Instant::now(),
            |c| async move { (c, ProcessExit::Success) },
        )
        .await;

        assert_eq!(report.error_count, 40);
        let mut err_logged = 0usize;
        while let Ok(ev) = rx.try_recv() {
            if let RunnerEvent::FolderProgress { log_lines, .. } = ev {
                err_logged += log_lines
                    .iter()
                    .filter(|l| l.kind == CompactLogKind::FileErr)
                    .count();
            }
        }
        assert_eq!(err_logged, MAX_STDERR_LINES);
    }

    #[tokio::test]
    async fn stream_runner_handles_mid_stream_cancellation_and_preserves_dirs() {
        let (mut writer, reader) = tokio::io::duplex(1024);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let task = sample_task("Cancel");
        writer
            .write_all(b" Compressing files in C:\\Cancel\\Sub\\\n")
            .await
            .unwrap();

        // Cancels as soon as the runner publishes the directory (event-driven, no timing).
        let cancel_trigger = cancel.clone();
        let watcher = tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                if let RunnerEvent::FolderProgress {
                    live_dirs_visited: 1,
                    ..
                } = ev
                {
                    cancel_trigger.cancel();
                    return;
                }
            }
        });

        // `writer` stays open until the end: the runner can only stop through cancellation.
        let report = tokio::time::timeout(
            Duration::from_secs(10),
            execute_folder_streams(
                0,
                &task,
                Some(reader),
                Some(tokio::io::empty()),
                &tx,
                &cancel,
                Instant::now(),
                |c| async move { (c, ProcessExit::WaitFailed) },
            ),
        )
        .await
        .expect("runner must stop on cancellation, not wait for EOF");
        watcher.await.unwrap();
        drop(writer);

        assert_eq!(report.status, FolderStatus::Cancelled);
        assert_eq!(report.directories_scanned, 1);
    }

    #[tokio::test]
    async fn stream_runner_caps_pending_batch_at_64_lines() {
        let mut out_buf = String::new();
        for i in 0..80 {
            use std::fmt::Write as _;
            let _ = writeln!(out_buf, "file_{i}.bin  100 : 50 = 2.0 to 1 [OK]");
        }
        let (tx, mut rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let task = sample_task("Batch");

        let _ = execute_folder_streams(
            0,
            &task,
            Some(Cursor::new(out_buf.into_bytes())),
            Some(tokio::io::empty()),
            &tx,
            &cancel,
            Instant::now(),
            |c| async move { (c, ProcessExit::Success) },
        )
        .await;

        let mut total_lines = 0usize;
        while let Ok(ev) = rx.try_recv() {
            if let RunnerEvent::FolderProgress { log_lines, .. } = ev {
                assert!(log_lines.len() <= MAX_BATCH_LINES);
                total_lines += log_lines.len();
            }
        }
        // First line flushes immediately (past-due last_emit); remaining 79 fit into <= 64 ring buffer.
        assert!(total_lines <= 65);
    }

    #[tokio::test]
    async fn unavailable_drive_worker_short_circuits_cleanly() {
        let plan = DrivePlan {
            label: "Z:".to_owned(),
            root_path: PathBuf::from(r"Z:\"),
            mode: RunMode::Compress(Algorithm::Lzx),
            available: false,
            initial_space: None,
            tasks: vec![],
            skipped_excluded: vec!["System".to_owned()],
            skipped_reparse: vec![],
            skipped_inaccessible: vec![],
            warnings: vec![],
        };
        let job = Arc::new(ChildJobObject::new().unwrap());
        let mut run = ActiveRun::start(vec![plan], false, &job);
        while !matches!(run.next_step().await, RunStep::AllWorkersDone) {}
        assert!(run.is_finished());
        let rep = run.build_report(false);
        assert_eq!(rep.drives.len(), 1);
        assert!(!rep.drives[0].available);
        assert_eq!(rep.drives[0].skipped_excluded, vec!["System"]);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn parallel_workers_emit_per_drive_logs_and_save_space() {
        let base = std::env::temp_dir().join(format!("compact_runner_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        let drive_a = base.join("DriveA");
        let drive_b = base.join("DriveB");
        std::fs::create_dir_all(drive_a.join("Pasta1")).unwrap();
        std::fs::create_dir_all(drive_b.join("Pasta2")).unwrap();

        let payload = "Compactacao NTFS paralela em Rust! ".repeat(4_000);
        std::fs::write(drive_a.join("Pasta1").join("a.txt"), &payload).unwrap();
        std::fs::write(drive_b.join("Pasta2").join("b.txt"), &payload).unwrap();

        let cfg = crate::config::AppConfig::default();
        let mut plans = crate::discovery::plan_run(
            crate::discovery::PlanRequest::TargetDir {
                path: &drive_a,
                algorithm: Algorithm::Xpress4k,
                force: false,
            },
            &cfg,
        )
        .unwrap();
        plans.extend(
            crate::discovery::plan_run(
                crate::discovery::PlanRequest::TargetDir {
                    path: &drive_b,
                    algorithm: Algorithm::Lzx,
                    force: false,
                },
                &cfg,
            )
            .unwrap(),
        );

        let job = Arc::new(ChildJobObject::new().unwrap());
        let mut run = ActiveRun::start(plans, true, &job);

        let mut log_counts = [0usize; 2];
        let mut count_event = |ev: RunnerEvent| {
            if let RunnerEvent::FolderProgress {
                drive_idx,
                log_lines,
                ..
            } = ev
            {
                log_counts[drive_idx] += log_lines.len();
            }
        };
        loop {
            match run.next_step().await {
                RunStep::Event(ev) => count_event(*ev),
                RunStep::AllWorkersDone => {
                    while let Some(ev) = run.try_recv_event() {
                        count_event(ev);
                    }
                    break;
                }
            }
        }

        let final_report = run.build_report(false);
        let _ = std::fs::remove_dir_all(&base);

        assert_eq!(final_report.drives.len(), 2);
        assert!(log_counts[0] > 0, "expected live log lines for drive 0");
        assert!(log_counts[1] > 0, "expected live log lines for drive 1");
        for rep in &final_report.drives {
            assert_eq!(rep.folders_completed, 1);
            assert_eq!(rep.files_compressed, 1);
            assert!(rep.saved_bytes > 0);
        }
    }
}
