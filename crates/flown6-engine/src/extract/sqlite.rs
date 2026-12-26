//! SQLite extractor (safety rule 6).
//!
//! Procedure: copy the file from the image into a temp directory, taking `-wal`/`-journal` along
//! if they lie next to the DB in the image. If there is a WAL, it is checkpointed **in the copy**
//! (the original in the image stays untouched); a hot journal is rolled back in
//! the copy. Then the copy is opened with `immutable=1`, read-only and `query_only`.
//! The query must pass the SELECT-only check and satisfy `sqlite3_stmt_readonly`.
//!
//! Within a run, all description files that match the same DB share one copy
//! ([`SqliteCopies`]): copying and checkpointing happen once; every query opens the copy
//! immutably for itself. The copy is deleted as soon as the last job releases it.
//!
//! Provenance: if possible, the query is rewritten so that the `rowid` of the grain table comes
//! along as the last column (`source_ref = rowid:<n>`). The grain table is the table of the
//! column of the `key: true` field (`data._id AS id` in a join of `raw_contacts` and `data`:
//! one result row per `data` row), otherwise the first table after the top-level `FROM`.
//! If that is not possible (DISTINCT, GROUP BY, HAVING, UNION, WITH, a view, an aggregate or
//! window function of the outer SELECT, WITHOUT ROWID), the value of the `key: true` field is
//! the reference (`source_ref = key:<value>`), and without one the position in the result
//! (`row:<n>`). Aggregates inside scalar subqueries keep the outer cardinality; where SQLite's
//! own program aggregates although the outer SELECT does not show it, a row-count check decides.
//! If the table has its own column `rowid`, `_rowid_` or `oid` is used; if all three names
//! are shadowed, there is no rowid.

use super::{Emit, ExtractCtx, ExtractError, Extractor, Row, Uncovered};
use crate::value::Value;
use flown6_catalog::{Requires, Source};
use flown6_image::{ImageSource, ReadSeek};
use indexmap::IndexMap;
use rusqlite::{Connection, OpenFlags, types::ValueRef};
use std::collections::{BTreeMap, HashMap};
use std::io::Read as _;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

pub struct SqliteExtractor;

const ROWID_ALIAS: &str = "__flown6_rowid";

/// Copies a DB (and its WAL/journal) from the image and opens the copy immutably. The copy is
/// checked against the run's temp budget and the free-space reserve while it is written
/// ([`flown6_guard::temp`]); short-lived callers that do not hold a lease themselves.
pub fn open_copy(
    image: &dyn ImageSource,
    path: &str,
    file: &mut dyn ReadSeek,
    dir: &Path,
) -> Result<Connection, ExtractError> {
    let lease = flown6_guard::temp::lease();
    let db = make_copy(image, path, file, dir, None, &lease)?;
    open_immutable(&db)
}

/// A DB copy that outlives one query, like [`open_copy`] (e.g. the viewer's source panel keeps
/// the last few, [`crate::raw::RawCache`]). The temp folder and its share of the temp budget go
/// when the value is dropped; every [`HeldCopy::open`] opens the copy immutably for itself.
pub struct HeldCopy {
    db: PathBuf,
    _lease: flown6_guard::temp::Lease,
    _dir: tempfile::TempDir,
}

impl HeldCopy {
    pub fn create(
        image: &dyn ImageSource,
        path: &str,
        file: &mut dyn ReadSeek,
    ) -> Result<HeldCopy, ExtractError> {
        let dir = tempfile::tempdir()?;
        let lease = flown6_guard::temp::lease();
        let db = make_copy(image, path, file, dir.path(), None, &lease)?;
        Ok(HeldCopy {
            db,
            _lease: lease,
            _dir: dir,
        })
    }

    pub fn open(&self) -> Result<Connection, ExtractError> {
        open_immutable(&self.db)
    }
}

/// Shared DB copies of a run, per path in the image. `uses` counts the jobs per path; after
/// the last release ([`SqliteCopies::release`]) the copy is deleted.
pub struct SqliteCopies {
    slots: Mutex<HashMap<String, Arc<CopySlot>>>,
}

/// A shared copy: temp directory, its share of the temp budget, database and the note of
/// [`make_copy_noted`] (WAL/journal could not be applied).
type SharedCopy = (
    tempfile::TempDir,
    flown6_guard::temp::Lease,
    PathBuf,
    Option<CopyNote>,
);

/// What [`make_copy_noted`] could not do as usual.
#[derive(Debug, Clone)]
struct CopyNote {
    text: String,
    /// The copy holds the state of the main file; the WAL/journal next to it is not applied.
    main_only: bool,
}

struct CopySlot {
    /// Temp folder, its share of the temp budget, the copy and its note.
    copy: OnceLock<Result<SharedCopy, String>>,
    users: AtomicUsize,
    /// Intact deleted cells of the file ([`super::sqlite_carve::carve`]): depend only on the file,
    /// not on the query, and are searched once for all descriptions of the same database.
    carved: OnceLock<Arc<Vec<super::sqlite_carve::Cell>>>,
}

impl SqliteCopies {
    pub fn new<'p>(paths: impl IntoIterator<Item = &'p str>) -> SqliteCopies {
        let mut slots: HashMap<String, Arc<CopySlot>> = HashMap::new();
        for p in paths {
            slots
                .entry(p.to_string())
                .or_insert_with(|| {
                    Arc::new(CopySlot {
                        copy: OnceLock::new(),
                        users: AtomicUsize::new(0),
                        carved: OnceLock::new(),
                    })
                })
                .users
                .fetch_add(1, Ordering::Relaxed);
        }
        SqliteCopies {
            slots: Mutex::new(slots),
        }
    }

    fn slot(&self, path: &str) -> Option<Arc<CopySlot>> {
        self.slots.lock().ok()?.get(path).cloned()
    }

    /// A job for `path` is finished; the last one deletes the copy.
    pub fn release(&self, path: &str) {
        let Ok(mut slots) = self.slots.lock() else {
            return;
        };
        if slots
            .get(path)
            .is_some_and(|s| s.users.fetch_sub(1, Ordering::AcqRel) <= 1)
        {
            slots.remove(path);
        }
    }

    /// Opens the (once created) copy of `path` together with the note of [`make_copy_noted`];
    /// `None` if the path is not registered.
    fn open(
        &self,
        image: &dyn ImageSource,
        path: &str,
        file: &mut dyn ReadSeek,
    ) -> Option<Result<(Connection, Option<CopyNote>), ExtractError>> {
        let slot = self.slot(path)?;
        let copy = slot.copy.get_or_init(|| {
            let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
            let lease = flown6_guard::temp::lease();
            let (db, note) = make_copy_noted(image, path, file, dir.path(), None, &lease)
                .map_err(|e| e.to_string())?;
            Ok((dir, lease, db, note))
        });
        Some(match copy {
            Ok((_, _, db, note)) => open_immutable(db).map(|c| (c, note.clone())),
            Err(e) => Err(ExtractError::Io(std::io::Error::other(e.clone()))),
        })
    }
}

/// Encryption of a database for [`make_copy`]: cipher and keychain.
type CipherKey<'a> = Option<(
    &'a flown6_catalog::model::Cipher,
    Option<&'a crate::keychain::Keychain>,
)>;

/// Copies the DB together with WAL/journal to `dir` and checkpoints it in the copy. Every byte
/// written takes its place in `lease` first: a huge (sparse) file in the image that a description
/// matches stops at the run's temp budget instead of filling the temp disk.
fn make_copy(
    image: &dyn ImageSource,
    path: &str,
    file: &mut dyn ReadSeek,
    dir: &Path,
    cipher: CipherKey<'_>,
    lease: &flown6_guard::temp::Lease,
) -> Result<PathBuf, ExtractError> {
    make_copy_noted(image, path, file, dir, cipher, lease).map(|(db, _)| db)
}

/// Like [`make_copy`]; also returns a note if the database is damaged or the WAL or journal lying
/// next to it could not be applied and the state of the main file alone is read. Rows committed only in
/// the WAL are then missing from the current state: the caller reports it as an error of the
/// file (after the rows that were read), never silently.
fn make_copy_noted(
    image: &dyn ImageSource,
    path: &str,
    file: &mut dyn ReadSeek,
    dir: &Path,
    cipher: CipherKey<'_>,
    lease: &flown6_guard::temp::Lease,
) -> Result<(PathBuf, Option<CopyNote>), ExtractError> {
    let db = dir.join("db.sqlite");
    let mut note = None;
    copy_to(file, &db, lease)?;
    gunzip_in_place(&db, lease)?;
    let mut needs_recovery = false;
    // Pages of an encrypted database that do not decrypt.
    let mut unreadable = 0usize;
    for suffix in ["-wal", "-journal"] {
        let side = format!("{path}{suffix}");
        if image.entry(&side).is_some_and(|e| e.size > 0) {
            let mut r = image.open(&side)?;
            copy_to(&mut r, &dir.join(format!("db.sqlite{suffix}")), lease)?;
            needs_recovery = true;
        }
    }
    if let Some((c, keychain)) = cipher {
        let file_key = c
            .key
            .file
            .as_deref()
            .and_then(|name| key_file(image, path, name));
        unreadable = crate::sqlcipher::decrypt_copy(&db, c, keychain, file_key.as_deref())
            .map_err(|e| ExtractError::format("sqlcipher", e))?
            .unreadable_pages();
    }
    if needs_recovery {
        // Only the copy is modified: checkpoint the WAL or roll back the hot journal.
        let c = Connection::open_with_flags(
            &db,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        // The schema comes from the evidence (`quick_check` evaluates its CHECK constraints).
        c.execute_batch("PRAGMA trusted_schema = OFF;")?;
        watch(&c, std::fs::metadata(&db).map_or(0, |m| m.len()));
        let _ = c.query_row("SELECT count(*) FROM sqlite_master", [], |r| {
            r.get::<_, i64>(0)
        });
        let applied =
            c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode = DELETE;");
        // An incomplete hot journal (image taken during a transaction, journal only
        // partly written) destroys the copy on rollback. Then the state of the main file applies.
        // Missing extensions (custom FTS tokenizer, virtual module of the app, e.g. Apple's
        // `ab_cf_tokenizer` in the address book) are not damage: the checkpointed copy applies.
        let ok = quick_check_ok(&c);
        // Can the state with the WAL be read at all?
        let readable = c
            .query_row("SELECT count(*) FROM sqlite_master", [], |r| {
                r.get::<_, i64>(0)
            })
            .is_ok();
        drop(c);
        if let Err(e) = &applied
            && ok
        {
            note = Some(CopyNote {
                text: format!(
                    "WAL/journal next to the database could not be applied ({}); the state of the main file was read, rows only in the WAL may be missing",
                    sql_message(e)
                ),
                main_only: true,
            });
        }
        if !ok {
            // Is it the WAL/journal? Only now, for a damaged copy, the main file is checked alone.
            let alone = dir.join("main.sqlite");
            let mut again = image.open(path)?;
            copy_to(&mut again, &alone, lease)?;
            gunzip_in_place(&alone, lease)?;
            if let Some((c, keychain)) = cipher {
                let file_key = c
                    .key
                    .file
                    .as_deref()
                    .and_then(|name| key_file(image, path, name));
                crate::sqlcipher::decrypt_copy(&alone, c, keychain, file_key.as_deref())
                    .map_err(|e| ExtractError::format("sqlcipher", e))?;
            }
            let has_wal = image
                .entry(&format!("{path}-wal"))
                .is_some_and(|e| e.size > 0);
            // Damaged either way: the state with the WAL holds the newest rows. A rollback journal
            // holds nothing newer; there the main file applies.
            let keep = has_wal
                && readable
                && applied.is_ok()
                && !open_immutable(&alone).is_ok_and(|c| quick_check_ok(&c));
            let drop_file = |p: &Path| {
                if let Ok(m) = std::fs::metadata(p)
                    && std::fs::remove_file(p).is_ok()
                {
                    lease.give_back(m.len());
                }
            };
            if keep {
                drop_file(&alone);
                note = Some(CopyNote {
                    text: "the database fails the integrity check with and without its WAL; it was read with the WAL, rows in damaged pages may be missing"
                        .to_string(),
                    main_only: false,
                });
            } else {
                for suffix in ["", "-wal", "-journal"] {
                    drop_file(&dir.join(format!("db.sqlite{suffix}")));
                }
                std::fs::rename(&alone, &db)?;
                note = Some(CopyNote {
                    text: "the database with its WAL/journal fails the integrity check; the state of the main file was read without them, rows only in the WAL may be missing"
                        .to_string(),
                    main_only: true,
                });
            }
        }
    }
    if unreadable > 0 {
        let text = format!(
            "encrypted database: {unreadable} damaged page(s) could not be decrypted, their rows are missing"
        );
        note = Some(match note {
            Some(n) => CopyNote {
                text: format!("{text}; {}", n.text),
                ..n
            },
            None => CopyNote {
                text,
                main_only: false,
            },
        });
    }
    Ok((db, note))
}

/// Is the checkpointed copy sound? Only messages about the structure of the file (pages, cells,
/// free list) count as damage, and every message of `quick_check` is looked at, not only the
/// first ([`is_logical_message`]): dropping the WAL for anything else would lose the newest rows.
///
/// What only the app knows (a collation such as Android's `PHONEBOOK`, an SQL function in an
/// index or CHECK, a full-text tokenizer, a virtual module) makes `quick_check` as a whole fail
/// with an error that is not damage either; then every table is checked on its own.
fn quick_check_ok(c: &Connection) -> bool {
    let check = |sql: &str| -> rusqlite::Result<Vec<String>> {
        c.prepare(sql)?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect()
    };
    let sound = |r: rusqlite::Result<Vec<String>>| match r {
        Ok(v) => Some(v.iter().all(|m| m == "ok" || is_logical_message(m))),
        Err(e) if is_damage(&e) => Some(false),
        // The time limit: nothing is known about the rest, and another check would not end sooner.
        Err(e) if e.sqlite_error_code() == Some(rusqlite::ErrorCode::OperationInterrupted) => {
            Some(true)
        }
        Err(_) => None,
    };
    if let Some(ok) = sound(check("PRAGMA quick_check")) {
        return ok;
    }
    match check("SELECT name FROM sqlite_master WHERE type = 'table'") {
        Ok(tables) => tables.iter().all(|t| {
            let t = t.replace('\'', "''");
            sound(check(&format!("PRAGMA quick_check('{t}')"))).unwrap_or(true)
        }),
        Err(e) => !is_damage(&e),
    }
}

/// SQLite itself says that the file is damaged or no database.
fn is_damage(e: &rusqlite::Error) -> bool {
    matches!(
        e.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase)
    )
}

