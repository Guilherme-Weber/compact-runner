use std::borrow::Cow;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use humansize::{BINARY, format_size};
use jiff::ZonedDateTime;
use serde::{Deserialize, Serialize};

use crate::i18n::{tr, trf, yes_no};
use crate::platform::DiskSpaceSnapshot;

/// Replaces control characters from external output (`compact.exe`, file names) with `?`
/// so rogue escape sequences or carriage returns can never corrupt the TUI screen.
/// Uses `Cow` to avoid allocating when the input already contains no control characters.
pub fn printable(s: &str) -> Cow<'_, str> {
    if !s.chars().any(char::is_control) {
        return Cow::Borrowed(s);
    }
    Cow::Owned(
        s.chars()
            .map(|c| if c.is_control() { '?' } else { c })
            .collect(),
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FolderStatus {
    Completed,
    Failed(String),
    Cancelled,
}

/// Files kept per reason and folder: a tree full of locked files cannot flood the report.
const MAX_FILES_PER_REASON: usize = 200;
/// Different reasons kept per folder.
const MAX_REASONS: usize = 16;
/// Files the text report lists per reason (the JSON has all that were kept).
const FILES_IN_TEXT: usize = 15;

/// Files `compact.exe` refused for one reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorGroup {
    /// The message of `compact.exe`, in the language of Windows.
    pub reason: String,
    pub count: u64,
    /// The first files: full paths, or bare names when `compact.exe` was not given a file list.
    pub files: Vec<String>,
}

