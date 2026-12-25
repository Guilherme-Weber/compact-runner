use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::future::Future;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use jiff::ZonedDateTime;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::cache::{
    COMMAND_LINE_BUDGET, CacheError, FileCache, ListedFile, ScanError, ScanOptions, batch_outcomes,
    split_batches,
};
use crate::config::{Algorithm, normalize_path_key};
use crate::discovery::{CompactMode, DrivePlan, FolderTask, count_subdirectories_incremental};
use crate::i18n::{tr, trf};
use crate::parser::{FolderParseAccumulator, ParsedLine};
use crate::platform::{ChildJobObject, DiskSpaceSnapshot, query_disk_space, system_program_path};
use crate::report::{
    DriveReport, FinalReport, FolderReport, FolderStatus, free_space_delta, printable,
};

/// Shortest time between two progress events of one drive.
const EMIT_INTERVAL: Duration = Duration::from_millis(60);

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
        /// The folder's own algorithm (a `[[folders]]` rule can differ from the drive's).
        algorithm: String,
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
    pub fn start(
        plans: Vec<DrivePlan>,
        elevated: bool,
        job: &Arc<ChildJobObject>,
        cache: &CacheOptions,
    ) -> Self {
        let drive_count = plans.len();
        let (tx, rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let workers = spawn_drive_workers(plans, &tx, &cancel, job, cache);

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
    cache: &CacheOptions,
) -> JoinSet<(usize, DriveReport)> {
    let mut set = JoinSet::new();

    for (drive_idx, plan) in plans.into_iter().enumerate() {
        let tx_clone = tx.clone();
        let cancel_clone = cancel.clone();
        let job_clone = Arc::clone(job);
        let cache_clone = cache.clone();

        set.spawn(async move {
            let report = run_drive_worker(
                drive_idx,
                plan,
                tx_clone,
                cancel_clone,
                job_clone,
                cache_clone,
            )
            .await;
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
    cache: CacheOptions,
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
            files_unchanged: 0,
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
    let mut total_unchanged = 0u64;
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
            algorithm: task.mode.to_string(),
        });

        let folder_report = run_single_folder(drive_idx, task, &tx, &cancel, &job, &cache).await;

        match &folder_report.status {
            FolderStatus::Completed => folders_completed += 1,
            FolderStatus::Failed(_) => folders_failed += 1,
            FolderStatus::Cancelled => folders_cancelled += 1,
        }

        total_files = total_files.saturating_add(folder_report.files_compressed);
        total_unchanged = total_unchanged.saturating_add(folder_report.files_unchanged);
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
        files_unchanged: total_unchanged,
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

/// File cache settings of a run (ADR 0007).
#[derive(Clone, Default)]
pub struct CacheOptions {
    /// `None`: the cache is off (`file_cache = false`) or could not be opened.
    pub cache: Option<Arc<FileCache>>,
    /// Ignores the cached entries this run (every file goes to `compact.exe`) and rewrites them.
    pub rescan: bool,
    /// Same as the configuration's `skip_reparse_points`, for subfolders found by the walk.
    pub skip_reparse: bool,
}

async fn run_single_folder(
    drive_idx: usize,
    task: &FolderTask,
    tx: &mpsc::UnboundedSender<RunnerEvent>,
    cancel: &CancellationToken,
    job: &Arc<ChildJobObject>,
    cache: &CacheOptions,
) -> FolderReport {
    if let (Some(store), CompactMode::StandardExe(alg)) = (&cache.cache, task.mode)
        && !task.force
        && let Some(report) =
            run_folder_cached(drive_idx, task, alg, store, cache, tx, cancel, job).await
    {
        return report;
    }

    let report = run_folder_whole(drive_idx, task, tx, cancel, job).await;

    // `/F` and `/U` change the compression without changing the last-write time: the entries
    // of this folder no longer say what is on disk.
    if let Some(store) = &cache.cache
        && (task.force || matches!(task.mode, CompactMode::UncompressExe))
    {
        let store = Arc::clone(store);
        let key = normalize_path_key(&task.path.to_string_lossy());
        let forgotten = tokio::task::spawn_blocking(move || store.forget_under(&key)).await;
        if let Ok(Err(err)) = forgotten {
            warn_cache(drive_idx, tx, &err);
        }
    }
    report
}

fn warn_cache(drive_idx: usize, tx: &mpsc::UnboundedSender<RunnerEvent>, err: &CacheError) {
    let _ = tx.send(RunnerEvent::Warning {
        drive_idx,
        message: trf!("File cache: {0}", err),
    });
}

/// One `compact /S` call for the whole folder (no cache, `/F`, `/U` or `/CompactOS`).
async fn run_folder_whole(
    drive_idx: usize,
    task: &FolderTask,
    tx: &mpsc::UnboundedSender<RunnerEvent>,
    cancel: &CancellationToken,
    job: &Arc<ChildJobObject>,
) -> FolderReport {
    let start = Instant::now();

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

    let args: Vec<OsString> = task
        .compact_args()
        .into_iter()
        .map(OsString::from)
        .collect();
    let current_dir = walks_tree.then_some(task.path.as_path());
    let mut child = match spawn_compact(&args, current_dir, drive_idx, tx, job) {
        Ok(c) => c,
        Err(err) => {
            count_cancel.cancel();
            if let Some(h) = counter_handle {
                let _ = h.await;
            }
            return spawn_failed_report(task, start, &err);
        }
    };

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
        move |was_cancelled| async move {
            let end = finish_child(&mut child, was_cancelled, cancel).await;

            // Stop the background directory counter immediately once compact.exe finishes.
            count_cancel.cancel();
            if let Some(h) = counter_handle {
                let _ = h.await;
            }

            end
        },
    )
    .await
}

/// Starts `compact.exe` by its System32 path and puts it in the Job Object.
#[expect(
    clippy::disallowed_methods,
    reason = "the only compact.exe spawn; the child joins the Job Object right after"
)]
fn spawn_compact(
    args: &[OsString],
    current_dir: Option<&Path>,
    drive_idx: usize,
    tx: &mpsc::UnboundedSender<RunnerEvent>,
    job: &Arc<ChildJobObject>,
) -> std::io::Result<Child> {
    // Absolute System32 path: a bare name would also search the folder of compact-runner.exe.
    let program = system_program_path("compact.exe")?;
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(dir) = current_dir {
        cmd.current_dir(dir);
    }
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn()?;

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
    Ok(child)
}

