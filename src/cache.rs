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
//! batch. Each folder path is stored once and its files point to it (ADR 0008); layout 1 kept the
//! full path in every row and is converted on the first open. A database of another program or of
//! an unknown layout is never written.
//!
//! [`FileCache::scan_folder`] walks and compares one directory at a time: only the files that need
//! `compact.exe` stay in memory, and the connection is free for the other drives in between.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use tokio_util::sync::CancellationToken;

use crate::config::{Algorithm, normalize_path_key};

/// File name of the cache, next to `compact-runner.exe` (portable, like the configuration).
pub const CACHE_FILENAME: &str = "compact-runner.cache.sqlite";

/// Path of the cache next to the running executable.
pub fn exe_cache_path() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(CACHE_FILENAME)))
}

/// Version of the cache layout (`PRAGMA user_version`). Layout 1 is converted on open; a file with
/// any other version is refused (the user deletes it: it is only a cache).
pub const SCHEMA_VERSION: i64 = 2;

const CREATE_TABLES: &str = "
    CREATE TABLE dirs (id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE);
    CREATE TABLE files (
        dir INTEGER NOT NULL,
        name TEXT NOT NULL,
        size INTEGER NOT NULL,
        mtime INTEGER NOT NULL,
        algorithm INTEGER NOT NULL,
        outcome INTEGER NOT NULL,
        PRIMARY KEY (dir, name)
    ) WITHOUT ROWID;";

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

/// Database code of an algorithm (never reuse or renumber one).
const fn algorithm_code(algorithm: Algorithm) -> i64 {
    match algorithm {
        Algorithm::Xpress4k => 1,
        Algorithm::Xpress8k => 2,
        Algorithm::Xpress16k => 3,
        Algorithm::Lzx => 4,
    }
}

const fn algorithm_from_code(code: i64) -> Option<Algorithm> {
    match code {
        1 => Some(Algorithm::Xpress4k),
        2 => Some(Algorithm::Xpress8k),
        3 => Some(Algorithm::Xpress16k),
        4 => Some(Algorithm::Lzx),
        _ => None,
    }
}

/// One cached file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CachedFile {
    pub size: u64,
    /// Last-write time in `FILETIME` ticks.
    pub mtime: u64,
    pub algorithm: Algorithm,
    pub outcome: Outcome,
}

/// A folder of the walk, shared by the files found in it.
#[derive(Debug, PartialEq, Eq)]
pub struct ListedDir {
    path: PathBuf,
    /// [`normalize_path_key`] of the folder as a parent (`c:\foo`, `c:` for the root).
    key: String,
}

impl ListedDir {
    fn new(path: PathBuf) -> Self {
        // Normalized with a child on the end, so the last component gets the same treatment as
        // in the key of a file inside it.
        let child = normalize_path_key(&path.join("x").to_string_lossy());
        let key = child
            .strip_suffix('x')
            .unwrap_or(&child)
            .trim_end_matches('\\')
            .to_owned();
        Self { path, key }
    }
}

/// One file found by [`FileCache::scan_folder`]. The folder path is shared: a drive can have
/// more than a million of these.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedFile {
    dir: Arc<ListedDir>,
    name: OsString,
    pub size: u64,
    /// Last-write time in `FILETIME` ticks.
    pub mtime: u64,
}

impl ListedFile {
    #[cfg(test)]
    pub fn new(path: &Path, size: u64, mtime: u64) -> Self {
        Self {
            dir: Arc::new(ListedDir::new(path.parent().unwrap().to_path_buf())),
            name: path.file_name().unwrap().to_owned(),
            size,
            mtime,
        }
    }

    pub fn path(&self) -> PathBuf {
        self.dir.path.join(&self.name)
    }

    /// [`normalize_path_key`] of the path.
    pub fn key(&self) -> String {
        format!("{}\\{}", self.dir.key, name_key(&self.name))
    }
}

/// Last component of a [`normalize_path_key`] key.
fn name_key(name: &OsStr) -> String {
    name.to_string_lossy().trim_end().to_ascii_lowercase()
}

/// What to look for in [`FileCache::scan_folder`].
#[derive(Debug, Clone, Copy)]
pub struct ScanOptions {
    pub algorithm: Algorithm,
    pub recursive: bool,
    /// Subfolders that are reparse points are left out.
    pub skip_reparse: bool,
    /// Ignores the cached entries: every file is pending.
    pub rescan: bool,
}

