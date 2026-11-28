use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::fs::MetadataExt;

use anyhow::Result;
use tokio_util::sync::CancellationToken;

#[cfg(windows)]
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

use crate::config::{
    Algorithm, AppConfig, DriveConfig, drive_letter_from_path, normalize_path_key, path_is_within,
};
use crate::disk_info::{DiskSpaceSnapshot, drive_root, query_disk_space};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactMode {
    StandardExe(Algorithm),
    CompactOs,
    UncompressExe,
}

#[derive(Debug, Clone)]
pub struct FolderTask {
    pub drive_label: String,
    pub path: PathBuf,
    pub name: String,
    pub mode: CompactMode,
    pub force: bool,
    /// `false` compacta só os arquivos soltos de `path` (sem `/S`): usado quando a pasta é
    /// expandida em volta de uma regra `[[folders]]` aninhada.
    pub recursive: bool,
}

impl FolderTask {
    /// Arguments passed to `compact.exe` when `current_dir` is set to `self.path`.
    pub fn compact_args(&self) -> Vec<String> {
        match self.mode {
            CompactMode::StandardExe(alg) => {
                let mut args = vec!["/C".to_owned()];
                if self.recursive {
                    args.push("/S".to_owned());
                }
                args.extend([
                    "/A".to_owned(),
                    "/I".to_owned(),
                    format!("/EXE:{}", alg.as_compact_arg()),
                ]);
                if self.force {
                    args.push("/F".to_owned());
                }
                args
            }
            CompactMode::CompactOs => vec!["/CompactOS:always".to_owned()],
            CompactMode::UncompressExe => {
                let mut args = vec!["/U".to_owned()];
                if self.recursive {
                    args.push("/S".to_owned());
                }
                args.extend(["/A".to_owned(), "/I".to_owned(), "/EXE".to_owned()]);
                args
            }
        }
    }

    pub fn display_command(&self) -> String {
        let args = self.compact_args().join(" ");
        match self.mode {
            CompactMode::StandardExe(_) | CompactMode::UncompressExe => {
                format!("(cd \"{}\") compact {args}", self.path.display())
            }
            CompactMode::CompactOs => format!("compact {args}"),
        }
    }
}

/// High-level operation planned for a drive (eliminates stringly-typed mode labels).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunMode {
    Compress(Algorithm),
    Uncompress,
}

