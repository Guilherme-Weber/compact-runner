//! File cache (ADR 0007): remembers which files `compact.exe` already handled, so a run sends
//! it only the files that are new or changed since then.
//!
//! Without `/F`, `compact.exe` skips a file that is already compressed, but a file it cannot
//! shrink (audio, video, pictures, encrypted data) stays uncompressed, so every run reads it and
//! tries again. The cache keeps, per file, the size and last-write time the file had when
//! `compact.exe` handled it, the algorithm and the outcome. WOF compression keeps the last-write
//! time and the file ID (checked 2026-12-19), so a file with the same size and time has not been
//! written since and is not sent again.
//!
//! Storage: SQLite next to the executable ([`CACHE_FILENAME`]), WAL mode, one transaction per
//! batch. A database of another program or of another cache layout is never written.

use std::collections::{HashMap, HashSet};
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};
use tokio_util::sync::CancellationToken;

use crate::config::normalize_path_key;

/// File name of the cache, next to `compact-runner.exe` (portable, like the configuration).
pub const CACHE_FILENAME: &str = "compact-runner.cache.sqlite";

/// Path of the cache next to the running executable.
pub fn exe_cache_path() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(CACHE_FILENAME)))
}

/// Version of the cache layout (`PRAGMA user_version`). A file with another version is refused:
/// the user deletes it (it is only a cache) or a later version migrates it explicitly.
pub const SCHEMA_VERSION: i64 = 1;

/// `PRAGMA application_id` of a compact-runner cache ("crun"): a file without it is never written.
pub const APPLICATION_ID: i64 = 0x6372_756E;

/// Room left for the program path and the fixed arguments on one command line (32,767 UTF-16
/// units on Windows).
pub const COMMAND_LINE_BUDGET: usize = 30_000;

/// Longest path, in UTF-16 units, that `compact.exe` accepts as a file argument. At 260 or more it
/// prints `Out of memory.`, exits with 1 and drops the rest of the list, `\\?\` prefix or not;
/// `compact /S` skips such a file silently (checked 2026-12-20).
pub const COMPACT_MAX_PATH: usize = 259;

const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

#[derive(Debug)]
pub enum CacheError {
    Sqlite(rusqlite::Error),
    /// The file was written by another cache layout.
    Schema {
        found: i64,
    },
    /// The file is a database of another program (or not a database): left untouched.
    NotACache,
}

impl std::fmt::Display for CacheError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sqlite(e) => write!(f, "{e}"),
            Self::Schema { found } => write!(f, "cache layout {found} is not {SCHEMA_VERSION}"),
            Self::NotACache => f.write_str("not a compact-runner cache"),
        }
    }
}

impl std::error::Error for CacheError {}

impl From<rusqlite::Error> for CacheError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sqlite(e)
    }
}

pub type Result<T> = std::result::Result<T, CacheError>;

/// What `compact.exe` did with a file the last time it got it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// It shrank the file.
    Compressed,
    /// It tried and the file did not get smaller (stays uncompressed).
    Incompressible,
    /// It printed nothing for the file: already compressed, so skipped without `/F`.
    AlreadyCompressed,
}

impl Outcome {
    const fn code(self) -> i64 {
        match self {
            Self::Compressed => 1,
            Self::Incompressible => 2,
            Self::AlreadyCompressed => 3,
        }
    }

    const fn from_code(code: i64) -> Option<Self> {
        match code {
            1 => Some(Self::Compressed),
            2 => Some(Self::Incompressible),
            3 => Some(Self::AlreadyCompressed),
            _ => None,
        }
    }
}

/// One cached file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedFile {
    pub size: u64,
    /// Last-write time in `FILETIME` ticks.
    pub mtime: u64,
    pub algorithm: String,
    pub outcome: Outcome,
}

