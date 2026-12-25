use std::collections::VecDeque;
use std::time::Instant;

use ratatui::layout::Rect;

use crate::discovery::DrivePlan;
use crate::i18n::{tr, trf};
use crate::report::{
    DriveReport, FinalReport, FolderStatus, format_bytes, format_duration, printable,
};
use crate::runner::{CompactLogKind, CompactLogLine, RunnerEvent};

use super::session::hit_test;
use super::widgets::spinner_char;

/// Bounded per-drive log buffer so long runs on Windows/Games never exhaust memory.
pub const MAX_LOGS_PER_DRIVE: usize = 1_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveRunStatus {
    Pending,
    Running,
    Completed,
    Unavailable,
    Cancelled,
}

impl DriveRunStatus {
    /// `true` once the drive's compression has ended (finished or cancelled).
    pub const fn is_finished(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled)
    }
}

#[derive(Debug, Clone)]
pub struct DriveUiState {
    pub label: String,
    pub algorithm: String,
    pub status: DriveRunStatus,
    pub folders_total: usize,
    pub folders_done: usize,
    pub folders_failed: usize,
    pub current_folder: Option<String>,
    /// Algorithm of the running folder; shown in the box title when it differs from the drive's.
    pub current_folder_algorithm: Option<String>,
    pub current_subdir: String,
    pub last_file: String,
    // Committed totals from finished folders
    pub committed_files: u64,
    pub committed_saved_bytes: u64,
    pub committed_errors: u64,
    // Live in-flight metrics for the currently running folder
    pub live_dirs_visited: u64,
    pub live_dirs_total: u64,
    pub live_dirs_counting: bool,
    pub live_files: u64,
    pub live_saved_bytes: u64,
    pub live_errors: u64,
    // Per-drive live compact.exe log ring buffer & scroll state
    pub logs: VecDeque<CompactLogLine>,
    /// Number of lines scrolled up from the newest line (`0` when pinned to bottom).
    pub scroll_from_bottom: usize,
    pub follow: bool,
    pub unseen_lines: usize,
    pub final_report: Option<DriveReport>,
}

impl DriveUiState {
    pub fn from_plan(plan: &DrivePlan) -> Self {
        let mut logs = VecDeque::with_capacity(64);
        if plan.available {
            logs.push_back(CompactLogLine {
                text: trf!(
                    "Queue: {0} folder(s) [{1}] | {2} excluded, {3} junction(s) skipped.",
                    plan.tasks.len(),
                    plan.mode,
                    plan.skipped_excluded.len(),
                    plan.skipped_reparse.len(),
                ),
                kind: CompactLogKind::Info,
            });
            logs.extend(plan.warnings.iter().map(|warning| CompactLogLine {
                text: trf!("WARNING: {0}", warning),
                kind: CompactLogKind::FileErr,
            }));
        } else {
            logs.push_back(CompactLogLine {
                text: tr("Drive unavailable or not mounted.").to_owned(),
                kind: CompactLogKind::Info,
            });
        }

        Self {
            label: plan.label.clone(),
            algorithm: plan.mode.to_string(),
            status: if plan.available {
                DriveRunStatus::Pending
            } else {
                DriveRunStatus::Unavailable
            },
            folders_total: plan.tasks.len(),
            folders_done: 0,
            folders_failed: 0,
            current_folder: None,
            current_folder_algorithm: None,
            current_subdir: String::new(),
            last_file: String::new(),
            committed_files: 0,
            committed_saved_bytes: 0,
            committed_errors: 0,
            live_dirs_visited: 0,
            live_dirs_total: 0,
            live_dirs_counting: false,
            live_files: 0,
            live_saved_bytes: 0,
            live_errors: 0,
            logs,
            scroll_from_bottom: 0,
            follow: true,
            unseen_lines: 0,
            final_report: None,
        }
    }

    pub fn push_log(&mut self, line: CompactLogLine) {
        if self.logs.len() >= MAX_LOGS_PER_DRIVE {
            self.logs.pop_front();
        }
        self.logs.push_back(line);
        if self.follow {
            self.scroll_from_bottom = 0;
            self.unseen_lines = 0;
        } else {
            self.scroll_from_bottom = self
                .scroll_from_bottom
                .saturating_add(1)
                .min(self.logs.len().saturating_sub(1));
            self.unseen_lines = self.unseen_lines.saturating_add(1);
        }
    }

