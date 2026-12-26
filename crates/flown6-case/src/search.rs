//! Search indexes of a case index in files of their own (ADR 0083).
//!
//! ```text
//! fall.index.db            case index (tables, derived structures)
//! fall.index.db.fts        full-text index `artifacts_fts` of all records
//! fall.index.db.content    optional content index `artifacts_trigram` (ADR 0067), part 0
//! fall.index.db.content.1  … further parts of the content index
//! ```
//!
//! Building an FTS5 index is the most expensive single step of the case index and runs on one
//! core; inside the index file it has to wait for the copying and blocks the indexes after it.
//! In files of their own, the search indexes are built by threads of their own, straight from
//! the exhibits' case files, while the main thread copies the tables and builds the indexes.
//!
//! - Both tables are contentless FTS5 tables (`content=''`): an external-content table cannot
//!   refer to a table in another database file. The viewer only reads `rowid` of the hits and
//!   takes the record from `artifacts`; nothing reads column values of the search tables.
//! - A connection to the case index gets the files attached read-only ([`attach`]) as
//!   `search_fts` and `search_content`; unqualified table names in queries then find them like
//!   tables of the index itself.
//! - The files belong to exactly one state of the index: `meta.search_files` of the index and
//!   `side_meta.token` of each file carry the same random token, renewed on every build. A file
//!   with another token is not attached; a missing or foreign full-text file makes the index
//!   stale ([`crate::fall::Fall::index_plan`]).
//! - The content index is by far the most expensive of them on real data (trigrams of every
//!   character of every record). It is split into parts ([`content_parts`], at most
//!   [`MAX_PARTS`]): blocks of [`BLOCK`] record IDs go to the parts in turn, each part is a file
//!   written by its own thread. A query asks all parts ([`content_match_sql`]).
//! - A case index of an older version has the search tables inside the index file. It is read
//!   and appended to as before; a rebuild writes the files.

use crate::{CaseError, Result};
use rusqlite::{Connection, OptionalExtension, params};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Key in `meta` of the case index: token of the search files that belong to this state.
pub const META_TOKEN: &str = "search_files";

/// One of the search indexes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Full-text index (`artifacts_fts`).
    Fts,
    /// Content index (`artifacts_trigram`, ADR 0067).
    Content,
}

/// Most parts a content index can have (each one is an attached database of every connection;
/// SQLite allows ten).
pub const MAX_PARTS: usize = 4;
/// Record IDs per block; the blocks go to the parts of the content index in turn.
pub const BLOCK: i64 = 4096;

/// One search file: the full text, or one part of the content index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Side {
    pub kind: Kind,
    /// Part of the content index (0 for the full text).
    pub part: usize,
}

impl Kind {
    pub fn table(self) -> &'static str {
        match self {
            Kind::Fts => "artifacts_fts",
            Kind::Content => crate::derived::CONTENT_INDEX,
        }
    }

    /// `fold`: the full text folds German spellings ([`crate::fold`]); no effect on the
    /// content index (substring search, checked with `LIKE`).
    fn ddl(self, fold: bool) -> String {
        match self {
            Kind::Fts if fold => format!(
                "CREATE VIRTUAL TABLE IF NOT EXISTS artifacts_fts USING fts5(data, content='', {})",
                crate::fold::FTS_TOKENIZE
            ),
            Kind::Fts => {
                "CREATE VIRTUAL TABLE IF NOT EXISTS artifacts_fts USING fts5(data, content='')"
                    .into()
            }
            Kind::Content => "CREATE VIRTUAL TABLE IF NOT EXISTS artifacts_trigram USING fts5(\
                 data, content='', tokenize='trigram', detail='none')"
                .into(),
        }
    }

    /// Settings while building: large buffer; the full text without intermediate merges (as in
    /// the writer), the content index with them (the filter reads all segments of a trigram).
    fn tune(self) -> &'static str {
        match self {
            Kind::Fts => {
                "INSERT INTO artifacts_fts(artifacts_fts, rank) VALUES ('hashsize', 67108864); \
                 INSERT INTO artifacts_fts(artifacts_fts, rank) VALUES ('automerge', 0);"
            }
            Kind::Content => {
                "INSERT INTO artifacts_trigram(artifacts_trigram, rank) VALUES ('hashsize', 67108864);"
            }
        }
    }
}