impl fmt::Display for RunMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Compress(alg) => write!(f, "{alg}"),
            Self::Uncompress => f.write_str("UNCOMPACT"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct DrivePlan {
    pub label: String,
    pub root_path: PathBuf,
    pub mode: RunMode,
    pub available: bool,
    pub initial_space: Option<DiskSpaceSnapshot>,
    pub tasks: Vec<FolderTask>,
    pub skipped_excluded: Vec<String>,
    pub skipped_reparse: Vec<String>,
    pub skipped_inaccessible: Vec<(String, String)>,
    /// Problemas de configuração encontrados ao montar o plano (ex.: regra `[[folders]]` para
    /// pasta inexistente ou excluída), mostrados no dry-run, no modo texto e no log do disco.
    pub warnings: Vec<String>,
}

/// Parsed exclusion rules for a single drive/root.
pub(crate) struct ExcludeMatcher {
    /// Single-segment names (e.g. `"$recycle.bin"`, `"windows"`) matched at root level or anywhere if global.
    global_names: HashSet<String>,
    /// Normalized relative paths from drive root (e.g. `"windows"`, `"program files\\windows defender"`).
    rel_paths: HashSet<String>,
}

impl ExcludeMatcher {
    pub(crate) fn new(
        global_excludes: &[String],
        drive_excludes: &[String],
        root_path: &Path,
    ) -> Self {
        let root_prefix = normalize_sep(&root_path.to_string_lossy());
        let mut global_names = HashSet::new();
        let mut rel_paths = HashSet::new();

        for item in global_excludes {
            let norm = normalize_exclude_entry(item, &root_prefix);
            if norm.is_empty() {
                continue;
            }
            if !norm.contains('\\') {
                global_names.insert(norm.clone());
            }
            rel_paths.insert(norm);
        }

        for item in drive_excludes {
            let norm = normalize_exclude_entry(item, &root_prefix);
            if !norm.is_empty() {
                rel_paths.insert(norm);
            }
        }

        Self {
            global_names,
            rel_paths,
        }
    }

    /// Returns `true` if `rel_path` (normalized lowercase relative to drive root) is excluded directly.
    pub(crate) fn is_excluded(&self, rel_path: &str, name_lower: &str) -> bool {
        self.global_names.contains(name_lower) || self.rel_paths.contains(rel_path)
    }

    /// Returns `true` if any exclusion targets a strict descendant inside `rel_path`.
    pub(crate) fn has_excluded_descendant(&self, rel_path: &str) -> bool {
        let prefix = format!("{rel_path}\\");
        self.rel_paths.iter().any(|p| p.starts_with(&prefix))
    }
}

fn normalize_sep(raw: &str) -> String {
    normalize_path_key(raw)
}

pub(crate) fn normalize_exclude_entry(raw: &str, root_prefix: &str) -> String {
    let mut norm = normalize_sep(raw);
    if !root_prefix.is_empty() {
        let with_slash = format!("{root_prefix}\\");
        if let Some(stripped) = norm.strip_prefix(&with_slash) {
            norm = stripped.to_owned();
        }
    }
    norm.trim_start_matches('\\').to_owned()
}

/// Discovers directories for a configured Windows drive, expanding any parent directory
/// that contains nested exclusions (e.g. `Program Files\Windows Defender`) so only
/// non-excluded subfolders are scheduled, and appending custom `[[folders]]`.
pub fn discover_drive_plan(
    drive_cfg: &DriveConfig,
    app_cfg: &AppConfig,
    force: bool,
) -> Result<DrivePlan> {
    let letter = drive_cfg.normalized_letter()?;
    let root = drive_root(letter);
    let label = format!("{letter}:");

    let root_key = normalize_path_key(&root.to_string_lossy());
    let rules: Vec<RelRule> = app_cfg
        .folders
        .iter()
        .filter(|rule| drive_letter_from_path(&rule.path) == Some(letter))
        .map(|rule| RelRule {
            rel: normalize_exclude_entry(&rule.path.to_string_lossy(), &root_key),
            shown: rule.path.display().to_string(),
            algorithm: rule.algorithm,
            matched: false,
        })
        .collect();

    Ok(discover_directory_plan(
        label,
        root,
        PlanRules {
            algorithm: drive_cfg.algorithm,
            excludes: &drive_cfg.excludes,
            folder_rules: rules,
        },
        app_cfg,
        force,
        letter == 'C',
    ))
}

/// Regras de um disco (ou pasta-alvo) para a varredura: algoritmo base, exclusões e `[[folders]]`.
struct PlanRules<'a> {
    algorithm: Algorithm,
    excludes: &'a [String],
    folder_rules: Vec<RelRule>,
}

/// Regra `[[folders]]` do disco, com o caminho relativo à raiz (`""` = a própria raiz).
struct RelRule {
    rel: String,
    shown: String,
    algorithm: Algorithm,
    matched: bool,
}

