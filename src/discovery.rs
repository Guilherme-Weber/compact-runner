#[cfg(any(test, fuzzing))]
use std::collections::HashMap;
use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::fs::MetadataExt;

use anyhow::{Result, bail};
use tokio_util::sync::CancellationToken;

#[cfg(windows)]
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

use crate::config::{
    Algorithm, AppConfig, DriveConfig, FolderRule, drive_letter_from_path, drive_root,
    normalize_path_key, path_is_within,
};
use crate::i18n::{tr, trf};
use crate::platform::{DiskSpaceSnapshot, query_disk_space};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactMode {
    StandardExe(Algorithm),
    CompactOs,
    UncompressExe,
}

impl fmt::Display for CompactMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StandardExe(alg) => write!(f, "{alg}"),
            Self::CompactOs => f.write_str("CompactOS"),
            Self::UncompressExe => f.write_str("UNCOMPACT"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct FolderTask {
    pub drive_label: String,
    pub path: PathBuf,
    pub name: String,
    pub mode: CompactMode,
    pub force: bool,
    /// `false` compresses only the files directly in `path` (no `/S`): used when the folder is
    /// expanded around a nested `[[folders]]` rule.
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

    /// Arguments for a file-list call (file cache): the paths follow, so no `/S` and no
    /// `current_dir`. Only for `StandardExe` tasks; empty otherwise.
    pub fn compact_file_args(&self) -> Vec<String> {
        match self.mode {
            CompactMode::StandardExe(alg) => vec![
                "/C".to_owned(),
                "/A".to_owned(),
                "/I".to_owned(),
                format!("/EXE:{}", alg.as_compact_arg()),
            ],
            CompactMode::CompactOs | CompactMode::UncompressExe => Vec::new(),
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
    /// Configuration problems found while building the plan (e.g. a `[[folders]]` rule for a
    /// missing or excluded folder), shown in the dry run, in text mode and in the drive log.
    pub warnings: Vec<String>,
}

/// Unified request for building execution plans across CLI and startup menu flows.
#[derive(Debug, Clone, Copy)]
pub enum PlanRequest<'a> {
    All {
        filter_drives: Option<&'a [char]>,
        force: bool,
    },
    SingleFolder {
        path: &'a Path,
        algorithm: Algorithm,
        force: bool,
    },
    TargetDir {
        path: &'a Path,
        algorithm: Algorithm,
        force: bool,
    },
    UncompactExcluded {
        filter_drives: Option<&'a [char]>,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct DirEntryInfo {
    path: PathBuf,
    name: String,
}

pub(crate) trait FsView {
    fn is_dir(&self, path: &Path) -> bool;
    /// Returns `Ok((is_dir, is_reparse))` or `Err(reason)` if metadata cannot be read.
    fn stat_entry(&self, path: &Path) -> std::result::Result<(bool, bool), String>;
    fn read_dir(&self, dir: &Path) -> std::result::Result<Vec<DirEntryInfo>, String>;
    fn disk_space(&self, path: &Path) -> Option<DiskSpaceSnapshot>;
}

struct RealFs;

impl FsView for RealFs {
    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }

    fn stat_entry(&self, path: &Path) -> std::result::Result<(bool, bool), String> {
        let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
        Ok((meta.is_dir(), is_reparse_point(&meta)))
    }

    fn read_dir(&self, dir: &Path) -> std::result::Result<Vec<DirEntryInfo>, String> {
        let entries = fs::read_dir(dir).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for entry_res in entries {
            let entry = entry_res.map_err(|e| e.to_string())?;
            out.push(DirEntryInfo {
                path: entry.path(),
                name: entry.file_name().to_string_lossy().into_owned(),
            });
        }
        Ok(out)
    }

    fn disk_space(&self, path: &Path) -> Option<DiskSpaceSnapshot> {
        query_disk_space(path)
    }
}

#[cfg(any(test, fuzzing))]
#[derive(Debug, Clone)]
enum MemNode {
    Dir {
        reparse: bool,
        read_err: Option<String>,
    },
    #[cfg(test)]
    File { reparse: bool },
    #[cfg(test)]
    StatErr(String),
}

/// In-memory filesystem adapter used by unit tests and fuzzing (`cfg(any(test, fuzzing))`).
#[cfg(any(test, fuzzing))]
#[derive(Debug, Default)]
pub(crate) struct MemFs {
    nodes: HashMap<String, MemNode>,
    children: HashMap<String, Vec<DirEntryInfo>>,
    spaces: HashMap<String, DiskSpaceSnapshot>,
}

#[cfg(any(test, fuzzing))]
impl MemFs {
    pub(crate) fn add_dir(&mut self, path: &Path) {
        self.insert_dir(path, false);
    }

    #[cfg(test)]
    pub(crate) fn add_reparse_dir(&mut self, path: &Path) {
        self.insert_dir(path, true);
    }

    #[cfg(test)]
    pub(crate) fn add_file(&mut self, path: &Path) {
        let key = normalize_path_key(&path.to_string_lossy());
        if key.is_empty() {
            return;
        }
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            self.insert_dir(parent, false);
            self.register_child(parent, path);
        }
        self.nodes.insert(key, MemNode::File { reparse: false });
    }

    #[cfg(test)]
    pub(crate) fn set_read_dir_error(&mut self, path: &Path, err: &str) {
        self.insert_dir(path, false);
        let key = normalize_path_key(&path.to_string_lossy());
        if let Some(MemNode::Dir { read_err, .. }) = self.nodes.get_mut(&key) {
            *read_err = Some(err.to_owned());
        }
    }

    #[cfg(test)]
    pub(crate) fn set_stat_error(&mut self, path: &Path, err: &str) {
        let key = normalize_path_key(&path.to_string_lossy());
        if key.is_empty() {
            return;
        }
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            self.insert_dir(parent, false);
            self.register_child(parent, path);
        }
        self.nodes.insert(key, MemNode::StatErr(err.to_owned()));
    }

    #[cfg(test)]
    pub(crate) fn set_disk_space(&mut self, path: &Path, snap: DiskSpaceSnapshot) {
        let key = normalize_path_key(&path.to_string_lossy());
        self.spaces.insert(key, snap);
    }

    fn insert_dir(&mut self, path: &Path, reparse: bool) {
        let key = normalize_path_key(&path.to_string_lossy());
        if key.is_empty() {
            return;
        }
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
            && normalize_path_key(&parent.to_string_lossy()) != key
        {
            self.insert_dir(parent, false);
            self.register_child(parent, path);
        }
        self.nodes
            .entry(key)
            .and_modify(|node| {
                if reparse && let MemNode::Dir { reparse: r, .. } = node {
                    *r = true;
                }
            })
            .or_insert(MemNode::Dir {
                reparse,
                read_err: None,
            });
    }

    fn register_child(&mut self, parent: &Path, child: &Path) {
        let parent_key = normalize_path_key(&parent.to_string_lossy());
        let Some(name) = child.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            return;
        };
        if name.is_empty() {
            return;
        }
        let child_key = normalize_path_key(&child.to_string_lossy());
        let list = self.children.entry(parent_key).or_default();
        if !list
            .iter()
            .any(|e| normalize_path_key(&e.path.to_string_lossy()) == child_key)
        {
            list.push(DirEntryInfo {
                path: child.to_path_buf(),
                name,
            });
        }
    }
}