/// Waits for `compact.exe` (or kills it on cancellation). Returns `(was_cancelled, exit)`.
async fn finish_child(
    child: &mut Child,
    mut was_cancelled: bool,
    cancel: &CancellationToken,
) -> (bool, ProcessExit) {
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
    (was_cancelled, exit)
}

fn spawn_failed_report(task: &FolderTask, start: Instant, err: &std::io::Error) -> FolderReport {
    FolderReport {
        drive_label: task.drive_label.clone(),
        folder_name: task.name.clone(),
        path: task.path.clone(),
        algorithm: task.mode.to_string(),
        files_compressed: 0,
        files_unchanged: 0,
        directories_scanned: 0,
        original_bytes: 0,
        compressed_bytes: 0,
        saved_bytes: 0,
        compression_ratio: 1.0,
        error_count: 1,
        duration_secs: start.elapsed().as_secs_f64(),
        status: FolderStatus::Failed(trf!("Could not start compact.exe: {0}", err)),
    }
}

/// Folder with the file cache: walks it, sends `compact.exe` only the new or changed files
/// (explicit paths, in batches that fit one command line) and records what it did with each.
/// `None` when the walk or the cache read fails: the caller then runs `compact /S` on the
/// whole folder as before.
#[expect(
    clippy::too_many_arguments,
    reason = "same context as run_single_folder plus the cache"
)]
async fn run_folder_cached(
    drive_idx: usize,
    task: &FolderTask,
    alg: Algorithm,
    store: &Arc<FileCache>,
    opts: &CacheOptions,
    tx: &mpsc::UnboundedSender<RunnerEvent>,
    cancel: &CancellationToken,
    job: &Arc<ChildJobObject>,
) -> Option<FolderReport> {
    let start = Instant::now();

    // Off the async threads: the scan reads the disk.
    let scan = {
        let root = task.path.clone();
        let options = ScanOptions {
            algorithm: alg,
            recursive: task.recursive,
            skip_reparse: opts.skip_reparse,
            rescan: opts.rescan,
        };
        let token = cancel.child_token();
        let store = Arc::clone(store);
        let scanned =
            tokio::task::spawn_blocking(move || store.scan_folder(&root, options, &token))
                .await
                .ok()?;
        match scanned {
            Ok(Some(scan)) => scan,
            Ok(None) => return Some(cancelled_report(task, start)),
            Err(ScanError::Folder) => return None,
            Err(ScanError::Cache(err)) => {
                warn_cache(drive_idx, tx, &err);
                return None;
            }
        }
    };

    if let Some(first) = &scan.first_too_long {
        let _ = tx.send(RunnerEvent::Warning {
            drive_idx,
            message: trf!(
                "{0} file(s) not compressed: compact.exe cannot take a path longer than 259 characters (first: {1})",
                scan.too_long,
                first.display()
            ),
        });
    }
    if let Some(err) = &scan.prune_error {
        warn_cache(drive_idx, tx, err);
    }

    let unchanged = scan.unchanged;
    let pending = Arc::new(scan.pending);
    let recompress = Arc::new(scan.recompress);

    let _ = tx.send(RunnerEvent::FolderDirCount {
        drive_idx,
        dirs_total: (pending.len() + recompress.len()) as u64,
        counting_done: true,
    });
    let info = if recompress.is_empty() {
        trf!(
            "File cache: {0} unchanged file(s) skipped, {1} to compact",
            unchanged,
            pending.len()
        )
    } else {
        trf!(
            "File cache: {0} unchanged file(s) skipped, {1} to compact, {2} to recompress with {3} (/F)",
            unchanged,
            pending.len(),
            recompress.len(),
            alg
        )
    };
    send_info(drive_idx, tx, info);

    let mut acc = FolderParseAccumulator::default();
    let mut status = FolderStatus::Completed;
    let mut record_failed = false;
    let batches = [(&pending, false), (&recompress, true)]
        .into_iter()
        .flat_map(|(files, force)| {
            split_batches(files, COMMAND_LINE_BUDGET)
                .into_iter()
                .map(move |range| (files, range, force))
        });

    for (files, range, force) in batches {
        if cancel.is_cancelled() {
            status = FolderStatus::Cancelled;
            break;
        }
        let batch = &files[range.clone()];
        let mut args: Vec<OsString> = task
            .compact_file_args()
            .into_iter()
            .map(OsString::from)
            .collect();
        if force {
            args.push(OsString::from("/F"));
        }
        args.extend(batch.iter().map(|f| f.path().into_os_string()));

        let mut child = match spawn_compact(&args, None, drive_idx, tx, job) {
            Ok(c) => c,
            Err(err) => {
                let mut report = spawn_failed_report(task, start, &err);
                report.files_unchanged = unchanged;
                return Some(report);
            }
        };
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let mut reported = HashMap::new();
        let end =
            stream_compact_output(
                drive_idx,
                stdout,
                stderr,
                tx,
                cancel,
                &mut acc,
                Some(&mut reported),
                move |was_cancelled| async move {
                    finish_child(&mut child, was_cancelled, cancel).await
                },
            )
            .await;

        let batch_status = folder_status(&end, acc.summary_files.is_some());
        let clean =
            matches!(end.exit, ProcessExit::Success) && !end.was_cancelled && end.new_errors == 0;
        let keys: Vec<String> = batch.iter().map(ListedFile::key).collect();
        let outcomes = batch_outcomes(&keys, &reported, clean);
        acc.finish_batch();

        let files = Arc::clone(files);
        let store = Arc::clone(store);
        let recorded =
            tokio::task::spawn_blocking(move || store.record(&files[range], &outcomes, alg)).await;
        if let Ok(Err(err)) = recorded
            && !record_failed
        {
            record_failed = true;
            warn_cache(drive_idx, tx, &err);
        }

        match batch_status {
            FolderStatus::Completed => {}
            FolderStatus::Cancelled => {
                status = FolderStatus::Cancelled;
                break;
            }
            failed @ FolderStatus::Failed(_) => status = failed,
        }
    }

    Some(FolderReport {
        drive_label: task.drive_label.clone(),
        folder_name: task.name.clone(),
        path: task.path.clone(),
        algorithm: task.mode.to_string(),
        files_compressed: acc.effective_files(),
        files_unchanged: unchanged,
        directories_scanned: scan.directories,
        original_bytes: acc.effective_original_bytes(),
        compressed_bytes: acc.effective_compressed_bytes(),
        saved_bytes: acc.effective_saved_bytes(),
        compression_ratio: acc.effective_ratio(),
        error_count: acc.error_count,
        duration_secs: start.elapsed().as_secs_f64(),
        status,
    })
}