#[derive(Debug)]
pub enum ScanError {
    /// The folder itself could not be read.
    Folder,
    Cache(CacheError),
}

impl From<CacheError> for ScanError {
    fn from(e: CacheError) -> Self {
        Self::Cache(e)
    }
}

impl From<rusqlite::Error> for ScanError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Cache(e.into())
    }
}

/// Result of [`FileCache::scan_folder`].
#[derive(Debug, Default)]
pub struct Scan {
    /// New, changed or not compressed: plain `compact /C`.
    pub pending: Vec<ListedFile>,
    /// Unchanged but compressed with another algorithm: `compact.exe` skips a compressed file
    /// unless `/F` is given.
    pub recompress: Vec<ListedFile>,
    pub unchanged: u64,
    pub directories: u64,
    /// Files left out because their path is longer than [`COMPACT_MAX_PATH`].
    pub too_long: u64,
    /// The first of them, for the warning.
    pub first_too_long: Option<PathBuf>,
    /// Entries of files that are gone could not be deleted (the scan itself is good).
    pub prune_error: Option<CacheError>,
}

/// Cached entries the walk did not find.
#[derive(Debug, Default)]
struct Stale {
    files: Vec<(i64, String)>,
    dirs: Vec<i64>,
}

/// The SQLite cache, shared by the drive workers (one short query or transaction at a time).
pub struct FileCache {
    conn: Mutex<Connection>,
}