impl Side {
    pub const FTS: Side = Side {
        kind: Kind::Fts,
        part: 0,
    };

    pub fn content(part: usize) -> Side {
        Side {
            kind: Kind::Content,
            part,
        }
    }

    /// Suffix of the file next to the case index.
    pub fn suffix(self) -> String {
        match (self.kind, self.part) {
            (Kind::Fts, _) => ".fts".into(),
            (Kind::Content, 0) => ".content".into(),
            (Kind::Content, n) => format!(".content.{n}"),
        }
    }

    /// Schema name under which the file is attached.
    pub fn schema(self) -> String {
        match (self.kind, self.part) {
            (Kind::Fts, _) => "search_fts".into(),
            (Kind::Content, 0) => "search_content".into(),
            (Kind::Content, n) => format!("search_content_{n}"),
        }
    }

    /// Does the record `id` belong into this file, with a content index of `parts` parts?
    fn holds(self, id: i64, parts: usize) -> bool {
        parts <= 1 || ((id - 1) / BLOCK).rem_euclid(parts as i64) == self.part as i64
    }
}

/// All search files a case index can have (existing or not): for removing, moving, copying.
pub fn all() -> Vec<Side> {
    let mut v = vec![Side::FTS];
    v.extend((0..MAX_PARTS).map(Side::content));
    v
}