/// Messages of `quick_check` about content that breaks a rule of the schema (NOT NULL, CHECK,
/// column types) or about an app's full-text index that disagrees with its table: the pages and
/// the rows are intact.
fn is_logical_message(m: &str) -> bool {
    m.starts_with("malformed inverted index for FTS")
        || m.starts_with("unable to validate the inverted index for FTS")
        || m.starts_with("CHECK constraint failed in ")
        || (m.contains(" value in ")
            && ["NULL ", "TEXT ", "NUMERIC ", "non-"]
                .iter()
                .any(|p| m.starts_with(p)))
}

/// Maximum size of a key file (`cipher.key.file`).
const KEY_FILE_MAX: u64 = 4096;

/// Content of the key file `name` in the directory of `path` or above it (the nearest hit).
fn key_file(image: &dyn ImageSource, path: &str, name: &str) -> Option<Vec<u8>> {
    let mut dir = path.rsplit_once('/').map_or("", |(d, _)| d);
    loop {
        let candidate = if dir.is_empty() {
            name.to_string()
        } else {
            format!("{dir}/{name}")
        };
        if let Some(e) = image.entry(&candidate)
            && e.size <= KEY_FILE_MAX
        {
            let mut buf = Vec::new();
            image
                .open(&candidate)
                .ok()?
                .take(KEY_FILE_MAX + 1)
                .read_to_end(&mut buf)
                .ok()?;
            return Some(buf);
        }
        if dir.is_empty() {
            return None;
        }
        dir = dir.rsplit_once('/').map_or("", |(d, _)| d);
    }
}

/// Helper SQL functions for description files (binary values, see `crate::postbox` and
/// `crate::typedstream`). Every connection a description query runs on needs them: the copy,
/// but also the reconstructed WAL states and carved databases, or recovering deleted rows
/// fails for every description that uses one of them.
pub(crate) fn register_helpers(conn: &Connection) -> rusqlite::Result<()> {
    crate::postbox::register(conn)?;
    crate::typedstream::register(conn)
}

/// Opens a copy read-only and immutably and checks that it is a SQLite file.
fn open_immutable(db: &Path) -> Result<Connection, ExtractError> {
    let uri = flown6_case::fall::sqlite_uri(db, true);
    let conn = Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.execute_batch("PRAGMA query_only = ON; PRAGMA trusted_schema = OFF;")?;
    register_helpers(&conn)?;
    watch(&conn, std::fs::metadata(db).map_or(0, |m| m.len()));
    // Check whether it is a SQLite file at all.
    conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| {
        r.get::<_, i64>(0)
    })?;
    Ok(conn)
}

/// Time limit for a connection on image data: a damaged database (page cycles,
/// huge overflow chains, broken indexes) or an expensive query must not stall the run.
/// When it expires, the connection is interrupted (`SQLITE_INTERRUPT`); the running query ends
/// with an error for this one file. Limit: 5 min + 2 s per MiB; adjustable via
/// `FLOWN6_SQLITE_SECONDS` (base value) and `FLOWN6_SQLITE_SECONDS_PER_MIB`.
pub(crate) fn watch(conn: &Connection, bytes: u64) {
    watch_for(
        conn,
        flown6_guard::reader_limit(
            flown6_guard::ENV_SQLITE_TIME,
            flown6_guard::ENV_SQLITE_PER_MIB,
            bytes,
        ),
    );
}

/// Cancel signals of the runs in progress in this process (see [`CancelWatch`]).
fn cancel_flags() -> &'static Mutex<Vec<Arc<std::sync::atomic::AtomicBool>>> {
    static FLAGS: OnceLock<Mutex<Vec<Arc<std::sync::atomic::AtomicBool>>>> = OnceLock::new();
    FLAGS.get_or_init(|| Mutex::new(Vec::new()))
}

/// While it lives, a cancellation through `flag` also interrupts the running SQLite queries
/// (within about 100 ms) instead of waiting until the query on a large database (a browser
/// history of 70 MB takes tens of seconds) ends on its own. Connections are not tied to a run:
/// with several runs in one process, cancelling one interrupts the queries running at that
/// moment in all of them (they end with a file error, nothing is dropped silently).
pub struct CancelWatch(Option<Arc<std::sync::atomic::AtomicBool>>);

impl CancelWatch {
    pub fn new(flag: Option<Arc<std::sync::atomic::AtomicBool>>) -> CancelWatch {
        if let (Some(f), Ok(mut l)) = (&flag, cancel_flags().lock()) {
            l.push(f.clone());
        }
        CancelWatch(flag)
    }
}

impl Drop for CancelWatch {
    fn drop(&mut self) {
        if let (Some(f), Ok(mut l)) = (&self.0, cancel_flags().lock())
            && let Some(i) = l.iter().position(|x| Arc::ptr_eq(x, f))
        {
            l.swap_remove(i);
        }
    }
}

/// Has a run registered with [`CancelWatch`] been cancelled?
fn any_cancelled() -> bool {
    cancel_flags().lock().is_ok_and(|l| {
        l.iter()
            .any(|f| f.load(std::sync::atomic::Ordering::Relaxed))
    })
}

/// Like [`watch`], with a fixed duration. A single watcher thread checks the deadlines and the
/// cancel signals of [`CancelWatch`]; an interrupt on an already closed connection has no effect.
pub(crate) fn watch_for(conn: &Connection, limit: std::time::Duration) {
    use std::time::{Duration, Instant};
    type Watched = Vec<(Instant, rusqlite::InterruptHandle)>;
    static WATCHED: OnceLock<Mutex<Watched>> = OnceLock::new();
    let mut started = false;
    let list = WATCHED.get_or_init(|| {
        started = true;
        Mutex::new(Vec::new())
    });
    // Without a deadline (overflow) the connection is still watched for cancellation.
    let deadline = Instant::now()
        .checked_add(limit)
        .unwrap_or_else(|| Instant::now() + Duration::from_secs(100 * 365 * 24 * 3600));
    if let Ok(mut l) = list.lock() {
        l.push((deadline, conn.get_interrupt_handle()));
    }
    if started {
        let spawned = std::thread::Builder::new()
            .name("sqlite-frist".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(Duration::from_millis(100));
                    let now = Instant::now();
                    let cancelled = any_cancelled();
                    if let Ok(mut l) = list.lock() {
                        l.retain(|(d, h)| {
                            if cancelled || *d <= now {
                                h.interrupt();
                                false
                            } else {
                                true
                            }
                        });
                    }
                }
            });
        drop(spawned);
    }
}

/// Upper limit for an unpacked gzip database.
const GUNZIP_MAX: u64 = 4 << 30;

/// Unpack a gzip-compressed database (e.g. archived powerlogs `*.PLSQL.gz`) in the copy.
fn gunzip_in_place(db: &Path, lease: &flown6_guard::temp::Lease) -> Result<(), ExtractError> {
    let mut head = [0u8; 2];
    {
        let mut f = std::fs::File::open(db)?;
        if std::io::Read::read(&mut f, &mut head)? < 2 || head != [0x1f, 0x8b] {
            return Ok(());
        }
    }
    let tmp = db.with_extension("gunzip");
    {
        let mut src =
            flate2::read::MultiGzDecoder::new(std::io::BufReader::new(std::fs::File::open(db)?));
        let mut dst = lease.writer(std::fs::File::create(&tmp)?);
        // Decompression bomb: output at most GUNZIP_MAX bytes.
        let n = std::io::copy(&mut (&mut src).take(GUNZIP_MAX + 1), &mut dst).map_err(|e| {
            if flown6_guard::temp::is_temp_error(&e) {
                ExtractError::Io(e)
            } else {
                ExtractError::format("gzip", e.to_string())
            }
        })?;
        if n > GUNZIP_MAX {
            drop(dst);
            let _ = std::fs::remove_file(&tmp);
            return Err(ExtractError::TooLarge {
                kind: "gzip",
                size: n,
                limit: GUNZIP_MAX,
            });
        }
        dst.flush()?;
    }
    let old = std::fs::metadata(db).map_or(0, |m| m.len());
    std::fs::rename(&tmp, db)?;
    lease.give_back(old);
    Ok(())
}

fn copy_to(
    r: &mut dyn ReadSeek,
    dst: &Path,
    lease: &flown6_guard::temp::Lease,
) -> Result<(), ExtractError> {
    // The reader may already have been read (detection by header); always copy from the start.
    r.seek(std::io::SeekFrom::Start(0))?;
    let f = std::fs::File::create(dst)?;
    if let Err(e) = lease.copy(r, f) {
        // No partial copy: it would be read as the complete database.
        let _ = std::fs::remove_file(dst);
        return Err(e.into());
    }
    Ok(())
}

impl Extractor for SqliteExtractor {
    fn rows(
        &self,
        file: &mut dyn ReadSeek,
        spec: &Source,
        ctx: &ExtractCtx<'_>,
        emit: &mut Emit<'_>,
    ) -> Result<(), ExtractError> {
        if let Some(c) = &spec.cipher {
            // Encrypted DB: own copy, decrypted with the key of this description.
            let dir = tempfile::tempdir()?;
            let lease = flown6_guard::temp::lease();
            let (db, note) = make_copy_noted(
                ctx.image,
                &ctx.entry.path,
                file,
                dir.path(),
                Some((c, ctx.keychain)),
                &lease,
            )?;
            let conn = open_immutable(&db)?;
            attach_siblings(&conn, spec, ctx, dir.path(), &lease)?;
            read(&conn, spec, ctx, &Provenance::keyed(ctx.key_column), emit)?;
            return note.map_or(Ok(()), |n| Err(ExtractError::format("sqlite", n.text)));
        }
        let attach_dir = tempfile::tempdir()?;
        let lease = flown6_guard::temp::lease();
        // Remember the current rows: what only occurs in earlier WAL states is deleted. Only if
        // deleted rows are searched for afterwards at all (remembering costs per row).
        let history = history_wanted(ctx);
        let prov = Provenance::keyed(ctx.key_column);
        let mut current = super::sqlite_history::Current::default();
        let mut track = |r: Row| {
            if history {
                current.add(&r);
            }
            emit(r)
        };
        let (query, note) = if let Some(conn) = ctx
            .sqlite_copies
            .and_then(|c| c.open(ctx.image, &ctx.entry.path, file))
        {
            let (conn, note) = conn?;
            attach_siblings(&conn, spec, ctx, attach_dir.path(), &lease)?;
            (read(&conn, spec, ctx, &prov, &mut track)?, note)
        } else {
            let dir = tempfile::tempdir()?;
            let (db, note) =
                make_copy_noted(ctx.image, &ctx.entry.path, file, dir.path(), None, &lease)?;
            let conn = open_immutable(&db)?;
            attach_siblings(&conn, spec, ctx, attach_dir.path(), &lease)?;
            (read(&conn, spec, ctx, &prov, &mut track)?, note)
        };
        if history {
            let main_only = note.as_ref().is_some_and(|n| n.main_only);
            recover_deleted(ctx, spec, &query, &prov, &current, main_only, emit)?;
        }
        // Rows stay; that the WAL was not applied is reported as an error of the file.
        note.map_or(Ok(()), |n| Err(ExtractError::format("sqlite", n.text)))
    }
}

/// Attaches neighbouring files (`source.attach`) read-only as separate, immutable copies. If one is missing,
/// it is left out; a query that needs it then reports "Structure not covered".
fn attach_siblings(
    conn: &Connection,
    spec: &Source,
    ctx: &ExtractCtx<'_>,
    dir: &Path,
    lease: &flown6_guard::temp::Lease,
) -> Result<(), ExtractError> {
    let parent = ctx.entry.path.rsplit_once('/').map_or("", |(p, _)| p);
    for (i, (alias, name)) in spec.attach.iter().enumerate() {
        if name.contains('/')
            || name.contains('\\')
            || name == ".."
            || alias == "main"
            || alias == "temp"
        {
            return Err(ExtractError::Query(format!(
                "attach `{alias}`: invalid name"
            )));
        }
        let path = if parent.is_empty() {
            name.clone()
        } else {
            format!("{parent}/{name}")
        };
        if ctx.image.entry(&path).is_none() {
            continue;
        }
        let sub = dir.join(format!("attach-{i}"));
        std::fs::create_dir_all(&sub)?;
        let mut f = ctx.image.open(&path)?;
        let (db, note) = make_copy_noted(ctx.image, &path, &mut *f, &sub, None, lease)?;
        let report = |t: String| ctx.report.borrow_mut().note(format!("{name}: {t}"));
        if let Some(n) = note {
            report(n.text);
        }
        let uri = flown6_case::fall::sqlite_uri(&db, true);
        let alias_q = alias.replace('"', "");
        if let Err(e) = conn.execute(&format!("ATTACH DATABASE ?1 AS \"{alias_q}\""), [uri]) {
            report(format!(
                "attached database not readable ({}); its values are missing",
                sql_message(&e)
            ));
            continue;
        }
        // Unreadable neighbouring file (e.g. placeholder of a non-decrypted file of
        // protection class A): detach again and treat it like a missing one.
        let read = conn.query_row(
            &format!("SELECT count(*) FROM \"{alias_q}\".sqlite_master"),
            [],
            |r| r.get::<_, i64>(0),
        );
        if let Err(e) = read {
            report(format!(
                "attached database not readable ({}); its values are missing",
                sql_message(&e)
            ));
            conn.execute(&format!("DETACH DATABASE \"{alias_q}\""), [])?;
        }
    }
    Ok(())
}