impl FileCache {
    /// Opens (or creates) the cache at `path` and converts an older layout, which takes a few
    /// seconds on a cache with millions of files ([`needs_upgrade`] tells beforehand). Refuses a
    /// file of another program or of an unknown layout.
    pub fn open(path: &Path) -> Result<Self> {
        Self::init(Connection::open(path)?)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> Result<Self> {
        conn.busy_timeout(Duration::from_secs(5))?;
        let app_id: i64 = conn.query_row("PRAGMA application_id", [], |r| r.get(0))?;
        let version = user_version(&conn)?;
        if app_id == 0 {
            let tables: i64 =
                conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get(0))?;
            if tables != 0 {
                return Err(CacheError::NotACache);
            }
            conn.execute_batch(&format!(
                "BEGIN IMMEDIATE;
                 PRAGMA application_id = {APPLICATION_ID};
                 PRAGMA user_version = {SCHEMA_VERSION};
                 {CREATE_TABLES}
                 COMMIT;"
            ))?;
        } else if app_id != APPLICATION_ID {
            return Err(CacheError::NotACache);
        } else if !matches!(version, 1 | SCHEMA_VERSION) {
            return Err(CacheError::Schema { found: version });
        }
        // An in-memory database answers "memory"; a file switches to WAL.
        let _: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
        conn.execute_batch("PRAGMA synchronous = NORMAL; PRAGMA cache_size = -32768;")?;
        if version == 1 && app_id != 0 {
            upgrade_from_v1(&mut conn)?;
        }
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        // A panic while holding the lock leaves at most an uncommitted transaction behind,
        // which SQLite rolls back: the connection is still usable.
        self.conn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lists the files of `root` (and of its subfolders when `recursive`), hidden and system
    /// files included, as `compact /A` sees them, and compares each with its cached entry:
    /// the result has only the files `compact.exe` must get. A subfolder that is a reparse point
    /// (junction, symbolic link) is skipped when `skip_reparse`; otherwise it is followed once (a
    /// loop is cut). Entries of files that are gone are deleted. `Ok(None)` when cancelled.
    pub fn scan_folder(
        &self,
        root: &Path,
        opts: ScanOptions,
        cancel: &CancellationToken,
    ) -> std::result::Result<Option<Scan>, ScanError> {
        let mut scan = Scan::default();
        let mut stale = Stale::default();
        let mut visited: HashSet<i64> = HashSet::new();
        let mut followed: HashSet<PathBuf> = HashSet::new();
        let mut pending = vec![root.to_path_buf()];
        let mut first = true;

        while let Some(path) = pending.pop() {
            if cancel.is_cancelled() {
                return Ok(None);
            }
            let entries = match std::fs::read_dir(&path) {
                Ok(entries) => entries,
                Err(_) if first => return Err(ScanError::Folder),
                Err(_) => continue,
            };
            first = false;
            scan.directories += 1;

            let dir = Arc::new(ListedDir::new(path));
            let dir_units = dir.path.as_os_str().encode_wide_len();
            // `C:\` already ends with the separator.
            let separator = usize::from(!dir.path.as_os_str().as_encoded_bytes().ends_with(b"\\"));
            let mut files = Vec::new();
            for entry in entries.flatten() {
                let Ok(md) = entry.metadata() else {
                    continue;
                };
                let (size, mtime, attributes) = file_facts(&md);
                if !md.is_dir() {
                    let name = entry.file_name();
                    if dir_units + separator + name.encode_wide_len() > COMPACT_MAX_PATH {
                        scan.too_long += 1;
                        scan.first_too_long.get_or_insert_with(|| entry.path());
                        continue;
                    }
                    files.push(ListedFile {
                        dir: Arc::clone(&dir),
                        name,
                        size,
                        mtime,
                    });
                    continue;
                }
                if !opts.recursive {
                    continue;
                }
                let path = entry.path();
                if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    if opts.skip_reparse {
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
            }
            if let Some(id) = self.classify_dir(&dir.key, files, opts, &mut scan, &mut stale)? {
                visited.insert(id);
            }
        }

        if opts.recursive {
            let root_key = ListedDir::new(root.to_path_buf()).key;
            stale.dirs = self.dirs_not_in(&root_key, &visited)?;
        }
        scan.prune_error = self.prune(&stale).err();
        Ok(Some(scan))
    }

    /// Sorts the files of one folder into `scan` and lists its cached names that are gone.
    /// Returns the folder's row, if it has one.
    fn classify_dir(
        &self,
        dir_key: &str,
        files: Vec<ListedFile>,
        opts: ScanOptions,
        scan: &mut Scan,
        stale: &mut Stale,
    ) -> Result<Option<i64>> {
        let (id, mut cached) = self.cached_in_dir(dir_key)?;
        for file in files {
            let known = cached.get_mut(&name_key(&file.name)).map(|(entry, seen)| {
                *seen = true;
                *entry
            });
            let known = known.flatten().filter(|_| !opts.rescan);
            match file_action(&file, known.as_ref(), opts.algorithm) {
                Action::Skip => scan.unchanged += 1,
                Action::Compact => scan.pending.push(file),
                Action::Recompress => scan.recompress.push(file),
            }
        }
        if let Some(id) = id {
            stale.files.extend(
                cached
                    .into_iter()
                    .filter(|(_, (_, seen))| !seen)
                    .map(|(name, _)| (id, name)),
            );
        }
        Ok(id)
    }

    /// Row of a folder and its cached files by name, each with a "seen by the walk" mark. A row
    /// this version cannot read comes as `None`: the file is sent again and the row rewritten.
    fn cached_in_dir(&self, dir_key: &str) -> Result<(Option<i64>, CachedDir)> {
        let conn = self.conn();
        let Some(id) = dir_id(&conn, dir_key)? else {
            return Ok((None, HashMap::new()));
        };
        let mut stmt = conn.prepare_cached(
            "SELECT name, size, mtime, algorithm, outcome FROM files WHERE dir = ?1",
        )?;
        let rows = stmt.query_map(params![id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                cached_from_columns(r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?),
            ))
        })?;
        let mut cached = HashMap::new();
        for row in rows {
            let (name, entry) = row?;
            cached.insert(name, (entry, false));
        }
        Ok((Some(id), cached))
    }

    /// Cached folders at or below `folder_key` that are not in `visited`.
    fn dirs_not_in(&self, folder_key: &str, visited: &HashSet<i64>) -> Result<Vec<i64>> {
        let conn = self.conn();
        let mut ids = dirs_under(&conn, folder_key)?;
        ids.retain(|id| !visited.contains(id));
        Ok(ids)
    }