#[cfg(any(test, fuzzing))]
impl FsView for MemFs {
    fn is_dir(&self, path: &Path) -> bool {
        let key = normalize_path_key(&path.to_string_lossy());
        matches!(self.nodes.get(&key), Some(MemNode::Dir { .. }))
    }

    fn stat_entry(&self, path: &Path) -> std::result::Result<(bool, bool), String> {
        let key = normalize_path_key(&path.to_string_lossy());
        match self.nodes.get(&key) {
            Some(MemNode::Dir { reparse, .. }) => Ok((true, *reparse)),
            #[cfg(test)]
            Some(MemNode::File { reparse }) => Ok((false, *reparse)),
            #[cfg(test)]
            Some(MemNode::StatErr(err)) => Err(err.clone()),
            None => Err(tr("path not found").to_owned()),
        }
    }

    fn read_dir(&self, dir: &Path) -> std::result::Result<Vec<DirEntryInfo>, String> {
        let key = normalize_path_key(&dir.to_string_lossy());
        match self.nodes.get(&key) {
            Some(MemNode::Dir {
                read_err: Some(err),
                ..
            }) => Err(err.clone()),
            Some(MemNode::Dir { read_err: None, .. }) => {
                Ok(self.children.get(&key).cloned().unwrap_or_default())
            }
            #[cfg(test)]
            Some(MemNode::File { .. }) => Err(tr("not a directory").to_owned()),
            #[cfg(test)]
            Some(MemNode::StatErr(err)) => Err(err.clone()),
            None => Err(tr("directory not found").to_owned()),
        }
    }

    fn disk_space(&self, path: &Path) -> Option<DiskSpaceSnapshot> {
        let key = normalize_path_key(&path.to_string_lossy());
        self.spaces.get(&key).copied()
    }
}

/// Parsed exclusion rules for a single drive/root.
struct ExcludeMatcher {
    /// Single-segment names (e.g. `"$recycle.bin"`, `"windows"`) matched at root level or anywhere if global.
    global_names: HashSet<String>,
    /// Normalized relative paths from drive root (e.g. `"windows"`, `"program files\\windows defender"`).
    rel_paths: HashSet<String>,
}

impl ExcludeMatcher {
    fn new(
        global_excludes: &[String],
        drive_excludes: &[String],
        root_path: &Path,
        drive_letter: Option<char>,
    ) -> Self {
        let root_prefix = normalize_path_key(&root_path.to_string_lossy());
        let mut global_names = HashSet::new();
        let mut rel_paths = HashSet::new();

        for item in global_excludes {
            if let Some(norm) = normalize_drive_exclude(item, &root_prefix, drive_letter) {
                if !norm.contains('\\') {
                    global_names.insert(norm.clone());
                }
                rel_paths.insert(norm);
            }
        }

        for item in drive_excludes {
            if let Some(norm) = normalize_drive_exclude(item, &root_prefix, drive_letter) {
                rel_paths.insert(norm);
            }
        }

        Self {
            global_names,
            rel_paths,
        }
    }