/// Maximum size of main file or WAL for the search for deleted rows.
const HISTORY_MAX_FILE: u64 = 512 << 20;

/// Deleted rows: from earlier states in the WAL ([`super::sqlite_history`]) and from intact cells
/// in the unallocated space of the file ([`super::sqlite_carve`]), in each case only what is missing in the current state.
///
/// `main_only`: the rows were read from the main file because its WAL could not be applied. The
/// commits in the WAL are then newer than the current state, not older: nothing in them is
/// deleted, so they are not searched.
fn recover_deleted(
    ctx: &ExtractCtx<'_>,
    spec: &Source,
    query: &str,
    prov: &Provenance,
    current: &super::sqlite_history::Current,
    main_only: bool,
    emit: &mut Emit<'_>,
) -> Result<(), ExtractError> {
    let path = &ctx.entry.path;
    let wal_path = format!("{path}-wal");
    let size = |p: &str| ctx.image.entry(p).map(|e| e.size);
    let wal_size = size(&wal_path);
    if ctx.entry.size > HISTORY_MAX_FILE {
        // Limits are reported, not dropped silently (ADR 0088).
        ctx.report.borrow_mut().note(format!(
            "deleted and earlier rows not searched: the database is larger than {} MiB (WAL history and free space)",
            HISTORY_MAX_FILE >> 20
        ));
        return Ok(());
    }
    if !history_wanted(ctx) {
        return Ok(());
    }
    if main_only && wal_size.is_some_and(|s| s > 0) {
        ctx.report.borrow_mut().note(
            "WAL history not read: the WAL was not applied, so its rows are newer than the state read and not deleted",
        );
    } else if wal_size.is_some_and(|s| s > HISTORY_MAX_FILE) {
        ctx.report.borrow_mut().note(format!(
            "WAL history not read: the WAL is larger than {} MiB; deleted rows only from free space",
            HISTORY_MAX_FILE >> 20
        ));
    }
    let has_wal = !main_only && wal_size.is_some_and(|s| s > 32 && s <= HISTORY_MAX_FILE);
    let slot = ctx.sqlite_copies.and_then(|c| c.slot(path));
    // An earlier description has already searched the file and found nothing, and there is
    // no WAL: the file does not need to be read again.
    if !has_wal
        && slot
            .as_ref()
            .and_then(|s| s.carved.get())
            .is_some_and(|c| c.is_empty())
    {
        return Ok(());
    }
    let read_all = |p: &str| -> Result<Vec<u8>, ExtractError> {
        let mut v = Vec::new();
        ctx.image
            .open(p)?
            .take(super::MAX_IN_MEMORY)
            .read_to_end(&mut v)?;
        Ok(v)
    };
    let main = read_all(path)?;
    if !main.starts_with(b"SQLite format 3\0") {
        return Ok(());
    }
    let wal = if has_wal {
        read_all(&wal_path)?
    } else {
        Vec::new()
    };
    // `optional_columns` (ADR 0059) also applies to earlier states: without the views the query would
    // not run there, and no deleted row would come back from databases with an older schema.
    let setup = |c: &Connection| {
        let _ = optional_views(c, spec, &mut Vec::new());
    };
    let mut delivered = super::sqlite_history::Current::default();
    if !wal.is_empty() {
        let h = super::sqlite_history::recover_with(
            &main,
            &wal,
            query,
            prov,
            current,
            &setup,
            &mut |r| {
                if let Some((_, inner)) = super::sqlite_history::parse_ref(&r.source_ref) {
                    delivered.add_parts(inner, &r.node);
                }
                emit(r)
            },
        )?;
        let mut report = ctx.report.borrow_mut();
        for n in h.notes {
            report.note(n);
        }
        report.wal_only.extend(h.wal_only);
    }
    let img = super::sqlite_history::current_image(&main, &wal);
    let cells = match &slot {
        Some(s) => s
            .carved
            .get_or_init(|| Arc::new(super::sqlite_carve::carve(&img)))
            .clone(),
        None => Arc::new(super::sqlite_carve::carve(&img)),
    };
    if cells.len() >= super::sqlite_carve::MAX_CELLS {
        ctx.report.borrow_mut().note(format!(
            "deleted rows from free space: only the first {} were read, further ones are missing",
            super::sqlite_carve::MAX_CELLS
        ));
    }
    let (_, failed) = super::sqlite_history::recover_carved_cells(
        &img, &cells, query, prov, current, &delivered, &setup, emit,
    )?;
    if let Some(e) = failed {
        ctx.report.borrow_mut().note(format!(
            "deleted rows from free space not read completely: {e}"
        ));
    }
    Ok(())
}

/// Are deleted rows searched for in this file ([`recover_deleted`])?
fn history_wanted(ctx: &ExtractCtx<'_>) -> bool {
    (512..=HISTORY_MAX_FILE).contains(&ctx.entry.size)
}

/// Reads the database with the matching query; returns the query used.
fn read(
    conn: &Connection,
    spec: &Source,
    ctx: &ExtractCtx<'_>,
    prov: &Provenance,
    emit: &mut Emit<'_>,
) -> Result<String, ExtractError> {
    let mut absent = Vec::new();
    let views = optional_views(conn, spec, &mut absent)?;
    let result = (|| {
        let (query, variant) = select_query(conn, spec)?;
        flown6_catalog::sql::check_select_only(query)
            .map_err(|e| ExtractError::Query(e.to_string()))?;
        *ctx.variant.borrow_mut() = variant.map(str::to_string);
        run_query_with(conn, query, prov, emit)?;
        Ok(query.to_string())
    })();
    drop_views(conn, &views);
    // An empty stand-in for a missing table only has the declared optional columns: when the
    // query still does not fit, the missing table is the cause, not the column SQLite names.
    match result {
        Err(ExtractError::Uncovered(mut u)) if !absent.is_empty() => {
            u.reason = format!("table {} missing ({})", absent.join(", "), u.reason);
            Err(ExtractError::Uncovered(u))
        }
        other => other,
    }
}

fn quote_ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

/// `source.optional_columns` (ADR 0059): if a table lacks declared columns, a temporary
/// view of the same name shadows the table and delivers them as NULL. SQLite looks up
/// unqualified names first in the schema `temp`; the database itself stays unchanged.
///
/// `absent` receives the tables that are missing entirely.
fn optional_views(
    conn: &Connection,
    spec: &Source,
    absent: &mut Vec<String>,
) -> Result<Vec<String>, ExtractError> {
    let mut made = union_views(conn, spec)?;
    for (table, cols) in &spec.optional_columns {
        let have = column_names(conn, table);
        if have.is_empty() {
            absent.push(table.clone());
            // Table missing entirely (older version): empty, with the declared columns – a
            // `LEFT JOIN` then yields NULL instead of "Structure not covered".
            let t = quote_ident(table);
            let cols: Vec<String> = cols
                .iter()
                .map(|c| format!("NULL AS {}", quote_ident(c)))
                .collect();
            let sql = format!(
                "CREATE TEMP VIEW {t} AS SELECT NULL AS rowid, {} WHERE 0",
                cols.join(", ")
            );
            conn.execute_batch("PRAGMA query_only = OFF")?;
            let r = conn.execute_batch(&sql);
            conn.execute_batch("PRAGMA query_only = ON")?;
            r?;
            made.push(table.clone());
            continue;
        }
        let lacking: Vec<&String> = cols
            .iter()
            .filter(|c| !have.iter().any(|h| h.eq_ignore_ascii_case(c)))
            .collect();
        if lacking.is_empty() {
            continue;
        }
        let extra: String = lacking
            .iter()
            .map(|c| format!(", NULL AS {}", quote_ident(c)))
            .collect();
        let t = quote_ident(table);
        let sql = format!(
            "CREATE TEMP VIEW {t} AS SELECT main.{t}.rowid AS rowid, *{extra} FROM main.{t}"
        );
        conn.execute_batch("PRAGMA query_only = OFF")?;
        let r = conn.execute_batch(&sql);
        conn.execute_batch("PRAGMA query_only = ON")?;
        r?;
        made.push(table.clone());
    }
    Ok(made)
}

/// `source.table_union`: one temporary view over all tables whose name matches the pattern
/// (`*` = any characters) and that have the same columns as the first one (in name order).
fn union_views(conn: &Connection, spec: &Source) -> Result<Vec<String>, ExtractError> {
    let mut made = Vec::new();
    if spec.table_union.is_empty() {
        return Ok(made);
    }
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM main.sqlite_master WHERE type = 'table' ORDER BY name")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<Result<_, _>>()?;
    for (name, pattern) in &spec.table_union {
        let hits: Vec<&String> = tables.iter().filter(|t| like_star(pattern, t)).collect();
        let Some(first) = hits.first() else { continue };
        let cols = column_names(conn, first);
        let parts: Vec<String> = hits
            .iter()
            .filter(|t| column_names(conn, t) == cols)
            .map(|t| {
                let q = quote_ident(t);
                let list: Vec<String> = cols
                    .iter()
                    .map(|c| format!("{q}.{}", quote_ident(c)))
                    .collect();
                format!(
                    "SELECT {q}.rowid AS rowid, {}, '{}' AS _table FROM main.{q}",
                    list.join(", "),
                    t.replace('\'', "''")
                )
            })
            .collect();
        let sql = format!(
            "CREATE TEMP VIEW {} AS {}",
            quote_ident(name),
            parts.join(" UNION ALL ")
        );
        conn.execute_batch("PRAGMA query_only = OFF")?;
        let r = conn.execute_batch(&sql);
        conn.execute_batch("PRAGMA query_only = ON")?;
        r?;
        made.push(name.clone());
    }
    Ok(made)
}

/// `*` = any number of characters, otherwise exact (case-sensitive, like table names in queries).
fn like_star(pattern: &str, s: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == s;
    }
    let Some(rest) = s.strip_prefix(parts[0]) else {
        return false;
    };
    let mut rest = rest;
    for (i, p) in parts.iter().enumerate().skip(1) {
        if i == parts.len() - 1 {
            return rest.len() >= p.len() && rest.ends_with(p);
        }
        match rest.find(p) {
            Some(pos) => rest = &rest[pos + p.len()..],
            None => return false,
        }
    }
    true
}

fn drop_views(conn: &Connection, views: &[String]) {
    if views.is_empty() {
        return;
    }
    let _ = conn.execute_batch("PRAGMA query_only = OFF");
    for v in views {
        let _ = conn.execute_batch(&format!("DROP VIEW IF EXISTS temp.{}", quote_ident(v)));
    }
    let _ = conn.execute_batch("PRAGMA query_only = ON");
}

/// The query that applies to this database, and the name of its variant. A variant matches
/// if `requires` is satisfied, its `when` probe (if any) is true and its query fits the schema.
pub fn select_query<'s>(
    conn: &Connection,
    spec: &'s Source,
) -> Result<(&'s str, Option<&'s str>), ExtractError> {
    if spec.variants.is_empty() {
        let query = spec
            .query
            .as_deref()
            .ok_or_else(|| ExtractError::Query("query missing".into()))?;
        return Ok((query, None));
    }
    let mut missing = Vec::new();
    for v in &spec.variants {
        let lacking = match &v.requires {
            Requires::Tables(t) => missing_columns(conn, t),
            Requires::Paths(_) => Vec::new(),
        };
        if !lacking.is_empty() {
            missing.push(format!("{}: {} missing", v.name, lacking.join(", ")));
            continue;
        }
        if let Some(when) = v.when.as_deref() {
            match when_holds(conn, when) {
                Ok(true) => {}
                Ok(false) => {
                    missing.push(format!("{}: when is false", v.name));
                    continue;
                }
                Err(e) => match e {
                    ExtractError::Sql(ref s) if schema_mismatch(s) => {
                        missing.push(format!("{}: when: {}", v.name, sql_message(s)));
                        continue;
                    }
                    other => return Err(other),
                },
            }
        }
        let Some(query) = v.query.as_deref() else {
            missing.push(format!("{}: query missing", v.name));
            continue;
        };
        match conn.prepare(query.trim().trim_end_matches(';').trim()) {
            Err(e) if schema_mismatch(&e) => {
                missing.push(format!("{}: {}", v.name, sql_message(&e)));
            }
            _ => return Ok((query, Some(&v.name))),
        }
    }
    Err(ExtractError::Uncovered(Uncovered {
        reason: format!("no variant matches ({})", missing.join("; ")),
        tables: schema_of(conn),
    }))
}

/// `variants[].when`: true if the first column of the first row is a non-zero number
/// (SQLite truthiness); no row, NULL, 0 or text count as false.
fn when_holds(conn: &Connection, when: &str) -> Result<bool, ExtractError> {
    flown6_catalog::sql::check_select_only(when).map_err(|e| ExtractError::Query(e.to_string()))?;
    let mut st = conn.prepare(when.trim().trim_end_matches(';').trim())?;
    let mut rows = st.query([])?;
    let Some(row) = rows.next()? else {
        return Ok(false);
    };
    Ok(match row.get_ref(0)? {
        rusqlite::types::ValueRef::Integer(i) => i != 0,
        rusqlite::types::ValueRef::Real(f) => f != 0.0,
        _ => false,
    })
}