    fn prune(&self, stale: &Stale) -> Result<()> {
        if stale.files.is_empty() && stale.dirs.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached("DELETE FROM files WHERE dir = ?1 AND name = ?2")?;
            for (dir, name) in &stale.files {
                stmt.execute(params![dir, name])?;
            }
        }
        delete_dirs(&tx, &stale.dirs)?;
        tx.commit()?;
        Ok(())
    }

    /// Every cached file at or below `folder_key` (a [`normalize_path_key`] key).
    #[cfg(test)]
    pub fn entries_under(&self, folder_key: &str) -> Result<HashMap<String, CachedFile>> {
        let conn = self.conn();
        let mut out = HashMap::new();
        for id in dirs_under(&conn, folder_key)? {
            let mut stmt = conn.prepare_cached(
                "SELECT d.path || '\\' || f.name, f.size, f.mtime, f.algorithm, f.outcome
                 FROM files f JOIN dirs d ON d.id = f.dir WHERE f.dir = ?1",
            )?;
            let rows = stmt.query_map(params![id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    cached_from_columns(r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?),
                ))
            })?;
            for row in rows {
                if let (key, Some(cached)) = row? {
                    out.insert(key, cached);
                }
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
        algorithm: Algorithm,
    ) -> Result<usize> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let mut written = 0;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT OR REPLACE INTO files (dir, name, size, mtime, algorithm, outcome)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            // The walk lists a folder's files together: one folder lookup per run of files.
            let mut current: Option<(&Arc<ListedDir>, i64)> = None;
            for (file, outcome) in files.iter().zip(outcomes) {
                let (Some(outcome), Ok(size), Ok(mtime)) =
                    (outcome, i64::try_from(file.size), i64::try_from(file.mtime))
                else {
                    continue;
                };
                let id = match current {
                    Some((dir, id)) if Arc::ptr_eq(dir, &file.dir) => id,
                    _ => ensure_dir(&tx, &file.dir.key)?,
                };
                current = Some((&file.dir, id));
                stmt.execute(params![
                    id,
                    name_key(&file.name),
                    size,
                    mtime,
                    algorithm_code(algorithm),
                    outcome.code()
                ])?;
                written += 1;
            }
        }
        tx.commit()?;
        Ok(written)
    }

    /// Removes every entry at or below `folder_key`: used after `/U` or `/F`, which change the
    /// compression without changing the last-write time.
    pub fn forget_under(&self, folder_key: &str) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let ids = dirs_under(&tx, folder_key)?;
        delete_dirs(&tx, &ids)?;
        tx.commit()?;
        Ok(())
    }
}

type CachedDir = HashMap<String, (Option<CachedFile>, bool)>;

fn user_version(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("PRAGMA user_version", [], |r| r.get(0))
}

fn dir_id(conn: &Connection, key: &str) -> rusqlite::Result<Option<i64>> {
    conn.prepare_cached("SELECT id FROM dirs WHERE path = ?1")?
        .query_row(params![key], |r| r.get(0))
        .optional()
}

fn ensure_dir(conn: &Connection, key: &str) -> rusqlite::Result<i64> {
    if let Some(id) = dir_id(conn, key)? {
        return Ok(id);
    }
    conn.prepare_cached("INSERT INTO dirs (path) VALUES (?1)")?
        .execute(params![key])?;
    Ok(conn.last_insert_rowid())
}

/// Rows of the folder `folder_key` and of everything below it.
fn dirs_under(conn: &Connection, folder_key: &str) -> rusqlite::Result<Vec<i64>> {
    let (low, high) = key_range(folder_key);
    conn.prepare_cached("SELECT id FROM dirs WHERE path = ?1 OR (path >= ?2 AND path < ?3)")?
        .query_map(params![folder_key, low, high], |r| r.get(0))?
        .collect()
}

fn delete_dirs(tx: &Transaction<'_>, ids: &[i64]) -> rusqlite::Result<()> {
    let mut files = tx.prepare_cached("DELETE FROM files WHERE dir = ?1")?;
    let mut dirs = tx.prepare_cached("DELETE FROM dirs WHERE id = ?1")?;
    for id in ids {
        files.execute(params![id])?;
        dirs.execute(params![id])?;
    }
    Ok(())
}

/// `true` when opening the cache at `path` will convert it from layout 1 first. Any doubt is
/// `false`: [`FileCache::open`] reports the real error.
pub fn needs_upgrade(path: &Path) -> bool {
    use rusqlite::OpenFlags;
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .and_then(|conn| {
            let owner: i64 = conn.pragma_query_value(None, "application_id", |r| r.get(0))?;
            Ok(owner == APPLICATION_ID && user_version(&conn)? == 1)
        })
        .unwrap_or(false)
}