    pub fn scroll_up(&mut self, lines: usize) {
        if self.logs.is_empty() {
            return;
        }
        self.follow = false;
        let max_offset = self.logs.len().saturating_sub(1);
        self.scroll_from_bottom = self
            .scroll_from_bottom
            .saturating_add(lines)
            .min(max_offset);
    }

    pub fn scroll_down(&mut self, lines: usize) {
        self.scroll_from_bottom = self.scroll_from_bottom.saturating_sub(lines);
        if self.scroll_from_bottom == 0 {
            self.follow = true;
            self.unseen_lines = 0;
        }
    }

    pub fn jump_top(&mut self) {
        if !self.logs.is_empty() {
            self.follow = false;
            self.scroll_from_bottom = self.logs.len().saturating_sub(1);
        }
    }

    pub fn resume_follow(&mut self) {
        self.follow = true;
        self.scroll_from_bottom = 0;
        self.unseen_lines = 0;
    }

    pub const fn total_files(&self) -> u64 {
        self.committed_files.saturating_add(self.live_files)
    }

    pub const fn total_saved_bytes(&self) -> u64 {
        self.committed_saved_bytes
            .saturating_add(self.live_saved_bytes)
    }

    pub const fn total_errors(&self) -> u64 {
        self.committed_errors.saturating_add(self.live_errors)
    }

    pub fn current_folder_fraction(&self) -> f64 {
        if self.current_folder.is_some() && self.live_dirs_total > 0 {
            let visited = self.live_dirs_visited.min(self.live_dirs_total);
            (visited as f64 / self.live_dirs_total as f64).clamp(0.0, 0.999)
        } else {
            0.0
        }
    }

    /// Formats live subdirectory progress for the active folder (e.g. `42/1280 · 1238 left`).
    pub fn subdir_progress_label(&self) -> Option<String> {
        self.current_folder.as_ref()?;
        if self.live_dirs_total == 0 {
            return self
                .live_dirs_counting
                .then(|| tr("counting subfolders...").to_owned());
        }
        if self.live_dirs_counting {
            return Some(trf!(
                "{0}/{1}+ counting...",
                self.live_dirs_visited,
                self.live_dirs_total
            ));
        }
        let visited = self.live_dirs_visited.min(self.live_dirs_total);
        let remaining = self.live_dirs_total.saturating_sub(visited);
        Some(trf!(
            "{0}/{1} · {2} left",
            visited,
            self.live_dirs_total,
            remaining
        ))
    }