fn cancelled_report(task: &FolderTask, start: Instant) -> FolderReport {
    FolderReport {
        drive_label: task.drive_label.clone(),
        folder_name: task.name.clone(),
        path: task.path.clone(),
        algorithm: task.mode.to_string(),
        files_compressed: 0,
        files_unchanged: 0,
        directories_scanned: 0,
        original_bytes: 0,
        compressed_bytes: 0,
        saved_bytes: 0,
        compression_ratio: 1.0,
        error_count: 0,
        duration_secs: start.elapsed().as_secs_f64(),
        status: FolderStatus::Cancelled,
    }
}

/// One informational line in the drive's log box.
fn send_info(drive_idx: usize, tx: &mpsc::UnboundedSender<RunnerEvent>, text: String) {
    let mut log_lines = VecDeque::with_capacity(1);
    log_lines.push_back(CompactLogLine {
        text,
        kind: CompactLogKind::Info,
    });
    let _ = tx.send(RunnerEvent::FolderProgress {
        drive_idx,
        current_subdir: String::new(),
        last_file: String::new(),
        live_dirs_visited: 0,
        live_files: 0,
        live_saved_bytes: 0,
        live_errors: 0,
        log_lines,
    });
}

/// How one `compact.exe` call ended.
struct StreamEnd {
    was_cancelled: bool,
    exit: ProcessExit,
    /// `[ERR]` lines and stderr lines of this call.
    new_errors: u64,
}