pub(crate) fn column_names(conn: &Connection, table: &str) -> Vec<String> {
    let Ok(mut st) = conn.prepare("SELECT name FROM pragma_table_xinfo(?1) ORDER BY cid") else {
        return Vec::new();
    };
    let Ok(rows) = st.query_map([table], |r| r.get::<_, String>(0)) else {
        return Vec::new();
    };
    rows.flatten().collect()
}

/// What is missing from `requires`. SQLite names are equal regardless of case.
fn missing_columns(
    conn: &Connection,
    tables: &indexmap::IndexMap<String, Vec<String>>,
) -> Vec<String> {
    let mut out = Vec::new();
    for (table, wanted) in tables {
        let have = column_names(conn, table);
        if have.is_empty() {
            out.push(format!("table {table}"));
            continue;
        }
        for c in wanted {
            if !have.iter().any(|h| h.eq_ignore_ascii_case(c)) {
                out.push(format!("{table}.{c}"));
            }
        }
    }
    out
}

/// Tables and columns of the database, names only.
fn schema_of(conn: &Connection) -> BTreeMap<String, Vec<String>> {
    let Ok(mut st) = conn.prepare(
        "SELECT name FROM sqlite_master WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite_%' ORDER BY name LIMIT 500",
    ) else {
        return BTreeMap::new();
    };
    let Ok(names) = st.query_map([], |r| r.get::<_, String>(0)) else {
        return BTreeMap::new();
    };
    names
        .flatten()
        .map(|t| {
            let cols = column_names(conn, &t);
            (t, cols)
        })
        .collect()
}

/// Does the query not fit the schema (as opposed to, for example, a damaged file)?
pub(super) fn schema_mismatch(e: &rusqlite::Error) -> bool {
    let m = sql_message(e);
    m.starts_with("no such column") || m.starts_with("no such table")
}

fn sql_message(e: &rusqlite::Error) -> String {
    match e {
        rusqlite::Error::SqlInputError { msg, .. } => msg.clone(),
        rusqlite::Error::SqliteFailure(_, Some(msg)) => msg.clone(),
        other => other.to_string(),
    }
}

/// How rows of one query get their provenance (`source_ref`), shared by the current state and
/// the earlier states of the same file (WAL history, carved cells).
#[derive(Debug, Default)]
pub struct Provenance {
    /// Result column of the description's `key: true` field. It names the table whose rowid is
    /// the provenance (the grain of a join), and where no rowid can be taken, its value is
    /// (`key:<value>`), so record keys and the matching of deleted rows follow the record, not
    /// its position in the result (ADR 0012 addendum 2026-11-27).
    pub key: Option<String>,
    /// Outcome of the row-count check of a query whose compiled program aggregates only in
    /// subqueries ([`outer_cardinality_kept`]); made once per file and query.
    checked: std::cell::OnceCell<bool>,
}

impl Provenance {
    pub fn keyed(key: Option<&str>) -> Provenance {
        Provenance {
            key: key.map(str::to_string),
            checked: Default::default(),
        }
    }
}

/// Result column of the `key: true` field of a SQLite description, if it names a plain column
/// (not a path into a nested value).
pub fn key_column(desc: &flown6_catalog::Description) -> Option<&str> {
    if desc.source.kind != flown6_catalog::SourceKind::Sqlite {
        return None;
    }
    desc.fields
        .values()
        .find(|f| f.key)
        .map(|f| f.from.as_str())
        .filter(|f| !f.is_empty() && !f.contains(['.', '[', '$']))
}

/// Runs the (checked) query and emits one row per result row.
pub fn run_query(conn: &Connection, query: &str, emit: &mut Emit<'_>) -> Result<(), ExtractError> {
    run_query_with(conn, query, &Provenance::default(), emit)
}

/// The query with the rowid of its grain table as the last column, if that rowid identifies a
/// result row: the query does not aggregate in its outer SELECT (aggregates in scalar
/// subqueries keep the cardinality), and where SQLite's compiled program aggregates anyway, a
/// row-count check confirms that the outer SELECT keeps one row per row of its FROM clause.
/// Wrong provenance is worse than none.
fn with_rowid(conn: &Connection, base: &str, prov: &Provenance) -> Option<String> {
    let q = rewrite_with_rowid_keyed(conn, base, prov.key.as_deref())?;
    if aggregates(conn, base)
        && !*prov
            .checked
            .get_or_init(|| outer_cardinality_kept(conn, base))
    {
        return None;
    }
    Some(q)
}

/// Runs the (checked) query with the provenance rules of `prov` and emits one row per result row.
pub fn run_query_with(
    conn: &Connection,
    query: &str,
    prov: &Provenance,
    emit: &mut Emit<'_>,
) -> Result<(), ExtractError> {
    let base = query.trim().trim_end_matches(';').trim();
    let rewritten = with_rowid(conn, base, prov);
    let (mut stmt, with_rowid) = match rewritten.as_deref().map(|q| conn.prepare(q)) {
        Some(Ok(s)) => (s, true),
        _ => match conn.prepare(base) {
            Ok(s) => (s, false),
            Err(e) if schema_mismatch(&e) => {
                return Err(ExtractError::Uncovered(Uncovered {
                    reason: sql_message(&e),
                    tables: schema_of(conn),
                }));
            }
            Err(e) => return Err(e.into()),
        },
    };
    if !stmt.readonly() {
        return Err(ExtractError::Query("statement is not read-only".into()));
    }
    let names: Vec<String> = stmt.column_names().map(str::to_string).collect();
    let rowid_col = if with_rowid && names.last().map(String::as_str) == Some(ROWID_ALIAS) {
        Some(names.len() - 1)
    } else {
        None
    };
    let key_col = prov.key.as_deref().and_then(|k| {
        let data = |i: &usize| Some(*i) != rowid_col;
        (0..names.len())
            .find(|i| data(i) && names[*i] == k)
            .or_else(|| (0..names.len()).find(|i| data(i) && names[*i].eq_ignore_ascii_case(k)))
    });
    // Duplicate column names would overwrite each other in the row.
    let mut seen = std::collections::HashSet::new();
    for (i, name) in names.iter().enumerate() {
        if Some(i) != rowid_col && !seen.insert(name.as_str()) {
            return Err(ExtractError::Query(format!(
                "column name `{name}` occurs more than once in the result (assign an alias with AS)"
            )));
        }
    }
    let mut rows = stmt.query([])?;
    let mut n = 0usize;
    while let Some(r) = rows.next()? {
        let mut map = IndexMap::with_capacity(names.len());
        let mut rowid = None;
        let mut key = None;
        for (i, name) in names.iter().enumerate() {
            let v = to_value(r.get_ref(i)?);
            if Some(i) == rowid_col {
                rowid = match v {
                    Value::Int(x) => Some(x),
                    _ => None,
                };
                continue;
            }
            if Some(i) == key_col {
                key = key_text(&v);
            }
            map.insert(name.clone(), v);
        }
        let source_ref = match (rowid, key) {
            (Some(id), _) => format!("rowid:{id}"),
            (None, Some(k)) => format!("{KEY_REF}{k}"),
            (None, None) => format!("row:{n}"),
        };
        emit(Row {
            source_ref,
            node: Value::Map(map),
            key: None,
            index: Some(n),
        })?;
        n += 1;
    }
    Ok(())
}

/// Prefix of a `source_ref` taken from the value of the `key: true` field (no rowid available).
pub const KEY_REF: &str = "key:";

/// The value of the key column as it goes into `source_ref`; NULL and empty text are no key.
fn key_text(v: &Value) -> Option<String> {
    match v {
        Value::Int(i) => Some(i.to_string()),
        Value::Float(f) => Some(f.to_string()),
        Value::Text(t) if !t.is_empty() => Some(t.clone()),
        Value::Bytes(b) if !b.is_empty() => Some(format!("0x{}", flown6_catalog::hex(b))),
        _ => None,
    }
}

/// Does the query aggregate (also in subqueries)? SQLite decides based on the compiled
/// program (`EXPLAIN`: Agg* and `Count` opcodes). If in doubt (not compilable): yes.
fn aggregates(conn: &Connection, q: &str) -> bool {
    let Ok(mut st) = conn.prepare(&format!("EXPLAIN {q}")) else {
        return true;
    };
    let Ok(rows) = st.query_map([], |r| r.get::<_, String>(1)) else {
        return true;
    };
    let mut any = false;
    for op in rows {
        match op {
            // `Count`: SQLite's shortcut for `count(*)` without WHERE.
            Ok(op) if op.starts_with("Agg") || op == "Count" => return true,
            Ok(_) => any = true,
            Err(_) => return true,
        }
    }
    !any
}

/// Row-count check for a query whose compiled program aggregates although its outer SELECT
/// shows no aggregation (scalar subqueries, or a function the tokenizer does not know): the
/// query must return as many rows as its FROM/WHERE part alone (same LIMIT, no ORDER BY). An
/// outer aggregate folds the rows into one and fails the check (unless exactly one row
/// matches, where the rowid is that row's anyway). Not checkable (e.g. WHERE refers to an
/// alias of the select list): no.
fn outer_cardinality_kept(conn: &Connection, q: &str) -> bool {
    let toks = top_level_tokens(q);
    let upper: Vec<String> = toks.iter().map(|(_, w)| w.to_ascii_uppercase()).collect();
    let Some(from) = upper.iter().position(|w| w == "FROM") else {
        return false;
    };
    let order = (from..upper.len().saturating_sub(1))
        .find(|i| upper[*i] == "ORDER" && upper[*i + 1] == "BY")
        .map(|i| toks[i].0);
    let limit = (from..upper.len())
        .find(|i| upper[*i] == "LIMIT")
        .map(|i| toks[i].0);
    let end = order.or(limit).unwrap_or(q.len());
    let mut probe = format!("SELECT 1 {}", &q[toks[from].0..end]);
    if let Some(l) = limit {
        probe.push(' ');
        probe.push_str(&q[l..]);
    }
    let count = |sql: &str| -> Option<i64> {
        conn.query_row(&format!("SELECT count(*) FROM ({sql})"), [], |r| r.get(0))
            .ok()
    };
    match (count(q), count(&probe)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

/// TEXT that is not valid UTF-8 is kept as bytes (nothing is silently replaced).
pub fn to_value(v: ValueRef<'_>) -> Value {
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::Int(i),
        ValueRef::Real(f) => Value::Float(f),
        ValueRef::Text(t) => match std::str::from_utf8(t) {
            Ok(s) => Value::Text(s.to_string()),
            Err(_) => Value::Bytes(t.to_vec()),
        },
        ValueRef::Blob(b) => Value::Bytes(b.to_vec()),
    }
}

/// Aggregate and window functions of SQLite (including JSON); a call in the outer SELECT (not in
/// a subquery) prevents the rowid.
const AGGREGATES: &[&str] = &[
    "count",
    "sum",
    "min",
    "max",
    "avg",
    "total",
    "group_concat",
    "string_agg",
    "json_group_array",
    "json_group_object",
    "jsonb_group_array",
    "jsonb_group_object",
    "median",
    "percentile",
    "percentile_cont",
    "percentile_disc",
    "row_number",
    "rank",
    "dense_rank",
    "percent_rank",
    "cume_dist",
    "ntile",
    "lag",
    "lead",
    "first_value",
    "last_value",
    "nth_value",
];

/// Is `name` a temporary view of this connection? Only [`optional_views`] creates those; views of
/// the database itself are in the schema `main`.
fn is_temp_view(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM temp.sqlite_master WHERE type = 'view' AND name = ?1 COLLATE NOCASE",
        [name],
        |_| Ok(()),
    )
    .is_ok()
}

/// The name under which SQLite returns the real rowid of `table`: the first of `rowid`,
/// `_rowid_`, `oid` that no column of the same name shadows. `None` if all are shadowed.
/// If SQLite does not know the table (view, schema prefix), it stays `rowid`.
pub fn rowid_name(conn: &Connection, table: &str) -> Option<&'static str> {
    let cols = column_names(conn, table);
    ["rowid", "_rowid_", "oid"]
        .into_iter()
        .find(|n| !cols.iter().any(|c| c.eq_ignore_ascii_case(n)))
}

/// Removes the quotes of an SQL identifier (`"a""b"`, `` `a` ``, `[a]`).
pub fn unquote_ident(t: &str) -> String {
    for (open, close) in [('"', '"'), ('`', '`'), ('[', ']')] {
        if let Some(inner) = t.strip_prefix(open).and_then(|x| x.strip_suffix(close)) {
            return if open == '[' {
                inner.to_string()
            } else {
                inner.replace(&format!("{close}{close}"), &close.to_string())
            };
        }
    }
    t.to_string()
}

fn splice_rowid(q: &str, alias: &str, rowid: &str, from_pos: usize) -> String {
    format!(
        "{}, {alias}.{rowid} AS {ROWID_ALIAS} {}",
        q[..from_pos].trim_end(),
        &q[from_pos..]
    )
}

/// Appends `<grain table>.rowid AS __flown6_rowid` as the **last** result column (so that
/// `ORDER BY <n>` means the same column) if the query is a simple SELECT query. Without a key
/// column the grain table is the first table after the top-level `FROM`.
/// Returns None if that could change the semantics (DISTINCT, GROUP BY, HAVING, set
/// operators, aggregate or window functions of the outer SELECT, subquery as primary table).
///
/// Does not check whether the table has its own column `rowid` – for that see
/// [`rewrite_with_rowid_in`].
pub fn rewrite_with_rowid(q: &str) -> Option<String> {
    let g = grain(None, q, None)?;
    Some(splice_rowid(q, &g.alias, "rowid", g.from_pos))
}