/// One file found by [`walk_files`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedFile {
    pub path: PathBuf,
    /// [`normalize_path_key`] of `path`.
    pub key: String,
    pub size: u64,
    /// Last-write time in `FILETIME` ticks.
    pub mtime: u64,
}

impl ListedFile {
    pub fn new(path: PathBuf, size: u64, mtime: u64) -> Self {
        let key = normalize_path_key(&path.to_string_lossy());
        Self {
            path,
            key,
            size,
            mtime,
        }
    }
}

/// The SQLite cache, shared by the drive workers (one short transaction at a time).
pub struct FileCache {
    conn: Mutex<Connection>,
}

impl FileCache {
    /// Opens (or creates) the cache at `path`. Refuses a file of another program or layout.
    pub fn open(path: &Path) -> Result<Self> {
        Self::init(Connection::open(path)?)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.busy_timeout(Duration::from_secs(5))?;
        let app_id: i64 = conn.query_row("PRAGMA application_id", [], |r| r.get(0))?;
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if app_id == 0 {
            let tables: i64 =
                conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get(0))?;
            if tables != 0 {
                return Err(CacheError::NotACache);
            }
            conn.execute_batch(&format!(
                "PRAGMA application_id = {APPLICATION_ID};
                 PRAGMA user_version = {SCHEMA_VERSION};
                 CREATE TABLE files (
                     key TEXT PRIMARY KEY,
                     size INTEGER NOT NULL,
                     mtime INTEGER NOT NULL,
                     algorithm TEXT NOT NULL,
                     outcome INTEGER NOT NULL
                 ) WITHOUT ROWID;"
            ))?;
        } else if app_id != APPLICATION_ID {
            return Err(CacheError::NotACache);
        } else if version != SCHEMA_VERSION {
            return Err(CacheError::Schema { found: version });
        }
        // An in-memory database answers "memory"; a file switches to WAL.
        let _: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
        conn.execute_batch("PRAGMA synchronous = NORMAL;")?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        // A panic while holding the lock leaves at most an uncommitted transaction behind,
        // which SQLite rolls back: the connection is still usable.
        self.conn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Splits the files a walk found into the ones `compact.exe` must get (`pending`, indices
    /// into `files`) and the unchanged ones, and lists the cached keys below `folder_key` the
    /// walk did not find (`stale`). `rescan` ignores the cached entries: every file is pending.
    pub fn classify(
        &self,
        files: &[ListedFile],
        algorithm: &str,
        folder_key: &str,
        recursive: bool,
        rescan: bool,
    ) -> Result<Classified> {
        let conn = self.conn();
        let mut pending = Vec::new();
        let mut recompress = Vec::new();
        let mut unchanged = 0u64;
        {
            let mut stmt = conn.prepare_cached(
                "SELECT size, mtime, algorithm, outcome FROM files WHERE key = ?1",
            )?;
            for (idx, file) in files.iter().enumerate() {
                let cached = if rescan {
                    None
                } else {
                    stmt.query_row(params![file.key], |r| {
                        Ok(cached_from_columns(
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                        ))
                    })
                    .optional()?
                    .flatten()
                };
                match file_action(file, cached.as_ref(), algorithm) {
                    Action::Skip => unchanged += 1,
                    Action::Compact => pending.push(idx),
                    Action::Recompress => recompress.push(idx),
                }
            }
        }

        let listed: HashSet<&str> = files.iter().map(|f| f.key.as_str()).collect();
        let (low, high) = key_range(folder_key);
        let mut stmt = conn.prepare_cached("SELECT key FROM files WHERE key >= ?1 AND key < ?2")?;
        let mut stale = Vec::new();
        for key in stmt.query_map(params![low, high], |r| r.get::<_, String>(0))? {
            let key = key?;
            if is_stale(&key, &low, &listed, recursive) {
                stale.push(key);
            }
        }
        Ok(Classified {
            pending,
            recompress,
            unchanged,
            stale,
        })
    }

    /// Every cached file at or below `folder_key` (a [`normalize_path_key`] key).
    #[cfg(test)]
    pub fn entries_under(&self, folder_key: &str) -> Result<HashMap<String, CachedFile>> {
        let (low, high) = key_range(folder_key);
        let conn = self.conn();
        let mut stmt = conn.prepare_cached(
            "SELECT key, size, mtime, algorithm, outcome FROM files WHERE key >= ?1 AND key < ?2",
        )?;
        let rows = stmt.query_map(params![low, high], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })?;
        let mut out = HashMap::new();
        for row in rows {
            let (key, size, mtime, algorithm, outcome) = row?;
            if let Some(cached) = cached_from_columns(size, mtime, algorithm, outcome) {
                out.insert(key, cached);
            }
        }
        Ok(out)
    }