fn folder_status(end: &StreamEnd, has_summary: bool) -> FolderStatus {
    if end.was_cancelled {
        return FolderStatus::Cancelled;
    }
    match end.exit {
        // compact.exe with /I may exit non-zero if locked files were skipped while others succeeded.
        ProcessExit::Success => FolderStatus::Completed,
        ProcessExit::Code(_) if has_summary => FolderStatus::Completed,
        ProcessExit::Code(code) => {
            let code = code.map_or_else(|| "?".to_owned(), |c| c.to_string());
            FolderStatus::Failed(trf!("compact.exe returned code {0}", code))
        }
        ProcessExit::WaitFailed => {
            FolderStatus::Failed(tr("Could not wait for compact.exe").to_owned())
        }
    }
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
    let mut acc = FolderParseAccumulator::default();
    let end = stream_compact_output(
        drive_idx,
        stdout,
        stderr,
        tx,
        cancel,
        &mut acc,
        None,
        finish_process,
    )
    .await;
    let status = folder_status(&end, acc.summary_files.is_some());

    FolderReport {
        drive_label: task.drive_label.clone(),
        folder_name: task.name.clone(),
        path: task.path.clone(),
        algorithm: task.mode.to_string(),
        files_compressed: acc.effective_files(),
        files_unchanged: 0,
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

fn send_progress(
    drive_idx: usize,
    tx: &mpsc::UnboundedSender<RunnerEvent>,
    acc: &FolderParseAccumulator,
    log_lines: VecDeque<CompactLogLine>,
) {
    let _ = tx.send(RunnerEvent::FolderProgress {
        drive_idx,
        current_subdir: acc.current_subdir.clone(),
        last_file: acc.last_file.clone(),
        live_dirs_visited: acc.live_dirs_visited,
        live_files: acc.effective_files(),
        live_saved_bytes: acc.effective_saved_bytes(),
        live_errors: acc.error_count,
        log_lines,
    });
}

/// Reads one `compact.exe` call: parses stdout into `acc`, drains stderr, sends progress in
/// bounded batches. With `reported`, also collects `(original, compressed)` bytes per file key
/// (file-list mode: each file comes after a `Compressing files in <folder>` line).
#[expect(
    clippy::too_many_arguments,
    reason = "internal stream reader shared by the whole-folder and the file-list runs"
)]
async fn stream_compact_output<O, E, F, Fut>(
    drive_idx: usize,
    stdout: Option<O>,
    stderr: Option<E>,
    tx: &mpsc::UnboundedSender<RunnerEvent>,
    cancel: &CancellationToken,
    acc: &mut FolderParseAccumulator,
    mut reported: Option<&mut HashMap<String, (u64, u64)>>,
    finish_process: F,
) -> StreamEnd
where
    O: AsyncRead + Unpin,
    E: AsyncRead + Unpin + Send + 'static,
    F: FnOnce(bool) -> Fut,
    Fut: Future<Output = (bool, ProcessExit)>,
{
    let errors_before = acc.error_count;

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

    // One progress event per interval at most: with file lists compact.exe prints a header line
    // for every file, so flushing on headers sent one event (and one redraw) per file.
    let mut next_emit = tokio::time::Instant::now();
    let mut pending_logs: VecDeque<CompactLogLine> = VecDeque::with_capacity(MAX_BATCH_LINES);
    let mut was_cancelled = false;
    let mut last_header = String::new();

    if let Some(out_pipe) = stdout {
        let mut reader = BufReader::new(out_pipe);
        let mut buf = Vec::with_capacity(512);
        loop {
            tokio::select! {
                _ = cancel.cancelled() => {
                    was_cancelled = true;
                    break;
                }
                // compact.exe went quiet (large file): show what is already here.
                _ = tokio::time::sleep_until(next_emit), if !pending_logs.is_empty() => {
                    next_emit = tokio::time::Instant::now() + EMIT_INTERVAL;
                    send_progress(drive_idx, tx, acc, std::mem::take(&mut pending_logs));
                }
                // Cut by another branch, `read_until` keeps what it read in `buf` and goes on
                // from there: `buf` is emptied only after a whole line.
                read_res = reader.read_until(b'\n', &mut buf) => {
                    match read_res {
                        Err(_) => break,
                        // An unterminated last line may already be in `buf`.
                        Ok(0) if buf.is_empty() => break,
                        Ok(_) => {
                            let line = std::mem::take(&mut buf);
                            let text = String::from_utf8_lossy(&line);
                            let trimmed = printable(text.trim());
                            if trimmed.is_empty() {
                                continue;
                            }
                            let parsed = acc.ingest(&trimmed);
                            if let (
                                Some(map),
                                ParsedLine::FileCompressed {
                                    name,
                                    original_bytes,
                                    compressed_bytes,
                                },
                            ) = (reported.as_deref_mut(), &parsed)
                            {
                                map.insert(
                                    reported_file_key(&acc.current_subdir, name),
                                    (*original_bytes, *compressed_bytes),
                                );
                            }
                            let kind = classify_log_kind(&parsed);

                            // File lists repeat the header for every file: once per folder is
                            // enough in the log.
                            let repeated = matches!(&parsed, ParsedLine::EnteringDir(dir)
                                if *dir == last_header);
                            if let ParsedLine::EnteringDir(dir) = parsed {
                                last_header = dir;
                            }
                            if !repeated {
                                if pending_logs.len() >= MAX_BATCH_LINES {
                                    pending_logs.pop_front();
                                }
                                pending_logs.push_back(CompactLogLine {
                                    text: trimmed.into_owned(),
                                    kind,
                                });
                            }

                            let now = tokio::time::Instant::now();
                            if now >= next_emit {
                                next_emit = now + EMIT_INTERVAL;
                                send_progress(drive_idx, tx, acc, std::mem::take(&mut pending_logs));
                            }
                        }
                    }
                }
            }
        }
    }

    let (was_cancelled, exit) = finish_process(was_cancelled).await;

    let (stderr_errors, stderr_lines) = stderr_handle.await.unwrap_or((0, Vec::new()));
    acc.add_external_errors(stderr_errors);
    for line in stderr_lines {
        if pending_logs.len() >= MAX_BATCH_LINES {
            pending_logs.pop_front();
        }
        pending_logs.push_back(line);
    }

    if !pending_logs.is_empty() {
        send_progress(drive_idx, tx, acc, pending_logs);
    }

    StreamEnd {
        was_cancelled,
        exit,
        new_errors: acc.error_count.saturating_sub(errors_before),
    }
}