/// Number of parts for a new content index: one thread each, two cores stay for the copying
/// and the full text.
pub fn content_parts() -> usize {
    // `FLOWN6_CONTENT_PARTS` overrides (measurements, tests).
    if let Some(n) = std::env::var("FLOWN6_CONTENT_PARTS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
    {
        return n.clamp(1, MAX_PARTS);
    }
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .saturating_sub(2)
        .clamp(1, MAX_PARTS)
}

/// Path of a search file of the case index `index`.
pub fn path(index: &Path, side: Side) -> PathBuf {
    let mut s = index.as_os_str().to_owned();
    s.push(side.suffix());
    PathBuf::from(s)
}

/// Token of the search files of an open case index; `None`: the index keeps its search tables
/// inside (older version, or a case file of an exhibit).
pub fn token(conn: &Connection) -> Option<String> {
    crate::meta(conn, META_TOKEN).filter(|t| !t.is_empty())
}

/// A new random token.
pub(crate) fn new_token() -> String {
    let mut b = [0u8; 16];
    if getrandom::fill(&mut b).is_err() {
        // No random source: time and address are enough to tell two builds apart.
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        b.copy_from_slice(&t.to_le_bytes());
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Removes a search file with its journal.
pub(crate) fn remove(index: &Path, side: Side) -> std::io::Result<()> {
    let p = path(index, side);
    for suffix in ["", "-journal", "-wal", "-shm"] {
        let mut s = p.as_os_str().to_owned();
        s.push(suffix);
        let f = PathBuf::from(s);
        if f.exists() {
            std::fs::remove_file(&f)?;
        }
    }
    Ok(())
}

fn is_attached(conn: &Connection, side: Side) -> bool {
    conn.query_row(
        "SELECT 1 FROM pragma_database_list WHERE name = ?1",
        [side.schema()],
        |_| Ok(()),
    )
    .optional()
    .ok()
    .flatten()
    .is_some()
}

fn detach(conn: &Connection, side: Side) {
    let _ = conn.execute_batch(&format!("DETACH DATABASE {}", side.schema()));
}

/// Attaches the search file `side` of the case index `index` to its connection `conn`, read-only.
/// `true` if it is attached afterwards. Not attached: the index keeps its search tables inside,
/// the file is missing or belongs to another state of the index.
fn attach_side(conn: &Connection, index: &Path, side: Side) -> bool {
    if is_attached(conn, side) {
        return true;
    }
    let Some(token) = token(conn) else {
        return false;
    };
    let file = path(index, side);
    if !file.is_file() {
        return false;
    }
    let abs = std::path::absolute(&file).unwrap_or(file);
    let schema = side.schema();
    // Without `immutable`: the content index is completed in the background while the index
    // is open.
    if conn
        .execute(
            &format!("ATTACH DATABASE ?1 AS {schema}"),
            [crate::fall::sqlite_uri(&abs, false)],
        )
        .is_err()
    {
        return false;
    }
    let ok = conn
        .query_row(
            &format!(
                "SELECT (SELECT value FROM {schema}.side_meta WHERE key = 'token') = ?1 \
                 AND EXISTS (SELECT 1 FROM {schema}.sqlite_master WHERE name = ?2)"
            ),
            params![token, side.kind.table()],
            |r| r.get::<_, Option<bool>>(0),
        )
        .ok()
        .flatten()
        .unwrap_or(false);
    if !ok {
        detach(conn, side);
    }
    ok
}

/// Number of parts the attached content index says it has.
fn attached_parts(conn: &Connection) -> usize {
    conn.query_row(
        &format!(
            "SELECT value FROM {}.side_meta WHERE key = 'parts'",
            Side::content(0).schema()
        ),
        [],
        |r| r.get::<_, String>(0),
    )
    .ok()
    .and_then(|v| v.parse().ok())
    .unwrap_or(1)
}

/// Attaches all parts of the content index; `None` (and none attached) unless all are there.
fn attach_content(conn: &Connection, index: &Path) -> Option<usize> {
    if !attach_side(conn, index, Side::content(0)) {
        return None;
    }
    let parts = attached_parts(conn);
    let ok = (1..=MAX_PARTS).contains(&parts)
        && (1..parts).all(|k| attach_side(conn, index, Side::content(k)));
    if !ok {
        for k in 0..MAX_PARTS {
            if is_attached(conn, Side::content(k)) {
                detach(conn, Side::content(k));
            }
        }
        return None;
    }
    Some(parts)
}

/// Attaches the search files of the case index `index` to its connection `conn`. Does nothing
/// for a case file or an index with the search tables inside.
pub fn attach(conn: &Connection, index: &Path) {
    if token(conn).is_none() {
        return;
    }
    attach_side(conn, index, Side::FTS);
    attach_content(conn, index);
}

/// File of the main database of a connection.
fn main_path(conn: &Connection) -> Option<PathBuf> {
    conn.path().filter(|p| !p.is_empty()).map(PathBuf::from)
}

/// State of the content index in its own files for the open case index `conn` (attached now if
/// it was not yet, e.g. built after the connection was opened): records indexed up to ID, the
/// lowest of its parts. `None`: no such files for this state of the index.
pub(crate) fn content_upto(conn: &Connection) -> Option<i64> {
    token(conn)?;
    let parts = if is_attached(conn, Side::content(0)) {
        attached_parts(conn)
    } else {
        attach_content(conn, &main_path(conn)?)?
    };
    let mut upto = i64::MAX;
    for k in 0..parts {
        let schema = Side::content(k).schema();
        // A part can be gone again (switched off while this connection had the file open).
        let v = conn
            .query_row(
                &format!(
                    "SELECT (SELECT value FROM {schema}.side_meta WHERE key = 'upto') \
                     FROM {schema}.sqlite_master WHERE name = ?1"
                ),
                [Kind::Content.table()],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()
            .ok()
            .flatten()?;
        upto = upto.min(v.and_then(|v| v.parse().ok()).unwrap_or(0));
    }
    Some(upto)
}

/// Subquery "record IDs whose content index entry matches", with one parameter (the FTS5
/// query): `a.id IN (<this>)`. With the content index in several files it asks every part.
pub fn content_match_sql(conn: &Connection) -> String {
    let table = Kind::Content.table();
    let parts = if token(conn).is_some() && is_attached(conn, Side::content(0)) {
        attached_parts(conn)
    } else {
        0
    };
    if parts <= 1 {
        return format!("SELECT rowid FROM {table} WHERE {table} MATCH ?");
    }
    let each: Vec<String> = (0..parts)
        .map(|k| {
            format!(
                "SELECT rowid FROM {}.{table}, q WHERE {table} MATCH q.m",
                Side::content(k).schema()
            )
        })
        .collect();
    format!("WITH q(m) AS (SELECT ?) {}", each.join(" UNION ALL "))
}

/// [`content_match_sql`] per part of a content index kept in several files (one parameter
/// each): the parts can be looked up at the same time. Empty for a content index in one place.
pub fn content_match_parts(conn: &Connection) -> Vec<String> {
    let table = Kind::Content.table();
    let parts = if token(conn).is_some() && is_attached(conn, Side::content(0)) {
        attached_parts(conn)
    } else {
        0
    };
    if parts <= 1 {
        return vec![];
    }
    (0..parts)
        .map(|k| {
            format!(
                "SELECT rowid FROM {}.{table} WHERE {table} MATCH ?",
                Side::content(k).schema()
            )
        })
        .collect()
}

/// What a search file says about itself.
struct SideState {
    token: String,
    upto: i64,
    parts: usize,
}

fn side_state(index: &Path, side: Side) -> Option<SideState> {
    let file = path(index, side);
    if !file.is_file() {
        return None;
    }
    let abs = std::path::absolute(&file).unwrap_or(file);
    let c = Connection::open_with_flags(
        crate::fall::sqlite_uri(&abs, false),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
            | rusqlite::OpenFlags::SQLITE_OPEN_URI
            | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    crate::untrusted_schema(&c).ok()?;
    let get = |k: &str| -> Option<String> {
        c.query_row("SELECT value FROM side_meta WHERE key = ?1", [k], |r| {
            r.get(0)
        })
        .ok()
    };
    let has: Option<i64> = c
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE name = ?1",
            [side.kind.table()],
            |r| r.get(0),
        )
        .optional()
        .ok()?;
    has?;
    Some(SideState {
        token: get("token")?,
        upto: get("upto")?.parse().ok()?,
        parts: get("parts").and_then(|v| v.parse().ok()).unwrap_or(1),
    })
}

/// Does the full-text file of the case index `index` fold German spellings ([`crate::fold`])?
/// `None` if there is no such file or it is unreadable.
pub fn fts_folds(index: &Path) -> Option<bool> {
    let file = path(index, Side::FTS);
    if !file.is_file() {
        return None;
    }
    let abs = std::path::absolute(&file).unwrap_or(file);
    let c = Connection::open_with_flags(
        crate::fall::sqlite_uri(&abs, false),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
            | rusqlite::OpenFlags::SQLITE_OPEN_URI
            | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    crate::untrusted_schema(&c).ok()?;
    let sql: String = c
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [Kind::Fts.table()],
            |r| r.get(0),
        )
        .ok()?;
    Some(crate::fold::is_folding_sql(&sql))
}

/// Token, "records indexed up to ID" and number of parts of a search index; for the content
/// index only if all its parts are there and agree (the lowest "up to" counts). `None` if it
/// is missing or unreadable.
pub fn state(index: &Path, kind: Kind) -> Option<(String, i64, usize)> {
    match kind {
        Kind::Fts => side_state(index, Side::FTS).map(|s| (s.token, s.upto, 1)),
        Kind::Content => {
            let first = side_state(index, Side::content(0))?;
            if !(1..=MAX_PARTS).contains(&first.parts) {
                return None;
            }
            let mut upto = first.upto;
            for k in 1..first.parts {
                let s = side_state(index, Side::content(k))?;
                if s.token != first.token || s.parts != first.parts {
                    return None;
                }
                upto = upto.min(s.upto);
            }
            Some((first.token, upto, first.parts))
        }
    }
}

/// Opens a search file for writing and creates what is missing. `fast`: without journal and
/// sync (a build that is repeated as a whole if it is interrupted).
fn open_side(
    file: &Path,
    kind: Kind,
    page_size: u32,
    fast: bool,
    fold: bool,
) -> Result<Connection> {
    let fresh = !file.is_file();
    let conn = Connection::open(file)?;
    crate::untrusted_schema(&conn)?;
    conn.busy_timeout(std::time::Duration::from_secs(30))?;
    if fresh {
        conn.execute_batch(&format!("PRAGMA page_size = {page_size};"))?;
    }
    if fast {
        conn.execute_batch(
            "PRAGMA journal_mode = OFF; PRAGMA synchronous = OFF; PRAGMA locking_mode = EXCLUSIVE;",
        )?;
    }
    conn.execute_batch("PRAGMA cache_size = -131072; PRAGMA temp_store = MEMORY;")?;
    conn.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS side_meta (key TEXT PRIMARY KEY, value TEXT) WITHOUT ROWID; {};",
        kind.ddl(fold)
    ))?;
    conn.execute_batch(kind.tune())?;
    Ok(conn)
}

fn set(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO side_meta(key, value) VALUES (?1, ?2)",
        params![key, value],
    )?;
    Ok(())
}

fn upto_of(conn: &Connection) -> i64 {
    conn.query_row("SELECT value FROM side_meta WHERE key = 'upto'", [], |r| {
        r.get::<_, String>(0)
    })
    .ok()
    .and_then(|v| v.parse().ok())
    .unwrap_or(0)
}

/// One search file to write while the case index is built.
pub(crate) struct Job {
    pub side: Side,
    /// Number of parts of the content index (1 for the full text).
    pub parts: usize,
    /// The index being written; the file lies next to it.
    pub index: PathBuf,
    /// Existing index whose search file is taken over first (append next to an open index).
    pub copy_from: Option<PathBuf>,
    /// Highest record ID of the existing content; the file must reach exactly up to it,
    /// otherwise nothing is appended here ([`run`] returns what the file covers).
    pub base: i64,
    /// Case files of the new exhibits with the amount their record IDs are shifted by.
    pub sources: Vec<(PathBuf, i64)>,
    /// Highest record ID after the build.
    pub upto: i64,
    pub token: String,
    pub page_size: u32,
    /// The full text folds German spellings ([`crate::fold`]); used when the file is created
    /// (an existing file keeps its tokenizer).
    pub fold: bool,
}

/// Failure of a [`Job`]; `source`: index of the exhibit in `sources` whose case file could not
/// be read (damaged, ADR 0065).
pub(crate) struct JobError {
    pub source: Option<usize>,
    pub error: CaseError,
}

impl From<CaseError> for JobError {
    fn from(error: CaseError) -> JobError {
        JobError {
            source: None,
            error,
        }
    }
}

impl From<rusqlite::Error> for JobError {
    fn from(e: rusqlite::Error) -> JobError {
        CaseError::from(e).into()
    }
}

impl From<std::io::Error> for JobError {
    fn from(e: std::io::Error) -> JobError {
        CaseError::from(e).into()
    }
}

/// Writes the records of the new exhibits into a search file, read straight from their case
/// files. Returns the highest record ID the file covers afterwards (less than `job.upto` if
/// the existing file did not reach `job.base`: the caller completes it from the finished index,
/// [`complete`]). `cancel` stops between records with an error.
pub(crate) fn run(
    job: &Job,
    cancel: &AtomicBool,
    outer: Option<&AtomicBool>,
) -> std::result::Result<i64, JobError> {
    // Stopped by the other threads (an error there) or by the caller (build cancelled).
    let halted =
        || cancel.load(Ordering::Relaxed) || outer.is_some_and(|o| o.load(Ordering::Relaxed));
    let stopped = || JobError::from(CaseError::Other("build of the search index stopped".into()));
    let mut steps = crate::derived::Steps::new();
    let file = path(&job.index, job.side);
    if let Some(from) = &job.copy_from {
        let src = path(from, job.side);
        remove(&job.index, job.side)?;
        if src.is_file() {
            std::fs::copy(&src, &file)?;
        }
    } else if job.base == 0 {
        remove(&job.index, job.side)?;
    }
    let conn = open_side(&file, job.side.kind, job.page_size, true, job.fold)?;
    let covered = upto_of(&conn);
    conn.execute_batch("BEGIN")?;
    set(&conn, "token", &job.token)?;
    set(&conn, "parts", &job.parts.to_string())?;
    let mut reached = covered;
    if covered == job.base {
        let table = job.side.kind.table();
        let mut add = conn.prepare(&format!("INSERT INTO {table}(rowid, data) VALUES (?1, ?2)"))?;
        for (i, (case, offset)) in job.sources.iter().enumerate() {
            let fail = |e: rusqlite::Error| JobError {
                source: Some(i),
                error: e.into(),
            };
            let src = Connection::open_with_flags(
                crate::fall::read_only_uri(case),
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                    | rusqlite::OpenFlags::SQLITE_OPEN_URI
                    | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .map_err(fail)?;
            crate::untrusted_schema(&src).map_err(fail)?;
            src.execute_batch("PRAGMA mmap_size = 68719476736;")
                .map_err(fail)?;
            let max: i64 = src
                .query_row("SELECT coalesce(max(id), 0) FROM artifacts", [], |r| {
                    r.get(0)
                })
                .map_err(fail)?;
            let mut read = src
                .prepare("SELECT id, data FROM artifacts WHERE id BETWEEN ?1 AND ?2 ORDER BY id")
                .map_err(fail)?;
            // The ID ranges of this exhibit that belong into this file: everything, or every
            // `parts`-th block of the IDs as they are in the index.
            let mut from = 1i64;
            while from <= max {
                let to = if job.parts <= 1 {
                    max
                } else {
                    let block_end = ((from + offset - 1) / BLOCK + 1) * BLOCK - offset;
                    block_end.min(max)
                };
                if job.side.holds(from + offset, job.parts) {
                    let mut rows = read.query([from, to]).map_err(fail)?;
                    let mut n = 0u32;
                    while let Some(r) = rows.next().map_err(fail)? {
                        let id: i64 = r.get(0).map_err(fail)?;
                        let data =
                            rusqlite::types::ToSqlOutput::Borrowed(r.get_ref(1).map_err(fail)?);
                        add.execute(params![id + offset, data])?;
                        n = n.wrapping_add(1);
                        if n.is_multiple_of(4096) && halted() {
                            return Err(stopped());
                        }
                    }
                }
                if halted() {
                    return Err(stopped());
                }
                from = to + 1;
            }
        }
        drop(add);
        reached = job.upto;
        set(&conn, "upto", &reached.to_string())?;
    }
    conn.execute_batch("COMMIT; PRAGMA journal_mode = DELETE;")?;
    conn.close().map_err(|(_, e)| CaseError::Sql(e))?;
    // Written without sync: on the disk before the index names it (like the index itself).
    crate::writer::sync_file(&file)?;
    steps.done(&format!("search file {} (own thread)", job.side.suffix()));
    Ok(reached)
}

/// Search files being written by threads of their own while the case index is built. Dropping
/// it stops the threads and waits for them.
pub(crate) struct Jobs {
    cancel: Arc<AtomicBool>,
    threads: Vec<(
        Side,
        std::thread::JoinHandle<std::result::Result<i64, JobError>>,
    )>,
}

impl Jobs {
    /// `outer`: the caller's cancellation (the whole build is cancelled).
    pub(crate) fn start(jobs: Vec<Job>, outer: Option<Arc<AtomicBool>>) -> Jobs {
        let cancel = Arc::new(AtomicBool::new(false));
        let threads = jobs
            .into_iter()
            .map(|job| {
                let cancel = cancel.clone();
                let outer = outer.clone();
                (
                    job.side,
                    std::thread::spawn(move || run(&job, &cancel, outer.as_deref())),
                )
            })
            .collect();
        Jobs { cancel, threads }
    }

    /// Waits for the threads: the highest record ID the full text and the content index (the
    /// lowest of its parts; `None` if it was not built) cover.
    pub(crate) fn finish(mut self) -> std::result::Result<(Option<i64>, Option<i64>), JobError> {
        let (mut fts, mut content): (Option<i64>, Option<i64>) = (None, None);
        let mut first = None;
        for (side, t) in std::mem::take(&mut self.threads) {
            match t.join() {
                Ok(Ok(upto)) => match side.kind {
                    Kind::Fts => fts = Some(upto),
                    Kind::Content => content = Some(content.map_or(upto, |c| c.min(upto))),
                },
                Ok(Err(e)) => {
                    // The others need not finish.
                    self.cancel.store(true, Ordering::Relaxed);
                    first.get_or_insert(e);
                }
                Err(_) => {
                    self.cancel.store(true, Ordering::Relaxed);
                    first.get_or_insert(JobError::from(CaseError::Other(
                        "thread of the search index cancelled".into(),
                    )));
                }
            }
        }
        match first {
            Some(e) => Err(e),
            None => Ok((fts, content)),
        }
    }
}

impl Drop for Jobs {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        for (_, t) in std::mem::take(&mut self.threads) {
            let _ = t.join();
        }
    }
}

/// One part of [`complete`]: adds what the part lacks, chunk by chunk.
#[allow(clippy::too_many_arguments)]
fn complete_part(
    index: &Path,
    side: Side,
    parts: usize,
    token: &str,
    page_size: u32,
    chunk: i64,
    done: &std::sync::atomic::AtomicI64,
    stop: &AtomicBool,
) -> Result<()> {
    let file = path(index, side);
    let conn = open_side(&file, side.kind, page_size, chunk == 0, false)?;
    let abs = std::path::absolute(index).unwrap_or_else(|_| index.to_path_buf());
    conn.execute(
        "ATTACH DATABASE ?1 AS idx",
        [crate::fall::sqlite_uri(&abs, false)],
    )?;
    set(&conn, "token", token)?;
    set(&conn, "parts", &parts.to_string())?;
    let max: i64 = conn.query_row("SELECT coalesce(max(id), 0) FROM idx.artifacts", [], |r| {
        r.get(0)
    })?;
    let mut upto = upto_of(&conn);
    let table = side.kind.table();
    let mine = if parts <= 1 {
        String::new()
    } else {
        format!(" AND ((id - 1) / {BLOCK}) % {parts} = {}", side.part)
    };
    while upto < max && !stop.load(Ordering::Relaxed) {
        let to = if chunk > 0 {
            (upto + chunk).min(max)
        } else {
            max
        };
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let r = conn
            .execute(
                &format!(
                    "INSERT INTO {table}(rowid, data) \
                     SELECT id, data FROM idx.artifacts WHERE id > ?1 AND id <= ?2{mine}"
                ),
                [upto, to],
            )
            .map_err(CaseError::from)
            .and_then(|_| set(&conn, "upto", &to.to_string()));
        if let Err(e) = r {
            let _ = conn.execute_batch("ROLLBACK");
            return Err(e);
        }
        conn.execute_batch("COMMIT")?;
        done.fetch_add(to - upto, Ordering::Relaxed);
        upto = to;
    }
    if chunk == 0 {
        conn.execute_batch("PRAGMA journal_mode = DELETE;")?;
    }
    conn.close().map_err(|(_, e)| CaseError::Sql(e))?;
    if chunk == 0 {
        crate::writer::sync_file(&file)?;
    }
    Ok(())
}

/// Adds the records of the case index `index` that its content index does not cover yet, read
/// from the index, one thread per part, in chunks of `chunk` records with their own transaction
/// (`chunk` 0: all at once, without journal; only while nobody reads the files). Files of
/// another state of the index start anew. `progress(done, total)` while it runs; `stop` cancels
/// between chunks (what is built stays and the next call continues). Returns whether records
/// were added.
pub(crate) fn complete(
    index: &Path,
    token: &str,
    page_size: u32,
    chunk: i64,
    progress: &mut dyn FnMut(i64, i64),
    stop: &dyn Fn() -> bool,
) -> Result<bool> {
    let existing = state(index, Kind::Content).filter(|(t, _, _)| t == token);
    let (start, parts) = match existing {
        Some((_, upto, parts)) => (upto, parts),
        None => {
            remove_content(index)?;
            (0, content_parts())
        }
    };
    let max: i64 = {
        let c = Connection::open_with_flags(
            crate::fall::sqlite_uri(
                &std::path::absolute(index).unwrap_or_else(|_| index.to_path_buf()),
                false,
            ),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                | rusqlite::OpenFlags::SQLITE_OPEN_URI
                | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        crate::untrusted_schema(&c)?;
        c.query_row("SELECT coalesce(max(id), 0) FROM artifacts", [], |r| {
            r.get(0)
        })?
    };
    // Every part passes over all missing records (it takes its blocks of them).
    let total = (max - start).max(0) * parts as i64;
    let done = std::sync::atomic::AtomicI64::new(0);
    let halt = AtomicBool::new(false);
    let results: Vec<Result<()>> = std::thread::scope(|s| {
        let threads: Vec<_> = (0..parts)
            .map(|k| {
                let (done, halt) = (&done, &halt);
                s.spawn(move || {
                    let r = complete_part(
                        index,
                        Side::content(k),
                        parts,
                        token,
                        page_size,
                        chunk,
                        done,
                        halt,
                    );
                    if r.is_err() {
                        halt.store(true, Ordering::Relaxed);
                    }
                    r
                })
            })
            .collect();
        let mut last = -1;
        while threads.iter().any(|t| !t.is_finished()) {
            if stop() {
                halt.store(true, Ordering::Relaxed);
            }
            let now = done.load(Ordering::Relaxed);
            if now != last {
                last = now;
                progress(now, total);
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        threads
            .into_iter()
            .map(|t| {
                t.join().unwrap_or_else(|_| {
                    Err(CaseError::Other(
                        "thread of the content index cancelled".into(),
                    ))
                })
            })
            .collect()
    });
    for r in results {
        r?;
    }
    progress(done.load(Ordering::Relaxed), total);
    Ok(done.load(Ordering::Relaxed) > 0)
}

/// Removes the content index files. A viewer that has one open keeps the file on Windows: then
/// the table in it is dropped, so that it counts as absent ([`content_upto`]).
pub(crate) fn remove_content(index: &Path) -> Result<bool> {
    let mut any = false;
    for k in 0..MAX_PARTS {
        let side = Side::content(k);
        let file = path(index, side);
        if !file.is_file() {
            continue;
        }
        any = true;
        if remove(index, side).is_ok() {
            continue;
        }
        let conn = Connection::open(&file)?;
        crate::untrusted_schema(&conn)?;
        conn.busy_timeout(std::time::Duration::from_secs(30))?;
        conn.execute_batch(&format!(
            "DROP TABLE IF EXISTS {}; DELETE FROM side_meta; VACUUM;",
            Kind::Content.table()
        ))?;
    }
    Ok(any)
}