    /// Records what `compact.exe` did with `files` (same order as `outcomes`; `None` = not
    /// recorded, so the file is sent again next run).
    pub fn record(
        &self,
        files: &[ListedFile],
        outcomes: &[Option<Outcome>],
        algorithm: &str,
    ) -> Result<usize> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let mut written = 0;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT OR REPLACE INTO files (key, size, mtime, algorithm, outcome)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for (file, outcome) in files.iter().zip(outcomes) {
                let (Some(outcome), Ok(size), Ok(mtime)) =
                    (outcome, i64::try_from(file.size), i64::try_from(file.mtime))
                else {
                    continue;
                };
                stmt.execute(params![file.key, size, mtime, algorithm, outcome.code()])?;
                written += 1;
            }
        }
        tx.commit()?;
        Ok(written)
    }

    /// Removes the given keys (files that are gone).
    pub fn forget(&self, keys: &[String]) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached("DELETE FROM files WHERE key = ?1")?;
            for key in keys {
                stmt.execute(params![key])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Removes every entry at or below `folder_key`: used after `/U` or `/F`, which change the
    /// compression without changing the last-write time.
    pub fn forget_under(&self, folder_key: &str) -> Result<usize> {
        let (low, high) = key_range(folder_key);
        let conn = self.conn();
        Ok(conn.execute(
            "DELETE FROM files WHERE key >= ?1 AND key < ?2",
            params![low, high],
        )?)
    }
}

/// Result of [`FileCache::classify`].
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Classified {
    /// New, changed or not compressed: plain `compact /C`.
    pub pending: Vec<usize>,
    /// Unchanged but compressed with another algorithm: `compact.exe` skips a compressed file
    /// unless `/F` is given.
    pub recompress: Vec<usize>,
    pub unchanged: u64,
    pub stale: Vec<String>,
}

/// A row this version cannot read is treated as absent: the file is sent again and the row
/// rewritten.
fn cached_from_columns(
    size: i64,
    mtime: i64,
    algorithm: String,
    outcome: i64,
) -> Option<CachedFile> {
    Some(CachedFile {
        size: u64::try_from(size).ok()?,
        mtime: u64::try_from(mtime).ok()?,
        algorithm,
        outcome: Outcome::from_code(outcome)?,
    })
}

/// Key range `[low, high)` of everything below `folder_key`: `\` is 0x5C and `]` is 0x5D, so
/// `c:\foo\` .. `c:\foo]` holds exactly the keys that start with `c:\foo\`.
fn key_range(folder_key: &str) -> (String, String) {
    (format!("{folder_key}\\"), format!("{folder_key}]"))
}

/// `true` when `file` must go to `compact.exe`: new, changed since it was recorded, or recorded
/// with another algorithm.
#[cfg(test)]
pub fn needs_compact(file: &ListedFile, cached: Option<&CachedFile>, algorithm: &str) -> bool {
    file_action(file, cached, algorithm) != Action::Skip
}

/// What a listed file needs from `compact.exe` on this run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Same size, time and algorithm as its cache entry.
    Skip,
    /// New, changed (a write leaves a WOF file uncompressed) or not compressed.
    Compact,
    /// Unchanged and compressed, but with another algorithm: needs `/F`, or `compact.exe`
    /// skips it as already compressed and the cache would record the new algorithm falsely.
    Recompress,
}