    /// Returns `true` if `rel_path` (normalized lowercase relative to drive root) is excluded directly.
    fn is_excluded(&self, rel_path: &str, name_lower: &str) -> bool {
        self.global_names.contains(name_lower) || self.rel_paths.contains(rel_path)
    }

    /// Returns `true` if any ancestor or exact path of `rel_path` is excluded (for standalone roots).
    fn is_path_or_ancestor_excluded(&self, rel_path: &str) -> bool {
        if self.rel_paths.contains(rel_path) {
            return true;
        }
        rel_path
            .split('\\')
            .any(|segment| self.global_names.contains(segment))
    }

    /// Returns `true` if any exclusion targets a strict descendant inside `rel_path`.
    fn has_excluded_descendant(&self, rel_path: &str) -> bool {
        let prefix = format!("{rel_path}\\");
        self.rel_paths.iter().any(|p| p.starts_with(&prefix))
    }
}

/// Normalizes an exclusion or rule path relative to `root_prefix`.
///
/// Cross-drive entries (e.g. `D:\Foo` listed under `C:`) return `None` so neither discovery
/// nor `--uncompact-excluded` ever escapes the target drive's root.
fn normalize_drive_exclude(
    raw: &str,
    root_prefix: &str,
    drive_letter: Option<char>,
) -> Option<String> {
    let mut norm = normalize_path_key(raw);
    if norm.is_empty() {
        return None;
    }
    if let Some(entry_drive) = drive_letter_from_path(Path::new(&norm))
        && drive_letter.is_some_and(|expected| expected != entry_drive)
    {
        return None;
    }
    if !root_prefix.is_empty() {
        if norm == root_prefix {
            return None;
        }
        let with_slash = format!("{root_prefix}\\");
        if let Some(stripped) = norm.strip_prefix(&with_slash) {
            norm = stripped.to_owned();
        }
    }
    let rel = norm.trim_start_matches('\\');
    (!rel.is_empty()).then(|| rel.to_owned())
}

/// Builds execution plans for any CLI or interactive menu request using the real OS filesystem.
pub fn plan_run(request: PlanRequest<'_>, cfg: &AppConfig) -> Result<Vec<DrivePlan>> {
    plan_run_with_fs(request, cfg, &RealFs)
}

pub(crate) fn plan_run_with_fs(
    request: PlanRequest<'_>,
    cfg: &AppConfig,
    fs: &impl FsView,
) -> Result<Vec<DrivePlan>> {
    match request {
        PlanRequest::All {
            filter_drives,
            force,
        } => plan_all(cfg, filter_drives, force, fs),
        PlanRequest::SingleFolder {
            path,
            algorithm,
            force,
        } => Ok(vec![discover_single_folder_plan(
            path, algorithm, force, fs,
        )]),
        PlanRequest::TargetDir {
            path,
            algorithm,
            force,
        } => {
            if !fs.is_dir(path) {
                bail!(
                    "{}",
                    trf!(
                        "The folder given in --target-dir does not exist: {0}",
                        path.display()
                    )
                );
            }
            Ok(vec![discover_target_dir_plan(
                path, algorithm, cfg, force, fs,
            )])
        }
        PlanRequest::UncompactExcluded { filter_drives } => {
            Ok(discover_excluded_uncompress_plans(cfg, filter_drives, fs))
        }
    }
}

