use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use humansize::{BINARY, format_size};
use serde::{Deserialize, Serialize};

use crate::disk_info::DiskSpaceSnapshot;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FolderStatus {
    Completed,
    Failed(String),
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FolderReport {
    pub drive_label: String,
    pub folder_name: String,
    pub path: PathBuf,
    pub algorithm: String,
    pub files_compressed: u64,
    pub directories_scanned: u64,
    pub original_bytes: u64,
    pub compressed_bytes: u64,
    pub saved_bytes: u64,
    pub compression_ratio: f64,
    pub error_count: u64,
    pub duration_secs: f64,
    pub status: FolderStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FinalReport {
    pub started_at: DateTime<Local>,
    pub finished_at: DateTime<Local>,
    pub total_duration_secs: f64,
    pub cancelled: bool,
    pub elevated: bool,
    pub drives: Vec<DriveReport>,
}

impl FinalReport {
    pub fn total_files_compressed(&self) -> u64 {
        self.drives.iter().map(|d| d.files_compressed).sum()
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

    pub fn format_plain_text(&self) -> String {
        let mut out = String::new();
        let status = if self.cancelled {
            "CANCELADO PELO USUÁRIO"
        } else {
            "CONCLUÍDO"
        };

        let _ = writeln!(
            out,
            "================================================================================"
        );
        let _ = writeln!(out, " RELATÓRIO FINAL — compact-runner ({status})");
        let _ = writeln!(
            out,
            "================================================================================"
        );
        let _ = writeln!(
            out,
            " Início:  {}  |  Fim: {}  |  Duração: {}",
            self.started_at.format("%Y-%m-%d %H:%M:%S"),
            self.finished_at.format("%Y-%m-%d %H:%M:%S"),
            format_duration(self.total_duration_secs),
        );
        let _ = writeln!(
            out,
            " Admin:   {}  |  Pastas: {}/{}  |  Arquivos compactados: {}  |  Erros: {}",
            if self.elevated { "Sim" } else { "Não" },
            self.total_folders_completed(),
            self.total_folders_planned(),
            self.total_files_compressed(),
            self.total_errors(),
        );
        let _ = writeln!(
            out,
            " Total:   {} -> {}  |  ESPAÇO SALVO: {} ({:.2}x)",
            format_bytes(self.total_original_bytes()),
            format_bytes(self.total_compressed_bytes()),
            format_bytes(self.total_saved_bytes()),
            self.overall_ratio(),
        );
        let _ = writeln!(
            out,
            "--------------------------------------------------------------------------------"
        );
        let _ = writeln!(
            out,
            " {:<8} {:<10} {:<10} {:>12} {:>12} {:>14} {:>12}",
            "DISCO", "ALGORITMO", "PASTAS", "ARQUIVOS", "SALVO (CMD)", "DELTA LIVRE", "TEMPO"
        );
        let _ = writeln!(
            out,
            "--------------------------------------------------------------------------------"
        );

        for d in &self.drives {
            if !d.available {
                let _ = writeln!(
                    out,
                    " {:<8} {:<10} {:<10} (unidade indisponível / não montada)",
                    d.label, d.algorithm, "-"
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
            let _ = writeln!(out, " TOP PASTAS COM MAIOR ECONOMIA DE ESPAÇO:");
            for (idx, f) in top.iter().enumerate() {
                let _ = writeln!(
                    out,
                    "  {:>2}. {:<45} {:>12} ({:.2}x, {} arqs, {})",
                    idx + 1,
                    f.path.display(),
                    format_bytes(f.saved_bytes),
                    f.compression_ratio,
                    f.files_compressed,
                    format_duration(f.duration_secs),
                );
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
            serde_json::to_string_pretty(self).context("Falha ao serializar relatório em JSON")?
        } else {
            self.format_plain_text()
        };

        fs::write(path, content)
            .with_context(|| format!("Falha ao salvar relatório em {}", path.display()))
    }
}

pub fn format_bytes(bytes: u64) -> String {
    format_size(bytes, BINARY)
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