pub fn file_action(file: &ListedFile, cached: Option<&CachedFile>, algorithm: &str) -> Action {
    let Some(c) = cached else {
        return Action::Compact;
    };
    if c.size != file.size || c.mtime != file.mtime {
        Action::Compact
    } else if c.algorithm == algorithm {
        Action::Skip
    } else if c.outcome == Outcome::Incompressible {
        Action::Compact
    } else {
        Action::Recompress
    }
}

/// `true` for a cached key below `prefix` (`folder_key` plus `\\`) that the walk did not find
/// (deleted or renamed file). A non-recursive walk only vouches for the files directly in the
/// folder.
pub fn is_stale(key: &str, prefix: &str, listed: &HashSet<&str>, recursive: bool) -> bool {
    key.strip_prefix(prefix)
        .is_some_and(|rest| recursive || !rest.contains('\\'))
        && !listed.contains(key)
}

/// Splits `files` into consecutive batches whose paths fit in `budget` command-line units
/// (each path quoted, plus a separating space). A path longer than the budget gets a batch of
/// its own.
pub fn split_batches(files: &[ListedFile], budget: usize) -> Vec<Range<usize>> {
    let mut batches = Vec::new();
    let mut start = 0;
    let mut used = 0usize;
    for (idx, file) in files.iter().enumerate() {
        let cost = command_line_cost(&file.path);
        if idx > start && used + cost > budget {
            batches.push(start..idx);
            start = idx;
            used = 0;
        }
        used += cost;
    }
    if start < files.len() {
        batches.push(start..files.len());
    }
    batches
}

/// UTF-16 units one path takes on the command line: quotes and the separating space included.
pub fn command_line_cost(path: &Path) -> usize {
    path.as_os_str().encode_wide_len() + 3
}

trait EncodeWideLen {
    fn encode_wide_len(&self) -> usize;
}

impl EncodeWideLen for std::ffi::OsStr {
    #[cfg(windows)]
    fn encode_wide_len(&self) -> usize {
        use std::os::windows::ffi::OsStrExt;
        self.encode_wide().count()
    }

    #[cfg(not(windows))]
    fn encode_wide_len(&self) -> usize {
        self.to_string_lossy().encode_utf16().count()
    }
}

/// Outcome of each file of a batch from what `compact.exe` printed. `reported` maps the key of
/// each file it printed to `(original, compressed)` bytes. A file it did not print was skipped
/// as already compressed, but only a clean batch (no error, not cancelled, exit code 0) vouches
/// for that: otherwise the file is not recorded and goes again next run.
pub fn batch_outcomes(
    keys: &[&str],
    reported: &HashMap<String, (u64, u64)>,
    clean: bool,
) -> Vec<Option<Outcome>> {
    keys.iter()
        .map(|key| match reported.get(*key) {
            Some(&(original, compressed)) if compressed < original => Some(Outcome::Compressed),
            Some(_) => Some(Outcome::Incompressible),
            None if clean => Some(Outcome::AlreadyCompressed),
            None => None,
        })
        .collect()
}

/// Files found below a folder.
#[derive(Debug, Default)]
pub struct Walk {
    pub files: Vec<ListedFile>,
    pub directories: u64,
    /// Subfolders that could not be read (access denied, removed during the walk).
    pub unreadable: u64,
    /// Files left out because their path is longer than [`COMPACT_MAX_PATH`].
    pub too_long: u64,
    /// The first of them, for the warning.
    pub first_too_long: Option<PathBuf>,
}