/// Builds per-drive plans to uncompress (`compact /U /S /A /I /EXE`) every existing folder
/// listed in each drive's `excludes` in `compact-runner.toml` (skips junctions/reparse points).
pub fn discover_excluded_uncompress_plans(
    app_cfg: &AppConfig,
    filter_letters: Option<&[char]>,
) -> Vec<DrivePlan> {
    let mut plans = Vec::new();

    for drive_cfg in &app_cfg.drives {
        let Ok(letter) = drive_cfg.normalized_letter() else {
            continue;
        };
        if let Some(allowed) = filter_letters
            && !allowed.contains(&letter)
        {
            continue;
        }
        let root = drive_root(letter);
        if !root.is_dir() {
            continue;
        }
        let label = format!("{letter}:");
        let mut tasks = Vec::new();
        let mut skipped_reparse = Vec::new();
        let mut seen = HashSet::new();

        for entry in &drive_cfg.excludes {
            let trimmed = entry.trim().trim_end_matches(['\\', '/']);
            if trimmed.is_empty() {
                continue;
            }
            let full_path = if drive_letter_from_path(Path::new(trimmed)).is_some() {
                PathBuf::from(trimmed)
            } else {
                root.join(trimmed)
            };
            let norm = normalize_sep(&full_path.to_string_lossy());
            if !seen.insert(norm) {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&full_path) else {
                continue;
            };
            if app_cfg.skip_reparse_points && is_reparse_point(&meta) {
                skipped_reparse.push(trimmed.to_owned());
                continue;
            }
            if !meta.is_dir() {
                continue;
            }

            tasks.push(FolderTask {
                drive_label: label.clone(),
                path: full_path,
                name: trimmed.to_owned(),
                mode: CompactMode::UncompressExe,
                force: false,
                recursive: true,
            });
        }

        if tasks.is_empty() {
            continue;
        }

        let initial_space = query_disk_space(&root);
        plans.push(DrivePlan {
            label,
            root_path: root,
            mode: RunMode::Uncompress,
            available: true,
            initial_space,
            tasks,
            skipped_excluded: Vec::new(),
            skipped_reparse,
            skipped_inaccessible: Vec::new(),
            warnings: Vec::new(),
        });
    }

    plans
}

/// Builds a single-folder plan that runs `compact /C /S /A /I /EXE:<alg>` directly on `folder`
/// (used by option 2 of the interactive startup menu).
pub fn discover_single_folder_plan(folder: &Path, algorithm: Algorithm, force: bool) -> DrivePlan {
    let available = folder.is_dir();
    let drive_label = drive_letter_from_path(folder)
        .map_or_else(|| "Pasta".to_owned(), |letter| format!("{letter}:"));
    let name = folder
        .file_name()
        .and_then(|n| n.to_str())
        .map_or_else(|| folder.display().to_string(), ToOwned::to_owned);

    let initial_space = available.then(|| query_disk_space(folder)).flatten();
    let tasks = if available {
        vec![FolderTask {
            drive_label: drive_label.clone(),
            path: folder.to_path_buf(),
            name,
            mode: CompactMode::StandardExe(algorithm),
            force,
            recursive: true,
        }]
    } else {
        Vec::new()
    };

    DrivePlan {
        label: drive_label,
        root_path: folder.to_path_buf(),
        mode: RunMode::Compress(algorithm),
        available,
        initial_space,
        tasks,
        skipped_excluded: Vec::new(),
        skipped_reparse: Vec::new(),
        skipped_inaccessible: Vec::new(),
        warnings: Vec::new(),
    }
}

/// Discovers first-level subdirectories under an arbitrary target directory (for `--target-dir`).
pub fn discover_target_dir_plan(
    target_dir: &Path,
    algorithm: Algorithm,
    app_cfg: &AppConfig,
    force: bool,
) -> DrivePlan {
    let label = target_dir
        .file_name()
        .and_then(|n| n.to_str())
        .map_or_else(|| target_dir.display().to_string(), ToOwned::to_owned);

    discover_directory_plan(
        label,
        target_dir.to_path_buf(),
        PlanRules {
            algorithm,
            excludes: &[],
            folder_rules: Vec::new(),
        },
        app_cfg,
        force,
        false,
    )
}

struct WalkCtx<'a> {
    label: &'a str,
    app_cfg: &'a AppConfig,
    matcher: &'a ExcludeMatcher,
    rules: Vec<RelRule>,
    force: bool,
    is_system_drive_c: bool,
    tasks: Vec<FolderTask>,
    skipped_excluded: Vec<String>,
    skipped_reparse: Vec<String>,
    skipped_inaccessible: Vec<(String, String)>,
}