/// Cache key of a file `compact.exe` printed under `Compressing files in <folder>`.
fn reported_file_key(folder: &str, name: &str) -> String {
    normalize_path_key(&format!("{}\\{name}", folder.trim_end_matches('\\')))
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
        assert!(
            matches!(fail_rep.status, FolderStatus::Failed(ref m) if m.contains("code 5") && !m.contains("Some"))
        );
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

    /// File lists: `compact.exe` prints the folder header again for every file. One event (and one
    /// redraw) per header flooded the interface.
    #[tokio::test]
    async fn repeated_headers_send_neither_events_nor_log_lines() {
        let mut out_buf = String::new();
        for i in 0..5_000 {
            use std::fmt::Write as _;
            let _ = writeln!(
                out_buf,
                " Compressing files in C:\\Demo\\\n\nf{i}.bin  100 : 50 = 2.0 to 1 [OK]"
            );
        }
        let (tx, mut rx) = mpsc::unbounded_channel();
        let started = Instant::now();
        let report = execute_folder_streams(
            0,
            &sample_task("Demo"),
            Some(Cursor::new(out_buf.into_bytes())),
            Some(tokio::io::empty()),
            &tx,
            &CancellationToken::new(),
            started,
            |c| async move { (c, ProcessExit::Success) },
        )
        .await;
        let allowed = started.elapsed().as_millis() / EMIT_INTERVAL.as_millis() + 2;

        assert_eq!(report.files_compressed, 5_000);
        let (mut events, mut headers) = (0u128, 0);
        while let Ok(ev) = rx.try_recv() {
            if let RunnerEvent::FolderProgress { log_lines, .. } = ev {
                events += 1;
                headers += log_lines
                    .iter()
                    .filter(|l| l.kind == CompactLogKind::DirHeader)
                    .count();
            }
        }
        assert!(events <= allowed, "{events} events, {allowed} allowed");
        assert_eq!(headers, 1);
    }

    /// A quiet `compact.exe` (one huge file) must not hold back the lines already read, and a line
    /// that arrives in pieces around that flush stays whole.
    #[tokio::test]
    async fn pending_lines_flush_while_the_output_is_quiet() {
        let (mut writer, reader) = tokio::io::duplex(1024);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let task = sample_task("Quiet");
        let run = execute_folder_streams(
            0,
            &task,
            Some(reader),
            Some(tokio::io::empty()),
            &tx,
            &cancel,
            Instant::now(),
            |c| async move { (c, ProcessExit::Success) },
        );
        let feed = async {
            writer
                .write_all(b"a.bin 100 : 50 = 2.0 to 1 [OK]\nb.bin 100 : 50 = 2.0 to 1 [OK]\nc.b")
                .await
                .unwrap();
            let mut seen = 0;
            while seen < 2 {
                if let Some(RunnerEvent::FolderProgress { live_files, .. }) = rx.recv().await {
                    seen = live_files;
                }
            }
            writer
                .write_all(b"in 100 : 50 = 2.0 to 1 [OK]")
                .await
                .unwrap();
            drop(writer);
        };
        let (report, ()) =
            tokio::time::timeout(Duration::from_secs(10), async { tokio::join!(run, feed) })
                .await
                .expect("the second line must arrive without more output");
        assert_eq!(report.files_compressed, 3);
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
        let mut run = ActiveRun::start(vec![plan], false, &job, &CacheOptions::default());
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
        let mut run = ActiveRun::start(plans, true, &job, &CacheOptions::default());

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
    /// Runs `plans` to the end and returns the report.
    #[cfg(windows)]
    async fn run_to_end(plans: Vec<DrivePlan>, cache: &CacheOptions) -> FinalReport {
        let job = Arc::new(ChildJobObject::new().unwrap());
        let mut run = ActiveRun::start(plans, true, &job, cache);
        loop {
            if let RunStep::AllWorkersDone = run.next_step().await {
                while run.try_recv_event().is_some() {}
                break;
            }
        }
        run.build_report(false)
    }

    /// Real `compact.exe` twice over the same folder with the file cache: the second run sends
    /// nothing, a changed file goes again, `--rescan` sends everything, and `/U` clears the
    /// entries.
    #[cfg(windows)]
    #[tokio::test]
    async fn file_cache_skips_unchanged_files_on_the_next_run() {
        let base = std::env::temp_dir().join(format!("compact_cache_run_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let folder = base.join("Songs");
        std::fs::create_dir_all(folder.join("Album")).unwrap();
        let text = "notes chart line ".repeat(8_000);
        std::fs::write(folder.join("Album").join("notes.chart"), &text).unwrap();
        // Random bytes: compact.exe tries and leaves the file uncompressed every time.
        let mut noise = Vec::with_capacity(256 * 1024);
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        for _ in 0..(256 * 1024) {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            noise.push((x >> 32) as u8);
        }
        std::fs::write(folder.join("Album").join("song.ogg"), &noise).unwrap();
        std::fs::write(folder.join("top.ini"), "x=1").unwrap();

        let store = Arc::new(FileCache::open(&base.join(crate::cache::CACHE_FILENAME)).unwrap());
        let cache = CacheOptions {
            cache: Some(Arc::clone(&store)),
            rescan: false,
            skip_reparse: true,
        };
        let plan_with = |algorithm: Algorithm, force: bool| {
            crate::discovery::plan_run(
                crate::discovery::PlanRequest::SingleFolder {
                    path: &folder,
                    algorithm,
                    force,
                },
                &crate::config::AppConfig::default(),
            )
            .unwrap()
        };
        let plan = |force: bool| plan_with(Algorithm::Lzx, force);

        let first = run_to_end(plan(false), &cache).await;
        let drive = &first.drives[0];
        assert_eq!(drive.folders_completed, 1);
        assert_eq!(drive.files_unchanged, 0);
        assert_eq!(drive.files_compressed, 3, "compact.exe printed every file");
        assert!(drive.saved_bytes > 0);
        let folder_key = normalize_path_key(&folder.to_string_lossy());
        let entries = store.entries_under(&folder_key).unwrap();
        assert_eq!(entries.len(), 3);
        let ogg_key = normalize_path_key(&folder.join("Album").join("song.ogg").to_string_lossy());
        assert_eq!(
            entries[&ogg_key].outcome,
            crate::cache::Outcome::Incompressible
        );

        let second = run_to_end(plan(false), &cache).await;
        assert_eq!(second.drives[0].files_unchanged, 3);
        assert_eq!(second.drives[0].files_compressed, 0);
        assert_eq!(second.drives[0].folders_completed, 1);

        std::fs::write(folder.join("top.ini"), "x=2\ny=3").unwrap();
        let third = run_to_end(plan(false), &cache).await;
        assert_eq!(third.drives[0].files_unchanged, 2);
        assert_eq!(third.drives[0].files_compressed, 1);

        let rescan = CacheOptions {
            rescan: true,
            ..cache.clone()
        };
        let fourth = run_to_end(plan(false), &rescan).await;
        assert_eq!(fourth.drives[0].files_unchanged, 0);

        std::fs::remove_file(folder.join("top.ini")).unwrap();
        let _ = run_to_end(plan(false), &cache).await;
        assert_eq!(
            store.entries_under(&folder_key).unwrap().len(),
            2,
            "deleted file pruned"
        );

        // Another algorithm: the compressed file needs /F (without it compact.exe prints nothing
        // for it and the cache would claim XPRESS4K); the incompressible one is simply tried.
        let chart_key =
            normalize_path_key(&folder.join("Album").join("notes.chart").to_string_lossy());
        let switched = run_to_end(plan_with(Algorithm::Xpress4k, false), &cache).await;
        assert_eq!(switched.drives[0].files_unchanged, 0);
        assert_eq!(switched.drives[0].files_compressed, 2);
        let entries = store.entries_under(&folder_key).unwrap();
        assert_eq!(entries[&chart_key].algorithm, Algorithm::Xpress4k);
        assert_eq!(
            entries[&chart_key].outcome,
            crate::cache::Outcome::Compressed,
            "recompressed with /F, not skipped"
        );

        let _ = run_to_end(plan(true), &cache).await;
        assert!(
            store.entries_under(&folder_key).unwrap().is_empty(),
            "/F clears the entries"
        );

        drop(store);
        let _ = std::fs::remove_dir_all(&base);
    }
}