/// Lists the files of `root` (and of its subfolders when `recursive`), hidden and system files
/// included, as `compact /A` sees them. A subfolder that is a reparse point (junction, symbolic
/// link) is skipped when `skip_reparse`; otherwise it is followed once (a loop is cut). Returns
/// `Ok(None)` when cancelled.
pub fn walk_files(
    root: &Path,
    recursive: bool,
    skip_reparse: bool,
    cancel: &CancellationToken,
) -> io::Result<Option<Walk>> {
    let mut walk = Walk::default();
    let mut followed: HashSet<PathBuf> = HashSet::new();
    let mut pending = vec![root.to_path_buf()];
    let mut first = true;

    while let Some(dir) = pending.pop() {
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if first => return Err(err),
            Err(_) => {
                walk.unreadable += 1;
                continue;
            }
        };
        first = false;
        walk.directories += 1;

        for entry in entries.flatten() {
            let Ok(md) = entry.metadata() else {
                continue;
            };
            let (size, mtime, attributes) = file_facts(&md);
            if md.is_dir() {
                if !recursive {
                    continue;
                }
                let path = entry.path();
                if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    if skip_reparse {
                        continue;
                    }
                    let Ok(target) = std::fs::canonicalize(&path) else {
                        continue;
                    };
                    if !followed.insert(target) {
                        continue;
                    }
                }
                pending.push(path);
            } else {
                let path = entry.path();
                if path.as_os_str().encode_wide_len() > COMPACT_MAX_PATH {
                    walk.too_long += 1;
                    walk.first_too_long.get_or_insert(path);
                    continue;
                }
                walk.files.push(ListedFile::new(path, size, mtime));
            }
        }
    }
    Ok(Some(walk))
}

#[cfg(windows)]
fn file_facts(md: &std::fs::Metadata) -> (u64, u64, u32) {
    use std::os::windows::fs::MetadataExt;
    (md.file_size(), md.last_write_time(), md.file_attributes())
}