fn discover_directory_plan(
    label: String,
    root_path: PathBuf,
    rules: PlanRules<'_>,
    app_cfg: &AppConfig,
    force: bool,
    is_system_drive_c: bool,
) -> DrivePlan {
    let PlanRules {
        algorithm,
        excludes,
        folder_rules: mut rules,
    } = rules;
    if !root_path.is_dir() {
        return DrivePlan {
            label,
            root_path,
            mode: RunMode::Compress(algorithm),
            available: false,
            initial_space: None,
            tasks: Vec::new(),
            skipped_excluded: Vec::new(),
            skipped_reparse: Vec::new(),
            skipped_inaccessible: Vec::new(),
            warnings: Vec::new(),
        };
    }

    let initial_space = query_disk_space(&root_path);
    let matcher = ExcludeMatcher::new(&app_cfg.global_excludes, excludes, &root_path);

    // Uma regra para a própria raiz troca o algoritmo base do disco.
    let mut base_algorithm = algorithm;
    for rule in rules.iter_mut().filter(|r| r.rel.is_empty()) {
        base_algorithm = rule.algorithm;
        rule.matched = true;
    }

    let mut ctx = WalkCtx {
        label: &label,
        app_cfg,
        matcher: &matcher,
        rules,
        force,
        is_system_drive_c,
        tasks: Vec::new(),
        skipped_excluded: Vec::new(),
        skipped_reparse: Vec::new(),
        skipped_inaccessible: Vec::new(),
    };

    collect_level(&root_path, "", base_algorithm, &mut ctx);

    let WalkCtx {
        rules,
        mut tasks,
        mut skipped_excluded,
        mut skipped_reparse,
        skipped_inaccessible,
        ..
    } = ctx;

    let warnings = rules
        .iter()
        .filter(|rule| !rule.matched)
        .map(|rule| unmatched_rule_warning(rule, &root_path))
        .collect();

    tasks.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
    });
    skipped_excluded.sort();
    skipped_reparse.sort();

    DrivePlan {
        label,
        root_path,
        mode: RunMode::Compress(algorithm),
        available: true,
        initial_space,
        tasks,
        skipped_excluded,
        skipped_reparse,
        skipped_inaccessible,
        warnings,
    }
}

fn unmatched_rule_warning(rule: &RelRule, root_path: &Path) -> String {
    if root_path.join(&rule.rel).is_dir() {
        format!(
            "Regra [[folders]] ignorada: {} fica em pasta excluída, junction ou pasta inacessível.",
            rule.shown
        )
    } else {
        format!(
            "Regra [[folders]] ignorada: {} não existe (ou não é uma pasta).",
            rule.shown
        )
    }
}