    pub fn progress_ratio(&self) -> f64 {
        if matches!(self.status, DriveRunStatus::Completed) {
            return 1.0;
        }
        if self.folders_total == 0 {
            0.0
        } else {
            ((self.folders_done as f64 + self.current_folder_fraction())
                / self.folders_total as f64)
                .clamp(0.0, 1.0)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveView {
    LiveBoxes,
    SummaryReport,
}

pub struct AppState {
    pub drives: Vec<DriveUiState>,
    /// Screen rects of rendered drive log boxes (updated on draw for mouse click/wheel hit-testing).
    pub drive_rects: Vec<(usize, Rect)>,
    pub focused_drive: usize,
    pub zoomed: bool,
    pub show_help: bool,
    pub report_scroll: usize,
    pub active_view: ActiveView,
    pub mouse_enabled: bool,
    pub started_at: Instant,
    pub finished_elapsed_secs: Option<f64>,
    pub elevated: bool,
    pub cancelling: bool,
    pub all_done: bool,
    pub final_report: Option<FinalReport>,
    pub status_notice: Option<String>,
    pub spinner_tick: usize,
}

impl AppState {
    pub fn new(plans: &[DrivePlan], elevated: bool) -> Self {
        let drives: Vec<DriveUiState> = plans.iter().map(DriveUiState::from_plan).collect();
        let focused_drive = drives
            .iter()
            .position(|d| d.status != DriveRunStatus::Unavailable)
            .unwrap_or(0);

        Self {
            drives,
            drive_rects: Vec::new(),
            focused_drive,
            zoomed: false,
            show_help: false,
            report_scroll: 0,
            active_view: ActiveView::LiveBoxes,
            mouse_enabled: true,
            started_at: Instant::now(),
            finished_elapsed_secs: None,
            elevated,
            cancelling: false,
            all_done: false,
            final_report: None,
            status_notice: None,
            spinner_tick: 0,
        }
    }

    pub fn elapsed_secs(&self) -> f64 {
        self.finished_elapsed_secs
            .unwrap_or_else(|| self.started_at.elapsed().as_secs_f64())
    }

    pub fn total_saved_bytes(&self) -> u64 {
        self.drives
            .iter()
            .map(DriveUiState::total_saved_bytes)
            .sum()
    }

    pub fn total_files(&self) -> u64 {
        self.drives.iter().map(DriveUiState::total_files).sum()
    }

    pub fn total_errors(&self) -> u64 {
        self.drives.iter().map(DriveUiState::total_errors).sum()
    }

    pub fn total_folders_done(&self) -> usize {
        self.drives.iter().map(|d| d.folders_done).sum()
    }

    pub fn total_folders_planned(&self) -> usize {
        self.drives.iter().map(|d| d.folders_total).sum()
    }

    /// Progress of the whole run (0..=1), each folder counting the same.
    pub fn overall_ratio(&self) -> f64 {
        let total = self.total_folders_planned();
        if total == 0 {
            return 0.0;
        }
        let done: f64 = self
            .drives
            .iter()
            .map(|d| d.progress_ratio() * d.folders_total as f64)
            .sum();
        (done / total as f64).clamp(0.0, 1.0)
    }

    pub fn active_drive_count(&self) -> usize {
        self.drives
            .iter()
            .filter(|d| d.status == DriveRunStatus::Running)
            .count()
    }

    /// Indices of the drives with a log box on screen.
    ///
    /// An unavailable drive (`OFF`) never gets a box: it has no log, and the status panel
    /// already lists it. During the run a drive's box disappears as soon as its compression
    /// ends, leaving room for the drives still running. Once all of them end (or none is
    /// left), every available drive's box comes back so the logs can be read. If no drive
    /// is available at all, every box is shown so the grid is never empty.
    pub fn visible_drive_indices(&self) -> Vec<usize> {
        let available: Vec<usize> = self
            .drives
            .iter()
            .enumerate()
            .filter(|(_, d)| d.status != DriveRunStatus::Unavailable)
            .map(|(idx, _)| idx)
            .collect();
        if available.is_empty() {
            return (0..self.drives.len()).collect();
        }
        if !self.all_done {
            let running: Vec<usize> = available
                .iter()
                .copied()
                .filter(|&idx| !self.drives[idx].status.is_finished())
                .collect();
            if !running.is_empty() {
                return running;
            }
        }
        available
    }

    /// Moves the focus to the next visible box when the focused box is removed.
    fn ensure_focus_visible(&mut self) {
        let visible = self.visible_drive_indices();
        if visible.contains(&self.focused_drive) {
            return;
        }
        if let Some(&next) = visible
            .iter()
            .find(|&&idx| idx > self.focused_drive)
            .or_else(|| visible.first())
        {
            self.focused_drive = next;
        }
    }

    pub fn focus_drive(&mut self, idx: usize) {
        if self.visible_drive_indices().contains(&idx) {
            self.focused_drive = idx;
        }
    }

    pub fn focus_next(&mut self) {
        self.cycle_focus(true);
    }

    pub fn focus_prev(&mut self) {
        self.cycle_focus(false);
    }

    fn cycle_focus(&mut self, forward: bool) {
        let visible = self.visible_drive_indices();
        if visible.is_empty() {
            return;
        }
        let pos = visible
            .iter()
            .position(|&idx| idx == self.focused_drive)
            .unwrap_or(0);
        let len = visible.len();
        let next = if forward {
            (pos + 1) % len
        } else {
            (pos + len - 1) % len
        };
        self.focused_drive = visible[next];
    }

    pub fn scroll_up(&mut self, step: usize) {
        match self.active_view {
            ActiveView::LiveBoxes => {
                if let Some(d) = self.drives.get_mut(self.focused_drive) {
                    d.scroll_up(step);
                }
            }
            ActiveView::SummaryReport => {
                self.report_scroll = self.report_scroll.saturating_sub(step);
            }
        }
    }

    pub fn scroll_down(&mut self, step: usize) {
        match self.active_view {
            ActiveView::LiveBoxes => {
                if let Some(d) = self.drives.get_mut(self.focused_drive) {
                    d.scroll_down(step);
                }
            }
            ActiveView::SummaryReport => {
                self.report_scroll = self.report_scroll.saturating_add(step);
            }
        }
    }

    pub fn jump_top(&mut self) {
        match self.active_view {
            ActiveView::LiveBoxes => {
                if let Some(d) = self.drives.get_mut(self.focused_drive) {
                    d.jump_top();
                }
            }
            ActiveView::SummaryReport => self.report_scroll = 0,
        }
    }

    pub fn resume_follow(&mut self) {
        if let Some(d) = self.drives.get_mut(self.focused_drive) {
            d.resume_follow();
        }
    }

    pub fn toggle_zoom(&mut self) {
        if self.active_view == ActiveView::LiveBoxes {
            self.zoomed = !self.zoomed;
        }
    }

    pub fn toggle_report_view(&mut self) {
        self.active_view = match self.active_view {
            ActiveView::LiveBoxes => ActiveView::SummaryReport,
            ActiveView::SummaryReport => ActiveView::LiveBoxes,
        };
    }

    pub fn drive_at(&self, col: u16, row: u16) -> Option<usize> {
        hit_test(&self.drive_rects, col, row)
    }

    pub fn apply_event(&mut self, event: RunnerEvent) {
        match event {
            RunnerEvent::DriveStarted { drive_idx } => {
                if let Some(d) = self.drives.get_mut(drive_idx) {
                    d.status = DriveRunStatus::Running;
                }
            }
            RunnerEvent::FolderStarted {
                drive_idx,
                folder_name,
                path,
                command,
                algorithm,
            } => {
                if let Some(d) = self.drives.get_mut(drive_idx) {
                    d.current_folder = Some(printable(&folder_name).into_owned());
                    d.current_folder_algorithm = Some(algorithm);
                    d.current_subdir = printable(&path).into_owned();
                    d.last_file.clear();
                    d.live_dirs_visited = 0;
                    d.live_dirs_total = 0;
                    d.live_dirs_counting = true;
                    d.live_files = 0;
                    d.live_saved_bytes = 0;
                    d.live_errors = 0;
                    d.push_log(CompactLogLine {
                        text: format!("> {}", printable(&command)),
                        kind: CompactLogKind::DirHeader,
                    });
                }
            }
            RunnerEvent::FolderDirCount {
                drive_idx,
                dirs_total,
                counting_done,
            } => {
                if let Some(d) = self.drives.get_mut(drive_idx)
                    && d.current_folder.is_some()
                {
                    d.live_dirs_total = dirs_total;
                    d.live_dirs_counting = !counting_done;
                }
            }
            RunnerEvent::FolderProgress {
                drive_idx,
                current_subdir,
                last_file,
                live_dirs_visited,
                live_files,
                live_saved_bytes,
                live_errors,
                log_lines,
            } => {
                if let Some(d) = self.drives.get_mut(drive_idx) {
                    if !current_subdir.is_empty() {
                        d.current_subdir = printable(&current_subdir).into_owned();
                    }
                    if !last_file.is_empty() {
                        d.last_file = printable(&last_file).into_owned();
                    }
                    d.live_dirs_visited = live_dirs_visited;
                    d.live_files = live_files;
                    d.live_saved_bytes = live_saved_bytes;
                    d.live_errors = live_errors;
                    for line in log_lines {
                        d.push_log(line);
                    }
                }
            }
            RunnerEvent::Warning { drive_idx, message } => {
                if let Some(d) = self.drives.get_mut(drive_idx) {
                    d.push_log(CompactLogLine {
                        text: trf!("warning: {0}", printable(&message)),
                        kind: CompactLogKind::FileErr,
                    });
                }
            }
            RunnerEvent::FolderFinished { drive_idx, report } => {
                if let Some(d) = self.drives.get_mut(drive_idx) {
                    d.folders_done += 1;
                    if matches!(report.status, FolderStatus::Failed(_)) {
                        d.folders_failed += 1;
                    }
                    d.committed_files = d.committed_files.saturating_add(report.files_compressed);
                    d.committed_saved_bytes =
                        d.committed_saved_bytes.saturating_add(report.saved_bytes);
                    d.committed_errors = d.committed_errors.saturating_add(report.error_count);
                    d.live_dirs_visited = 0;
                    d.live_dirs_total = 0;
                    d.live_dirs_counting = false;
                    d.live_files = 0;
                    d.live_saved_bytes = 0;
                    d.live_errors = 0;
                    d.current_folder = None;
                    d.current_folder_algorithm = None;
                    d.last_file.clear();

                    let (kind, text) = match &report.status {
                        FolderStatus::Completed => (
                            CompactLogKind::Summary,
                            trf!(
                                "[OK] {0} — {1} saved ({2}x, {3} files, {4})",
                                printable(&report.folder_name),
                                format_bytes(report.saved_bytes),
                                format!("{:.2}", report.compression_ratio),
                                report.files_compressed,
                                format_duration(report.duration_secs),
                            ),
                        ),
                        FolderStatus::Failed(reason) => (
                            CompactLogKind::FileErr,
                            format!(
                                "[ERR] {} — {}",
                                printable(&report.folder_name),
                                printable(reason)
                            ),
                        ),
                        FolderStatus::Cancelled => (
                            CompactLogKind::Info,
                            trf!(
                                "[STOP] {0} — cancelled ({1} saved)",
                                printable(&report.folder_name),
                                format_bytes(report.saved_bytes),
                            ),
                        ),
                    };
                    d.push_log(CompactLogLine { text, kind });
                }
            }
            RunnerEvent::DriveFinished { drive_idx, report } => {
                if let Some(d) = self.drives.get_mut(drive_idx) {
                    d.status = if !report.available {
                        DriveRunStatus::Unavailable
                    } else if report.folders_cancelled > 0 {
                        DriveRunStatus::Cancelled
                    } else {
                        DriveRunStatus::Completed
                    };
                    d.current_folder = None;
                    d.current_subdir.clear();
                    d.last_file.clear();
                    d.live_dirs_visited = 0;
                    d.live_dirs_total = 0;
                    d.live_dirs_counting = false;
                    d.live_files = 0;
                    d.live_saved_bytes = 0;
                    d.live_errors = 0;
                    if report.available {
                        d.push_log(CompactLogLine {
                            text: trf!(
                                "=== Done: {0}/{1} folders | {2} saved | {3} ===",
                                report.folders_completed,
                                report.folders_planned,
                                format_bytes(report.saved_bytes),
                                format_duration(report.duration_secs),
                            ),
                            kind: CompactLogKind::Summary,
                        });
                    }
                    d.final_report = Some(report);
                }
                self.ensure_focus_visible();
            }
        }
    }

    pub fn set_final_report(&mut self, report: FinalReport) {
        self.finished_elapsed_secs = Some(report.total_duration_secs);
        self.all_done = true;
        self.final_report = Some(report);
        self.active_view = ActiveView::SummaryReport;
        self.zoomed = false;
    }

    pub fn spinner_char(&self) -> &'static str {
        spinner_char(self.spinner_tick)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use crate::config::Algorithm;
    use crate::discovery::{CompactMode, FolderTask, RunMode};

    use super::*;

    fn sample_plans() -> Vec<DrivePlan> {
        vec![
            DrivePlan {
                label: "C:".to_owned(),
                root_path: PathBuf::from(r"C:\"),
                mode: RunMode::Compress(Algorithm::Xpress4k),
                available: true,
                initial_space: None,
                tasks: vec![FolderTask {
                    drive_label: "C:".to_owned(),
                    path: PathBuf::from(r"C:\Windows"),
                    name: "Windows".to_owned(),
                    mode: CompactMode::StandardExe(Algorithm::Xpress4k),
                    force: false,
                    recursive: true,
                }],
                skipped_excluded: vec!["Apps".to_owned()],
                skipped_reparse: vec![],
                skipped_inaccessible: vec![],
                warnings: vec![],
            },
            DrivePlan {
                label: "D:".to_owned(),
                root_path: PathBuf::from(r"D:\"),
                mode: RunMode::Compress(Algorithm::Lzx),
                available: true,
                initial_space: None,
                tasks: vec![],
                skipped_excluded: vec![],
                skipped_reparse: vec![],
                skipped_inaccessible: vec![],
                warnings: vec![],
            },
        ]
    }

    #[test]
    fn focus_cycles_and_direct_jump_works() {
        let mut app = AppState::new(&sample_plans(), true);
        assert_eq!(app.focused_drive, 0);
        app.focus_next();
        assert_eq!(app.focused_drive, 1);
        app.focus_next();
        assert_eq!(app.focused_drive, 0);
        app.focus_prev();
        assert_eq!(app.focused_drive, 1);
        app.focus_drive(0);
        assert_eq!(app.focused_drive, 0);
        app.focus_drive(99);
        assert_eq!(app.focused_drive, 0);
    }

    #[test]
    fn drive_log_follow_pauses_on_scroll_up_and_tracks_unseen() {
        let mut app = AppState::new(&sample_plans(), true);
        for i in 0..5 {
            app.drives[0].push_log(CompactLogLine {
                text: format!("file_{i}.dll [OK]"),
                kind: CompactLogKind::FileOk,
            });
        }
        assert!(app.drives[0].follow);
        assert_eq!(app.drives[0].unseen_lines, 0);

        app.scroll_up(2);
        assert!(!app.drives[0].follow);
        assert_eq!(app.drives[0].scroll_from_bottom, 2);

        app.drives[0].push_log(CompactLogLine {
            text: "new_file.exe [OK]".to_owned(),
            kind: CompactLogKind::FileOk,
        });
        assert_eq!(app.drives[0].unseen_lines, 1);
        assert_eq!(app.drives[0].scroll_from_bottom, 3);

        app.resume_follow();
        assert!(app.drives[0].follow);
        assert_eq!(app.drives[0].unseen_lines, 0);
        assert_eq!(app.drives[0].scroll_from_bottom, 0);
    }

    #[test]
    fn subdir_counter_drives_smooth_progress_and_remaining_label() {
        let mut app = AppState::new(&sample_plans(), true);
        app.apply_event(RunnerEvent::DriveStarted { drive_idx: 0 });
        app.apply_event(RunnerEvent::FolderStarted {
            drive_idx: 0,
            folder_name: "Windows".to_owned(),
            path: r"C:\Windows".to_owned(),
            command: "compact".to_owned(),
            algorithm: "XPRESS4K".to_owned(),
        });
        assert_eq!(
            app.drives[0].subdir_progress_label().as_deref(),
            Some("counting subfolders...")
        );

        app.apply_event(RunnerEvent::FolderDirCount {
            drive_idx: 0,
            dirs_total: 100,
            counting_done: true,
        });
        app.apply_event(RunnerEvent::FolderProgress {
            drive_idx: 0,
            current_subdir: r"C:\Windows\System32\".to_owned(),
            last_file: "a.dll".to_owned(),
            live_dirs_visited: 40,
            live_files: 10,
            live_saved_bytes: 1024,
            live_errors: 0,
            log_lines: VecDeque::new(),
        });
        assert_eq!(
            app.drives[0].subdir_progress_label().as_deref(),
            Some("40/100 · 60 left")
        );
        assert!((app.drives[0].progress_ratio() - 0.40).abs() < 0.01);
    }

    fn finish_drive(app: &mut AppState, drive_idx: usize) {
        let plan = &sample_plans()[drive_idx];
        app.apply_event(RunnerEvent::DriveFinished {
            drive_idx,
            report: DriveReport {
                label: plan.label.clone(),
                algorithm: plan.mode.to_string(),
                available: true,
                folders_planned: plan.tasks.len(),
                folders_completed: plan.tasks.len(),
                folders_failed: 0,
                folders_cancelled: 0,
                skipped_excluded: vec![],
                skipped_reparse: vec![],
                files_compressed: 0,
                files_unchanged: 0,
                original_bytes: 0,
                compressed_bytes: 0,
                saved_bytes: 0,
                error_count: 0,
                initial_space: None,
                final_space: None,
                volume_free_delta_bytes: None,
                duration_secs: 1.0,
                folders: vec![],
            },
        });
    }

    fn empty_final_report() -> FinalReport {
        FinalReport {
            started_at: jiff::ZonedDateTime::now(),
            finished_at: jiff::ZonedDateTime::now(),
            total_duration_secs: 1.0,
            cancelled: false,
            elevated: true,
            drives: vec![],
        }
    }

    #[test]
    fn finished_drive_box_is_removed_and_focus_moves_to_running_drive() {
        let mut app = AppState::new(&sample_plans(), true);
        app.apply_event(RunnerEvent::DriveStarted { drive_idx: 0 });
        app.apply_event(RunnerEvent::DriveStarted { drive_idx: 1 });
        assert_eq!(app.visible_drive_indices(), vec![0, 1]);
        assert_eq!(app.focused_drive, 0);

        finish_drive(&mut app, 0);
        assert_eq!(app.drives[0].status, DriveRunStatus::Completed);
        assert_eq!(app.visible_drive_indices(), vec![1]);
        assert_eq!(app.focused_drive, 1);

        // Focus shortcuts skip the removed box.
        app.focus_drive(0);
        assert_eq!(app.focused_drive, 1);
        app.focus_next();
        assert_eq!(app.focused_drive, 1);
    }

    #[test]
    fn all_boxes_return_after_run_finishes() {
        let mut app = AppState::new(&sample_plans(), true);
        finish_drive(&mut app, 0);
        finish_drive(&mut app, 1);
        // No drive running: show every box instead of leaving the area empty.
        assert_eq!(app.visible_drive_indices(), vec![0, 1]);

        app.set_final_report(empty_final_report());
        assert_eq!(app.visible_drive_indices(), vec![0, 1]);
        app.focus_drive(0);
        assert_eq!(app.focused_drive, 0);
    }

    /// `sample_plans()` plus an unavailable `E:` at the end, so `finish_drive` still works
    /// for drives 0 and 1.
    fn plans_with_unavailable_drive() -> Vec<DrivePlan> {
        let mut plans = sample_plans();
        let mut off = plans[1].clone();
        off.label = "E:".to_owned();
        off.root_path = PathBuf::from(r"E:\");
        off.available = false;
        plans.push(off);
        plans
    }

    #[test]
    fn unavailable_drive_never_gets_a_box() {
        let mut app = AppState::new(&plans_with_unavailable_drive(), true);
        assert_eq!(app.drives[2].status, DriveRunStatus::Unavailable);
        assert_eq!(app.visible_drive_indices(), vec![0, 1]);
        app.focus_drive(2);
        assert_eq!(app.focused_drive, 0);

        // Only the OFF drive left unfinished: the available boxes come back, not the OFF one.
        finish_drive(&mut app, 0);
        assert_eq!(app.visible_drive_indices(), vec![1]);
        finish_drive(&mut app, 1);
        assert_eq!(app.visible_drive_indices(), vec![0, 1]);

        app.set_final_report(empty_final_report());
        assert_eq!(app.visible_drive_indices(), vec![0, 1]);
        for _ in 0..3 {
            app.focus_next();
            assert_ne!(app.focused_drive, 2);
        }
    }

    #[test]
    fn every_box_is_shown_when_no_drive_is_available() {
        let mut plans = sample_plans();
        for plan in &mut plans {
            plan.available = false;
        }
        let app = AppState::new(&plans, true);
        assert_eq!(app.visible_drive_indices(), vec![0, 1]);
    }

    #[test]
    fn ring_buffer_caps_memory_at_max_logs_per_drive() {
        let mut app = AppState::new(&sample_plans(), true);
        for i in 0..(MAX_LOGS_PER_DRIVE + 150) {
            app.drives[0].push_log(CompactLogLine {
                text: format!("line {i}"),
                kind: CompactLogKind::FileOk,
            });
        }
        assert_eq!(app.drives[0].logs.len(), MAX_LOGS_PER_DRIVE);
        assert_eq!(
            app.drives[0].logs.back().unwrap().text,
            format!("line {}", MAX_LOGS_PER_DRIVE + 149)
        );
    }

    #[test]
    fn runner_warning_lands_in_drive_log_as_sanitized_error_line() {
        let mut app = AppState::new(&sample_plans(), true);
        app.apply_event(RunnerEvent::Warning {
            drive_idx: 1,
            message: "fora do Job Object\x1b[2J".to_owned(),
        });
        let last = app.drives[1].logs.back().unwrap();
        assert_eq!(last.text, "warning: fora do Job Object?[2J");
        assert_eq!(last.kind, CompactLogKind::FileErr);
        assert!(
            app.drives[0]
                .logs
                .iter()
                .all(|l| !l.text.starts_with("aviso:"))
        );
    }
}