/// Like [`rewrite_with_rowid`], but with a name for the rowid that no column of the
/// table shadows (`rowid`, otherwise `_rowid_`, otherwise `oid`). If all three are shadowed,
/// the rewrite is skipped (`source_ref = row:<n>`).
pub fn rewrite_with_rowid_in(conn: &Connection, q: &str) -> Option<String> {
    rewrite_with_rowid_keyed(conn, q, None)
}

/// Like [`rewrite_with_rowid_in`], with the rowid of the table the key column `key` comes from
/// (the grain of a 1:N join: one result row per row of that table), see [`rowid_table`].
pub fn rewrite_with_rowid_keyed(conn: &Connection, q: &str, key: Option<&str>) -> Option<String> {
    let g = grain(Some(conn), q, key)?;
    // If a view for `optional_columns` shadows the table, its column `rowid` is the real
    // rowid ([`optional_views`]); a view does not know `_rowid_` and `oid`. Without this exception
    // such queries would lose their provenance (`row:<n>`) and with it the deleted rows.
    let name = if is_temp_view(conn, &g.table) {
        "rowid"
    } else {
        rowid_name(conn, &g.table)?
    };
    Some(splice_rowid(q, &g.alias, name, g.from_pos))
}

/// The table whose rowid is the provenance of the query's rows: the table of the key column
/// `key` (the `key: true` field), otherwise the first table after the top-level `FROM`. `None`
/// if the rows have no rowid (aggregation, set operators, subquery, …). The source panel reads
/// the original row from this table.
pub fn rowid_table(conn: &Connection, q: &str, key: Option<&str>) -> Option<String> {
    let q = q.trim().trim_end_matches(';').trim();
    grain(Some(conn), q, key).map(|g| g.table)
}

/// The table whose rowid identifies a result row.
struct Grain {
    /// Table name without quotes.
    table: String,
    /// Its name in the query (alias or quoted name), used to qualify the rowid.
    alias: String,
    /// Position of the top-level `FROM`.
    from_pos: usize,
}

/// One entry of the top-level FROM clause.
struct FromItem {
    /// Table name without quotes; empty for a subquery or table-valued function.
    table: String,
    /// Its name in the query (alias or quoted name).
    alias: String,
}

/// Grain table of a simple SELECT: the table of the key column if the query tells it
/// (`alias.column`, or a bare column that exactly one table of the FROM clause has), otherwise
/// the first table of the FROM clause.
fn grain(conn: Option<&Connection>, q: &str, key: Option<&str>) -> Option<Grain> {
    let toks = top_level_tokens(q);
    let upper: Vec<String> = toks.iter().map(|(_, w)| w.to_ascii_uppercase()).collect();
    // Only a simple SELECT without WITH, without set operators and grouping.
    if upper.first().map(String::as_str) != Some("SELECT") {
        return None;
    }
    for bad in [
        "DISTINCT",
        "ALL",
        "GROUP",
        "HAVING",
        "UNION",
        "INTERSECT",
        "EXCEPT",
        "WINDOW",
        "OVER",
        "VALUES",
        "FILTER",
    ] {
        if upper.iter().any(|w| w == bad) {
            return None;
        }
    }
    // Aggregates of the outer SELECT only: a scalar subquery (`(SELECT group_concat(…) …)`)
    // yields one value per outer row and keeps the cardinality.
    if outer_calls(q)
        .iter()
        .any(|f| AGGREGATES.iter().any(|a| f.eq_ignore_ascii_case(a)))
    {
        return None;
    }
    let from_idx = upper.iter().position(|w| w == "FROM")?;
    let items = from_items(q, &toks, &upper, from_idx);
    let first = items.first()?;
    let chosen = key
        .and_then(|k| key_item(conn, q, &toks, from_idx, &items, k))
        .unwrap_or(first);
    if chosen.table.is_empty() {
        return None;
    }
    Some(Grain {
        table: chosen.table.clone(),
        alias: chosen.alias.clone(),
        from_pos: toks[from_idx].0,
    })
}

/// Words that end the FROM clause.
fn ends_from(w: &str) -> bool {
    matches!(
        w,
        "WHERE"
            | "GROUP"
            | "HAVING"
            | "ORDER"
            | "LIMIT"
            | "WINDOW"
            | "UNION"
            | "INTERSECT"
            | "EXCEPT"
    )
}

/// Words between two entries of the FROM clause.
fn join_word(w: &str) -> bool {
    matches!(
        w,
        "JOIN" | "LEFT" | "RIGHT" | "FULL" | "INNER" | "OUTER" | "CROSS" | "NATURAL"
    )
}

/// The entries of the top-level FROM clause in order, with their aliases.
fn from_items(
    q: &str,
    toks: &[(usize, String)],
    upper: &[String],
    from_idx: usize,
) -> Vec<FromItem> {
    let mut items = Vec::new();
    let mut i = from_idx + 1;
    while i < toks.len() && !ends_from(&upper[i]) {
        let (at, word) = &toks[i];
        let mut table = String::new();
        let mut alias = String::new();
        if word == "(" {
            // Subquery or parenthesised join.
            i += 1;
        } else {
            let mut name = word.clone();
            i += 1;
            // `schema.table`: the table is the word after the dot.
            if let Some((next_at, next)) = toks.get(i)
                && q.get(at + word.len()..*next_at).map(str::trim) == Some(".")
            {
                name = next.clone();
                i += 1;
            }
            // `json_each(…)`: a table-valued function, no rowid of a table.
            if toks.get(i).is_some_and(|(_, w)| w == "(") {
                i += 1;
            } else {
                alias = name.clone();
                table = name;
            }
        }
        // Alias: `t AS a` or `t a`.
        if let Some(nu) = upper.get(i) {
            if nu == "AS" {
                if let Some((_, a)) = toks.get(i + 1) {
                    alias = a.clone();
                }
                i += 2;
            } else if !is_keyword(nu) && !ends_from(nu) && nu != "," && nu != "(" {
                alias = toks[i].1.clone();
                i += 1;
            }
        }
        items.push(FromItem {
            table: unquote_ident(&table),
            alias,
        });
        // Skip `INDEXED BY x`, `ON …`, `USING (…)` up to the next entry.
        while i < toks.len() && !ends_from(&upper[i]) && upper[i] != "," && !join_word(&upper[i]) {
            i += 1;
        }
        while i < toks.len() && (upper[i] == "," || join_word(&upper[i])) {
            i += 1;
        }
    }
    items
}

/// The FROM entry the key column `key` comes from, if the query tells it unambiguously.
fn key_item<'i>(
    conn: Option<&Connection>,
    q: &str,
    toks: &[(usize, String)],
    from_idx: usize,
    items: &'i [FromItem],
    key: &str,
) -> Option<&'i FromItem> {
    // The select list, split at its top-level commas.
    let mut bounds = vec![toks.first()?.0 + "SELECT".len()];
    for (at, w) in &toks[..from_idx] {
        if w == "," {
            bounds.push(*at);
            bounds.push(at + 1);
        }
    }
    bounds.push(toks[from_idx].0);
    let mut star = false;
    let mut found = None;
    for part in bounds.chunks(2) {
        let seg = q[part[0]..part[1]].trim();
        if seg == "*" || seg.ends_with(".*") {
            star = true;
            continue;
        }
        let (expr, out) = split_alias(seg);
        match column_ref(expr) {
            Some((qual, col)) => {
                if out.as_deref().unwrap_or(&col).eq_ignore_ascii_case(key) {
                    found = Some((qual, col));
                    break;
                }
            }
            // The key is computed (`CAST(…)`, `CASE …`): its table cannot be told.
            None if out.is_some_and(|o| o.eq_ignore_ascii_case(key)) => return None,
            None => {}
        }
    }
    let (qual, col) = match found {
        Some(f) => f,
        None if star => (None, key.to_string()),
        None => return None,
    };
    let mut tables = items.iter().filter(|it| !it.table.is_empty());
    match qual {
        Some(qn) => tables.find(|it| unquote_ident(&it.alias).eq_ignore_ascii_case(&qn)),
        None => {
            let conn = conn?;
            let mut having = tables.filter(|it| {
                column_names(conn, &it.table)
                    .iter()
                    .any(|c| c.eq_ignore_ascii_case(&col))
            });
            let one = having.next()?;
            having.next().is_none().then_some(one)
        }
    }
}

/// `expr AS name` / `expr name` → (expr, Some(name)); otherwise (expr, None).
fn split_alias(seg: &str) -> (&str, Option<String>) {
    let toks = top_level_tokens(seg);
    let n = toks.len();
    if n >= 2 && toks[n - 2].1.eq_ignore_ascii_case("AS") {
        return (
            seg[..toks[n - 2].0].trim(),
            Some(unquote_ident(&toks[n - 1].1)),
        );
    }
    // `t.col alias`: a name after whitespace that does not continue a dotted name.
    if n >= 2 {
        let (at, last) = &toks[n - 1];
        let before = &seg[..*at];
        if before.ends_with(char::is_whitespace)
            && !before.trim_end().ends_with('.')
            && column_ref(before.trim()).is_some()
        {
            return (before.trim(), Some(unquote_ident(last)));
        }
    }
    (seg, None)
}

/// `col`, `t.col` or `schema.t.col` (quoted or not) → (qualifier, column); anything else None.
fn column_ref(expr: &str) -> Option<(Option<String>, String)> {
    let mut parts = Vec::new();
    let mut rest = expr.trim();
    loop {
        let (ident, after) = take_ident(rest)?;
        parts.push(ident);
        let after = after.trim_start();
        if let Some(r) = after.strip_prefix('.') {
            rest = r.trim_start();
        } else if after.is_empty() {
            break;
        } else {
            return None;
        }
    }
    let col = parts.pop()?;
    if parts.len() > 2 {
        return None;
    }
    Some((parts.pop(), col))
}

/// An identifier at the start of `s` (bare or quoted), unquoted, and the rest.
fn take_ident(s: &str) -> Option<(String, &str)> {
    let b = s.as_bytes();
    let first = *b.first()?;
    let close = match first {
        b'"' => Some(b'"'),
        b'`' => Some(b'`'),
        b'[' => Some(b']'),
        _ => None,
    };
    if let Some(close) = close {
        let mut i = 1;
        while i < b.len() {
            if b[i] == close {
                // A doubled quote is part of the name.
                if close != b']' && b.get(i + 1) == Some(&close) {
                    i += 2;
                    continue;
                }
                return Some((unquote_ident(&s[..=i]), &s[i + 1..]));
            }
            i += 1;
        }
        return None;
    }
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return None;
    }
    let end = b
        .iter()
        .position(|c| !(c.is_ascii_alphanumeric() || *c == b'_' || *c == b'$'))
        .unwrap_or(b.len());
    let word = &s[..end];
    let w = word.to_ascii_uppercase();
    if is_keyword(&w) || matches!(w.as_str(), "CASE" | "CAST" | "NULL" | "SELECT") {
        return None;
    }
    Some((word.to_string(), &s[end..]))
}

/// Names of the function calls (`name (`) of the outer SELECT: at every parenthesis depth
/// (`coalesce(max(a), 0)` aggregates), but not inside a subquery `(SELECT …)`, whose
/// aggregates do not change the number of outer rows. Strings and comments are skipped.
fn outer_calls(q: &str) -> Vec<String> {
    let b = q.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'-' && b.get(i + 1) == Some(&b'-') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            i = q[i + 2..].find("*/").map_or(b.len(), |e| i + 2 + e + 2);
        } else if c == b'\'' || c == b'"' || c == b'`' || c == b'[' {
            i = skip_quoted(b, i);
        } else if c == b'(' {
            let word: String = q[i + 1..]
                .trim_start()
                .chars()
                .take_while(char::is_ascii_alphabetic)
                .collect();
            if word.eq_ignore_ascii_case("SELECT") || word.eq_ignore_ascii_case("WITH") {
                i = skip_group(b, i);
            } else {
                i += 1;
            }
        } else if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'$') {
                i += 1;
            }
            let name = &q[start..i];
            let mut j = i;
            while j < b.len() && b[j].is_ascii_whitespace() {
                j += 1;
            }
            if b.get(j) == Some(&b'(') {
                out.push(name.to_string());
            }
        } else {
            i += 1;
        }
    }
    out
}

/// Position after the quoted name or string starting at `i`.
fn skip_quoted(b: &[u8], mut i: usize) -> usize {
    let close = if b[i] == b'[' { b']' } else { b[i] };
    i += 1;
    while i < b.len() && b[i] != close {
        i += 1;
    }
    i + 1
}