fn plan_all(
    cfg: &AppConfig,
    filter_drives: Option<&[char]>,
    force: bool,
    fs: &impl FsView,
) -> Result<Vec<DrivePlan>> {
    let mut plans = Vec::new();
    let mut configured_drives = HashSet::new();

    for drive_cfg in &cfg.drives {
        let letter = drive_cfg.normalized_letter()?;
        configured_drives.insert(letter);
        if let Some(allowed) = filter_drives
            && !allowed.contains(&letter)
        {
            continue;
        }
        plans.push(discover_drive_plan(drive_cfg, cfg, force, fs)?);
    }

    // `[[folders]]` rules on drives without `[[drives]]` (e.g. a config with only `[[folders]]`).
    let mut standalone_by_drive: Vec<(char, Vec<&FolderRule>)> = Vec::new();
    for rule in &cfg.folders {
        let Some(letter) = drive_letter_from_path(&rule.path) else {
            continue;
        };
        if configured_drives.contains(&letter) {
            continue;
        }
        if let Some(allowed) = filter_drives
            && !allowed.contains(&letter)
        {
            continue;
        }
        if let Some((_, group)) = standalone_by_drive.iter_mut().find(|(l, _)| *l == letter) {
            group.push(rule);
        } else {
            standalone_by_drive.push((letter, vec![rule]));
        }
    }

    for (letter, drive_rules) in standalone_by_drive {
        plans.push(plan_standalone_folders_for_drive(
            letter,
            &drive_rules,
            cfg,
            force,
            fs,
        ));
    }

    if plans.is_empty()
        && let Some(allowed) = filter_drives
    {
        bail!(
            "{}",
            trf!(
                "None of the requested drives ({0}) is configured in [[drives]] or [[folders]].",
                allowed
                    .iter()
                    .map(|c| format!("{c}:"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        );
    }

    Ok(plans)
}

fn plan_standalone_folders_for_drive(
    letter: char,
    drive_rules: &[&FolderRule],
    app_cfg: &AppConfig,
    force: bool,
    fs: &impl FsView,
) -> DrivePlan {
    let root = drive_root(letter);
    let label = format!("{letter}:");
    let root_key = normalize_path_key(&root.to_string_lossy());
    let rules: Vec<RelRule> = drive_rules
        .iter()
        .map(|rule| RelRule {
            rel: normalize_drive_exclude(&rule.path.to_string_lossy(), &root_key, Some(letter))
                .unwrap_or_default(),
            shown: rule.path.display().to_string(),
            algorithm: rule.algorithm,
            matched: false,
        })
        .collect();

    if rules.iter().any(|r| r.rel.is_empty()) {
        return discover_directory_plan(
            label,
            root,
            PlanRules {
                algorithm: app_cfg.default_single_folder_algorithm,
                excludes: &[],
                folder_rules: rules,
            },
            app_cfg,
            force,
            letter == 'C',
            fs,
        );
    }

    if !fs.is_dir(&root) {
        return DrivePlan {
            label,
            root_path: root,
            mode: RunMode::Compress(app_cfg.default_single_folder_algorithm),
            available: false,
            initial_space: None,
            tasks: Vec::new(),
            skipped_excluded: Vec::new(),
            skipped_reparse: Vec::new(),
            skipped_inaccessible: Vec::new(),
            warnings: Vec::new(),
        };
    }

    let initial_space = fs.disk_space(&root);
    let matcher = ExcludeMatcher::new(&app_cfg.global_excludes, &[], &root, Some(letter));

    let top_level_indices: Vec<usize> = (0..rules.len())
        .filter(|&i| {
            !(0..rules.len()).any(|j| {
                j != i
                    && rules[i].rel != rules[j].rel
                    && path_is_within(&rules[i].rel, &rules[j].rel)
            })
        })
        .collect();

    let mut ctx = WalkCtx {
        label: &label,
        app_cfg,
        matcher: &matcher,
        rules,
        force,
        is_system_drive_c: letter == 'C',
        tasks: Vec::new(),
        skipped_excluded: Vec::new(),
        skipped_reparse: Vec::new(),
        skipped_inaccessible: Vec::new(),
    };

    for idx in top_level_indices {
        let rel = ctx.rules[idx].rel.clone();
        let alg = ctx.rules[idx].algorithm;
        let rule_path = drive_rules[idx].path.clone();
        let rel_display =
            rel_display_from_root(&rule_path, &root_key).unwrap_or_else(|| rel.clone());

        match fs.stat_entry(&rule_path) {
            Ok((true, is_reparse)) => {
                if app_cfg.skip_reparse_points && is_reparse {
                    ctx.skipped_reparse.push(rel_display);
                    continue;
                }
            }
            Ok((false, _)) | Err(_) => continue,
        }

        if matcher.is_path_or_ancestor_excluded(&rel) {
            ctx.skipped_excluded.push(rel_display);
            continue;
        }

        ctx.rules[idx].matched = true;
        let has_excluded_desc = matcher.has_excluded_descendant(&rel);
        let has_nested_rule = ctx
            .rules
            .iter()
            .any(|r| r.rel != rel && path_is_within(&r.rel, &rel));

        if has_excluded_desc {
            collect_level(&rule_path, &rel_display, alg, &mut ctx, fs);
        } else if has_nested_rule {
            ctx.tasks.push(FolderTask {
                drive_label: label.clone(),
                path: rule_path.clone(),
                name: trf!("{0} (files in the folder)", rel_display),
                mode: CompactMode::StandardExe(alg),
                force,
                recursive: false,
            });
            collect_level(&rule_path, &rel_display, alg, &mut ctx, fs);
        } else {
            let mode = if ctx.is_system_drive_c
                && app_cfg.use_compact_os_for_windows
                && rel == "windows"
            {
                CompactMode::CompactOs
            } else {
                CompactMode::StandardExe(alg)
            };
            ctx.tasks.push(FolderTask {
                drive_label: label.clone(),
                path: rule_path,
                name: rel_display,
                mode,
                force,
                recursive: true,
            });
        }
    }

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
        .map(|rule| unmatched_rule_warning(rule, &root, fs))
        .collect();

    tasks.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
    });
    skipped_excluded.sort();
    skipped_reparse.sort();

    let mode_alg = if drive_rules.len() == 1 {
        drive_rules[0].algorithm
    } else {
        app_cfg.default_single_folder_algorithm
    };

    DrivePlan {
        label,
        root_path: root,
        mode: RunMode::Compress(mode_alg),
        available: true,
        initial_space,
        tasks,
        skipped_excluded,
        skipped_reparse,
        skipped_inaccessible,
        warnings,
    }
}

fn rel_display_from_root(path: &Path, root_key: &str) -> Option<String> {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim().strip_prefix(r"\\?\").unwrap_or(raw.trim());
    let normalized = trimmed.replace('/', "\\");
    let lower = normalized.to_ascii_lowercase();
    let prefix = format!("{root_key}\\");
    let rest = if lower.starts_with(&prefix) {
        &normalized[prefix.len()..]
    } else {
        normalized.as_str()
    };
    let clean = rest.trim_matches('\\');
    (!clean.is_empty()).then(|| clean.to_owned())
}

/// Discovers directories for a configured Windows drive, expanding any parent directory
/// that contains nested exclusions (e.g. `Program Files\Windows Defender`) so only
/// non-excluded subfolders are scheduled, and appending custom `[[folders]]`.
fn discover_drive_plan(
    drive_cfg: &DriveConfig,
    app_cfg: &AppConfig,
    force: bool,
    fs: &impl FsView,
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
            rel: normalize_drive_exclude(&rule.path.to_string_lossy(), &root_key, Some(letter))
                .unwrap_or_default(),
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
        fs,
    ))
}