/// Converts layout 1 (`files(key, ...)`, one full path per row, algorithm as text) in one
/// transaction, so a crash leaves the old cache whole, and gives the freed space back.
fn upgrade_from_v1(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // Another instance may have converted it while this one waited for the lock, maybe a newer one
    // with a layout this version does not know.
    let converts = match user_version(&tx)? {
        1 => true,
        SCHEMA_VERSION => false,
        found => return Err(CacheError::Schema { found }),
    };
    if converts {
        tx.execute_batch(&format!(
            "ALTER TABLE files RENAME TO files_v1;{CREATE_TABLES}"
        ))?;
        {
            let mut old =
                tx.prepare("SELECT key, size, mtime, algorithm, outcome FROM files_v1")?;
            let mut insert = tx.prepare("INSERT INTO files VALUES (?1, ?2, ?3, ?4, ?5, ?6)")?;
            let mut ids: HashMap<String, i64> = HashMap::new();
            let mut rows = old.query([])?;
            while let Some(row) = rows.next()? {
                let key = row.get_ref(0)?.as_str().unwrap_or_default();
                let algorithm = row.get_ref(3)?.as_str().unwrap_or_default();
                let (Some((dir, name)), Some(algorithm)) =
                    (key.rsplit_once('\\'), algorithm_from_name(algorithm))
                else {
                    continue;
                };
                let id = if let Some(id) = ids.get(dir) {
                    *id
                } else {
                    let id = ensure_dir(&tx, dir)?;
                    ids.insert(dir.to_owned(), id);
                    id
                };
                insert.execute(params![
                    id,
                    name,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    algorithm_code(algorithm),
                    row.get::<_, i64>(4)?
                ])?;
            }
        }
        tx.execute_batch("DROP TABLE files_v1;")?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    }
    tx.commit()?;
    // Best effort: without room for the copy the cache works the same, only larger.
    if converts {
        let _ = conn.execute_batch("VACUUM;");
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    }
    Ok(())
}

fn algorithm_from_name(name: &str) -> Option<Algorithm> {
    use clap::ValueEnum;
    Algorithm::value_variants()
        .iter()
        .copied()
        .find(|a| a.as_compact_arg() == name)
}