#[cfg(not(windows))]
fn file_facts(md: &std::fs::Metadata) -> (u64, u64, u32) {
    let mtime = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| u64::try_from(d.as_nanos() / 100).unwrap_or(u64::MAX));
    let reparse = if md.file_type().is_symlink() {
        FILE_ATTRIBUTE_REPARSE_POINT
    } else {
        0
    };
    (md.len(), mtime, reparse)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(path: &str, size: u64, mtime: u64) -> ListedFile {
        ListedFile::new(PathBuf::from(path), size, mtime)
    }

    #[test]
    fn records_and_reads_back_entries_below_a_folder() {
        let cache = FileCache::open_in_memory().unwrap();
        let files = vec![
            listed(r"C:\Songs\a\song.ogg", 100, 7),
            listed(r"C:\Songs\b\notes.chart", 50, 8),
            listed(r"C:\Songs2\other.ogg", 10, 9),
        ];
        let outcomes = [
            Some(Outcome::Incompressible),
            Some(Outcome::Compressed),
            Some(Outcome::AlreadyCompressed),
        ];
        assert_eq!(cache.record(&files, &outcomes, "LZX").unwrap(), 3);

        let under = cache.entries_under(r"c:\songs").unwrap();
        assert_eq!(under.len(), 2, "c:\\songs2 is a sibling, not a child");
        let ogg = &under[r"c:\songs\a\song.ogg"];
        assert_eq!((ogg.size, ogg.mtime), (100, 7));
        assert_eq!(ogg.outcome, Outcome::Incompressible);
        assert_eq!(ogg.algorithm, "LZX");

        assert_eq!(cache.entries_under("c:").unwrap().len(), 3);
    }

    #[test]
    fn classify_sends_only_new_or_changed_files_and_finds_stale_ones() {
        let cache = FileCache::open_in_memory().unwrap();
        let old = vec![
            listed(r"C:\S\same.ogg", 100, 1),
            listed(r"C:\S\edited.ini", 10, 1),
            listed(r"C:\S\deleted.png", 5, 1),
        ];
        cache
            .record(&old, &[Some(Outcome::Incompressible); 3], "LZX")
            .unwrap();
        let now = vec![
            listed(r"C:\S\same.ogg", 100, 1),
            listed(r"C:\S\edited.ini", 12, 2),
            listed(r"C:\S\new.chart", 7, 3),
        ];
        let got = cache.classify(&now, "LZX", r"c:\s", true, false).unwrap();
        assert_eq!(got.pending, vec![1, 2]);
        assert_eq!(got.unchanged, 1);
        assert_eq!(got.stale, vec![r"c:\s\deleted.png".to_owned()]);

        let rescan = cache.classify(&now, "LZX", r"c:\s", true, true).unwrap();
        assert_eq!(rescan.pending, vec![0, 1, 2]);
        let other_alg = cache
            .classify(&now, "XPRESS4K", r"c:\s", true, false)
            .unwrap();
        assert_eq!(other_alg.unchanged, 0);
        assert!(
            other_alg.recompress.is_empty(),
            "incompressible files need no /F"
        );

        cache
            .record(&now[..1], &[Some(Outcome::Compressed)], "LZX")
            .unwrap();
        let switched = cache
            .classify(&now, "XPRESS4K", r"c:\s", true, false)
            .unwrap();
        assert_eq!(switched.recompress, vec![0]);
        assert_eq!(switched.pending, vec![1, 2]);
    }

    #[test]
    fn unrecorded_outcomes_are_not_written() {
        let cache = FileCache::open_in_memory().unwrap();
        let files = vec![listed(r"C:\x\a.bin", 1, 1), listed(r"C:\x\b.bin", 1, 1)];
        let written = cache
            .record(&files, &[Some(Outcome::Compressed), None], "LZX")
            .unwrap();
        assert_eq!(written, 1);
        assert!(
            !cache
                .entries_under(r"c:\x")
                .unwrap()
                .contains_key(r"c:\x\b.bin")
        );
    }

    #[test]
    fn forget_under_clears_only_that_folder() {
        let cache = FileCache::open_in_memory().unwrap();
        let files = vec![listed(r"C:\a\1", 1, 1), listed(r"C:\ab\2", 1, 1)];
        cache
            .record(&files, &[Some(Outcome::Compressed); 2], "LZX")
            .unwrap();
        assert_eq!(cache.forget_under(r"c:\a").unwrap(), 1);
        assert_eq!(cache.entries_under("c:").unwrap().len(), 1);
        cache.forget(&[r"c:\ab\2".to_owned()]).unwrap();
        assert!(cache.entries_under("c:").unwrap().is_empty());
    }

    #[test]
    fn refuses_a_database_of_another_program_or_layout() {
        let dir = std::env::temp_dir().join(format!("compact_cache_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        let foreign = dir.join("foreign.sqlite");
        let _ = std::fs::remove_file(&foreign);
        Connection::open(&foreign)
            .unwrap()
            .execute_batch("CREATE TABLE notes (x TEXT);")
            .unwrap();
        assert!(matches!(
            FileCache::open(&foreign),
            Err(CacheError::NotACache)
        ));

        let old = dir.join("old.sqlite");
        let _ = std::fs::remove_file(&old);
        Connection::open(&old)
            .unwrap()
            .execute_batch(&format!(
                "PRAGMA application_id = {APPLICATION_ID}; PRAGMA user_version = 99;"
            ))
            .unwrap();
        assert!(matches!(
            FileCache::open(&old),
            Err(CacheError::Schema { found: 99 })
        ));

        let fresh = dir.join(CACHE_FILENAME);
        let _ = std::fs::remove_file(&fresh);
        {
            let cache = FileCache::open(&fresh).unwrap();
            cache
                .record(
                    &[listed(r"C:\k\f", 3, 4)],
                    &[Some(Outcome::Compressed)],
                    "LZX",
                )
                .unwrap();
        }
        let reopened = FileCache::open(&fresh).unwrap();
        assert_eq!(reopened.entries_under(r"c:\k").unwrap().len(), 1);
        drop(reopened);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn changed_new_or_other_algorithm_files_need_compact() {
        let file = listed(r"C:\x\a", 10, 5);
        let same = CachedFile {
            size: 10,
            mtime: 5,
            algorithm: "LZX".to_owned(),
            outcome: Outcome::Incompressible,
        };
        assert!(!needs_compact(&file, Some(&same), "LZX"));
        assert!(needs_compact(&file, None, "LZX"));
        assert!(needs_compact(&file, Some(&same), "XPRESS4K"));
        // Not compressed under LZX: a plain compact tries the new algorithm.
        assert_eq!(file_action(&file, Some(&same), "XPRESS4K"), Action::Compact);
        for outcome in [Outcome::Compressed, Outcome::AlreadyCompressed] {
            let compressed = CachedFile {
                outcome,
                ..same.clone()
            };
            assert_eq!(
                file_action(&file, Some(&compressed), "XPRESS4K"),
                Action::Recompress,
                "{outcome:?}"
            );
            assert_eq!(file_action(&file, Some(&compressed), "LZX"), Action::Skip);
            let written = CachedFile {
                mtime: 6,
                ..compressed
            };
            assert_eq!(
                file_action(&file, Some(&written), "XPRESS4K"),
                Action::Compact
            );
        }
        let resized = CachedFile {
            size: 11,
            ..same.clone()
        };
        assert!(needs_compact(&file, Some(&resized), "LZX"));
        let rewritten = CachedFile { mtime: 6, ..same };
        assert!(needs_compact(&file, Some(&rewritten), "LZX"));
    }

    #[test]
    fn stale_keys_respect_recursion() {
        let entry = CachedFile {
            size: 1,
            mtime: 1,
            algorithm: "LZX".to_owned(),
            outcome: Outcome::Compressed,
        };
        let cached: HashMap<String, CachedFile> =
            [r"c:\f\kept", r"c:\f\gone", r"c:\f\sub\gone", r"c:\fx\other"]
                .into_iter()
                .map(|k| (k.to_owned(), entry.clone()))
                .collect();
        let listed: HashSet<&str> = [r"c:\f\kept"].into_iter().collect();

        let stale = |recursive: bool| {
            let mut keys: Vec<&String> = cached
                .keys()
                .filter(|k| is_stale(k, r"c:\f\", &listed, recursive))
                .collect();
            keys.sort();
            keys
        };
        assert_eq!(stale(false), vec![r"c:\f\gone"]);
        assert_eq!(stale(true), vec![r"c:\f\gone", r"c:\f\sub\gone"]);
    }

    #[test]
    fn batch_outcomes_trust_silence_only_in_a_clean_batch() {
        let reported: HashMap<String, (u64, u64)> = [
            (r"c:\x\text.log".to_owned(), (1000, 100)),
            (r"c:\x\song.ogg".to_owned(), (500, 500)),
        ]
        .into_iter()
        .collect();
        let keys = [r"c:\x\text.log", r"c:\x\song.ogg", r"c:\x\done.bin"];
        assert_eq!(
            batch_outcomes(&keys, &reported, true),
            vec![
                Some(Outcome::Compressed),
                Some(Outcome::Incompressible),
                Some(Outcome::AlreadyCompressed),
            ]
        );
        assert_eq!(batch_outcomes(&keys, &reported, false)[2], None);
    }

    #[test]
    fn walk_lists_files_and_cuts_on_cancel() {
        let base = std::env::temp_dir().join(format!("compact_walk_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("sub").join("deep")).unwrap();
        std::fs::write(base.join("top.txt"), b"abc").unwrap();
        std::fs::write(base.join("sub").join("mid.txt"), b"abcd").unwrap();
        std::fs::write(base.join("sub").join("deep").join("low.txt"), b"x").unwrap();

        let token = CancellationToken::new();
        let deep = walk_files(&base, true, true, &token).unwrap().unwrap();
        assert_eq!(deep.files.len(), 3);
        assert_eq!(deep.directories, 3);
        let top = deep
            .files
            .iter()
            .find(|f| f.path.ends_with("top.txt"))
            .unwrap();
        assert_eq!(top.size, 3);
        assert!(top.mtime > 0);

        let flat = walk_files(&base, false, true, &token).unwrap().unwrap();
        assert_eq!(flat.files.len(), 1);

        // A path compact.exe cannot take is left out and counted.
        let room = COMPACT_MAX_PATH + 1 - base.join("sub").as_os_str().encode_wide_len() - 1;
        let long_name = format!("{}.png", "n".repeat(room - 4));
        let long_path = base.join("sub").join(&long_name);
        assert_eq!(
            long_path.as_os_str().encode_wide_len(),
            COMPACT_MAX_PATH + 1
        );
        std::fs::write(&long_path, b"long").unwrap();
        let fits = base.join("sub").join(&long_name[1..]);
        std::fs::write(&fits, b"fits").unwrap();
        let with_long = walk_files(&base, true, true, &token).unwrap().unwrap();
        assert_eq!(with_long.files.len(), 4, "the 259-unit path stays");
        assert_eq!(with_long.too_long, 1);
        assert_eq!(
            with_long.first_too_long.as_deref(),
            Some(long_path.as_path())
        );

        token.cancel();
        assert!(walk_files(&base, true, true, &token).unwrap().is_none());
        assert!(walk_files(&base.join("missing"), true, true, &CancellationToken::new()).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn batches_respect_the_budget() {
        let files: Vec<ListedFile> = (0..10)
            .map(|i| listed(&format!(r"C:\folder\file{i}.bin"), 1, 1))
            .collect();
        let cost = command_line_cost(&files[0].path);
        let batches = split_batches(&files, cost * 3);
        assert_eq!(batches, vec![0..3, 3..6, 6..9, 9..10]);
        assert_eq!(
            split_batches(&files, 1),
            (0..10).map(|i| i..i + 1).collect::<Vec<_>>()
        );
        assert!(split_batches(&[], 100).is_empty());
    }

    mod properties {
        use proptest::prelude::*;

        use super::*;

        proptest! {
            #[test]
            fn batches_cover_every_file_once_within_budget(
                lens in proptest::collection::vec(1usize..400, 0..200),
                budget in 1usize..4000,
            ) {
                let files: Vec<ListedFile> = lens
                    .iter()
                    .enumerate()
                    .map(|(i, len)| {
                        let name = "a".repeat(*len);
                        listed(&format!(r"C:\{name}{i}"), 1, 1)
                    })
                    .collect();
                let batches = split_batches(&files, budget);
                let mut next = 0;
                for batch in &batches {
                    prop_assert_eq!(batch.start, next);
                    prop_assert!(batch.end > batch.start);
                    let used: usize = files[batch.clone()]
                        .iter()
                        .map(|f| command_line_cost(&f.path))
                        .sum();
                    prop_assert!(used <= budget || batch.len() == 1);
                    next = batch.end;
                }
                prop_assert_eq!(next, files.len());
            }

            #[test]
            fn an_unchanged_recorded_file_is_never_sent_again(
                size in any::<u64>(),
                mtime in any::<u64>(),
                outcome in prop_oneof![
                    Just(Outcome::Compressed),
                    Just(Outcome::Incompressible),
                    Just(Outcome::AlreadyCompressed),
                ],
            ) {
                let file = listed(r"C:\x\f.bin", size, mtime);
                let cached = CachedFile { size, mtime, algorithm: "LZX".to_owned(), outcome };
                prop_assert!(!needs_compact(&file, Some(&cached), "LZX"));
                prop_assert_eq!(Outcome::from_code(outcome.code()), Some(outcome));
            }
        }
    }
}