fn collect_level(dir: &Path, rel_prefix: &str, algorithm: Algorithm, ctx: &mut WalkCtx<'_>) {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(err) => {
            ctx.skipped_inaccessible
                .push((dir.display().to_string(), err.to_string()));
            return;
        }
    };

    for entry_res in entries {
        let entry = match entry_res {
            Ok(e) => e,
            Err(err) => {
                ctx.skipped_inaccessible
                    .push(("<entry>".to_owned(), err.to_string()));
                continue;
            }
        };

        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel_display = if rel_prefix.is_empty() {
            name.clone()
        } else {
            format!("{rel_prefix}\\{name}")
        };

        // Use symlink_metadata so we inspect the directory entry itself without following junctions.
        let metadata = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(err) => {
                ctx.skipped_inaccessible
                    .push((rel_display, err.to_string()));
                continue;
            }
        };

        if ctx.app_cfg.skip_reparse_points && is_reparse_point(&metadata) {
            ctx.skipped_reparse.push(rel_display);
            continue;
        }

        if !metadata.is_dir() {
            continue;
        }

        let name_lower = name.to_ascii_lowercase();
        let rel_lower = rel_display.to_ascii_lowercase();

        if ctx.matcher.is_excluded(&rel_lower, &name_lower) {
            ctx.skipped_excluded.push(rel_display);
            continue;
        }

        // A `[[folders]]` rule for this exact folder overrides the inherited algorithm.
        let mut entry_algorithm = algorithm;
        for rule in ctx.rules.iter_mut().filter(|r| r.rel == rel_lower) {
            entry_algorithm = rule.algorithm;
            rule.matched = true;
        }

        // If a nested subfolder inside this directory is excluded (e.g. `Program Files\Windows Defender`),
        // expand this directory instead of compacting it monolithically.
        if ctx.matcher.has_excluded_descendant(&rel_lower) {
            collect_level(&path, &rel_display, entry_algorithm, ctx);
            continue;
        }

        // A `[[folders]]` rule deeper inside also splits this folder: its own files go in a
        // non-recursive task and each subfolder is planned on its own, so a parent `/S` run
        // neither overwrites the inner rule's algorithm (`/F`) nor makes it a no-op (no `/F`).
        if ctx
            .rules
            .iter()
            .any(|r| r.rel != rel_lower && path_is_within(&r.rel, &rel_lower))
        {
            ctx.tasks.push(FolderTask {
                drive_label: ctx.label.to_owned(),
                path: path.clone(),
                name: format!("{rel_display} (arquivos da pasta)"),
                mode: CompactMode::StandardExe(entry_algorithm),
                force: ctx.force,
                recursive: false,
            });
            collect_level(&path, &rel_display, entry_algorithm, ctx);
            continue;
        }

        let mode = if ctx.is_system_drive_c
            && ctx.app_cfg.use_compact_os_for_windows
            && rel_lower == "windows"
        {
            CompactMode::CompactOs
        } else {
            CompactMode::StandardExe(entry_algorithm)
        };

        ctx.tasks.push(FolderTask {
            drive_label: ctx.label.to_owned(),
            path,
            name: rel_display,
            mode,
            force: ctx.force,
            recursive: true,
        });
    }
}

/// Iteratively counts `root` plus all non-reparse subdirectories below it (matching `compact /S`).
///
/// Runs without recursion (stack-safe on deep trees), checks `cancel` frequently, and invokes
/// `on_progress` periodically so the UI can show live totals while scanning huge trees.
pub fn count_subdirectories_incremental(
    root: &Path,
    cancel: &CancellationToken,
    mut on_progress: impl FnMut(u64),
) -> u64 {
    if !root.is_dir() {
        return 0;
    }

    let mut stack = vec![root.to_path_buf()];
    let mut count: u64 = 1; // `compact /S` counts the root folder itself as directory #1
    let mut last_emit = Instant::now();
    let emit_every = Duration::from_millis(100);
    let mut checks: u32 = 0;

    while let Some(dir) = stack.pop() {
        checks = checks.wrapping_add(1);
        if checks.is_multiple_of(32) && cancel.is_cancelled() {
            return count;
        }

        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };

        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if is_reparse_point(&meta) || !meta.is_dir() {
                continue;
            }
            count = count.saturating_add(1);
            stack.push(path);
        }

        if last_emit.elapsed() >= emit_every {
            last_emit = Instant::now();
            on_progress(count);
        }
    }

    count
}

#[cfg(windows)]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    (metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
}