fn cached_from_columns(size: i64, mtime: i64, algorithm: i64, outcome: i64) -> Option<CachedFile> {
    Some(CachedFile {
        size: u64::try_from(size).ok()?,
        mtime: u64::try_from(mtime).ok()?,
        algorithm: algorithm_from_code(algorithm)?,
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
pub fn needs_compact(file: &ListedFile, cached: Option<&CachedFile>, algorithm: Algorithm) -> bool {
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

pub fn file_action(file: &ListedFile, cached: Option<&CachedFile>, algorithm: Algorithm) -> Action {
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

/// Splits `files` into consecutive batches whose paths fit in `budget` command-line units
/// (each path quoted, plus a separating space). A path longer than the budget gets a batch of
/// its own.
pub fn split_batches(files: &[ListedFile], budget: usize) -> Vec<Range<usize>> {
    let mut batches = Vec::new();
    let mut start = 0;
    let mut used = 0usize;
    for (idx, file) in files.iter().enumerate() {
        let cost = command_line_cost(file);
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
pub fn command_line_cost(file: &ListedFile) -> usize {
    file.path().as_os_str().encode_wide_len() + 3
}

trait EncodeWideLen {
    fn encode_wide_len(&self) -> usize;
}

impl EncodeWideLen for OsStr {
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

/// File name of a [`ListedFile::key`].
pub fn file_name_of(key: &str) -> &str {
    key.rsplit('\\').next().unwrap_or(key)
}

/// Keys of the file names `compact.exe` reported as failed, for [`batch_outcomes`]. `None` when a
/// name is not in the batch: the error cannot be tied to a file, so silence proves nothing.
/// `compact.exe` gives no folder, so every file of the batch with a failed name counts as failed.
pub fn failed_names<'a>(
    keys: &[String],
    names: impl IntoIterator<Item = &'a str>,
) -> Option<HashSet<String>> {
    let known: HashSet<&str> = keys.iter().map(|k| file_name_of(k)).collect();
    names
        .into_iter()
        .map(|name| name_key(OsStr::new(name)))
        .map(|name| known.contains(name.as_str()).then_some(name))
        .collect()
}

/// Outcome of each file of a batch from what `compact.exe` printed. `reported` maps the key of
/// each file it printed to `(original, compressed)` bytes. A file it did not print was skipped
/// as already compressed, unless its name is in `failed` ([`failed_names`]). With `None` the batch
/// vouches for no silent file: those are not recorded and go again next run.
pub fn batch_outcomes(
    keys: &[String],
    reported: &HashMap<String, (u64, u64)>,
    failed: Option<&HashSet<String>>,
) -> Vec<Option<Outcome>> {
    keys.iter()
        .map(|key| match reported.get(key) {
            Some(&(original, compressed)) if compressed < original => Some(Outcome::Compressed),
            Some(_) => Some(Outcome::Incompressible),
            None => failed
                .filter(|names| !names.contains(file_name_of(key)))
                .map(|_| Outcome::AlreadyCompressed),
        })
        .collect()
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

    const LZX: Algorithm = Algorithm::Lzx;
    const XPRESS4K: Algorithm = Algorithm::Xpress4k;

    fn options(algorithm: Algorithm) -> ScanOptions {
        ScanOptions {
            algorithm,
            recursive: true,
            skip_reparse: true,
            rescan: false,
        }
    }

    fn listed(path: &str, size: u64, mtime: u64) -> ListedFile {
        ListedFile::new(Path::new(path), size, mtime)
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
        assert_eq!(cache.record(&files, &outcomes, LZX).unwrap(), 3);

        let under = cache.entries_under(r"c:\songs").unwrap();
        assert_eq!(under.len(), 2, "c:\\songs2 is a sibling, not a child");
        let ogg = &under[r"c:\songs\a\song.ogg"];
        assert_eq!((ogg.size, ogg.mtime), (100, 7));
        assert_eq!(ogg.outcome, Outcome::Incompressible);
        assert_eq!(ogg.algorithm, LZX);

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
            .record(&old, &[Some(Outcome::Incompressible); 3], LZX)
            .unwrap();
        let now = vec![
            listed(r"C:\S\same.ogg", 100, 1),
            listed(r"C:\S\edited.ini", 12, 2),
            listed(r"C:\S\new.chart", 7, 3),
        ];
        let classify = |algorithm: Algorithm, rescan: bool| {
            let (mut scan, mut stale) = (Scan::default(), Stale::default());
            let opts = ScanOptions {
                rescan,
                ..options(algorithm)
            };
            cache
                .classify_dir(r"c:\s", now.clone(), opts, &mut scan, &mut stale)
                .unwrap()
                .expect("the folder has a row");
            let stale: Vec<String> = stale.files.into_iter().map(|(_, name)| name).collect();
            (scan, stale)
        };
        let (got, stale) = classify(LZX, false);
        assert_eq!(got.pending, now[1..]);
        assert_eq!(got.unchanged, 1);
        assert_eq!(stale, vec!["deleted.png".to_owned()]);

        assert_eq!(classify(LZX, true).0.pending, now);
        let (other_alg, _) = classify(XPRESS4K, false);
        assert_eq!(other_alg.unchanged, 0);
        assert!(
            other_alg.recompress.is_empty(),
            "incompressible files need no /F"
        );

        cache
            .record(&now[..1], &[Some(Outcome::Compressed)], LZX)
            .unwrap();
        let (switched, _) = classify(XPRESS4K, false);
        assert_eq!(switched.recompress, now[..1]);
        assert_eq!(switched.pending, now[1..]);
    }

    #[test]
    fn unrecorded_outcomes_are_not_written() {
        let cache = FileCache::open_in_memory().unwrap();
        let files = vec![listed(r"C:\x\a.bin", 1, 1), listed(r"C:\x\b.bin", 1, 1)];
        let written = cache
            .record(&files, &[Some(Outcome::Compressed), None], LZX)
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
            .record(&files, &[Some(Outcome::Compressed); 2], LZX)
            .unwrap();
        cache.forget_under(r"c:\a").unwrap();
        let left = cache.entries_under("c:").unwrap();
        assert_eq!(left.keys().collect::<Vec<_>>(), [r"c:\ab\2"]);
        cache.forget_under(r"c:\ab").unwrap();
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
        // The layout may change between the first check and the lock of the conversion.
        assert!(matches!(
            upgrade_from_v1(&mut Connection::open(&old).unwrap()),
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
                    LZX,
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
            algorithm: LZX,
            outcome: Outcome::Incompressible,
        };
        assert!(!needs_compact(&file, Some(&same), LZX));
        assert!(needs_compact(&file, None, LZX));
        assert!(needs_compact(&file, Some(&same), XPRESS4K));
        // Not compressed under LZX: a plain compact tries the new algorithm.
        assert_eq!(file_action(&file, Some(&same), XPRESS4K), Action::Compact);
        for outcome in [Outcome::Compressed, Outcome::AlreadyCompressed] {
            let compressed = CachedFile { outcome, ..same };
            assert_eq!(
                file_action(&file, Some(&compressed), XPRESS4K),
                Action::Recompress,
                "{outcome:?}"
            );
            assert_eq!(file_action(&file, Some(&compressed), LZX), Action::Skip);
            let written = CachedFile {
                mtime: 6,
                ..compressed
            };
            assert_eq!(
                file_action(&file, Some(&written), XPRESS4K),
                Action::Compact
            );
        }
        let resized = CachedFile { size: 11, ..same };
        assert!(needs_compact(&file, Some(&resized), LZX));
        let rewritten = CachedFile { mtime: 6, ..same };
        assert!(needs_compact(&file, Some(&rewritten), LZX));
    }

    #[test]
    fn folder_keys_survive_odd_roots() {
        for (path, key) in [
            (r"C:\", "c:"),
            ("C:", "c:"),
            ("", ""),
            (r"C:\Foo\", r"c:\foo"),
        ] {
            assert_eq!(ListedDir::new(PathBuf::from(path)).key, key, "{path:?}");
        }
    }

    #[test]
    fn keys_match_the_full_path_normalization() {
        for path in [r"C:\file.TXT", r"C:\Foo \Bar\name.ext ", r"\\?\C:\Foo\x"] {
            assert_eq!(listed(path, 1, 1).key(), normalize_path_key(path), "{path}");
        }
        assert_eq!(
            listed(r"C:\Dir\file", 1, 1).path(),
            Path::new(r"C:\Dir\file")
        );
    }

    #[test]
    fn upgrades_layout_1_and_keeps_every_entry() {
        let dir = std::env::temp_dir().join(format!("compact_cache_v1_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(CACHE_FILENAME);
        assert!(!needs_upgrade(&path), "a missing file is not created");
        assert!(!path.exists());
        Connection::open(&path)
            .unwrap()
            .execute_batch(&format!(
                r"PRAGMA application_id = {APPLICATION_ID}; PRAGMA user_version = 1;
                 CREATE TABLE files (key TEXT PRIMARY KEY, size INTEGER NOT NULL,
                     mtime INTEGER NOT NULL, algorithm TEXT NOT NULL, outcome INTEGER NOT NULL
                 ) WITHOUT ROWID;
                 INSERT INTO files VALUES
                     ('c:\a\1.bin', 10, 5, 'LZX', 1), ('c:\a\b\2.bin', 11, 6, 'XPRESS4K', 2),
                     ('c:\a\3.bin', 12, 7, 'LZX', 3), ('c:\root.bin', 13, 8, 'XPRESS16K', 1),
                     ('c:\a\odd.bin', 1, 1, 'ZIP', 1);"
            ))
            .unwrap();
        assert!(needs_upgrade(&path));

        let cache = FileCache::open(&path).unwrap();
        let entries = cache.entries_under("c:").unwrap();
        assert_eq!(entries.len(), 4, "the unknown algorithm is dropped");
        assert_eq!(
            entries[r"c:\a\b\2.bin"],
            CachedFile {
                size: 11,
                mtime: 6,
                algorithm: XPRESS4K,
                outcome: Outcome::Incompressible,
            }
        );
        assert_eq!(entries[r"c:\a\3.bin"].outcome, Outcome::AlreadyCompressed);
        assert_eq!(entries[r"c:\root.bin"].algorithm, Algorithm::Xpress16k);
        drop(cache);
        assert!(!needs_upgrade(&path));
        let again = FileCache::open(&path).unwrap();
        assert_eq!(again.entries_under("c:").unwrap().len(), 4);
        drop(again);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn batch_outcomes_trust_silence_only_in_a_clean_batch() {
        let reported: HashMap<String, (u64, u64)> = [
            (r"c:\x\text.log".to_owned(), (1000, 100)),
            (r"c:\x\song.ogg".to_owned(), (500, 500)),
        ]
        .into_iter()
        .collect();
        let keys = [r"c:\x\text.log", r"c:\x\song.ogg", r"c:\x\done.bin"].map(str::to_owned);
        assert_eq!(
            batch_outcomes(&keys, &reported, Some(&HashSet::new())),
            vec![
                Some(Outcome::Compressed),
                Some(Outcome::Incompressible),
                Some(Outcome::AlreadyCompressed),
            ]
        );
        assert_eq!(batch_outcomes(&keys, &reported, None)[2], None);
    }

    #[test]
    fn a_failed_file_does_not_taint_the_rest_of_the_batch() {
        let keys = [r"c:\x\done.bin", r"c:\x\locked.db", r"c:\y\locked.db"].map(str::to_owned);
        let failed = failed_names(&keys, ["Locked.db"]);
        assert_eq!(
            batch_outcomes(&keys, &HashMap::new(), failed.as_ref()),
            vec![Some(Outcome::AlreadyCompressed), None, None]
        );
        assert_eq!(failed_names(&keys, ["Locked.db", "other.db"]), None);
    }

    #[test]
    fn scan_lists_files_prunes_gone_ones_and_cuts_on_cancel() {
        let base = std::env::temp_dir().join(format!("compact_walk_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("sub").join("deep")).unwrap();
        std::fs::write(base.join("top.txt"), b"abc").unwrap();
        std::fs::write(base.join("sub").join("mid.txt"), b"abcd").unwrap();
        std::fs::write(base.join("sub").join("deep").join("low.txt"), b"x").unwrap();

        let cache = FileCache::open_in_memory().unwrap();
        let token = CancellationToken::new();
        let scan = |root: &Path, recursive: bool| {
            let opts = ScanOptions {
                recursive,
                ..options(LZX)
            };
            cache.scan_folder(root, opts, &token)
        };
        let deep = scan(&base, true).unwrap().unwrap();
        assert_eq!(deep.pending.len(), 3);
        assert_eq!(deep.directories, 3);
        let top = deep
            .pending
            .iter()
            .find(|f| f.path().ends_with("top.txt"))
            .unwrap();
        assert_eq!(top.size, 3);
        assert!(top.mtime > 0);
        cache
            .record(&deep.pending, &[Some(Outcome::Compressed); 3], LZX)
            .unwrap();

        let again = scan(&base, true).unwrap().unwrap();
        assert_eq!((again.unchanged, again.pending.len()), (3, 0));
        let flat = scan(&base, false).unwrap().unwrap();
        assert_eq!(flat.unchanged, 1);
        let root_key = normalize_path_key(&base.to_string_lossy());
        let cached = || cache.entries_under(&root_key).unwrap().len();
        assert_eq!(cached(), 3, "a flat scan does not vouch for the subfolders");

        // A file and a whole folder that are gone leave the cache.
        std::fs::remove_file(base.join("top.txt")).unwrap();
        std::fs::remove_dir_all(base.join("sub").join("deep")).unwrap();
        assert!(scan(&base, false).unwrap().unwrap().prune_error.is_none());
        assert_eq!(cached(), 2);
        scan(&base, true).unwrap().unwrap();
        assert_eq!(cached(), 1);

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
        let with_long = scan(&base, true).unwrap().unwrap();
        assert_eq!(with_long.pending.len(), 1, "the 259-unit path stays");
        assert_eq!(with_long.too_long, 1);
        assert_eq!(
            with_long.first_too_long.as_deref(),
            Some(long_path.as_path())
        );

        assert!(matches!(
            scan(&base.join("missing"), true),
            Err(ScanError::Folder)
        ));
        token.cancel();
        assert!(scan(&base, true).unwrap().is_none());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn batches_respect_the_budget() {
        let files: Vec<ListedFile> = (0..10)
            .map(|i| listed(&format!(r"C:\folder\file{i}.bin"), 1, 1))
            .collect();
        let cost = command_line_cost(&files[0]);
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
                        .map(command_line_cost)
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
                let cached = CachedFile { size, mtime, algorithm: LZX, outcome };
                prop_assert!(!needs_compact(&file, Some(&cached), LZX));
                prop_assert_eq!(Outcome::from_code(outcome.code()), Some(outcome));
            }
        }
    }
}