/// Scan rules of a drive (or target folder): base algorithm, exclusions and `[[folders]]`.
struct PlanRules<'a> {
    algorithm: Algorithm,
    excludes: &'a [String],
    folder_rules: Vec<RelRule>,
}

/// A drive's `[[folders]]` rule, with the path relative to the root (`""` = the root itself).
struct RelRule {
    rel: String,
    shown: String,
    algorithm: Algorithm,
    matched: bool,
}

/// Builds per-drive plans to uncompress (`compact /U /S /A /I /EXE`) every existing folder
/// listed in each drive's `excludes` in `compact-runner.toml` (skips junctions/reparse points).
fn discover_excluded_uncompress_plans(
    app_cfg: &AppConfig,
    filter_letters: Option<&[char]>,
    fs: &impl FsView,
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
        if !fs.is_dir(&root) {
            continue;
        }
        let root_key = normalize_path_key(&root.to_string_lossy());
        let label = format!("{letter}:");
        let mut tasks = Vec::new();
        let mut skipped_reparse = Vec::new();
        let mut seen = HashSet::new();

        for entry in &drive_cfg.excludes {
            let Some(rel) = normalize_drive_exclude(entry, &root_key, Some(letter)) else {
                continue;
            };
            if !seen.insert(rel.clone()) {
                continue;
            }
            let full_path = root.join(&rel);
            let Ok((is_dir, is_reparse)) = fs.stat_entry(&full_path) else {
                continue;
            };
            let display_name = rel_display_from_root(&PathBuf::from(entry.trim()), &root_key)
                .unwrap_or_else(|| rel.clone());
            if app_cfg.skip_reparse_points && is_reparse {
                skipped_reparse.push(display_name);
                continue;
            }
            if !is_dir {
                continue;
            }

            tasks.push(FolderTask {
                drive_label: label.clone(),
                path: full_path,
                name: display_name,
                mode: CompactMode::UncompressExe,
                force: false,
                recursive: true,
            });
        }

        if tasks.is_empty() {
            continue;
        }

        tasks.sort_by(|a, b| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
        });
        skipped_reparse.sort();

        let initial_space = fs.disk_space(&root);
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
fn discover_single_folder_plan(
    folder: &Path,
    algorithm: Algorithm,
    force: bool,
    fs: &impl FsView,
) -> DrivePlan {
    let available = fs.is_dir(folder);
    let drive_label = drive_letter_from_path(folder)
        .map_or_else(|| tr("Folder").to_owned(), |letter| format!("{letter}:"));
    let name = folder
        .file_name()
        .and_then(|n| n.to_str())
        .map_or_else(|| folder.display().to_string(), ToOwned::to_owned);

    let initial_space = available.then(|| fs.disk_space(folder)).flatten();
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
fn discover_target_dir_plan(
    target_dir: &Path,
    algorithm: Algorithm,
    app_cfg: &AppConfig,
    force: bool,
    fs: &impl FsView,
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
        fs,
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
    fs: &impl FsView,
) -> DrivePlan {
    let PlanRules {
        algorithm,
        excludes,
        folder_rules: mut rules,
    } = rules;
    if !fs.is_dir(&root_path) {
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

    let initial_space = fs.disk_space(&root_path);
    let matcher = ExcludeMatcher::new(
        &app_cfg.global_excludes,
        excludes,
        &root_path,
        drive_letter_from_path(&root_path),
    );

    // A rule for the root itself replaces the drive's base algorithm.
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

    collect_level(&root_path, "", base_algorithm, &mut ctx, fs);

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
        .map(|rule| unmatched_rule_warning(rule, &root_path, fs))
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

fn unmatched_rule_warning(rule: &RelRule, root_path: &Path, fs: &impl FsView) -> String {
    if fs.is_dir(&root_path.join(&rule.rel)) {
        trf!(
            "[[folders]] rule skipped: {0} is inside an excluded folder, a junction or an inaccessible folder.",
            rule.shown
        )
    } else {
        trf!(
            "[[folders]] rule skipped: {0} does not exist (or is not a folder).",
            rule.shown
        )
    }
}

fn collect_level(
    dir: &Path,
    rel_prefix: &str,
    algorithm: Algorithm,
    ctx: &mut WalkCtx<'_>,
    fs: &impl FsView,
) {
    let entries = match fs.read_dir(dir) {
        Ok(e) => e,
        Err(err) => {
            ctx.skipped_inaccessible
                .push((dir.display().to_string(), err));
            return;
        }
    };

    for entry in entries {
        let path = entry.path;
        let name = entry.name;
        let rel_display = if rel_prefix.is_empty() {
            name.clone()
        } else {
            format!("{rel_prefix}\\{name}")
        };

        let (is_dir, is_reparse) = match fs.stat_entry(&path) {
            Ok(info) => info,
            Err(err) => {
                ctx.skipped_inaccessible.push((rel_display, err));
                continue;
            }
        };

        if ctx.app_cfg.skip_reparse_points && is_reparse {
            ctx.skipped_reparse.push(rel_display);
            continue;
        }

        if !is_dir {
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
            collect_level(&path, &rel_display, entry_algorithm, ctx, fs);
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
                name: trf!("{0} (files in the folder)", rel_display),
                mode: CompactMode::StandardExe(entry_algorithm),
                force: ctx.force,
                recursive: false,
            });
            collect_level(&path, &rel_display, entry_algorithm, ctx, fs);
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

    fn cfg_only(letter: char) -> AppConfig {
        toml::from_str(&format!(
            "[[drives]]\nletter = \"{letter}\"\nalgorithm = \"LZX\"\nexcludes = [\"Windows\"]\n"
        ))
        .unwrap()
    }

    fn rel_rule(rel: &str, algorithm: Algorithm) -> RelRule {
        RelRule {
            rel: rel.to_ascii_lowercase(),
            shown: rel.to_owned(),
            algorithm,
            matched: false,
        }
    }

    fn plan_for(
        base: &Path,
        excludes: &[&str],
        rules: Vec<RelRule>,
        fs: &impl FsView,
    ) -> DrivePlan {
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
            fs,
        )
    }

    fn summarize(plan: &DrivePlan) -> Vec<(String, CompactMode, bool)> {
        plan.tasks
            .iter()
            .map(|t| (t.name.clone(), t.mode, t.recursive))
            .collect()
    }

    #[test]
    fn excludes_match_case_insensitively_and_nested_descendants() {
        let matcher = ExcludeMatcher::new(
            &["$Recycle.Bin".to_owned()],
            &[
                "SteamGames".to_owned(),
                r"Program Files\Windows Defender".to_owned(),
                r"D:\CrossDrive".to_owned(),
            ],
            Path::new(r"C:\"),
            Some('C'),
        );
        assert!(matcher.is_excluded("$recycle.bin", "$recycle.bin"));
        assert!(matcher.is_excluded("steamgames", "steamgames"));
        assert!(!matcher.is_excluded("program files", "program files"));
        assert!(matcher.has_excluded_descendant("program files"));
        assert!(matcher.is_excluded(r"program files\windows defender", "windows defender"));
        assert!(!matcher.is_excluded("crossdrive", "crossdrive"));
    }

    #[test]
    fn nested_exclusion_expands_parent_folder_around_excluded_children() {
        let mut fs = MemFs::default();
        let base = Path::new(r"T:\Root");
        fs.add_dir(&base.join("Windows"));
        fs.add_dir(&base.join("Program Files").join("Windows Defender"));
        fs.add_dir(&base.join("Program Files").join("7-Zip"));
        fs.add_dir(
            &base
                .join("Program Files")
                .join("Common Files")
                .join("System"),
        );
        fs.add_dir(
            &base
                .join("Program Files")
                .join("Common Files")
                .join("Adobe"),
        );
        fs.add_dir(&base.join("Games"));

        let plan = plan_for(
            base,
            &[
                "Windows",
                r"Program Files\Windows Defender",
                r"Program Files\Common Files\System",
            ],
            Vec::new(),
            &fs,
        );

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

    #[test]
    fn folder_rules_set_algorithm_and_nested_rule_splits_its_parent() {
        let mut fs = MemFs::default();
        let base = Path::new(r"T:\Rules");
        for dir in [
            r"Users\Demo",
            r"Programs\Editor",
            r"SteamGames\Jogo\Shaders",
            r"SteamGames\Jogo\Data",
            r"SteamGames\Outro",
        ] {
            fs.add_dir(&base.join(dir));
        }

        let plan = plan_for(
            base,
            &[],
            vec![
                rel_rule("Programs", Algorithm::Lzx),
                rel_rule("SteamGames", Algorithm::Lzx),
                rel_rule(r"SteamGames\Jogo\Shaders", Algorithm::Xpress8k),
            ],
            &fs,
        );

        let lzx = CompactMode::StandardExe(Algorithm::Lzx);
        assert_eq!(
            summarize(&plan),
            vec![
                ("Programs".to_owned(), lzx, true),
                ("SteamGames (files in the folder)".to_owned(), lzx, false),
                (
                    r"SteamGames\Jogo (files in the folder)".to_owned(),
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
        let mut fs = MemFs::default();
        let base = Path::new(r"T:\Warn");
        fs.add_dir(&base.join(r"Windows\Temp"));
        fs.add_dir(&base.join("Games"));

        let plan = plan_for(
            base,
            &["Windows"],
            vec![
                rel_rule("NaoExiste", Algorithm::Lzx),
                rel_rule(r"Windows\Temp", Algorithm::Lzx),
            ],
            &fs,
        );

        let names: Vec<&str> = plan.tasks.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["Games"]);
        assert_eq!(plan.warnings.len(), 2, "{:?}", plan.warnings);
        assert!(
            plan.warnings[0].contains("NaoExiste") && plan.warnings[0].contains("does not exist")
        );
        assert!(
            plan.warnings[1].contains(r"Windows\Temp") && plan.warnings[1].contains("excluded")
        );
    }

    #[test]
    fn folders_only_config_plans_standalone_rules_and_splits_nested() {
        let mut fs = MemFs::default();
        fs.add_dir(Path::new(r"C:\Programs\Sub"));
        fs.add_dir(Path::new(r"C:\Programs\Deep"));
        fs.add_dir(Path::new(r"C:\Unrelated"));

        let cfg: AppConfig = toml::from_str(
            r#"
            drives = []
            [[folders]]
            path = 'C:\Programs'
            algorithm = 'LZX'
            [[folders]]
            path = 'C:\Programs\Deep'
            algorithm = 'XPRESS8K'
            [[folders]]
            path = 'C:\Missing'
            algorithm = 'LZX'
            "#,
        )
        .unwrap();

        let plans = plan_run_with_fs(
            PlanRequest::All {
                filter_drives: None,
                force: false,
            },
            &cfg,
            &fs,
        )
        .unwrap();

        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].label, "C:");
        assert_eq!(
            summarize(&plans[0]),
            vec![
                (
                    "Programs (files in the folder)".to_owned(),
                    CompactMode::StandardExe(Algorithm::Lzx),
                    false
                ),
                (
                    r"Programs\Deep".to_owned(),
                    CompactMode::StandardExe(Algorithm::Xpress8k),
                    true
                ),
                (
                    r"Programs\Sub".to_owned(),
                    CompactMode::StandardExe(Algorithm::Lzx),
                    true
                ),
            ]
        );
        assert_eq!(plans[0].warnings.len(), 1);
        assert!(plans[0].warnings[0].contains("Missing"));
    }

    #[test]
    fn system_drive_c_uses_compact_os_for_windows_when_enabled() {
        let mut fs = MemFs::default();
        fs.add_dir(Path::new(r"C:\Windows"));
        fs.add_dir(Path::new(r"C:\Users"));
        fs.set_disk_space(
            Path::new(r"C:\"),
            DiskSpaceSnapshot {
                total_bytes: 1_000,
                free_bytes: 400,
            },
        );

        let cfg: AppConfig = toml::from_str(
            r#"
            use_compact_os_for_windows = true
            [[drives]]
            letter = "C"
            algorithm = "XPRESS4K"
            excludes = []
            "#,
        )
        .unwrap();

        let plans = plan_run_with_fs(
            PlanRequest::All {
                filter_drives: None,
                force: false,
            },
            &cfg,
            &fs,
        )
        .unwrap();

        assert_eq!(plans[0].initial_space.unwrap().free_bytes, 400);
        assert_eq!(
            summarize(&plans[0]),
            vec![
                (
                    "Users".to_owned(),
                    CompactMode::StandardExe(Algorithm::Xpress4k),
                    true
                ),
                ("Windows".to_owned(), CompactMode::CompactOs, true),
            ]
        );
    }

    #[test]
    fn reparse_points_and_inaccessible_entries_are_recorded_based_on_config() {
        let mut fs = MemFs::default();
        fs.add_dir(Path::new(r"D:\Normal"));
        fs.add_reparse_dir(Path::new(r"D:\Junction"));
        fs.set_stat_error(Path::new(r"D:\Locked"), "Access denied");
        fs.set_read_dir_error(Path::new(r"D:\Unreadable"), "Permission denied");

        let mut cfg: AppConfig = toml::from_str(
            r#"
            [[drives]]
            letter = "D"
            algorithm = "LZX"
            excludes = ["Unreadable\\Nested"]
            "#,
        )
        .unwrap();
        let plans = plan_run_with_fs(
            PlanRequest::All {
                filter_drives: None,
                force: false,
            },
            &cfg,
            &fs,
        )
        .unwrap();
        assert_eq!(plans[0].tasks.len(), 1);
        assert_eq!(plans[0].tasks[0].name, "Normal");
        assert_eq!(plans[0].skipped_reparse, vec!["Junction"]);
        assert!(
            plans[0]
                .skipped_inaccessible
                .contains(&("Locked".to_owned(), "Access denied".to_owned()))
        );
        assert!(
            plans[0]
                .skipped_inaccessible
                .contains(&(r"D:\Unreadable".to_owned(), "Permission denied".to_owned()))
        );

        cfg.skip_reparse_points = false;
        let plans_with_reparse = plan_run_with_fs(
            PlanRequest::All {
                filter_drives: None,
                force: false,
            },
            &cfg,
            &fs,
        )
        .unwrap();
        let names: Vec<&str> = plans_with_reparse[0]
            .tasks
            .iter()
            .map(|t| t.name.as_str())
            .collect();
        assert_eq!(names, vec!["Junction", "Normal"]);
        assert!(plans_with_reparse[0].skipped_reparse.is_empty());
    }

    #[test]
    fn uncompact_excluded_normalizes_paths_ignores_cross_drive_and_skips_reparse() {
        let mut fs = MemFs::default();
        fs.add_dir(Path::new(r"C:\Windows"));
        fs.add_dir(Path::new(r"C:\Program Files\Windows Defender"));
        fs.add_reparse_dir(Path::new(r"C:\Link"));
        fs.add_file(Path::new(r"C:\pagefile.sys"));
        fs.add_dir(Path::new(r"D:\Other"));

        let cfg: AppConfig = toml::from_str(
            r#"
            [[drives]]
            letter = "C"
            algorithm = "XPRESS4K"
            excludes = [
                "Windows",
                "c:\\windows\\",
                "Program Files\\Windows Defender",
                "Link",
                "pagefile.sys",
                "D:\\Other",
            ]
            "#,
        )
        .unwrap();

        let plans = plan_run_with_fs(
            PlanRequest::UncompactExcluded {
                filter_drives: None,
            },
            &cfg,
            &fs,
        )
        .unwrap();

        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].mode, RunMode::Uncompress);
        assert_eq!(plans[0].skipped_reparse, vec!["Link"]);
        assert_eq!(
            summarize(&plans[0]),
            vec![
                (
                    r"Program Files\Windows Defender".to_owned(),
                    CompactMode::UncompressExe,
                    true
                ),
                ("Windows".to_owned(), CompactMode::UncompressExe, true),
            ]
        );
    }

    #[test]
    fn plan_run_rejects_unknown_drive_filters_and_marks_missing_drive_unavailable() {
        let cfg = cfg_only('Y');
        let empty_fs = MemFs::default();

        let err = plan_run_with_fs(
            PlanRequest::All {
                filter_drives: Some(&['Z']),
                force: false,
            },
            &cfg,
            &empty_fs,
        )
        .unwrap_err();
        assert!(err.to_string().contains("Z:"), "{err}");

        let uncompact_empty = plan_run_with_fs(
            PlanRequest::UncompactExcluded {
                filter_drives: Some(&['Z']),
            },
            &cfg,
            &empty_fs,
        )
        .unwrap();
        assert!(uncompact_empty.is_empty());

        let plans = plan_run_with_fs(
            PlanRequest::All {
                filter_drives: Some(&['Y']),
                force: false,
            },
            &cfg,
            &empty_fs,
        )
        .unwrap();
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].label, "Y:");
        assert!(!plans[0].available);
        assert!(plans[0].tasks.is_empty());
    }

    #[test]
    fn plan_run_target_dir_validates_and_uses_cli_algorithm_and_force() {
        let cfg = cfg_only('Y');
        let mut fs = MemFs::default();
        let missing = Path::new(r"T:\missing_dir_xyz");
        assert!(
            plan_run_with_fs(
                PlanRequest::TargetDir {
                    path: missing,
                    algorithm: Algorithm::Xpress16k,
                    force: true,
                },
                &cfg,
                &fs,
            )
            .is_err()
        );

        let base = Path::new(r"T:\target_test");
        fs.add_dir(&base.join("b"));
        fs.add_dir(&base.join("a"));
        let plans = plan_run_with_fs(
            PlanRequest::TargetDir {
                path: base,
                algorithm: Algorithm::Xpress16k,
                force: true,
            },
            &cfg,
            &fs,
        )
        .unwrap();

        assert_eq!(plans.len(), 1);
        let names: Vec<&str> = plans[0].tasks.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["a", "b"]);
        for task in &plans[0].tasks {
            assert_eq!(task.mode, CompactMode::StandardExe(Algorithm::Xpress16k));
            assert!(task.force && task.recursive);
        }
    }

    #[test]
    fn non_recursive_task_omits_slash_s() {
        let task = FolderTask {
            drive_label: "C:".to_owned(),
            path: PathBuf::from(r"C:\SteamGames"),
            name: "SteamGames (files in the folder)".to_owned(),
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
        let plans = plan_run(
            PlanRequest::SingleFolder {
                path: &tmp,
                algorithm: Algorithm::Lzx,
                force: false,
            },
            &AppConfig::default(),
        )
        .unwrap();
        assert_eq!(plans.len(), 1);
        assert!(plans[0].available);
        assert_eq!(plans[0].tasks.len(), 1);
        assert_eq!(plans[0].tasks[0].path, tmp);
        assert_eq!(
            plans[0].tasks[0].mode,
            CompactMode::StandardExe(Algorithm::Lzx)
        );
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