/// Adds errors to `groups` within the limits above; past `MAX_REASONS` a new reason is dropped.
pub fn add_errors(
    groups: &mut Vec<ErrorGroup>,
    reason: &str,
    count: u64,
    files: impl IntoIterator<Item = String>,
) {
    let idx = match groups.iter().position(|g| g.reason == reason) {
        Some(idx) => idx,
        None if groups.len() < MAX_REASONS => {
            groups.push(ErrorGroup {
                reason: reason.to_owned(),
                count: 0,
                files: Vec::new(),
            });
            groups.len() - 1
        }
        None => return,
    };
    let group = &mut groups[idx];
    group.count = group.count.saturating_add(count);
    let room = MAX_FILES_PER_REASON.saturating_sub(group.files.len());
    group.files.extend(files.into_iter().take(room));
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FolderReport {
    pub drive_label: String,
    pub folder_name: String,
    pub path: PathBuf,
    pub algorithm: String,
    pub files_compressed: u64,
    /// Files the file cache did not send to `compact.exe` (unchanged since the last run).
    #[serde(default)]
    pub files_unchanged: u64,
    pub directories_scanned: u64,
    pub original_bytes: u64,
    pub compressed_bytes: u64,
    pub saved_bytes: u64,
    pub compression_ratio: f64,
    pub error_count: u64,
    /// Why files failed, by reason.
    #[serde(default)]
    pub errors: Vec<ErrorGroup>,
    pub duration_secs: f64,
    pub status: FolderStatus,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DriveReport {
    pub label: String,
    pub algorithm: String,
    pub available: bool,
    pub folders_planned: usize,
    pub folders_completed: usize,
    pub folders_failed: usize,
    pub folders_cancelled: usize,
    pub skipped_excluded: Vec<String>,
    pub skipped_reparse: Vec<String>,
    pub files_compressed: u64,
    #[serde(default)]
    pub files_unchanged: u64,
    pub original_bytes: u64,
    pub compressed_bytes: u64,
    pub saved_bytes: u64,
    pub error_count: u64,
    pub initial_space: Option<DiskSpaceSnapshot>,
    pub final_space: Option<DiskSpaceSnapshot>,
    pub volume_free_delta_bytes: Option<i64>,
    pub duration_secs: f64,
    pub folders: Vec<FolderReport>,
}

impl DriveReport {
    /// Adds a folder that ended to the drive's totals.
    pub fn add(&mut self, folder: FolderReport) {
        match folder.status {
            FolderStatus::Completed => self.folders_completed += 1,
            FolderStatus::Failed(_) => self.folders_failed += 1,
            FolderStatus::Cancelled => self.folders_cancelled += 1,
        }
        for (total, part) in [
            (&mut self.files_compressed, folder.files_compressed),
            (&mut self.files_unchanged, folder.files_unchanged),
            (&mut self.original_bytes, folder.original_bytes),
            (&mut self.compressed_bytes, folder.compressed_bytes),
            (&mut self.saved_bytes, folder.saved_bytes),
            (&mut self.error_count, folder.error_count),
        ] {
            *total = total.saturating_add(part);
        }
        self.folders.push(folder);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FinalReport {
    #[serde(with = "rfc3339_offset")]
    pub started_at: ZonedDateTime,
    #[serde(with = "rfc3339_offset")]
    pub finished_at: ZonedDateTime,
    pub total_duration_secs: f64,
    pub cancelled: bool,
    pub elevated: bool,
    pub drives: Vec<DriveReport>,
}

/// Serializes a `ZonedDateTime` as RFC 3339 with a numeric offset (`2026-11-28T10:00:00-03:00`), without
/// the `[time zone]` annotation jiff adds by default, so exported JSON keeps the same shape it had
/// with chrono. Deserializing keeps the instant and the offset (as a fixed-offset time zone).
mod rfc3339_offset {
    use std::borrow::Cow;

    use jiff::fmt::temporal::{Pieces, PiecesOffset};
    use jiff::tz::TimeZone;
    use jiff::{Timestamp, ZonedDateTime};
    use serde::de::Error as _;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(at: &ZonedDateTime, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(&at.timestamp().display_with_offset(at.offset()))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<ZonedDateTime, D::Error> {
        let text = Cow::<'de, str>::deserialize(d)?;
        let ts: Timestamp = text.parse().map_err(D::Error::custom)?;
        let tz = match Pieces::parse(text.as_ref())
            .map_err(D::Error::custom)?
            .offset()
        {
            Some(PiecesOffset::Numeric(n)) => TimeZone::fixed(n.offset()),
            _ => TimeZone::UTC,
        };
        Ok(ts.to_zoned_datetime(tz))
    }
}

impl FinalReport {
    pub fn total_files_compressed(&self) -> u64 {
        self.drives.iter().map(|d| d.files_compressed).sum()
    }

    pub fn total_files_unchanged(&self) -> u64 {
        self.drives.iter().map(|d| d.files_unchanged).sum()
    }

    pub fn total_original_bytes(&self) -> u64 {
        self.drives.iter().map(|d| d.original_bytes).sum()
    }

    pub fn total_compressed_bytes(&self) -> u64 {
        self.drives.iter().map(|d| d.compressed_bytes).sum()
    }

    pub fn total_saved_bytes(&self) -> u64 {
        self.drives.iter().map(|d| d.saved_bytes).sum()
    }

    pub fn total_errors(&self) -> u64 {
        self.drives.iter().map(|d| d.error_count).sum()
    }

    pub fn total_folders_completed(&self) -> usize {
        self.drives.iter().map(|d| d.folders_completed).sum()
    }

    pub fn total_folders_planned(&self) -> usize {
        self.drives.iter().map(|d| d.folders_planned).sum()
    }

    pub fn overall_ratio(&self) -> f64 {
        let comp = self.total_compressed_bytes();
        if comp == 0 {
            1.0
        } else {
            self.total_original_bytes() as f64 / comp as f64
        }
    }

    /// Returns the top `limit` folders ranked by space saved (descending).
    pub fn top_folders_by_savings(&self, limit: usize) -> Vec<&FolderReport> {
        let mut all: Vec<&FolderReport> = self
            .drives
            .iter()
            .flat_map(|d| d.folders.iter())
            .filter(|f| f.saved_bytes > 0)
            .collect();
        all.sort_by_key(|a| std::cmp::Reverse(a.saved_bytes));
        all.truncate(limit);
        all
    }

    /// Errors of every folder by reason, most frequent first, with the first files of each.
    pub fn errors_by_reason(&self) -> Vec<ErrorGroup> {
        let mut all = Vec::new();
        for group in self
            .drives
            .iter()
            .flat_map(|d| &d.folders)
            .flat_map(|f| &f.errors)
        {
            add_errors(
                &mut all,
                &group.reason,
                group.count,
                group.files.iter().cloned(),
            );
        }
        all.sort_by_key(|g| std::cmp::Reverse(g.count));
        all
    }

    pub fn format_plain_text(&self) -> String {
        let mut out = String::new();
        let status = if self.cancelled {
            tr("CANCELLED BY THE USER")
        } else {
            tr("DONE")
        };

        let _ = writeln!(
            out,
            "================================================================================"
        );
        let _ = writeln!(
            out,
            "{}",
            trf!(" FINAL REPORT — compact-runner ({0})", status)
        );
        let _ = writeln!(
            out,
            "================================================================================"
        );
        let _ = writeln!(
            out,
            "{}",
            trf!(
                " Start:   {0}  |  End: {1}  |  Duration: {2}",
                self.started_at.strftime("%Y-%m-%d %H:%M:%S"),
                self.finished_at.strftime("%Y-%m-%d %H:%M:%S"),
                format_duration(self.total_duration_secs),
            )
        );
        let _ = writeln!(
            out,
            "{}",
            trf!(
                " Admin:   {0}  |  Folders: {1}/{2}  |  Files compressed: {3}  |  Errors: {4}",
                yes_no(self.elevated),
                self.total_folders_completed(),
                self.total_folders_planned(),
                self.total_files_compressed(),
                self.total_errors(),
            )
        );
        let _ = writeln!(
            out,
            "{}",
            trf!(
                " Total:   {0} -> {1}  |  SPACE SAVED: {2} ({3}x)",
                format_bytes(self.total_original_bytes()),
                format_bytes(self.total_compressed_bytes()),
                format_bytes(self.total_saved_bytes()),
                format!("{:.2}", self.overall_ratio()),
            )
        );
        if self.total_files_unchanged() > 0 {
            let _ = writeln!(
                out,
                "{}",
                trf!(
                    " Cache:   {0} unchanged file(s) not sent to compact.exe",
                    self.total_files_unchanged()
                )
            );
        }
        let _ = writeln!(
            out,
            "--------------------------------------------------------------------------------"
        );
        let _ = writeln!(
            out,
            " {:<8} {:<10} {:<10} {:>12} {:>12} {:>14} {:>12}",
            tr("DRIVE"),
            tr("ALGORITHM"),
            tr("FOLDERS"),
            tr("FILES"),
            tr("SAVED (CMD)"),
            tr("FREE DELTA"),
            tr("TIME")
        );
        let _ = writeln!(
            out,
            "--------------------------------------------------------------------------------"
        );

        for d in &self.drives {
            if !d.available {
                let _ = writeln!(
                    out,
                    " {:<8} {:<10} {:<10} {}",
                    d.label,
                    d.algorithm,
                    "-",
                    tr("(drive unavailable / not mounted)")
                );
                continue;
            }
            let delta_str = match d.volume_free_delta_bytes {
                Some(delta) => format_signed_bytes(delta),
                None => "-".to_owned(),
            };
            let _ = writeln!(
                out,
                " {:<8} {:<10} {:<10} {:>12} {:>12} {:>14} {:>12}",
                d.label,
                d.algorithm,
                format!("{}/{}", d.folders_completed, d.folders_planned),
                d.files_compressed,
                format_bytes(d.saved_bytes),
                delta_str,
                format_duration(d.duration_secs),
            );
        }

        let top = self.top_folders_by_savings(15);
        if !top.is_empty() {
            let _ = writeln!(
                out,
                "--------------------------------------------------------------------------------"
            );
            let _ = writeln!(out, "{}", tr(" TOP FOLDERS BY SPACE SAVED:"));
            for (idx, f) in top.iter().enumerate() {
                let _ = writeln!(
                    out,
                    "  {:>2}. {:<45} {:>12} {}",
                    idx + 1,
                    f.path.display(),
                    format_bytes(f.saved_bytes),
                    trf!(
                        "({0}x, {1} files, {2})",
                        format!("{:.2}", f.compression_ratio),
                        f.files_compressed,
                        format_duration(f.duration_secs),
                    ),
                );
            }
        }

        let errors = self.errors_by_reason();
        if !errors.is_empty() {
            let _ = writeln!(
                out,
                "--------------------------------------------------------------------------------"
            );
            let _ = writeln!(out, "{}", tr(" ERRORS BY REASON:"));
            for group in &errors {
                let _ = writeln!(out, "  {:>6}  {}", group.count, group.reason);
                let shown = group.files.len().min(FILES_IN_TEXT);
                for file in &group.files[..shown] {
                    let _ = writeln!(out, "          {file}");
                }
                let hidden = group.count.saturating_sub(shown as u64);
                if shown > 0 && hidden > 0 {
                    let _ = writeln!(out, "          {}", trf!("... and {0} more", hidden));
                }
            }
        }

        let _ = writeln!(
            out,
            "================================================================================"
        );
        out
    }

    pub fn export_to_file(&self, path: &Path) -> Result<()> {
        let is_json = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("json"));

        let content = if is_json {
            serde_json::to_string_pretty(self)
                .context(tr("Could not serialize the report as JSON"))?
        } else {
            self.format_plain_text()
        };

        fs::write(path, content)
            .with_context(|| trf!("Could not save the report to {0}", path.display()))
    }
}

pub fn format_bytes(bytes: u64) -> String {
    format_size(bytes, BINARY)
}

/// Change in free space (`after - before`), saturated at the `i64` limits instead of
/// overflowing in the `u64 -> i64` cast (no volume exceeds 8 EiB, but the cast must not fail silently).
pub fn free_space_delta(before: u64, after: u64) -> i64 {
    let delta = i128::from(after) - i128::from(before);
    i64::try_from(delta).unwrap_or(if delta < 0 { i64::MIN } else { i64::MAX })
}

pub fn format_signed_bytes(delta: i64) -> String {
    if delta >= 0 {
        format!("+{}", format_size(delta as u64, BINARY))
    } else {
        format!("-{}", format_size(delta.unsigned_abs(), BINARY))
    }
}

pub fn format_duration(secs: f64) -> String {
    let total = secs.max(0.0) as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h:02}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;
    use jiff::tz::{TimeZone, offset};

    use super::*;

    fn folder(name: &str, saved: u64) -> FolderReport {
        FolderReport {
            drive_label: "C:".to_owned(),
            folder_name: name.to_owned(),
            path: PathBuf::from(format!(r"C:\{name}")),
            algorithm: "LZX".to_owned(),
            files_compressed: 10,
            files_unchanged: 0,
            directories_scanned: 2,
            original_bytes: saved * 2,
            compressed_bytes: saved,
            saved_bytes: saved,
            compression_ratio: 2.0,
            error_count: 0,
            errors: Vec::new(),
            duration_secs: 1.0,
            status: FolderStatus::Completed,
        }
    }

    fn drive(label: &str, folders: Vec<FolderReport>) -> DriveReport {
        DriveReport {
            label: label.to_owned(),
            algorithm: "LZX".to_owned(),
            available: true,
            folders_planned: folders.len(),
            folders_completed: folders.len(),
            folders_failed: 0,
            folders_cancelled: 0,
            skipped_excluded: vec![],
            skipped_reparse: vec![],
            files_compressed: folders.iter().map(|f| f.files_compressed).sum(),
            files_unchanged: 0,
            original_bytes: folders.iter().map(|f| f.original_bytes).sum(),
            compressed_bytes: folders.iter().map(|f| f.compressed_bytes).sum(),
            saved_bytes: folders.iter().map(|f| f.saved_bytes).sum(),
            error_count: 1,
            initial_space: None,
            final_space: None,
            volume_free_delta_bytes: Some(-2048),
            duration_secs: 65.0,
            folders,
        }
    }

    fn report(drives: Vec<DriveReport>) -> FinalReport {
        let at = date(2026, 11, 28)
            .at(10, 0, 0, 0)
            .to_zoned_datetime(TimeZone::fixed(offset(-3)))
            .unwrap();
        FinalReport {
            started_at: at.clone(),
            finished_at: at,
            total_duration_secs: 3661.0,
            cancelled: false,
            elevated: true,
            drives,
        }
    }

    #[test]
    fn totals_and_ratio_sum_all_drives() {
        let rep = report(vec![
            drive("C:", vec![folder("A", 100), folder("B", 300)]),
            drive("D:", vec![folder("C", 600)]),
        ]);
        assert_eq!(rep.total_saved_bytes(), 1000);
        assert_eq!(rep.total_original_bytes(), 2000);
        assert_eq!(rep.total_compressed_bytes(), 1000);
        assert_eq!(rep.total_files_compressed(), 30);
        assert_eq!(rep.total_errors(), 2);
        assert_eq!(rep.total_folders_completed(), 3);
        assert_eq!(rep.total_folders_planned(), 3);
        assert!((rep.overall_ratio() - 2.0).abs() < f64::EPSILON);
        // Nothing compressed: neutral ratio instead of a division by zero.
        assert!((report(vec![]).overall_ratio() - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn top_folders_skip_zero_savings_sort_descending_and_truncate() {
        let rep = report(vec![
            drive("C:", vec![folder("Pouco", 10), folder("Zero", 0)]),
            drive("D:", vec![folder("Muito", 900), folder("Medio", 50)]),
        ]);
        let names: Vec<&str> = rep
            .top_folders_by_savings(2)
            .iter()
            .map(|f| f.folder_name.as_str())
            .collect();
        assert_eq!(names, vec!["Muito", "Medio"]);
        assert_eq!(rep.top_folders_by_savings(10).len(), 3);
    }

    #[test]
    fn plain_text_shows_status_unavailable_drive_delta_and_top_list() {
        let mut offline = drive("E:", vec![]);
        offline.available = false;
        let mut rep = report(vec![drive("C:", vec![folder("Jogos", 4096)]), offline]);

        let text = rep.format_plain_text();
        assert!(text.contains("(DONE)"));
        assert!(text.contains("Duration: 01:01:01"));
        assert!(text.contains("Folders: 1/1"));
        assert!(text.contains("-2 KiB"), "{text}");
        assert!(text.contains("(drive unavailable / not mounted)"));
        assert!(text.contains("TOP FOLDERS"));
        assert!(text.contains(r"C:\Jogos"));

        rep.cancelled = true;
        assert!(rep.format_plain_text().contains("CANCELLED BY THE USER"));

        let pt = crate::i18n::with_language(crate::i18n::Lang::PtBr, || rep.format_plain_text());
        assert!(pt.contains("CANCELADO PELO USUÁRIO"), "{pt}");
        assert!(
            pt.contains("Duração: 01:01:01") && pt.contains("TOP PASTAS"),
            "{pt}"
        );
    }

    #[test]
    fn export_writes_json_round_trip_or_plain_text_by_extension() {
        let dir = std::env::temp_dir().join(format!("compact_report_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let rep = report(vec![drive("C:", vec![folder("Jogos", 4096)])]);

        let json_path = dir.join("relatorio.JSON");
        rep.export_to_file(&json_path).unwrap();
        let back: FinalReport =
            serde_json::from_str(&fs::read_to_string(&json_path).unwrap()).unwrap();
        assert_eq!(back.total_saved_bytes(), 4096);
        assert_eq!(back.drives[0].folders[0].status, FolderStatus::Completed);
        assert_eq!(back.started_at, rep.started_at);
        assert_eq!(back.started_at.offset(), offset(-3));
        let json = fs::read_to_string(&json_path).unwrap();
        assert!(
            json.contains(r#""started_at": "2026-11-28T10:00:00-03:00""#),
            "{json}"
        );

        let txt_path = dir.join("relatorio.txt");
        rep.export_to_file(&txt_path).unwrap();
        assert_eq!(
            fs::read_to_string(&txt_path).unwrap(),
            rep.format_plain_text()
        );

        let err = rep.export_to_file(&dir.join("does-not-exist").join("x.txt"));
        let _ = fs::remove_dir_all(&dir);
        assert!(err.is_err());
    }

    #[test]
    fn free_space_delta_saturates_instead_of_wrapping() {
        assert_eq!(free_space_delta(100, 150), 50);
        assert_eq!(free_space_delta(150, 100), -50);
        assert_eq!(free_space_delta(0, u64::MAX), i64::MAX);
        assert_eq!(free_space_delta(u64::MAX, 0), i64::MIN);
    }

    #[test]
    fn signed_bytes_and_duration_formatting_edges() {
        assert_eq!(format_signed_bytes(0), "+0 B");
        assert_eq!(format_signed_bytes(-1024), "-1 KiB");
        assert!(format_signed_bytes(i64::MIN).starts_with('-'));
        assert_eq!(format_duration(59.9), "00:59");
        assert_eq!(format_duration(3600.0), "01:00:00");
        assert_eq!(format_duration(-5.0), "00:00");
        assert_eq!(format_duration(f64::NAN), "00:00");
    }

    #[test]
    fn errors_group_by_reason_across_folders() {
        let with = |name: &str, reason: &str, n: usize| {
            let mut f = folder(name, 0);
            let files = (0..n).map(|i| format!(r"C:\{name}\{i}.log"));
            add_errors(&mut f.errors, reason, n as u64, files);
            f
        };
        let mut drive = DriveReport::default();
        drive.add(with("A", "Access is denied.", 1));
        drive.add(with("B", "In use.", 300));
        drive.add(with("C", "In use.", 2));
        let at = ZonedDateTime::now();
        let report = FinalReport {
            started_at: at.clone(),
            finished_at: at,
            total_duration_secs: 1.0,
            cancelled: false,
            elevated: true,
            drives: vec![drive],
        };

        let groups = report.errors_by_reason();
        assert_eq!(groups[0].reason, "In use.");
        assert_eq!(groups[0].count, 302);
        assert_eq!(groups[0].files.len(), MAX_FILES_PER_REASON);
        assert_eq!(groups[1].files, [r"C:\A\0.log"]);
        let text = report.format_plain_text();
        assert!(text.contains("302  In use."), "{text}");
        assert!(text.contains(r"C:\B\14.log") && !text.contains(r"C:\B\15.log"));
        assert!(text.contains("287"), "{text}");
    }

    #[test]
    fn printable_strips_escape_and_control_chars() {
        assert_eq!(printable("normal.txt"), "normal.txt");
        assert_eq!(printable("\x1b[31mred\r\n"), "?[31mred??");
        assert_eq!(printable("Ação 100%"), "Ação 100%");
    }
}

#[cfg(test)]
mod properties {
    use std::borrow::Cow;

    use proptest::prelude::*;

    use super::{format_duration, free_space_delta, printable};

    proptest! {
        #[test]
        fn printable_never_returns_control_characters(text in any::<String>()) {
            let out = printable(&text);
            prop_assert!(!out.chars().any(char::is_control));
            prop_assert_eq!(out.chars().count(), text.chars().count());
            if !text.chars().any(char::is_control) {
                prop_assert!(matches!(out, Cow::Borrowed(_)));
                prop_assert_eq!(out.as_ref(), text.as_str());
            }
        }

        #[test]
        fn free_space_delta_is_the_clamped_difference(before in any::<u64>(), after in any::<u64>()) {
            let exact = i128::from(after) - i128::from(before);
            let clamped = exact.clamp(i128::from(i64::MIN), i128::from(i64::MAX));
            prop_assert_eq!(i128::from(free_space_delta(before, after)), clamped);
        }

        #[test]
        fn format_duration_reads_back_as_whole_seconds(secs in 0u64..(100 * 3600), frac in 0.0f64..1.0) {
            let text = format_duration(secs as f64 + frac);
            let parts: Vec<u64> = text.split(':').map(|p| p.parse().unwrap()).collect();
            let total = parts.iter().fold(0, |acc, p| acc * 60 + p);
            prop_assert_eq!(total, secs);
            prop_assert_eq!(parts.len(), if secs >= 3600 { 3 } else { 2 });
        }
    }
}