#[cfg(not(windows))]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excludes_match_case_insensitively_and_nested_descendants() {
        let matcher = ExcludeMatcher::new(
            &["$Recycle.Bin".to_owned()],
            &[
                "SteamGames".to_owned(),
                r"Program Files\Windows Defender".to_owned(),
            ],
            Path::new(r"C:\"),
        );
        assert!(matcher.is_excluded("$recycle.bin", "$recycle.bin"));
        assert!(matcher.is_excluded("steamgames", "steamgames"));
        assert!(!matcher.is_excluded("program files", "program files"));
        assert!(matcher.has_excluded_descendant("program files"));
        assert!(matcher.is_excluded(r"program files\windows defender", "windows defender"));
    }

    #[test]
    fn nested_exclusion_expands_parent_folder_around_excluded_children() {
        let base = std::env::temp_dir().join(format!("compact_nested_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("Windows")).unwrap();
        fs::create_dir_all(base.join("Program Files").join("Windows Defender")).unwrap();
        fs::create_dir_all(base.join("Program Files").join("7-Zip")).unwrap();
        fs::create_dir_all(
            base.join("Program Files")
                .join("Common Files")
                .join("System"),
        )
        .unwrap();
        fs::create_dir_all(
            base.join("Program Files")
                .join("Common Files")
                .join("Adobe"),
        )
        .unwrap();
        fs::create_dir_all(base.join("Games")).unwrap();

        let plan = plan_for(
            &base,
            &[
                "Windows",
                r"Program Files\Windows Defender",
                r"Program Files\Common Files\System",
            ],
            Vec::new(),
        );
        let _ = fs::remove_dir_all(&base);

        let names: Vec<&str> = plan.tasks.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "Games",
                r"Program Files\7-Zip",
                r"Program Files\Common Files\Adobe",
            ]
        );
        assert!(plan.skipped_excluded.contains(&"Windows".to_owned()));
        assert!(
            plan.skipped_excluded
                .contains(&r"Program Files\Windows Defender".to_owned())
        );
        assert!(
            plan.skipped_excluded
                .contains(&r"Program Files\Common Files\System".to_owned())
        );
    }

    fn rel_rule(rel: &str, algorithm: Algorithm) -> RelRule {
        RelRule {
            rel: rel.to_ascii_lowercase(),
            shown: rel.to_owned(),
            algorithm,
            matched: false,
        }
    }

    fn plan_for(base: &Path, excludes: &[&str], rules: Vec<RelRule>) -> DrivePlan {
        let excludes: Vec<String> = excludes.iter().map(|e| (*e).to_owned()).collect();
        discover_directory_plan(
            "TEST:".to_owned(),
            base.to_path_buf(),
            PlanRules {
                algorithm: Algorithm::Xpress4k,
                excludes: &excludes,
                folder_rules: rules,
            },
            &AppConfig::default(),
            false,
            false,
        )
    }

    fn summarize(plan: &DrivePlan) -> Vec<(String, CompactMode, bool)> {
        plan.tasks
            .iter()
            .map(|t| (t.name.clone(), t.mode, t.recursive))
            .collect()
    }

    #[test]
    fn folder_rules_set_algorithm_and_nested_rule_splits_its_parent() {
        let base = std::env::temp_dir().join(format!("compact_rules_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        for dir in [
            r"Users\Demo",
            r"Programs\Editor",
            r"SteamGames\Jogo\Shaders",
            r"SteamGames\Jogo\Data",
            r"SteamGames\Outro",
        ] {
            fs::create_dir_all(base.join(dir)).unwrap();
        }

        let plan = plan_for(
            &base,
            &[],
            vec![
                rel_rule("Programs", Algorithm::Lzx),
                rel_rule("SteamGames", Algorithm::Lzx),
                rel_rule(r"SteamGames\Jogo\Shaders", Algorithm::Xpress8k),
            ],
        );
        let _ = fs::remove_dir_all(&base);

        let lzx = CompactMode::StandardExe(Algorithm::Lzx);
        assert_eq!(
            summarize(&plan),
            vec![
                ("Programs".to_owned(), lzx, true),
                ("SteamGames (arquivos da pasta)".to_owned(), lzx, false),
                (
                    r"SteamGames\Jogo (arquivos da pasta)".to_owned(),
                    lzx,
                    false
                ),
                (r"SteamGames\Jogo\Data".to_owned(), lzx, true),
                (
                    r"SteamGames\Jogo\Shaders".to_owned(),
                    CompactMode::StandardExe(Algorithm::Xpress8k),
                    true
                ),
                (r"SteamGames\Outro".to_owned(), lzx, true),
                (
                    "Users".to_owned(),
                    CompactMode::StandardExe(Algorithm::Xpress4k),
                    true
                ),
            ]
        );
        assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
    }

    #[test]
    fn unmatched_folder_rules_become_warnings_and_exclusion_wins() {
        let base = std::env::temp_dir().join(format!("compact_warn_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join(r"Windows\Temp")).unwrap();
        fs::create_dir_all(base.join("Games")).unwrap();

        let plan = plan_for(
            &base,
            &["Windows"],
            vec![
                rel_rule("NaoExiste", Algorithm::Lzx),
                rel_rule(r"Windows\Temp", Algorithm::Lzx),
            ],
        );
        let _ = fs::remove_dir_all(&base);

        let names: Vec<&str> = plan.tasks.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["Games"]);
        assert_eq!(plan.warnings.len(), 2, "{:?}", plan.warnings);
        assert!(plan.warnings[0].contains("NaoExiste") && plan.warnings[0].contains("não existe"));
        assert!(
            plan.warnings[1].contains(r"Windows\Temp") && plan.warnings[1].contains("excluída")
        );
    }

    #[test]
    fn non_recursive_task_omits_slash_s() {
        let task = FolderTask {
            drive_label: "C:".to_owned(),
            path: PathBuf::from(r"C:\SteamGames"),
            name: "SteamGames (arquivos da pasta)".to_owned(),
            mode: CompactMode::StandardExe(Algorithm::Lzx),
            force: true,
            recursive: false,
        };
        assert_eq!(
            task.compact_args(),
            vec!["/C", "/A", "/I", "/EXE:LZX", "/F"]
        );
    }

    #[test]
    fn standard_task_builds_exact_compact_args() {
        let task = FolderTask {
            drive_label: "C:".to_owned(),
            path: PathBuf::from(r"C:\Users"),
            name: "Users".to_owned(),
            mode: CompactMode::StandardExe(Algorithm::Xpress4k),
            force: false,
            recursive: true,
        };
        assert_eq!(
            task.compact_args(),
            vec!["/C", "/S", "/A", "/I", "/EXE:XPRESS4K"]
        );
    }

    #[test]
    fn force_flag_appends_slash_f() {
        let task = FolderTask {
            drive_label: "D:".to_owned(),
            path: PathBuf::from(r"D:\Backups"),
            name: "Backups".to_owned(),
            mode: CompactMode::StandardExe(Algorithm::Lzx),
            force: true,
            recursive: true,
        };
        assert_eq!(
            task.compact_args(),
            vec!["/C", "/S", "/A", "/I", "/EXE:LZX", "/F"]
        );
    }

    #[test]
    fn single_folder_plan_targets_pasted_directory_directly() {
        let tmp = std::env::temp_dir();
        let plan = discover_single_folder_plan(&tmp, Algorithm::Lzx, false);
        assert!(plan.available);
        assert_eq!(plan.tasks.len(), 1);
        assert_eq!(plan.tasks[0].path, tmp);
        assert_eq!(plan.tasks[0].mode, CompactMode::StandardExe(Algorithm::Lzx));
    }

    #[test]
    fn count_subdirectories_counts_root_and_nested_children() {
        let base = std::env::temp_dir().join(format!("compact_count_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("a").join("b")).unwrap();
        fs::create_dir_all(base.join("c")).unwrap();
        fs::write(base.join("file.txt"), b"hello").unwrap();

        let cancel = CancellationToken::new();
        let total = count_subdirectories_incremental(&base, &cancel, |_| {});
        let _ = fs::remove_dir_all(&base);

        // base + a + a/b + c = 4 directories (file.txt ignored)
        assert_eq!(total, 4);
    }
}