/// Position after the parenthesised group starting at `i` (strings and comments respected).
fn skip_group(b: &[u8], mut i: usize) -> usize {
    let mut depth = 0i32;
    while i < b.len() {
        let c = b[i];
        if c == b'-' && b.get(i + 1) == Some(&b'-') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if c == b'/' && b.get(i + 1) == Some(&b'*') {
            i = b[i + 2..]
                .windows(2)
                .position(|w| w == b"*/")
                .map_or(b.len(), |e| i + 2 + e + 2);
            continue;
        }
        match c {
            b'\'' | b'"' | b'`' | b'[' => {
                i = skip_quoted(b, i);
                continue;
            }
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    b.len()
}

fn is_keyword(w: &str) -> bool {
    matches!(
        w,
        "WHERE"
            | "LEFT"
            | "RIGHT"
            | "INNER"
            | "OUTER"
            | "CROSS"
            | "JOIN"
            | "NATURAL"
            | "ORDER"
            | "LIMIT"
            | "ON"
            | "USING"
            | "FULL"
            | "INDEXED"
            | "NOT"
    )
}

/// Words at parenthesis level 0 (identifiers, keywords, quoted names, `(` groups as `(`).
pub(crate) fn top_level_tokens(q: &str) -> Vec<(usize, String)> {
    let b = q.as_bytes();
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'-' && b.get(i + 1) == Some(&b'-') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            i = q[i + 2..].find("*/").map_or(b.len(), |e| i + 2 + e + 2);
        } else if c == b'\'' || c == b'"' || c == b'`' || c == b'[' {
            let close = if c == b'[' { b']' } else { c };
            let start = i;
            i += 1;
            while i < b.len() && b[i] != close {
                i += 1;
            }
            i += 1;
            if depth == 0 && c != b'\'' {
                out.push((start, q[start..i.min(b.len())].to_string()));
            }
        } else if c == b'(' {
            if depth == 0 {
                out.push((i, "(".to_string()));
            }
            depth += 1;
            i += 1;
        } else if c == b')' {
            depth -= 1;
            i += 1;
        } else if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'$') {
                i += 1;
            }
            if depth == 0 {
                out.push((start, q[start..i].to_string()));
            }
        } else if c == b',' {
            if depth == 0 {
                out.push((i, ",".to_string()));
            }
            i += 1;
        } else {
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A query that never ends (damaged DB, expensive query) is interrupted after the deadline
    /// and ends with an error instead of stalling the run.
    #[test]
    fn endless_query_is_interrupted() {
        let c = Connection::open_in_memory().expect("db");
        watch_for(&c, std::time::Duration::from_millis(300));
        let t = std::time::Instant::now();
        let r = c.query_row(
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n) SELECT count(*) FROM n",
            [],
            |r| r.get::<_, i64>(0),
        );
        assert!(r.is_err());
        assert!(t.elapsed() < std::time::Duration::from_secs(10));
    }

    /// Cancelling a run interrupts a running query at once, not only at its deadline.
    #[test]
    fn cancel_interrupts_query() {
        let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let _w = CancelWatch::new(Some(flag.clone()));
        let c = Connection::open_in_memory().expect("db");
        watch_for(&c, std::time::Duration::from_secs(3600));
        let f = flag.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            f.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        let t = std::time::Instant::now();
        let r = c.query_row(
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n) SELECT count(*) FROM n",
            [],
            |r| r.get::<_, i64>(0),
        );
        assert!(r.is_err());
        assert!(t.elapsed() < std::time::Duration::from_secs(10));
    }

    /// A rollback journal whose end refers to a super-journal `super_path`.
    fn journal_with_super(db_pages: u32, super_path: &str) -> Vec<u8> {
        const MAGIC: [u8; 8] = [0xd9, 0xd5, 0x05, 0xf9, 0x20, 0xa1, 0x63, 0xd7];
        let mut j = MAGIC.to_vec();
        for v in [0u32, 0, db_pages, 512, 4096] {
            j.extend(v.to_be_bytes());
        }
        j.resize(512, 0);
        j.extend(0u32.to_be_bytes());
        j.extend(super_path.as_bytes());
        j.extend((super_path.len() as u32).to_be_bytes());
        let sum: u32 = super_path.bytes().map(u32::from).sum();
        j.extend(sum.to_be_bytes());
        j.extend(MAGIC);
        j
    }

    /// An image can bring along, next to the database, a journal that names an arbitrary file of the
    /// analysis machine as its super-journal. Older SQLite versions (checked: 3.45.1)
    /// delete this file after the rollback; the bundled version (`bundled`) only does so
    /// if the name looks like a super-journal and the file refers to the journal. The
    /// test pins this down in case it is ever linked against a system SQLite.
    #[test]
    fn broken_hot_journal_falls_back_to_main_file() {
        let img_dir = tempfile::tempdir().expect("tmp");
        let db = img_dir.path().join("a.db");
        {
            let c = Connection::open(&db).expect("open");
            c.execute_batch(
                "PRAGMA page_size=4096; CREATE TABLE t(x); INSERT INTO t VALUES (1),(2),(3);",
            )
            .expect("create");
        }
        // Hot journal that announces 3 pages but contains only garbage for page 1.
        let mut j = vec![0u8; 512];
        j[..8].copy_from_slice(&[0xd9, 0xd5, 0x05, 0xf9, 0x20, 0xa1, 0x63, 0xd7]);
        j[8..12].copy_from_slice(&3u32.to_be_bytes());
        let pages = (std::fs::metadata(&db).expect("md").len() / 4096) as u32;
        j[16..20].copy_from_slice(&pages.to_be_bytes());
        j[20..24].copy_from_slice(&512u32.to_be_bytes());
        j[24..28].copy_from_slice(&4096u32.to_be_bytes());
        j.extend_from_slice(&1u32.to_be_bytes());
        j.extend(std::iter::repeat_n(0xAB, 4096));
        // Checksum: nonce (0) plus every 200th byte from page size − 200 (20 bytes of 0xAB).
        j.extend_from_slice(&(20u32 * 0xAB).to_be_bytes());
        std::fs::write(img_dir.path().join("a.db-journal"), &j).expect("journal");
        let image = flown6_image::open_image(img_dir.path()).expect("image");
        let out = tempfile::tempdir().expect("tmp");
        let mut f = image.open("a.db").expect("db");
        let lease = flown6_guard::temp::lease();
        let (copy, note) =
            make_copy_noted(image.as_ref(), "a.db", &mut *f, out.path(), None, &lease)
                .expect("copy");
        let c = open_immutable(&copy).expect("open copy");
        let n: i64 = c
            .query_row("SELECT count(*) FROM t", [], |r| r.get(0))
            .expect("count");
        assert_eq!(n, 3);
        // The fallback is reported, not silent.
        assert!(note.is_some_and(|n| n.main_only && n.text.contains("main file")));
    }

    #[test]
    fn hot_journal_cannot_delete_files_outside_the_copy() {
        let dir = tempfile::tempdir().expect("dir");
        let img_dir = dir.path().join("img");
        std::fs::create_dir_all(&img_dir).expect("mkdir");
        {
            let c = Connection::open(img_dir.join("a.db")).expect("open");
            c.execute_batch("CREATE TABLE t(a TEXT); INSERT INTO t VALUES ('x');")
                .expect("setup");
        }
        let pages = (std::fs::metadata(img_dir.join("a.db")).expect("md").len() / 4096) as u32;
        let victim = dir.path().join("fall.flown6");
        std::fs::write(&victim, b"wichtig").expect("victim");
        std::fs::write(
            img_dir.join("a.db-journal"),
            journal_with_super(pages, &victim.to_string_lossy()),
        )
        .expect("journal");
        let img = flown6_image::open_image(&img_dir).expect("img");
        let mut f = img.open("a.db").expect("open");
        let tmp = tempfile::tempdir().expect("tmp");
        let conn = open_copy(img.as_ref(), "a.db", &mut *f, tmp.path()).expect("copy");
        assert!(victim.exists(), "file outside the copy was deleted");
        assert_eq!(std::fs::read(&victim).expect("read"), b"wichtig");
        let got = run(&conn, "SELECT a FROM t").expect("q");
        assert_eq!(got.len(), 1);
    }

    /// Image folder with `a.db` and its WAL: row 1 in the main file, rows 2, 3 and 4 each in a
    /// commit of their own only in the WAL. `init` runs before (in the main file).
    fn wal_image(init: &str) -> tempfile::TempDir {
        let work = tempfile::tempdir().expect("dir");
        let img = tempfile::tempdir().expect("dir");
        let c = Connection::open(work.path().join("a.db")).expect("open");
        c.create_scalar_function(
            "appf",
            1,
            rusqlite::functions::FunctionFlags::SQLITE_UTF8
                | rusqlite::functions::FunctionFlags::SQLITE_DETERMINISTIC,
            |x| x.get::<String>(0),
        )
        .expect("function");
        c.execute_batch(&format!(
            "PRAGMA page_size = 4096; PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;
             CREATE TABLE t (id INTEGER PRIMARY KEY, body TEXT); CREATE TABLE u (x TEXT);
             {init}
             INSERT INTO t VALUES (1, 'eins'); INSERT INTO u VALUES ('u');
             PRAGMA wal_checkpoint(TRUNCATE);
             INSERT INTO t VALUES (2, 'zwei'); INSERT INTO t VALUES (3, 'drei');
             INSERT INTO t VALUES (4, 'vier');"
        ))
        .expect("init");
        for f in ["a.db", "a.db-wal"] {
            std::fs::copy(work.path().join(f), img.path().join(f)).expect("copy");
        }
        img
    }

    /// References of all rows of `SELECT id, body FROM t`, the error text and the notes.
    fn read_wal_image(dir: &Path) -> (Vec<String>, Option<String>, Vec<String>) {
        let img = flown6_image::open_image(dir).expect("img");
        let entry = img.entry("a.db").expect("entry").clone();
        let spec: Source = serde_yaml::from_str(
            "kind: sqlite\npath_glob: a.db\nquery: \"SELECT id, body FROM t\"",
        )
        .expect("spec");
        let ctx = ExtractCtx {
            image: img.as_ref(),
            entry: &entry,
            catalog_root: dir,
            sqlite_copies: None,
            shared: None,
            row_reads: None,
            variant: Default::default(),
            keychain: None,
            only_ref: None,
            key_column: None,
            report: Default::default(),
        };
        let mut f = img.open("a.db").expect("open");
        let mut refs = Vec::new();
        let r = SqliteExtractor.rows(&mut *f, &spec, &ctx, &mut |r| {
            refs.push(r.source_ref);
            Ok(())
        });
        let notes = ctx.report.into_inner().notes;
        (refs, r.err().map(|e| e.to_string()), notes)
    }

    /// Breaks the page of table `t` in the last commit of the WAL, with valid checksums.
    fn break_last_commit(wal: &mut [u8]) {
        let be = wal[3] & 1 == 1;
        let ps = 4096;
        let mut sum = crate::wal::checksum(be, &wal[..24], (0, 0));
        let frames = (wal.len() - 32) / (24 + ps);
        for i in 0..frames {
            let (h, page) = wal[32 + i * (24 + ps)..32 + (i + 1) * (24 + ps)].split_at_mut(24);
            if i == frames - 1 {
                assert_eq!(page[0], 0x0D, "leaf of `t`");
                // Cell pointers far outside the cell content.
                page[8..16].fill(0x00);
            }
            sum = crate::wal::checksum(be, page, crate::wal::checksum(be, &h[..8], sum));
            h[16..20].copy_from_slice(&sum.0.to_be_bytes());
            h[20..24].copy_from_slice(&sum.1.to_be_bytes());
        }
    }

    /// An index over an SQL function of the app: `quick_check` cannot run, but nothing is
    /// damaged – the rows in the WAL are current rows.
    #[test]
    fn wal_applies_despite_functions_only_the_app_knows() {
        let dir = wal_image("CREATE INDEX ix ON t (appf(body));");
        let (refs, err, notes) = read_wal_image(dir.path());
        assert_eq!(refs, ["rowid:1", "rowid:2", "rowid:3", "rowid:4"]);
        assert_eq!((err, notes), (None, vec![]));
    }

    /// The WAL breaks the database: the main file applies, and the newer commits of the WAL are
    /// not delivered as deleted rows.
    #[test]
    fn rows_of_an_unapplied_wal_are_not_deleted() {
        let dir = wal_image("");
        let p = dir.path().join("a.db-wal");
        let mut wal = std::fs::read(&p).expect("wal");
        break_last_commit(&mut wal);
        std::fs::write(&p, wal).expect("write");
        let (refs, err, notes) = read_wal_image(dir.path());
        assert_eq!(refs, ["rowid:1"]);
        assert!(err.is_some_and(|e| e.contains("state of the main file")));
        assert!(notes.iter().any(|n| n.starts_with("WAL history not read")));
    }

    /// Damage in the main file itself is no reason to give up the WAL.
    #[test]
    fn wal_applies_when_the_main_file_is_damaged_too() {
        let dir = wal_image("");
        let p = dir.path().join("a.db");
        let mut db = std::fs::read(&p).expect("db");
        // Page 3: the only page of table `u`.
        db[2 * 4096..2 * 4096 + 16].fill(0xEE);
        std::fs::write(&p, db).expect("write");
        let (refs, err, _) = read_wal_image(dir.path());
        assert_eq!(refs, ["rowid:1", "rowid:2", "rowid:3", "rowid:4"]);
        assert!(err.is_some_and(|e| e.contains("with and without its WAL")));
    }

    #[test]
    fn only_structural_messages_are_damage() {
        for m in [
            "NULL value in r.b",
            "TEXT value in t.n",
            "non-INT value in t.n",
            "CHECK constraint failed in t",
            "malformed inverted index for FTS5 table main.f",
        ] {
            assert!(is_logical_message(m), "{m}");
        }
        for m in [
            "*** in database main ***\nTree 3 page 3: btreeInitPage() returns error code 11",
            "wrong # of entries in index ix",
            "Page 7 is never used",
        ] {
            assert!(!is_logical_message(m), "{m}");
        }
    }

    /// Several descriptions of the same database: the search for deleted cells runs once
    /// (remembered in the shared slot); every query still gets its recovered rows.
    #[test]
    fn carved_cells_are_shared_between_descriptions() {
        let dir = tempfile::tempdir().expect("dir");
        {
            let c = Connection::open(dir.path().join("a.db")).expect("open");
            c.execute_batch(
                "PRAGMA secure_delete = OFF;
                 CREATE TABLE t (id INTEGER PRIMARY KEY, body TEXT);",
            )
            .expect("init");
            for i in 1..=50 {
                c.execute(
                    "INSERT INTO t VALUES (?1, ?2)",
                    rusqlite::params![i, format!("Zeile {i}")],
                )
                .expect("ins");
            }
            c.execute_batch("DELETE FROM t WHERE id = 50;")
                .expect("del");
            let c = Connection::open(dir.path().join("clean.db")).expect("open");
            c.execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY, body TEXT); INSERT INTO t VALUES (1, 'x');")
                .expect("init");
        }
        let img = flown6_image::open_image(dir.path()).expect("img");
        let copies = SqliteCopies::new(["a.db", "a.db", "clean.db", "clean.db"]);
        let run = |path: &str, query: &str| -> Vec<String> {
            let entry = img.entry(path).expect("entry").clone();
            let spec: Source = serde_yaml::from_str(&format!(
                "kind: sqlite\npath_glob: {path}\nquery: \"{query}\""
            ))
            .expect("spec");
            let ctx = ExtractCtx {
                image: img.as_ref(),
                entry: &entry,
                catalog_root: dir.path(),
                sqlite_copies: Some(&copies),
                shared: None,
                row_reads: None,
                variant: Default::default(),
                keychain: None,
                only_ref: None,
                key_column: None,
                report: Default::default(),
            };
            let mut f = img.open(path).expect("open");
            let mut refs = Vec::new();
            SqliteExtractor
                .rows(&mut *f, &spec, &ctx, &mut |r| {
                    refs.push(r.source_ref);
                    Ok(())
                })
                .expect("rows");
            refs
        };
        for query in ["SELECT id, body FROM t", "SELECT body FROM t"] {
            let refs = run("a.db", query);
            assert_eq!(refs.len(), 50, "{query}: {refs:?}");
            assert_eq!(
                refs.last().map(String::as_str),
                Some("recovered:carved:rowid:50")
            );
        }
        let slot = copies.slot("a.db").expect("slot");
        assert_eq!(slot.carved.get().map(|c| c.len()), Some(1));
        for _ in 0..2 {
            assert_eq!(run("clean.db", "SELECT id, body FROM t"), ["rowid:1"]);
        }
        let slot = copies.slot("clean.db").expect("slot");
        assert_eq!(slot.carved.get().map(|c| c.len()), Some(0));
    }

    /// `optional_columns` (ADR 0059): the missing column is NULL, the provenance stays the real
    /// rowid, and deleted rows also come back from the database with the older schema.
    #[test]
    fn table_union_over_tables_with_ids_in_their_names() {
        let dir = tempfile::tempdir().expect("dir");
        {
            let c = Connection::open(dir.path().join("u.db")).expect("open");
            c.execute_batch(
                "CREATE TABLE played_111 (item TEXT, ts INTEGER);
                 CREATE TABLE played_222 (item TEXT, ts INTEGER);
                 CREATE TABLE played_other (x TEXT);
                 CREATE TABLE unrelated (item TEXT, ts INTEGER);
                 INSERT INTO played_111 VALUES ('a', 1), ('b', 2);
                 INSERT INTO played_222 VALUES ('c', 3);
                 INSERT INTO played_other VALUES ('no');
                 INSERT INTO unrelated VALUES ('no', 9);",
            )
            .expect("init");
        }
        let img = flown6_image::open_image(dir.path()).expect("img");
        let entry = img.entry("u.db").expect("entry").clone();
        let spec: Source = serde_yaml::from_str(
            "kind: sqlite\npath_glob: u.db\ntable_union: { played: \"played_*\" }\nvariants:\n  - name: v\n    requires: { played: [item, ts] }\n    query: \"SELECT item, ts, _table FROM played ORDER BY ts\"",
        )
        .expect("spec");
        let ctx = ExtractCtx {
            image: img.as_ref(),
            entry: &entry,
            catalog_root: dir.path(),
            sqlite_copies: None,
            shared: None,
            row_reads: None,
            variant: Default::default(),
            keychain: None,
            only_ref: None,
            key_column: None,
            report: Default::default(),
        };
        let mut f = img.open("u.db").expect("open");
        let mut rows = Vec::new();
        SqliteExtractor
            .rows(&mut *f, &spec, &ctx, &mut |r| {
                rows.push(r);
                Ok(())
            })
            .expect("rows");
        let items: Vec<String> = rows
            .iter()
            .filter_map(|r| match &r.node {
                Value::Map(m) => match (m.get("item"), m.get("_table")) {
                    (Some(Value::Text(i)), Some(Value::Text(t))) => Some(format!("{i}@{t}")),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        assert_eq!(items, ["a@played_111", "b@played_111", "c@played_222"]);
        assert!(like_star("Chat_*", "Chat_abc") && !like_star("Chat_*", "Chats"));
    }

    #[test]
    fn optional_columns_keep_rowid_and_deleted_rows() {
        let dir = tempfile::tempdir().expect("dir");
        {
            let c = Connection::open(dir.path().join("o.db")).expect("open");
            c.execute_batch(
                "PRAGMA secure_delete = OFF;
                 CREATE TABLE t (id INTEGER PRIMARY KEY, body TEXT);",
            )
            .expect("init");
            for i in 1..=50 {
                c.execute(
                    "INSERT INTO t VALUES (?1, ?2)",
                    rusqlite::params![i * 10, format!("Zeile {i}")],
                )
                .expect("ins");
            }
            c.execute_batch("DELETE FROM t WHERE id = 500;")
                .expect("del");
        }
        let img = flown6_image::open_image(dir.path()).expect("img");
        let entry = img.entry("o.db").expect("entry").clone();
        let spec: Source = serde_yaml::from_str(
            "kind: sqlite\npath_glob: o.db\nquery: \"SELECT id, body, extra FROM t\"\noptional_columns: { t: [extra] }",
        )
        .expect("spec");
        let ctx = ExtractCtx {
            image: img.as_ref(),
            entry: &entry,
            catalog_root: dir.path(),
            sqlite_copies: None,
            shared: None,
            row_reads: None,
            variant: Default::default(),
            keychain: None,
            only_ref: None,
            key_column: None,
            report: Default::default(),
        };
        let mut f = img.open("o.db").expect("open");
        let mut rows = Vec::new();
        SqliteExtractor
            .rows(&mut *f, &spec, &ctx, &mut |r| {
                rows.push(r);
                Ok(())
            })
            .expect("rows");
        assert_eq!(rows.len(), 50);
        assert_eq!(rows[0].source_ref, "rowid:10");
        assert!(matches!(&rows[0].node, Value::Map(m) if m.get("extra") == Some(&Value::Null)));
        assert_eq!(rows[49].source_ref, "recovered:carved:rowid:500");
    }

    /// `optional_columns` for a table that is missing entirely: when the query still does not fit
    /// (it names other columns of that table), the reason names the missing table, not the
    /// column SQLite happened to stumble over.
    #[test]
    fn missing_optional_table_is_named_as_the_reason() {
        let dir = tempfile::tempdir().expect("dir");
        {
            let c = Connection::open(dir.path().join("h.db")).expect("open");
            c.execute_batch("CREATE TABLE other (x INTEGER);")
                .expect("init");
        }
        let img = flown6_image::open_image(dir.path()).expect("img");
        let entry = img.entry("h.db").expect("entry").clone();
        let spec: Source = serde_yaml::from_str(
            "kind: sqlite\npath_glob: h.db\nquery: \"SELECT Z_PK, ZDATE, ZACC FROM ZHINT\"\noptional_columns: { ZHINT: [ZACC] }",
        )
        .expect("spec");
        let ctx = ExtractCtx {
            image: img.as_ref(),
            entry: &entry,
            catalog_root: dir.path(),
            sqlite_copies: None,
            shared: None,
            row_reads: None,
            variant: Default::default(),
            keychain: None,
            report: Default::default(),
            only_ref: None,
            key_column: None,
        };
        let mut f = img.open("h.db").expect("open");
        let err = SqliteExtractor
            .rows(&mut *f, &spec, &ctx, &mut |_| Ok(()))
            .expect_err("uncovered");
        let ExtractError::Uncovered(u) = err else {
            panic!("{err}")
        };
        assert!(
            u.reason.starts_with("table ZHINT missing ("),
            "{}",
            u.reason
        );
    }

    #[test]
    fn rewrites_simple_queries() {
        assert_eq!(
            rewrite_with_rowid(
                "SELECT m.id, m.ts FROM messages m LEFT JOIN chats c ON m.chat_id = c.id"
            )
            .as_deref(),
            Some(
                "SELECT m.id, m.ts, m.rowid AS __flown6_rowid FROM messages m LEFT JOIN chats c ON m.chat_id = c.id"
            )
        );
        assert_eq!(
            rewrite_with_rowid("select a from t where x = 1").as_deref(),
            Some("select a, t.rowid AS __flown6_rowid from t where x = 1")
        );
        assert_eq!(
            rewrite_with_rowid("SELECT a FROM t AS z").as_deref(),
            Some("SELECT a, z.rowid AS __flown6_rowid FROM t AS z")
        );
        assert!(rewrite_with_rowid("SELECT DISTINCT a FROM t").is_none());
        assert!(rewrite_with_rowid("SELECT count(*) FROM t").is_none());
        assert!(rewrite_with_rowid("WITH x AS (SELECT 1) SELECT * FROM x").is_none());
        assert!(rewrite_with_rowid("SELECT a FROM (SELECT a FROM t)").is_none());
        assert!(rewrite_with_rowid("SELECT a FROM t UNION SELECT b FROM u").is_none());
        // Aggregates also with spaces, nested or as a JSON aggregate.
        assert!(rewrite_with_rowid("SELECT count (*) FROM t").is_none());
        assert!(rewrite_with_rowid("SELECT coalesce(max(a), 0) FROM t").is_none());
        assert!(rewrite_with_rowid("SELECT json_group_array(a) FROM t").is_none());
        assert!(rewrite_with_rowid("SELECT a FROM t GROUP BY a").is_none());
        assert!(rewrite_with_rowid("SELECT a, row_number() OVER () FROM t").is_none());
        // A name in a string is not a call.
        assert!(rewrite_with_rowid("SELECT a FROM t WHERE b = 'count(x)'").is_some());
        assert_eq!(unquote_ident("\"a\"\"b\""), "a\"b");
        assert_eq!(unquote_ident("[a b]"), "a b");
    }

    fn run(conn: &Connection, q: &str) -> Result<Vec<Row>, ExtractError> {
        let mut got = Vec::new();
        run_query(conn, q, &mut |r| {
            got.push(r);
            Ok(())
        })?;
        Ok(got)
    }

    #[test]
    fn shadowed_rowid_uses_an_unshadowed_alias() {
        let conn = Connection::open_in_memory().expect("db");
        conn.execute_batch(
            "CREATE TABLE t(rowid TEXT, a TEXT); INSERT INTO t VALUES ('99', 'x'), ('98', 'y');
             CREATE TABLE u(\"RowId\" INTEGER, _rowid_ INTEGER, a TEXT); INSERT INTO u VALUES (7, 8, 'x');
             CREATE TABLE v(rowid, _rowid_, oid, a); INSERT INTO v VALUES (5, 6, 7, 'x');
             CREATE TABLE \"q x\"(oid, a); INSERT INTO \"q x\" VALUES (42, 'x');",
        )
        .expect("setup");
        assert_eq!(rowid_name(&conn, "t"), Some("_rowid_"));
        assert_eq!(rowid_name(&conn, "u"), Some("oid"));
        assert_eq!(rowid_name(&conn, "v"), None);
        assert_eq!(rowid_name(&conn, "q x"), Some("rowid"));
        assert_eq!(
            rewrite_with_rowid_in(&conn, "SELECT a FROM t").as_deref(),
            Some("SELECT a, t._rowid_ AS __flown6_rowid FROM t")
        );
        assert!(rewrite_with_rowid_in(&conn, "SELECT a FROM v").is_none());
        let refs = |q: &str| -> Vec<String> {
            run(&conn, q)
                .expect("q")
                .into_iter()
                .map(|r| r.source_ref)
                .collect()
        };
        // The own column `rowid` stays content; the provenance is the real row number.
        assert_eq!(
            refs("SELECT rowid AS r, a FROM t"),
            vec!["rowid:1", "rowid:2"]
        );
        assert_eq!(refs("SELECT a FROM u x"), vec!["rowid:1"]);
        assert_eq!(refs("SELECT a FROM v"), vec!["row:0"]);
        assert_eq!(refs("SELECT a FROM \"q x\""), vec!["rowid:1"]);
    }

    #[test]
    fn schema_qualified_table_with_shadowed_rowid() {
        let conn = Connection::open_in_memory().expect("db");
        conn.execute_batch(
            "CREATE TABLE t(rowid INTEGER, a TEXT); INSERT INTO t VALUES (99, 'x'), (98, 'y');",
        )
        .expect("setup");
        let refs = |q: &str| -> Vec<String> {
            run(&conn, q)
                .expect("q")
                .into_iter()
                .map(|r| r.source_ref)
                .collect()
        };
        // The column `rowid` is content (99, 98), not the row number.
        assert_eq!(refs("SELECT a FROM main.t"), vec!["rowid:1", "rowid:2"]);
        assert_eq!(
            refs("SELECT a FROM main.t AS x"),
            vec!["rowid:1", "rowid:2"]
        );
        assert_eq!(refs("SELECT a FROM main.t x"), vec!["rowid:1", "rowid:2"]);
        assert_eq!(
            refs("SELECT a FROM \"main\".\"t\" WHERE a > ''"),
            vec!["rowid:1", "rowid:2"]
        );
    }

    #[test]
    fn positional_order_by_keeps_its_meaning() {
        let conn = Connection::open_in_memory().expect("db");
        conn.execute_batch(
            "CREATE TABLE t(a TEXT, b INTEGER); INSERT INTO t VALUES ('x', 2), ('y', 1), ('z', 3);",
        )
        .expect("setup");
        let got = run(&conn, "SELECT a, b FROM t ORDER BY 1 DESC").expect("q");
        let refs: Vec<&str> = got.iter().map(|r| r.source_ref.as_str()).collect();
        assert_eq!(refs, vec!["rowid:3", "rowid:2", "rowid:1"]);
        assert!(
            matches!(&got[0].node, Value::Map(m) if m.len() == 2 && m.get("a") == Some(&Value::Text("z".into())))
        );
    }

    #[test]
    fn aggregates_unknown_to_the_tokenizer_get_no_rowid() {
        let conn = Connection::open_in_memory().expect("db");
        conn.execute_batch("CREATE TABLE t(a TEXT); INSERT INTO t VALUES ('x'), ('y');")
            .expect("setup");
        // The word list knows `count`, but SQLite itself is the authority: the program
        // aggregates, so no rowid.
        assert!(aggregates(&conn, "SELECT count (*) FROM t"));
        assert!(aggregates(&conn, "SELECT json_group_array(a) FROM t"));
        assert!(aggregates(&conn, "SELECT max(rowid) FROM t"));
        assert!(aggregates(&conn, "SELECT min(a) FROM t"));
        conn.execute_batch("CREATE INDEX ta ON t(a)")
            .expect("index");
        assert!(aggregates(&conn, "SELECT max(a) FROM t"));
        assert!(aggregates(&conn, "SELECT count(*) FROM t WHERE a > 'a'"));
        assert!(!aggregates(&conn, "SELECT a FROM t"));
        let got = run(&conn, "SELECT json_group_array(a) AS j FROM t").expect("q");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].source_ref, "row:0");
    }

    #[test]
    fn duplicate_column_names_are_an_error() {
        let conn = Connection::open_in_memory().expect("db");
        conn.execute_batch("CREATE TABLE t(id, x); CREATE TABLE u(id, t_id); INSERT INTO t VALUES (1, 2); INSERT INTO u VALUES (5, 1);")
            .expect("setup");
        let err =
            run(&conn, "SELECT t.id, u.id FROM t JOIN u ON u.t_id = t.id").expect_err("duplicate");
        assert!(err.to_string().contains("`id`"), "{err}");
        run(
            &conn,
            "SELECT t.id, u.id AS uid FROM t JOIN u ON u.t_id = t.id",
        )
        .expect("aliased");
    }

    #[test]
    fn invalid_utf8_text_stays_bytes() {
        let conn = Connection::open_in_memory().expect("db");
        conn.execute_batch(
            "CREATE TABLE t(a TEXT); INSERT INTO t VALUES (CAST(x'41ff42' AS TEXT)), ('ok');",
        )
        .expect("setup");
        let got = run(&conn, "SELECT a FROM t").expect("q");
        assert!(
            matches!(&got[0].node, Value::Map(m) if m.get("a") == Some(&Value::Bytes(vec![0x41, 0xff, 0x42])))
        );
        assert!(
            matches!(&got[1].node, Value::Map(m) if m.get("a") == Some(&Value::Text("ok".into())))
        );
    }

    #[test]
    fn query_yields_rowids_and_falls_back() {
        let conn = Connection::open_in_memory().expect("db");
        conn.execute_batch("CREATE TABLE t(a TEXT, b BLOB); INSERT INTO t VALUES ('x', x'0102'); INSERT INTO t VALUES ('y', NULL); CREATE TABLE w(k INTEGER PRIMARY KEY, v) WITHOUT ROWID;")
            .expect("setup");
        let mut got = Vec::new();
        run_query(&conn, "SELECT a, b FROM t", &mut |r| {
            got.push(r);
            Ok(())
        })
        .expect("query");
        assert_eq!(got[1].source_ref, "rowid:2");
        assert!(
            matches!(&got[0].node, Value::Map(m) if m.get("b") == Some(&Value::Bytes(vec![1, 2])))
        );
        let mut refs = Vec::new();
        run_query(&conn, "SELECT DISTINCT a FROM t", &mut |r| {
            refs.push(r.source_ref);
            Ok(())
        })
        .expect("q");
        assert_eq!(refs, vec!["row:0", "row:1"]);
        run_query(&conn, "SELECT k FROM w", &mut |_| Ok(())).expect("without rowid falls back");
    }

    fn refs_with(conn: &Connection, q: &str, key: Option<&str>) -> Vec<String> {
        let mut got = Vec::new();
        run_query_with(conn, q, &Provenance::keyed(key), &mut |r| {
            got.push(r.source_ref);
            Ok(())
        })
        .expect("query");
        got
    }

    /// An aggregate in a scalar subquery yields one value per outer row: the rows keep their
    /// rowid (and with it WAL and carving recovery), unlike an aggregate of the outer SELECT.
    #[test]
    fn scalar_subquery_aggregates_keep_the_rowid() {
        let conn = Connection::open_in_memory().expect("db");
        conn.execute_batch(
            "CREATE TABLE message(ROWID INTEGER PRIMARY KEY, text TEXT);
             CREATE TABLE handle(id TEXT, m INTEGER);
             INSERT INTO message VALUES (5, 'a'), (7, 'b');
             INSERT INTO handle VALUES ('x', 5), ('y', 5), ('z', 7);",
        )
        .expect("setup");
        let q = "SELECT m.ROWID AS id, m.text, (SELECT group_concat(h.id) FROM handle h WHERE h.m = m.ROWID) AS participants FROM message m ORDER BY m.ROWID";
        assert!(aggregates(&conn, q), "SQLite's program aggregates");
        assert!(rewrite_with_rowid(q).is_some());
        assert_eq!(refs_with(&conn, q, None), ["rowid:5", "rowid:7"]);
        // `coalesce(max(…))` aggregates the outer SELECT although inside parentheses.
        assert!(rewrite_with_rowid("SELECT coalesce(max(text), '') FROM message").is_none());
        assert!(rewrite_with_rowid("SELECT a FROM t WHERE b IN (SELECT max(c) FROM u)").is_some());
        assert!(
            rewrite_with_rowid("SELECT (WITH x AS (SELECT 1) SELECT count(*) FROM x) AS n FROM t")
                .is_some()
        );
    }

    /// A user aggregate the word list does not know: the row-count check sees that the outer
    /// SELECT folds the rows, so no rowid; inside a scalar subquery it passes.
    #[test]
    fn row_count_check_catches_unknown_outer_aggregates() {
        struct Concat;
        impl rusqlite::functions::Aggregate<String, String> for Concat {
            fn init(&self, _: &mut rusqlite::functions::Context<'_>) -> rusqlite::Result<String> {
                Ok(String::new())
            }
            fn step(
                &self,
                ctx: &mut rusqlite::functions::Context<'_>,
                acc: &mut String,
            ) -> rusqlite::Result<()> {
                acc.push_str(&ctx.get::<String>(0)?);
                Ok(())
            }
            fn finalize(
                &self,
                _: &mut rusqlite::functions::Context<'_>,
                acc: Option<String>,
            ) -> rusqlite::Result<String> {
                Ok(acc.unwrap_or_default())
            }
        }
        let conn = Connection::open_in_memory().expect("db");
        conn.create_aggregate_function(
            "glue",
            1,
            rusqlite::functions::FunctionFlags::SQLITE_UTF8,
            Concat,
        )
        .expect("aggregate");
        conn.execute_batch("CREATE TABLE t(a TEXT); INSERT INTO t VALUES ('x'), ('y'), ('z');")
            .expect("setup");
        assert_eq!(
            refs_with(&conn, "SELECT glue(a) AS g FROM t", None),
            ["row:0"]
        );
        assert_eq!(
            refs_with(
                &conn,
                "SELECT a, (SELECT glue(a) FROM t) AS g FROM t ORDER BY a DESC LIMIT 2",
                None
            ),
            ["rowid:3", "rowid:2"]
        );
    }

    /// 1:N join: the rowid comes from the table of the `key: true` column, not from the first
    /// table after FROM. Two data rows of one contact get their own rowids, and deleting the
    /// first does not move its key to the second.
    #[test]
    fn rowid_comes_from_the_table_of_the_key_column() {
        let conn = Connection::open_in_memory().expect("db");
        conn.execute_batch(
            "CREATE TABLE raw_contacts(_id INTEGER PRIMARY KEY, name TEXT);
             CREATE TABLE data(_id INTEGER PRIMARY KEY, raw_contact_id INTEGER, data1 TEXT);
             INSERT INTO raw_contacts VALUES (1, 'Quilla');
             INSERT INTO data VALUES (2, 1, '+99912345601'), (3, 1, 'quilla@example.org');",
        )
        .expect("setup");
        let q = "SELECT data._id AS data_id, raw_contacts.name AS name, data.data1 AS value
                   FROM raw_contacts LEFT OUTER JOIN data ON data.raw_contact_id = raw_contacts._id
                  ORDER BY data._id";
        assert_eq!(refs_with(&conn, q, None), ["rowid:1", "rowid:1"]);
        assert_eq!(refs_with(&conn, q, Some("data_id")), ["rowid:2", "rowid:3"]);
        assert_eq!(
            rowid_table(&conn, q, Some("data_id")).as_deref(),
            Some("data")
        );
        // Aliases, quoted names, bare columns that only one table has, `t.col alias`.
        let q2 = "SELECT d.\"_id\" id, r.name FROM raw_contacts AS r JOIN data d ON d.raw_contact_id = r._id";
        assert_eq!(refs_with(&conn, q2, Some("id")), ["rowid:2", "rowid:3"]);
        let q3 = "SELECT data1, name FROM raw_contacts r, data WHERE raw_contact_id = r._id ORDER BY data1";
        assert_eq!(refs_with(&conn, q3, Some("data1")), ["rowid:2", "rowid:3"]);
        // A bare column both tables have, or a computed key: first table as before.
        let q4 = "SELECT data._id, name FROM raw_contacts JOIN data ON raw_contact_id = raw_contacts._id";
        assert_eq!(refs_with(&conn, q4, Some("_id")), ["rowid:2", "rowid:3"]);
        let q5 = "SELECT CAST(data._id AS TEXT) AS k, name FROM raw_contacts JOIN data ON raw_contact_id = raw_contacts._id";
        assert_eq!(refs_with(&conn, q5, Some("k")), ["rowid:1", "rowid:1"]);
        conn.execute_batch("DELETE FROM data WHERE _id = 2")
            .expect("delete");
        assert_eq!(refs_with(&conn, q, Some("data_id")), ["rowid:3"]);
    }

    /// Without a rowid (WITH, a view, GROUP BY) the value of the key column is the reference;
    /// without one either, the position.
    #[test]
    fn rows_without_rowid_are_referenced_by_their_key() {
        let conn = Connection::open_in_memory().expect("db");
        conn.execute_batch(
            "CREATE TABLE files(_id INTEGER PRIMARY KEY, media_type INTEGER, name TEXT);
             INSERT INTO files VALUES (10, 1, 'a.jpg'), (11, 3, 'b.mp4'), (12, 1, NULL);
             CREATE VIEW images AS SELECT * FROM files WHERE media_type = 1;",
        )
        .expect("setup");
        assert_eq!(
            refs_with(
                &conn,
                "SELECT _id, name FROM images ORDER BY _id",
                Some("_id")
            ),
            ["key:10", "key:12"]
        );
        assert_eq!(
            refs_with(&conn, "SELECT _id, name FROM images ORDER BY _id", None),
            ["row:0", "row:1"]
        );
        assert_eq!(
            refs_with(
                &conn,
                "WITH x AS (SELECT * FROM files) SELECT name, _id FROM x ORDER BY _id",
                Some("name")
            ),
            ["key:a.jpg", "key:b.mp4", "row:2"]
        );
        // The base table itself: rowids.
        assert_eq!(
            refs_with(
                &conn,
                "SELECT _id, name FROM files WHERE media_type = 1",
                Some("_id")
            ),
            ["rowid:10", "rowid:12"]
        );
    }

    #[test]
    fn from_clause_entries_and_aliases() {
        let q = "SELECT a FROM main.t AS x LEFT JOIN u ON u.k = x.k AND u.z IN (1, 2) CROSS JOIN \"v w\" vv, json_each(x.j) j WHERE 1";
        let toks = top_level_tokens(q);
        let upper: Vec<String> = toks.iter().map(|(_, w)| w.to_ascii_uppercase()).collect();
        let from = upper.iter().position(|w| w == "FROM").expect("from");
        let items: Vec<(String, String)> = from_items(q, &toks, &upper, from)
            .into_iter()
            .map(|i| (i.table, i.alias))
            .collect();
        assert_eq!(
            items,
            [
                ("t".to_string(), "x".to_string()),
                ("u".to_string(), "u".to_string()),
                ("v w".to_string(), "vv".to_string()),
                (String::new(), "j".to_string()),
            ]
        );
        assert_eq!(
            column_ref("main.\"t\".col"),
            Some((Some("t".to_string()), "col".to_string()))
        );
        assert_eq!(column_ref("a + b"), None);
        assert_eq!(split_alias("x.y AS \"z\"").1.as_deref(), Some("z"));
        assert_eq!(split_alias("x.y z"), ("x.y", Some("z".to_string())));
        assert_eq!(split_alias("CASE WHEN a THEN b END").1, None);
    }
}
