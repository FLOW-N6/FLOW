//! Sidecar `case.notes.db`: tags, bookmarks, notes, reports and viewer settings.
//! The case file itself is never written again after `flowN6 run`.
//!
//! Tags and comments are merged (ADR 0046): every comment hangs on a
//! tag assignment (`notes.tag_id` + the same `target` in `tag_links`). Without a choice it gets the
//! tag "Comment" ([`COMMENT_TAG`], "Kommentar" in older sidecars); the assignment is created along with it. If the assignment is removed
//! (individually, in bulk or with the whole tag), its comments go with it; the wording stays
//! in the log (`activity`, action `note.delete`).
//!
//! Targets (`target`) are `r:<record_key>` for artifacts (stable across re-runs, ADR 0012) and
//! `t:<description-id>|<thread>` for conversations.
//!
//! Older sidecars point with `a:<artifact-id>` to row numbers, which can shift with every re-run;
//! `artifact_id` is additionally set there. As long as the sidecar is bound to exactly the
//! case file whose rows are meant,
//! [`Notes::migrate_legacy_targets`] rewrites them once to `r:`. Otherwise they stay unassigned.

use crate::Result;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

mod keymove;
mod runs;
pub use keymove::{
    KeyMigration, KeyPlan, keys_moved_from, plan_key_moves, real_deleted_names, reencode_legacy_dup,
};
pub(crate) use keymove::{case_state, has_pending};
pub use runs::{NewTagRun, RunUndo, TagRun, UndoStep};

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS tags (
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL UNIQUE,
  color TEXT NOT NULL,
  author TEXT NOT NULL,
  created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS tag_links (
  target TEXT NOT NULL,
  artifact_id INTEGER,
  tag_id INTEGER NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
  author TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (target, tag_id)
);
-- Covering (tag_id, target): tag filters and reports read the targets of a tag in one index
-- range; the former index on tag_id alone fetched every assignment row (seconds for a million).
CREATE INDEX IF NOT EXISTS tag_links_tag_target ON tag_links(tag_id, target);
DROP INDEX IF EXISTS tag_links_tag;
CREATE TABLE IF NOT EXISTS bookmarks (
  target TEXT PRIMARY KEY,
  artifact_id INTEGER,
  author TEXT NOT NULL,
  created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS notes (
  id INTEGER PRIMARY KEY,
  target TEXT NOT NULL,
  artifact_id INTEGER,
  text TEXT NOT NULL,
  author TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  tag_id INTEGER
);
CREATE INDEX IF NOT EXISTS notes_target ON notes(target);
CREATE TABLE IF NOT EXISTS reports (
  id INTEGER PRIMARY KEY,
  title TEXT NOT NULL,
  author TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  tag_ids TEXT NOT NULL,
  formats TEXT NOT NULL,
  pdf BLOB,
  docx BLOB
);
CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
"#;

/// A tag of the case with the number of its assignments (canonical layer 3.5).
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../../../web/src/adapter/generated/"))]
pub struct Tag {
    #[cfg_attr(test, ts(type = "number"))]
    pub id: i64,
    pub name: String,
    pub color: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub count: i64,
}

/// A comment on a target (canonical layer 3.5); it hangs on a tag assignment.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../web/src/adapter/generated/",
        rename_all = "camelCase"
    )
)]
pub struct Note {
    #[cfg_attr(test, ts(type = "number"))]
    pub id: i64,
    pub target: String,
    pub text: String,
    pub author: String,
    /// Milliseconds (UTC).
    #[cfg_attr(test, ts(type = "number"))]
    pub created_at: i64,
    /// Tag on whose assignment the comment hangs (ADR 0046).
    #[cfg_attr(test, ts(type = "number"))]
    pub tag_id: i64,
    pub tag_name: String,
    pub tag_color: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub id: i64,
    pub title: String,
    /// Who created the report (not who is viewing it right now).
    pub author: String,
    pub created_at: i64,
    pub tag_ids: Vec<i64>,
    pub formats: Vec<String>,
}

pub struct Notes {
    conn: Connection,
    /// Write-ahead log switched on by [`Notes::concurrent`]; switched off again on close.
    wal: bool,
    path: PathBuf,
    /// Read-only connections next to this one ([`Notes::readers`]); only with the write-ahead
    /// log, and never on a reader itself.
    readers: Option<Arc<Readers>>,
}

/// Read-only connections to a sidecar in write-ahead-log mode ([`Notes::concurrent`]).
///
/// The viewer keeps one writing [`Notes`] per case behind a mutex. Without these, every read of
/// annotations (tags of a detail view, comments, the tag list, conversations) of every person
/// waits for that mutex, and a write that tags 100 000 records holds it for its whole
/// transaction. With the write-ahead log a reader sees the last committed state without waiting
/// for the writer, so reads take a connection from here instead.
pub struct Readers {
    path: PathBuf,
    idle: Mutex<Vec<Notes>>,
    /// The writer was closed: connections handed back are closed too, so the sidecar can return
    /// to one plain file.
    closed: AtomicBool,
}

/// Idle read connections kept per sidecar; more are opened while needed and closed afterwards.
const MAX_IDLE_READERS: usize = 8;

impl Readers {
    /// A read-only connection; opened if none is idle.
    pub fn get(self: &Arc<Self>) -> Result<Reader> {
        let idle = self.idle.lock().unwrap_or_else(|e| e.into_inner()).pop();
        let notes = match idle {
            Some(n) => n,
            None => Notes::open_reader(&self.path)?,
        };
        Ok(Reader {
            notes: Some(notes),
            home: self.clone(),
        })
    }

    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.idle.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

/// A read-only [`Notes`] from [`Readers::get`]; goes back to the idle ones when dropped.
pub struct Reader {
    notes: Option<Notes>,
    home: Arc<Readers>,
}

impl std::ops::Deref for Reader {
    type Target = Notes;

    fn deref(&self) -> &Notes {
        // Only taken out in `drop`.
        self.notes.as_ref().unwrap_or_else(|| unreachable!())
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        let Some(n) = self.notes.take() else { return };
        if self.home.closed.load(Ordering::SeqCst) {
            return;
        }
        let mut idle = self.home.idle.lock().unwrap_or_else(|e| e.into_inner());
        if idle.len() < MAX_IDLE_READERS {
            idle.push(n);
        }
    }
}

/// Runs `f` (which must only read) on the sidecar of `shared`: on a read-only connection of its
/// own while the sidecar has a write-ahead log ([`Readers`]), otherwise on the writer under its
/// lock.
///
/// A viewer keeps one writer per case for everyone who has the case open. If every read of
/// tags, comments or conversations took that writer, many people would queue behind each other
/// and behind every write; tagging 100 000 records would hold all of them for its whole
/// transaction. The read connections are taken from the writer once and remembered here by the
/// address of `shared`, so later reads do not even need the writer's lock.
pub fn read_shared<T>(shared: &Arc<Mutex<Notes>>, f: impl FnOnce(&Notes) -> T) -> T {
    use std::sync::{LazyLock, Weak};
    // A `Weak` keeps the allocation of the mutex alive, so its address names this sidecar and
    // no other until the entry is pruned.
    type Entry = (Weak<Mutex<Notes>>, Weak<Readers>);
    static KNOWN: LazyLock<Mutex<Vec<Entry>>> = LazyLock::new(Default::default);
    let known = || KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    let found = known()
        .iter()
        .find(|(n, _)| std::ptr::eq(n.as_ptr(), Arc::as_ptr(shared)))
        .and_then(|(_, r)| r.upgrade());
    let readers = found.or_else(|| {
        let r = shared.lock().unwrap_or_else(|e| e.into_inner()).readers()?;
        let mut k = known();
        k.retain(|(n, r)| n.strong_count() > 0 && r.strong_count() > 0);
        k.push((Arc::downgrade(shared), Arc::downgrade(&r)));
        Some(r)
    });
    read_with(readers.as_ref(), shared, f)
}

/// Like [`read_shared`] with the read connections already at hand ([`Notes::readers`]).
pub fn read_with<T>(
    readers: Option<&Arc<Readers>>,
    shared: &Mutex<Notes>,
    f: impl FnOnce(&Notes) -> T,
) -> T {
    if let Some(r) = readers.and_then(|r| r.get().ok()) {
        return f(&r);
    }
    f(&shared.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Waiting time for the write lock while the sidecar has no write-ahead log: a reader with a
/// long tag-filtered query holds the file for the duration of that query.
const PLAIN_BUSY_MS: u32 = 20_000;

impl Notes {
    /// The sidecar file.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Notes {
    fn drop(&mut self) {
        // Entries of bulk writes are sealed at the latest when the sidecar is closed (ADR 0091
        // phase 6). A read-only sidecar cannot seal; the next writer does.
        if self.seal_activity().is_err() {
            flown6_log::warn!(crate::diag::codes::SEAL_FAILED);
        }
        // Own read connections first: while they are open the journal mode cannot change.
        if let Some(r) = &self.readers {
            r.close();
        }
        // At rest the sidecar is one plain file (copies, portable cases, network drives). While
        // other connections are still open this does nothing; the next open settles it.
        if self.wal {
            let _ = self
                .conn
                .query_row("PRAGMA journal_mode = DELETE", [], |_| Ok(()));
        }
    }
}

/// Name of the tag that takes in the former bookmarks.
pub const BOOKMARK_TAG: &str = "Lesezeichen";

/// Default tag for comments without a chosen tag (ADR 0046). New sidecars create it as "Comment";
/// sidecars from before the switch to English have it as "Kommentar" ([`LEGACY_COMMENT_TAG`]), which
/// is still recognised. The UI shows both in the display language.
pub const COMMENT_TAG: &str = "Comment";
/// Name of the comment tag in sidecars created before ADR 0066.
pub const LEGACY_COMMENT_TAG: &str = "Kommentar";
const COMMENT_TAG_COLOR: &str = "#6b7280";

/// Key in `meta` of the highest tag ID ever handed out ([`Notes::create_tag`]).
const TAG_ID_MARK: &str = "tag_id_max";

/// Comments that went or would go along when removing tag assignments.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct CommentLoss {
    /// Targets with at least one affected comment.
    pub targets: i64,
    pub comments: i64,
}

/// What one chunk of [`Notes::set_tag_bulk`] changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct BulkTagged {
    /// Targets whose assignment was created or removed (already tagged / untagged ones do not count).
    pub changed: u64,
    /// Comments added (setting with a comment) or deleted along with the assignment (removing).
    pub comments: u64,
}

/// A chunk of a bulk run ([`Notes::set_tag_bulk`]): the run, and how many records the chunk
/// covers (also those without a change), for the run's progress.
#[derive(Debug, Clone, Copy)]
pub struct RunChunk {
    pub run: i64,
    pub records: u64,
}

/// Artifact ID from an old target `a:<id>` (row number, only for rewriting now).
pub fn artifact_of(target: &str) -> Option<i64> {
    target.strip_prefix("a:").and_then(|s| s.parse().ok())
}

/// Target of an artifact: `r:<record_key>`.
pub fn record_target(record_key: &str) -> String {
    format!("r:{record_key}")
}

/// `record_key` from a target `r:<key>` (32 hex characters, optionally `.<n>`).
pub fn record_key_of(target: &str) -> Option<&str> {
    let key = target.strip_prefix("r:")?;
    let (hex, nth) = key.split_once('.').unwrap_or((key, "1"));
    let ok = hex.len() == 32
        && hex
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        && !nth.is_empty()
        && nth.len() <= 10
        && nth.bytes().all(|b| b.is_ascii_digit());
    ok.then_some(key)
}

/// Valid targets for writing: `r:<record_key>` and `t:<description>|<thread>`. Old
/// `a:<id>` targets are rewritten to `r:` by the viewer beforehand.
pub fn valid_target(target: &str) -> bool {
    record_key_of(target).is_some()
        || target
            .strip_prefix("t:")
            .is_some_and(|s| s.contains('|') && s.len() < 1024)
}

/// Result of [`Notes::migrate_legacy_targets`]: rewritten and remaining `a:` targets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct LegacyMigration {
    pub migrated: usize,
    pub remaining: usize,
}

/// Before a re-run that replaces `case`: if the sidecar belongs to exactly this case file,
/// old `a:` targets are rewritten now, while their row numbers are still right. The caller
/// binds the result to the new case file with [`Notes::rebind`] after the replacement. `None`
/// if there is no sidecar or it belongs to a different case file (then everything stays as it
/// is, and the viewer warns). Also returns the SHA-256 of the old case file (for
/// [`plan_key_moves`]).
pub fn before_replace(
    case: &Path,
    sidecar: &Path,
) -> Result<Option<(Notes, LegacyMigration, String)>> {
    if !case.is_file() || !sidecar.is_file() {
        return Ok(None);
    }
    let old = crate::file_sha256(case)?;
    let notes = Notes::open(sidecar, &old)?;
    if notes.bound_case().as_deref() != Some(old.as_str()) {
        return Ok(None);
    }
    let m = if notes.legacy_targets()?.is_empty() || notes.legacy_case().as_deref() != Some(&old) {
        LegacyMigration::default()
    } else {
        let conn = crate::open_read_only(case)?;
        notes.migrate_legacy_targets(&conn)?
    };
    Ok(Some((notes, m, old)))
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Inserts a comment (and the tag assignment if missing) with their log entries, inside the
/// caller's transaction. Returns the ID of the comment.
#[allow(clippy::too_many_arguments)]
fn insert_note(
    tx: &Connection,
    target: &str,
    text: &str,
    author: &str,
    tag_id: i64,
    tag_name: &str,
    created_at: i64,
    run: Option<i64>,
) -> Result<i64> {
    // Cached statements: a comment on 100 000 selected records runs this per record.
    let linked = tx
        .prepare_cached(
            "INSERT OR IGNORE INTO tag_links(target, tag_id, author, created_at) VALUES (?1, ?2, ?3, ?4)",
        )?
        .execute(params![target, tag_id, author, created_at])?;
    let mut log = tx.prepare_cached(
        "INSERT INTO activity(at, author, action, target, detail, run_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?;
    if linked > 0 {
        log.execute(params![
            created_at, author, "tag.set", target, tag_name, run
        ])?;
    }
    tx.prepare_cached(
        "INSERT INTO notes(target, text, author, created_at, tag_id) VALUES (?1, ?2, ?3, ?4, ?5)",
    )?
    .execute(params![target, text, author, created_at, tag_id])?;
    let id = tx.last_insert_rowid();
    // The full wording: the log must keep what was written even if the comment is later
    // deleted (a shortened text could not prove it).
    log.execute(params![
        created_at,
        author,
        "note.add",
        target,
        format!("[{tag_name}] {text}"),
        run
    ])?;
    Ok(id)
}

impl Notes {
    pub(crate) fn conn(&self) -> &Connection {
        &self.conn
    }

    /// Opens or creates the sidecar and binds it to the hash of the case file.
    pub fn open(path: &Path, case_sha256: &str) -> Result<Notes> {
        let n = Notes::open_unbound(path)?;
        n.bind(case_sha256)?;
        Ok(n)
    }

    /// Opens or creates the sidecar without binding it. The viewer does not know the hash of the
    /// case file at startup yet (it is computed in the background) and binds afterwards with
    /// [`Notes::bind`]; annotations point to `r:`/`t:` targets and do not need the hash.
    pub fn open_unbound(path: &Path) -> Result<Notes> {
        let conn = Connection::open(path)?;
        crate::untrusted_schema(&conn)?;
        conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 3000;")?;
        // One transaction for the whole schema: in autocommit every `CREATE … IF NOT EXISTS`
        // of a new sidecar would be a transaction of its own with a disk sync (~90 of them,
        // half a second and more when creating a case). Immediate: the statements below write
        // (`INSERT OR IGNORE` takes the write lock even when it inserts nothing); upgrading a
        // deferred read transaction while another connection writes fails at once with
        // SQLITE_BUSY, without the busy timeout. The write lock is waited for instead.
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let schema = (|| -> Result<()> {
            conn.execute_batch(SCHEMA)?;
            conn.execute_batch(crate::lists::SCHEMA)?;
            conn.execute_batch(crate::activity::SCHEMA)?;
            conn.execute_batch(crate::relations::SCHEMA)?;
            conn.execute_batch(crate::similarity::SIDECAR_SCHEMA)?;
            conn.execute_batch(crate::verification::store::SCHEMA)?;
            conn.execute_batch(crate::agent::SCHEMA)?;
            crate::enrich::create_schema(&conn)?;
            conn.execute_batch(runs::SCHEMA)?;
            conn.execute(
                "INSERT OR IGNORE INTO meta(key, value) VALUES ('schema_version', '1')",
                [],
            )?;
            Ok(())
        })();
        match schema {
            Ok(()) => conn.execute_batch("COMMIT")?,
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                return Err(e);
            }
        }
        let n = Notes {
            conn,
            wal: false,
            path: path.to_path_buf(),
            readers: None,
        };
        n.migrate_bookmarks()?;
        n.migrate_note_tags()?;
        n.migrate_agent_shared()?;
        n.migrate_activity_runs()?;
        // After the migrations: older sidecars get `notes.tag_id` there.
        n.seed_tag_id_mark()?;
        n.resume_beside();
        Ok(n)
    }

    /// Prepares the sidecar for several people working at once. With `local_disk` it gets a
    /// write-ahead log for as long as it is open: readers (tag filters of running queries) and
    /// the writer no longer wait for each other. On network drives a write-ahead log is not
    /// reliable; there the writer waits longer for readers instead. Returns whether the
    /// write-ahead log is on.
    pub fn concurrent(&mut self, local_disk: bool) -> bool {
        let mode = if local_disk { "WAL" } else { "DELETE" };
        let got: String = self
            .conn
            .query_row(&format!("PRAGMA journal_mode = {mode}"), [], |r| r.get(0))
            .unwrap_or_default();
        self.wal = got.eq_ignore_ascii_case("wal");
        if self.wal {
            if self.readers.is_none() {
                self.readers = Some(Arc::new(Readers {
                    path: self.path.clone(),
                    idle: Mutex::new(Vec::new()),
                    closed: AtomicBool::new(false),
                }));
            }
        } else {
            if let Some(r) = self.readers.take() {
                r.close();
            }
            let _ = self
                .conn
                .execute_batch(&format!("PRAGMA busy_timeout = {PLAIN_BUSY_MS};"));
        }
        self.wal
    }

    /// Returns the sidecar to one plain file before the program ends: the read connections are
    /// closed, the write-ahead log is written into the file (`wal_checkpoint(TRUNCATE)`) and the
    /// journal mode set back to `DELETE`. Dropping does the same, but a viewer that is ended
    /// (Ctrl+C, SIGTERM) does not drop the cases its background threads still hold; the tags
    /// written last would stay in `*-wal` only. Returns whether the sidecar is a plain file now
    /// (not while other connections, e.g. attached by queries, are still open).
    pub fn settle(&mut self) -> bool {
        if let Some(r) = self.readers.take() {
            r.close();
        }
        if !self.wal {
            return true;
        }
        let _ = self
            .conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        let mode: String = self
            .conn
            .query_row("PRAGMA journal_mode = DELETE", [], |r| r.get(0))
            .unwrap_or_default();
        self.wal = !mode.eq_ignore_ascii_case("delete");
        !self.wal
    }

    /// Read-only connections next to this writer, if the sidecar has a write-ahead log
    /// ([`Notes::concurrent`]). Without it a reader would hold the writer up (and the other way
    /// round), so reads then stay on this connection.
    pub fn readers(&self) -> Option<Arc<Readers>> {
        self.readers.clone()
    }

    /// A read-only connection to a sidecar that a writer keeps open in write-ahead-log mode: no
    /// schema changes, no migrations, `query_only` on top of the read-only flag.
    fn open_reader(path: &Path) -> Result<Notes> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_URI,
        )?;
        conn.execute_batch("PRAGMA busy_timeout = 3000; PRAGMA query_only = ON;")?;
        Ok(Notes {
            conn,
            wal: false,
            path: path.to_path_buf(),
            readers: None,
        })
    }

    /// Binds a still unbound sidecar to the hash of the case file; a bound one stays.
    pub fn bind(&self, case_sha256: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO meta(key, value) VALUES ('case_sha256', ?1)",
            [case_sha256],
        )?;
        Ok(())
    }

    /// Hash of the case file for which the sidecar was created.
    pub fn bound_case(&self) -> Option<String> {
        self.conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'case_sha256'",
                [],
                |r| r.get(0),
            )
            .ok()
    }

    /// Binds the sidecar to a new case file after a re-run has replaced the bound one.
    /// Annotations on `r:`/`t:` targets stay valid; old `a:` targets are rewritten by the caller
    /// beforehand ([`Notes::migrate_legacy_targets`]).
    /// If `a:` targets remain, the sidecar remembers which case file their
    /// row numbers belong to ([`Notes::legacy_case`]); they are never rewritten against a different one.
    pub fn rebind(&self, case_sha256: &str) -> Result<()> {
        if !self.legacy_targets()?.is_empty()
            && let Some(old) = self.legacy_case()
        {
            self.conn.execute(
                "INSERT OR IGNORE INTO meta(key, value) VALUES ('legacy_case_sha256', ?1)",
                [old],
            )?;
        }
        self.conn.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES ('case_sha256', ?1)",
            [case_sha256],
        )?;
        Ok(())
    }

    /// Hash of the case file the row numbers of old `a:` targets belong to: the bound one,
    /// as long as no re-run has replaced it.
    pub fn legacy_case(&self) -> Option<String> {
        self.conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'legacy_case_sha256'",
                [],
                |r| r.get(0),
            )
            .ok()
            .or_else(|| self.bound_case())
    }

    /// All old targets `a:<id>` (tags, notes, bookmarks), sorted.
    pub fn legacy_targets(&self) -> Result<Vec<String>> {
        let mut st = self.conn.prepare(
            "SELECT target FROM tag_links WHERE target LIKE 'a:%' UNION SELECT target FROM notes WHERE target LIKE 'a:%' \
             UNION SELECT target FROM bookmarks WHERE target LIKE 'a:%' ORDER BY 1",
        )?;
        Ok(st
            .query_map([], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?)
    }

    /// Rewrites old targets `a:<id>` to `r:<record_key>`. `case` must be the case file to
    /// which the sidecar is bound (the caller checks the hash): only there does the row number mean
    /// the right artifact. IDs that do not exist there stay unchanged. One transaction.
    pub fn migrate_legacy_targets(&self, case: &Connection) -> Result<LegacyMigration> {
        let targets = self.legacy_targets()?;
        let mut out = LegacyMigration::default();
        if targets.is_empty() {
            return Ok(out);
        }
        let mut lookup = case.prepare("SELECT record_key FROM artifacts WHERE id = ?1")?;
        let tx = self.conn.unchecked_transaction()?;
        for t in targets {
            let key: Option<String> = match artifact_of(&t) {
                Some(id) => lookup
                    .query_row([id], |r| r.get::<_, Option<String>>(0))
                    .optional()?
                    .flatten(),
                None => None,
            };
            let Some(key) = key else {
                out.remaining += 1;
                continue;
            };
            let new = record_target(&key);
            // If the same tag or bookmark already exists at the new target, the existing one stays.
            tx.execute(
                "UPDATE OR IGNORE tag_links SET target = ?2, artifact_id = NULL WHERE target = ?1",
                params![t, new],
            )?;
            // What could not be moved is a duplicate of an assignment at the new target: it is
            // dropped, but with a log entry naming the old target, tag, author and time.
            let at = now_ms();
            tx.execute(
                "INSERT INTO activity(at, author, action, target, detail) \
                 SELECT ?1, 'Migration', 'tag.migrate.drop', ?2, \
                        'duplicate of ' || ?3 || ': [' || coalesce((SELECT name FROM tags WHERE id = l.tag_id), '?') \
                        || '] by ' || coalesce(l.author, '?') || ' at ' || l.created_at \
                 FROM tag_links l WHERE l.target = ?2 ORDER BY l.tag_id",
                params![at, t, new],
            )?;
            tx.execute("DELETE FROM tag_links WHERE target = ?1", [&t])?;
            tx.execute(
                "UPDATE OR IGNORE bookmarks SET target = ?2, artifact_id = NULL WHERE target = ?1",
                params![t, new],
            )?;
            tx.execute(
                "INSERT INTO activity(at, author, action, target, detail) \
                 SELECT ?1, 'Migration', 'bookmark.migrate.drop', ?2, \
                        'duplicate of ' || ?3 || ': by ' || coalesce(b.author, '?') || ' at ' || b.created_at \
                 FROM bookmarks b WHERE b.target = ?2",
                params![at, t, new],
            )?;
            tx.execute("DELETE FROM bookmarks WHERE target = ?1", [&t])?;
            tx.execute(
                "UPDATE notes SET target = ?2, artifact_id = NULL WHERE target = ?1",
                params![t, new],
            )?;
            // The assignment of every comment must be at the new target (ADR 0046).
            tx.execute(
                "INSERT OR IGNORE INTO tag_links(target, tag_id, author, created_at) \
                 SELECT target, tag_id, author, created_at FROM notes WHERE target = ?1 AND tag_id IS NOT NULL",
                [&new],
            )?;
            out.migrated += 1;
        }
        tx.commit()?;
        Ok(out)
    }

    pub fn tags(&self) -> Result<Vec<Tag>> {
        let mut st = self.conn.prepare(
            "SELECT t.id, t.name, t.color, (SELECT count(*) FROM tag_links l WHERE l.tag_id = t.id) FROM tags t ORDER BY t.name",
        )?;
        let rows = st.query_map([], |r| {
            Ok(Tag {
                id: r.get(0)?,
                name: r.get(1)?,
                color: r.get(2)?,
                count: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Whether the tag exists; unlike [`Notes::tags`] without counting the assignments of every
    /// tag (millions in a large case), so a write can check its tag cheaply.
    pub fn tag_exists(&self, id: i64) -> Result<bool> {
        Ok(self
            .conn
            .prepare_cached("SELECT 1 FROM tags WHERE id = ?1")?
            .exists([id])?)
    }

    /// Name of the tag, if it exists.
    pub fn tag_name(&self, id: i64) -> Result<Option<String>> {
        Ok(self
            .conn
            .prepare_cached("SELECT name FROM tags WHERE id = ?1")?
            .query_row([id], |r| r.get(0))
            .optional()?)
    }

    /// Records the highest tag ID ever handed out in `meta` (key [`TAG_ID_MARK`]) once, for
    /// sidecars from before the mark: the IDs of existing tags and the IDs that reports,
    /// comments and bulk runs still name. A tag deleted before that and not named anywhere can
    /// still have its ID reused once; nothing points to it any more.
    fn seed_tag_id_mark(&self) -> Result<()> {
        let known: bool = self
            .conn
            .prepare("SELECT 1 FROM meta WHERE key = ?1")?
            .exists([TAG_ID_MARK])?;
        if known {
            return Ok(());
        }
        let ids = [
            "SELECT max(id) FROM tags",
            "SELECT max(tag_id) FROM tag_links",
            "SELECT max(tag_id) FROM notes",
            "SELECT max(tag_id) FROM tag_runs",
            "SELECT max(CAST(j.value AS INTEGER)) FROM reports, json_each(reports.tag_ids) j \
             WHERE json_valid(reports.tag_ids) AND json_type(reports.tag_ids) = 'array'",
        ];
        let mut max = 0i64;
        for sql in ids {
            let v: Option<i64> = self.conn.query_row(sql, [], |r| r.get(0))?;
            max = max.max(v.unwrap_or(0));
        }
        self.conn.execute(
            "INSERT OR IGNORE INTO meta(key, value) VALUES (?1, ?2)",
            params![TAG_ID_MARK, max],
        )?;
        Ok(())
    }

    pub fn create_tag(&self, name: &str, color: &str, author: &str) -> Result<Tag> {
        // IDs are never reused: an old report or bulk run names its tags by ID, so a new tag
        // must not take the ID of a deleted one (the table has no AUTOINCREMENT; `meta` keeps
        // the highest ID handed out instead).
        self.conn.execute(
            "INSERT INTO tags(id, name, color, author, created_at) VALUES ( \
               max(coalesce((SELECT max(id) FROM tags), 0), \
                   coalesce((SELECT CAST(value AS INTEGER) FROM meta WHERE key = ?5), 0)) + 1, \
               ?1, ?2, ?3, ?4)",
            params![name, color, author, now_ms(), TAG_ID_MARK],
        )?;
        let id = self.conn.last_insert_rowid();
        self.conn.execute(
            "INSERT INTO meta(key, value) VALUES (?1, ?2) \
             ON CONFLICT(key) DO UPDATE SET value = max(CAST(value AS INTEGER), CAST(excluded.value AS INTEGER))",
            params![TAG_ID_MARK, id],
        )?;
        self.log(author, "tag.create", None, Some(name))?;
        Ok(Tag {
            id,
            name: name.to_string(),
            color: color.to_string(),
            count: 0,
        })
    }

    /// Renames and/or recolours a tag (annotate-09). Each change is logged: `tag.rename`
    /// (`old → new`) and `tag.recolor` (`name: #old → #new`). Returns the tag afterwards, `None`
    /// if it does not exist. The caller checks the name (non-empty, not reserved); a name that
    /// another tag already has fails with the unique constraint and changes nothing.
    pub fn update_tag(
        &self,
        id: i64,
        name: Option<&str>,
        color: Option<&str>,
        author: &str,
    ) -> Result<Option<Tag>> {
        let old: Option<(String, String)> = self
            .conn
            .query_row("SELECT name, color FROM tags WHERE id = ?1", [id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        let Some((old_name, old_color)) = old else {
            return Ok(None);
        };
        let tx = self.conn.unchecked_transaction()?;
        let at = now_ms();
        let mut cur_name = old_name.clone();
        if let Some(n) = name.filter(|n| *n != old_name) {
            tx.execute("UPDATE tags SET name = ?1 WHERE id = ?2", params![n, id])?;
            tx.execute(
                "INSERT INTO activity(at, author, action, target, detail) VALUES (?1, ?2, 'tag.rename', NULL, ?3)",
                params![at, author, format!("{old_name} → {n}")],
            )?;
            cur_name = n.to_string();
        }
        let mut cur_color = old_color.clone();
        if let Some(c) = color.filter(|c| !c.eq_ignore_ascii_case(&old_color)) {
            tx.execute("UPDATE tags SET color = ?1 WHERE id = ?2", params![c, id])?;
            tx.execute(
                "INSERT INTO activity(at, author, action, target, detail) VALUES (?1, ?2, 'tag.recolor', NULL, ?3)",
                params![at, author, format!("{cur_name}: {old_color} → {c}")],
            )?;
            cur_color = c.to_string();
        }
        tx.commit()?;
        let count: i64 = self.conn.query_row(
            "SELECT count(*) FROM tag_links WHERE tag_id = ?1",
            [id],
            |r| r.get(0),
        )?;
        Ok(Some(Tag {
            id,
            name: cur_name,
            color: cur_color,
            count,
        }))
    }

    /// Number of assignments of the tag (confirmation before deleting it).
    pub fn tag_assignments(&self, id: i64) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT count(*) FROM tag_links WHERE tag_id = ?1",
            [id],
            |r| r.get(0),
        )?)
    }

    /// Whether `name` is the name of a tag with a fixed meaning: the bookmark tag and the comment
    /// tag (also its older name), compared like [`Notes::comment_tag`] does. These are found by
    /// name, so they must not be renamed, and no other tag may take their name.
    pub fn is_reserved_tag_name(name: &str) -> bool {
        let n = name.trim().to_lowercase();
        n == BOOKMARK_TAG.to_lowercase()
            || n == COMMENT_TAG.to_lowercase()
            || n == LEGACY_COMMENT_TAG.to_lowercase()
    }

    /// Deletes the tag including assignments and the comments on them (ADR 0046; wording into the log).
    pub fn delete_tag(&self, id: i64) -> Result<()> {
        self.delete_tag_by("System", id)?;
        Ok(())
    }

    /// Like [`Notes::delete_tag`], with the actor for the log; returns the comments deleted along with it.
    /// In one transaction with its log entries: every comment (`note.delete`), every assignment
    /// that goes with the tag (`tag.unset`) and the tag itself (`tag.delete`).
    pub fn delete_tag_by(&self, author: &str, id: i64) -> Result<CommentLoss> {
        let loss = self.comment_loss_for_tag(id)?;
        let name: Option<String> = self
            .conn
            .query_row("SELECT name FROM tags WHERE id = ?1", [id], |r| r.get(0))
            .optional()?;
        let Some(name) = name else {
            return Ok(loss);
        };
        let tx = self.conn.unchecked_transaction()?;
        log_note_deletions(&tx, author, "WHERE tag_id = ?1", params![id], None)?;
        let at = now_ms();
        tx.execute(
            "INSERT INTO activity(at, author, action, target, detail) \
             SELECT ?1, ?2, 'tag.unset', target, ?3 FROM tag_links WHERE tag_id = ?4 ORDER BY target",
            params![at, author, name, id],
        )?;
        tx.execute("DELETE FROM notes WHERE tag_id = ?1", [id])?;
        tx.execute("DELETE FROM tag_links WHERE tag_id = ?1", [id])?;
        tx.execute("DELETE FROM tags WHERE id = ?1", [id])?;
        let detail = match loss.comments {
            0 => name,
            k => format!("{name} (with {k} comments)"),
        };
        tx.execute(
            "INSERT INTO activity(at, author, action, target, detail) VALUES (?1, ?2, 'tag.delete', NULL, ?3)",
            params![at, author, detail],
        )?;
        tx.commit()?;
        Ok(loss)
    }

    /// How many comments hang on the whole tag (confirmation before deleting the tag).
    pub fn comment_loss_for_tag(&self, tag_id: i64) -> Result<CommentLoss> {
        Ok(self.conn.query_row(
            "SELECT count(DISTINCT target), count(*) FROM notes WHERE tag_id = ?1",
            [tag_id],
            |r| {
                Ok(CommentLoss {
                    targets: r.get(0)?,
                    comments: r.get(1)?,
                })
            },
        )?)
    }

    /// How many comments would go along when removing `tag_id` from `targets`.
    pub fn comment_loss(&self, targets: &[String], tag_id: i64) -> Result<CommentLoss> {
        let mut st = self
            .conn
            .prepare_cached("SELECT count(*) FROM notes WHERE target = ?1 AND tag_id = ?2")?;
        let mut out = CommentLoss::default();
        let mut seen = std::collections::HashSet::new();
        for t in targets {
            if !seen.insert(t.as_str()) {
                continue;
            }
            let n: i64 = st.query_row(params![t, tag_id], |r| r.get(0))?;
            if n > 0 {
                out.targets += 1;
                out.comments += n;
            }
        }
        Ok(out)
    }

    /// Sets or removes a tag. On removal the comments on this assignment go with it
    /// (ADR 0046); whether that is intended is asked by the viewer beforehand ([`Notes::comment_loss`]).
    /// Returns the targets whose assignment actually changed, so that undoing reverts only those.
    pub fn set_tag(
        &self,
        targets: &[String],
        tag_id: i64,
        on: bool,
        author: &str,
    ) -> Result<Vec<String>> {
        let mut changed_targets = Vec::new();
        let name: Option<String> = self
            .conn
            .query_row("SELECT name FROM tags WHERE id = ?1", [tag_id], |r| {
                r.get(0)
            })
            .optional()?;
        let tx = self.conn.unchecked_transaction()?;
        // Prepared once for all targets: a bulk tag over 100 000 records otherwise parses the
        // same statements 300 000 times while every other writer of the case waits.
        let mut log = tx.prepare_cached(
            "INSERT INTO activity(at, author, action, target, detail) VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        let action = if on { "tag.set" } else { "tag.unset" };
        // Only what actually changed goes into the log: setting a tag that is already assigned
        // (by someone else) or removing one that is not must not read as an assignment.
        for t in targets.iter().filter(|t| valid_target(t)) {
            let changed = if on {
                tx.prepare_cached(
                    "INSERT OR IGNORE INTO tag_links(target, tag_id, author, created_at) VALUES (?1, ?2, ?3, ?4)",
                )?
                .execute(params![t, tag_id, author, now_ms()])?
            } else {
                log_note_deletions(
                    &tx,
                    author,
                    "WHERE target = ?1 AND tag_id = ?2",
                    params![t, tag_id],
                    None,
                )?;
                tx.prepare_cached("DELETE FROM notes WHERE target = ?1 AND tag_id = ?2")?
                    .execute(params![t, tag_id])?;
                tx.prepare_cached("DELETE FROM tag_links WHERE target = ?1 AND tag_id = ?2")?
                    .execute(params![t, tag_id])?
            };
            if changed > 0 {
                log.execute(params![now_ms(), author, action, t, name])?;
                changed_targets.push(t.clone());
            }
        }
        drop(log);
        tx.commit()?;
        Ok(changed_targets)
    }

    /// One chunk of tagging all hits of a query (viewer, `POST /api/annotate/query`): sets or
    /// removes `tag_id` on `targets` in one transaction, like [`Notes::set_tag`] and, with
    /// `comment`, like [`Notes::add_note_to_many`] (the comment hangs on the assignment,
    /// ADR 0046). The caller holds the writer only for one chunk, so other people's writes
    /// interleave with a tagging of millions of records.
    ///
    /// Unlike [`Notes::set_tag`] the log gets an entry per target only where something changed
    /// (`tag.set` for a new assignment, `tag.unset` for a removed one, `note.add`/`note.delete`
    /// per comment): a run over millions of records, most of them already tagged, would
    /// otherwise write millions of entries that record nothing.
    ///
    /// With `run` ([`Notes::begin_tag_run`]) every change is also kept for undoing the run
    /// ([`Notes::undo_step`]): one compact row per changed record (`tag_run_items`), the deleted
    /// comments with text, author and time (`tag_run_notes`), and the log entries carry the
    /// run, so the activity view folds them into one line.
    pub fn set_tag_bulk(
        &self,
        targets: &[String],
        tag_id: i64,
        on: bool,
        author: &str,
        comment: Option<&str>,
        run: Option<RunChunk>,
    ) -> Result<BulkTagged> {
        let name: String = self
            .conn
            .query_row("SELECT name FROM tags WHERE id = ?1", [tag_id], |r| {
                r.get(0)
            })
            .optional()?
            .ok_or_else(|| crate::CaseError::Input(format!("Unknown tag {tag_id}")))?;
        let mut out = BulkTagged::default();
        let tx = self.conn.unchecked_transaction()?;
        let at = now_ms();
        let run_id = run.map(|r| r.run);
        {
            let mut log = tx.prepare_cached(
                "INSERT INTO activity(at, author, action, target, detail, run_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            let mut link = tx.prepare_cached(
                "INSERT OR IGNORE INTO tag_links(target, tag_id, author, created_at) VALUES (?1, ?2, ?3, ?4)",
            )?;
            let mut linked_by = tx.prepare_cached(
                "SELECT author, created_at FROM tag_links WHERE target = ?1 AND tag_id = ?2",
            )?;
            let mut unlink =
                tx.prepare_cached("DELETE FROM tag_links WHERE target = ?1 AND tag_id = ?2")?;
            let mut has_notes =
                tx.prepare_cached("SELECT 1 FROM notes WHERE target = ?1 AND tag_id = ?2")?;
            let mut items = runs::ItemWriter::new(&tx, run_id)?;
            for t in targets.iter().filter(|t| valid_target(t)) {
                if on {
                    if let Some(text) = comment {
                        // Creates the assignment if missing and logs both.
                        let linked: bool = !tx
                            .prepare_cached(
                                "SELECT 1 FROM tag_links WHERE target = ?1 AND tag_id = ?2",
                            )?
                            .exists(params![t, tag_id])?;
                        let note = insert_note(&tx, t, text, author, tag_id, &name, at, run_id)?;
                        out.changed += u64::from(linked);
                        out.comments += 1;
                        let change = runs::COMMENT_ADDED | if linked { runs::TAG_SET } else { 0 };
                        items.add(t, change, Some(note), None)?;
                    } else if link.execute(params![t, tag_id, author, at])? > 0 {
                        log.execute(params![at, author, "tag.set", t, name, run_id])?;
                        out.changed += 1;
                        items.add(t, runs::TAG_SET, None, None)?;
                    }
                } else {
                    // Only targets with comments on this assignment need the wording logged.
                    let mut change = 0;
                    if has_notes.exists(params![t, tag_id])? {
                        let seq = items.next_seq();
                        if let Some(r) = run_id {
                            // Kept for undo: the comments come back with text, author and time.
                            tx.prepare_cached(
                                "INSERT INTO tag_run_notes(run, seq, note, text, author, created_at) \
                                 SELECT ?1, ?2, id, text, author, created_at FROM notes \
                                 WHERE target = ?3 AND tag_id = ?4",
                            )?
                            .execute(params![r, seq, t, tag_id])?;
                        }
                        log_note_deletions(
                            &tx,
                            author,
                            "WHERE target = ?1 AND tag_id = ?2",
                            params![t, tag_id],
                            run_id,
                        )?;
                        out.comments += tx
                            .prepare_cached("DELETE FROM notes WHERE target = ?1 AND tag_id = ?2")?
                            .execute(params![t, tag_id])?
                            as u64;
                        change |= runs::COMMENTS_DELETED;
                    }
                    let before: Option<(String, i64)> = if run_id.is_some() {
                        linked_by
                            .query_row(params![t, tag_id], |r| Ok((r.get(0)?, r.get(1)?)))
                            .optional()?
                    } else {
                        None
                    };
                    if unlink.execute(params![t, tag_id])? > 0 {
                        log.execute(params![at, author, "tag.unset", t, name, run_id])?;
                        out.changed += 1;
                        change |= runs::TAG_REMOVED;
                    }
                    if change != 0 {
                        items.add(t, change, None, before)?;
                    }
                }
            }
            if let Some(r) = run {
                items.finish(r.records, out)?;
            }
        }
        tx.commit()?;
        Ok(out)
    }

    /// Tag IDs per target for a list of targets.
    pub fn tags_for(
        &self,
        targets: &[String],
    ) -> Result<std::collections::HashMap<String, Vec<i64>>> {
        let mut out = std::collections::HashMap::new();
        let mut st = self
            .conn
            .prepare_cached("SELECT tag_id FROM tag_links WHERE target = ?1 ORDER BY tag_id")?;
        for t in targets {
            let ids: Vec<i64> = st
                .query_map([t], |r| r.get(0))?
                .collect::<std::result::Result<_, _>>()?;
            if !ids.is_empty() {
                out.insert(t.clone(), ids);
            }
        }
        Ok(out)
    }

    /// All targets with one of the tags (empty = with any tag).
    pub fn targets_with_tags(&self, tag_ids: &[i64]) -> Result<Vec<String>> {
        // Filtered in SQL (index `tag_links_tag_target`): bulk tagging can leave millions of assignments,
        // which need not all be read for one tag.
        let ids = serde_json::to_string(tag_ids).unwrap_or_else(|_| "[]".into());
        let mut st = self.conn.prepare(
            "SELECT DISTINCT target FROM tag_links \
             WHERE ?1 = '[]' OR tag_id IN (SELECT value FROM json_each(?1)) ORDER BY target",
        )?;
        Ok(st
            .query_map([ids], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?)
    }

    pub fn targets_with_notes(&self) -> Result<Vec<String>> {
        let mut st = self
            .conn
            .prepare("SELECT DISTINCT target FROM notes ORDER BY target")?;
        Ok(st
            .query_map([], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?)
    }

    pub fn note_counts(
        &self,
        targets: &[String],
    ) -> Result<std::collections::HashMap<String, i64>> {
        let mut out = std::collections::HashMap::new();
        let mut st = self
            .conn
            .prepare_cached("SELECT count(*) FROM notes WHERE target = ?1")?;
        for t in targets {
            let n: i64 = st.query_row([t], |r| r.get(0))?;
            if n > 0 {
                out.insert(t.clone(), n);
            }
        }
        Ok(out)
    }

    /// Comments of a target with their tag, by time.
    pub fn notes(&self, target: &str) -> Result<Vec<Note>> {
        let mut st = self.conn.prepare(
            "SELECT n.id, n.target, n.text, n.author, n.created_at, n.tag_id, t.name, t.color \
             FROM notes n JOIN tags t ON t.id = n.tag_id WHERE n.target = ?1 ORDER BY n.created_at, n.id",
        )?;
        let rows = st.query_map([target], |r| {
            Ok(Note {
                id: r.get(0)?,
                target: r.get(1)?,
                text: r.get(2)?,
                author: r.get(3)?,
                created_at: r.get(4)?,
                tag_id: r.get(5)?,
                tag_name: r.get(6)?,
                tag_color: r.get(7)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Comment on the comment tag ([`Notes::comment_tag`]) (ADR 0046); see [`Notes::add_note_tagged`].
    pub fn add_note(&self, target: &str, text: &str, author: &str) -> Result<Note> {
        self.add_note_tagged(target, text, author, None)
    }

    /// Creates a comment on the assignment `tag_id` (if not given: the comment tag, created if
    /// needed). The assignment is created along with it if missing. One transaction.
    pub fn add_note_tagged(
        &self,
        target: &str,
        text: &str,
        author: &str,
        tag_id: Option<i64>,
    ) -> Result<Note> {
        let tag_id = match tag_id {
            Some(id) => id,
            None => self.comment_tag(author)?,
        };
        let (tag_name, tag_color): (String, String) = self
            .conn
            .query_row(
                "SELECT name, color FROM tags WHERE id = ?1",
                [tag_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .ok_or_else(|| crate::CaseError::Input(format!("Unknown tag {tag_id}")))?;
        let created_at = now_ms();
        let tx = self.conn.unchecked_transaction()?;
        let id = insert_note(
            &tx, target, text, author, tag_id, &tag_name, created_at, None,
        )?;
        tx.commit()?;
        Ok(Note {
            id,
            target: target.to_string(),
            text: text.to_string(),
            author: author.to_string(),
            created_at,
            tag_id,
            tag_name,
            tag_color,
        })
    }

    /// The same comment on many targets in one transaction (multi-selection in the viewer);
    /// like [`Notes::add_note_tagged`] per target. Returns the number of comments added.
    pub fn add_note_to_many(
        &self,
        targets: &[String],
        text: &str,
        author: &str,
        tag_id: Option<i64>,
    ) -> Result<usize> {
        let tag_id = match tag_id {
            Some(id) => id,
            None => self.comment_tag(author)?,
        };
        let tag_name: String = self
            .conn
            .query_row("SELECT name FROM tags WHERE id = ?1", [tag_id], |r| {
                r.get(0)
            })
            .optional()?
            .ok_or_else(|| crate::CaseError::Input(format!("Unknown tag {tag_id}")))?;
        let created_at = now_ms();
        let tx = self.conn.unchecked_transaction()?;
        for target in targets {
            insert_note(
                &tx, target, text, author, tag_id, &tag_name, created_at, None,
            )?;
        }
        tx.commit()?;
        Ok(targets.len())
    }

    /// Deletes a comment; the tag assignment stays. The wording goes into the log.
    pub fn delete_note(&self, id: i64) -> Result<()> {
        self.delete_note_by("System", id)
    }

    pub fn delete_note_by(&self, author: &str, id: i64) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        log_note_deletions(&tx, author, "WHERE id = ?1", params![id], None)?;
        tx.execute("DELETE FROM notes WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(())
    }

    /// ID of the comment tag ("Comment", or "Kommentar" in older sidecars); creates "Comment" if
    /// neither exists (case-insensitive).
    pub fn comment_tag(&self, author: &str) -> Result<i64> {
        let id: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM tags WHERE lower(trim(name)) IN (lower(?1), lower(?2)) ORDER BY id LIMIT 1",
                [COMMENT_TAG, LEGACY_COMMENT_TAG],
                |r| r.get(0),
            )
            .optional()?;
        match id {
            Some(id) => Ok(id),
            None => Ok(self.create_tag(COMMENT_TAG, COMMENT_TAG_COLOR, author)?.id),
        }
    }

    /// Assigns a tag once to comments of older sidecars (ADR 0046): the tag that the same
    /// author assigned at the same target closest in time, otherwise the comment tag. Afterwards every
    /// comment has an assignment at its target.
    fn migrate_note_tags(&self) -> Result<()> {
        let has_col: bool = self
            .conn
            .prepare("SELECT 1 FROM pragma_table_info('notes') WHERE name = 'tag_id'")?
            .exists([])?;
        if !has_col {
            self.conn
                .execute_batch("ALTER TABLE notes ADD COLUMN tag_id INTEGER")?;
        }
        self.conn
            .execute_batch("CREATE INDEX IF NOT EXISTS notes_tag ON notes(tag_id, target)")?;
        let open: i64 = self.conn.query_row(
            "SELECT count(*) FROM notes WHERE tag_id IS NULL OR tag_id NOT IN (SELECT id FROM tags)",
            [],
            |r| r.get(0),
        )?;
        if open == 0 {
            return Ok(());
        }
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "UPDATE notes SET tag_id = ( \
               SELECT l.tag_id FROM tag_links l WHERE l.target = notes.target AND l.author = notes.author \
               ORDER BY abs(l.created_at - notes.created_at), l.tag_id LIMIT 1) \
             WHERE tag_id IS NULL OR tag_id NOT IN (SELECT id FROM tags)",
            [],
        )?;
        tx.commit()?;
        let rest: i64 =
            self.conn
                .query_row("SELECT count(*) FROM notes WHERE tag_id IS NULL", [], |r| {
                    r.get(0)
                })?;
        if rest > 0 {
            let id = self.comment_tag("Migration")?;
            self.conn
                .execute("UPDATE notes SET tag_id = ?1 WHERE tag_id IS NULL", [id])?;
        }
        let tx = self.conn.unchecked_transaction()?;
        let linked = tx.execute(
            "INSERT OR IGNORE INTO tag_links(target, artifact_id, tag_id, author, created_at) \
             SELECT target, artifact_id, tag_id, author, min(created_at) FROM notes GROUP BY target, tag_id",
            [],
        )?;
        tx.execute(
            "INSERT INTO activity(at, author, action, target, detail) VALUES (?1, 'Migration', 'note.migrate', NULL, ?2)",
            params![
                now_ms(),
                format!("{open} comments assigned to a tag, {linked} assignments added")
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Bookmarks are a tag "Lesezeichen" (filterable and reportable like any other tag).
    pub fn set_bookmark(&self, target: &str, on: bool, author: &str) -> Result<()> {
        let id = self.bookmark_tag(author)?;
        self.set_tag(&[target.to_string()], id, on, author)?;
        Ok(())
    }

    /// ID of the tag "Lesezeichen"; creates it if it does not exist.
    pub(crate) fn bookmark_tag(&self, author: &str) -> Result<i64> {
        let id: Option<i64> = self
            .conn
            .query_row("SELECT id FROM tags WHERE name = ?1", [BOOKMARK_TAG], |r| {
                r.get(0)
            })
            .optional()?;
        match id {
            Some(id) => Ok(id),
            None => Ok(self.create_tag(BOOKMARK_TAG, "#f59e0b", author)?.id),
        }
    }

    /// Moves bookmarks of older sidecars once into the tag "Lesezeichen" (with author and
    /// time); the table `bookmarks` is empty afterwards.
    fn migrate_bookmarks(&self) -> Result<()> {
        let n: i64 = self
            .conn
            .query_row("SELECT count(*) FROM bookmarks", [], |r| r.get(0))?;
        if n == 0 {
            return Ok(());
        }
        let id = self.bookmark_tag("Migration")?;
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT OR IGNORE INTO tag_links(target, artifact_id, tag_id, author, created_at) \
             SELECT target, artifact_id, ?1, author, created_at FROM bookmarks",
            [id],
        )?;
        tx.execute(
            "INSERT INTO activity(at, author, action, target, detail) VALUES (?1, 'Migration', 'bookmark.migrate', NULL, ?2)",
            params![now_ms(), format!("{n} bookmarks moved into the tag “{BOOKMARK_TAG}”")],
        )?;
        tx.execute("DELETE FROM bookmarks", [])?;
        tx.commit()?;
        Ok(())
    }

    /// Targets with the tag "Lesezeichen".
    pub fn bookmarks(&self) -> Result<Vec<String>> {
        let mut st = self.conn.prepare(
            "SELECT l.target FROM tag_links l JOIN tags t ON t.id = l.tag_id WHERE t.name = ?1 ORDER BY l.created_at, l.target",
        )?;
        Ok(st
            .query_map([BOOKMARK_TAG], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?)
    }

    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
                r.get(0)
            })
            .optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO settings(key, value) VALUES (?1, ?2)",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn reports(&self) -> Result<Vec<Report>> {
        let mut st = self.conn.prepare("SELECT id, title, created_at, tag_ids, formats, author FROM reports ORDER BY created_at DESC, id DESC")?;
        let rows = st.query_map([], |r| {
            let tags: String = r.get(3)?;
            let formats: String = r.get(4)?;
            Ok(Report {
                id: r.get(0)?,
                title: r.get(1)?,
                author: r.get::<_, Option<String>>(5)?.unwrap_or_default(),
                created_at: r.get(2)?,
                tag_ids: serde_json::from_str(&tags).unwrap_or_default(),
                formats: serde_json::from_str(&formats).unwrap_or_default(),
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn add_report(
        &self,
        title: &str,
        author: &str,
        tag_ids: &[i64],
        pdf: Option<&[u8]>,
        docx: Option<&[u8]>,
    ) -> Result<i64> {
        let mut formats = Vec::new();
        if pdf.is_some() {
            formats.push("pdf");
        }
        if docx.is_some() {
            formats.push("docx");
        }
        self.conn.execute(
            "INSERT INTO reports(title, author, created_at, tag_ids, formats, pdf, docx) VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![
                title,
                author,
                now_ms(),
                serde_json::to_string(tag_ids).unwrap_or_else(|_| "[]".into()),
                serde_json::to_string(&formats).unwrap_or_else(|_| "[]".into()),
                pdf,
                docx
            ],
        )?;
        let id = self.conn.last_insert_rowid();
        // Hashes of the generated files in the log: the report stays verifiable.
        let sha = |b: &[u8]| {
            use sha2::{Digest, Sha256};
            flown6_catalog::hex(&Sha256::digest(b))
        };
        let detail = [
            pdf.map(|b| format!("PDF SHA-256 {}", sha(b))),
            docx.map(|b| format!("DOCX SHA-256 {}", sha(b))),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
        self.log(
            author,
            "report.create",
            Some(&format!("report:{id}")),
            Some(&format!("{title} · {detail}")),
        )?;
        Ok(id)
    }

    pub fn report_file(&self, id: i64, format: &str) -> Result<Option<(String, Vec<u8>)>> {
        let col = match format {
            "pdf" => "pdf",
            "docx" => "docx",
            _ => return Ok(None),
        };
        let row: Option<(String, Option<Vec<u8>>)> = self
            .conn
            .query_row(
                &format!("SELECT title, {col} FROM reports WHERE id = ?1"),
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(row.and_then(|(t, b)| b.map(|b| (t, b))))
    }

    pub fn delete_report(&self, id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM reports WHERE id = ?1", [id])?;
        Ok(())
    }
}

/// Writes every comment that `filter` (over `notes`) is about to delete, with full wording, into the
/// log: the deletion stays traceable, whichever way it comes.
fn log_note_deletions(
    tx: &rusqlite::Transaction<'_>,
    author: &str,
    filter: &str,
    p: impl rusqlite::Params,
    run: Option<i64>,
) -> Result<()> {
    let gone: Vec<(String, String)> = {
        let mut st = tx.prepare_cached(&format!(
            "SELECT target, '[' || coalesce((SELECT name FROM tags WHERE id = notes.tag_id), '?') || '] ' \
                    || author || ': ' || text FROM notes {filter} ORDER BY id"
        ))?;
        st.query_map(p, |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<std::result::Result<_, _>>()?
    };
    let at = now_ms();
    for (target, detail) in gone {
        tx.prepare_cached(
            "INSERT INTO activity(at, author, action, target, detail, run_id) VALUES (?1, ?2, 'note.delete', ?3, ?4, ?5)",
        )?
        .execute(params![at, author, target, detail, run])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Undoing a tag must not remove assignments that existed before: `set_tag` names the
    /// targets it changed.
    #[test]
    fn set_tag_names_only_changed_targets() {
        let dir = tempfile::tempdir().expect("tmp");
        let n = Notes::open(&dir.path().join("case.notes.db"), "abc").expect("open");
        let tag = n.create_tag("Seen", "#ef4444", "t").expect("tag");
        let t: Vec<String> = ["1", "2", "3"]
            .iter()
            .map(|c| format!("r:{}", c.repeat(32)))
            .collect();
        assert_eq!(
            n.set_tag(&t[..1], tag.id, true, "anna").expect("first"),
            t[..1]
        );
        assert_eq!(n.set_tag(&t, tag.id, true, "ben").expect("all"), t[1..]);
        assert!(
            n.set_tag(&t, tag.id, true, "ben")
                .expect("again")
                .is_empty()
        );
        // Undo of the second change: the first assignment stays.
        assert_eq!(
            n.set_tag(&t[1..], tag.id, false, "ben").expect("undo"),
            t[1..]
        );
        assert_eq!(
            n.targets_with_tags(&[tag.id]).expect("left"),
            t[..1].to_vec()
        );
        assert_eq!(n.set_tag(&t, tag.id, false, "ben").expect("off"), t[..1]);
    }

    #[test]
    fn rename_and_recolour_are_logged() {
        let dir = tempfile::tempdir().expect("tmp");
        let n = Notes::open(&dir.path().join("case.notes.db"), "abc").expect("open");
        let a = n.create_tag("Typo", "#ef4444", "t").expect("a");
        n.create_tag("Other", "#ef4444", "t").expect("b");
        n.set_tag(&[format!("r:{}", "1".repeat(32))], a.id, true, "t")
            .expect("set");
        let t = n
            .update_tag(a.id, Some("Fixed"), Some("#3b82f6"), "me")
            .expect("update")
            .expect("exists");
        assert_eq!(
            (t.name.as_str(), t.color.as_str(), t.count),
            ("Fixed", "#3b82f6", 1)
        );
        // Unchanged values are not logged; a taken name fails and changes nothing.
        n.update_tag(a.id, Some("Fixed"), Some("#3B82F6"), "me")
            .expect("same");
        assert!(n.update_tag(a.id, Some("Other"), None, "me").is_err());
        assert_eq!(n.tag_name(a.id).expect("name").as_deref(), Some("Fixed"));
        assert!(
            n.update_tag(999, Some("x"), None, "me")
                .expect("none")
                .is_none()
        );
        let log: Vec<(String, String)> = n
            .conn
            .prepare("SELECT action, detail FROM activity WHERE action LIKE 'tag.re%' ORDER BY id")
            .expect("prep")
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .expect("q")
            .collect::<std::result::Result<_, _>>()
            .expect("rows");
        assert_eq!(
            log,
            [
                ("tag.rename".to_string(), "Typo → Fixed".to_string()),
                (
                    "tag.recolor".to_string(),
                    "Fixed: #ef4444 → #3b82f6".to_string()
                )
            ]
        );
        assert_eq!(n.tag_assignments(a.id).expect("count"), 1);
        assert!(Notes::is_reserved_tag_name(" comment "));
        assert!(Notes::is_reserved_tag_name("Kommentar"));
        assert!(Notes::is_reserved_tag_name("Lesezeichen"));
        assert!(!Notes::is_reserved_tag_name("Fixed"));
    }

    /// A report or bulk run names its tags by ID: a new tag must never take the ID of a deleted
    /// one, also after reopening, and an older sidecar starts above every ID still named.
    #[test]
    fn tag_ids_are_never_reused() {
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("case.notes.db");
        let n = Notes::open(&path, "abc").expect("open");
        let a = n.create_tag("A", "#e11", "t").expect("a");
        let b = n.create_tag("B", "#e11", "t").expect("b");
        n.add_report("B", "t", &[b.id], Some(b"%PDF"), None)
            .expect("report");
        n.delete_tag(b.id).expect("delete");
        let c = n.create_tag("C", "#e11", "t").expect("c");
        assert!(c.id > b.id, "{} reused", c.id);
        n.delete_tag(c.id).expect("delete");
        drop(n);
        let n = Notes::open(&path, "abc").expect("reopen");
        let d = n.create_tag("D", "#e11", "t").expect("d");
        assert!(d.id > c.id && a.id < b.id, "{} reused", d.id);
        // A sidecar from before the mark: the highest ID a report still names counts.
        n.conn
            .execute_batch(
                "DELETE FROM meta WHERE key = 'tag_id_max'; DELETE FROM tags WHERE name = 'D';
                 UPDATE reports SET tag_ids = '[41]';",
            )
            .expect("old state");
        drop(n);
        let n = Notes::open(&path, "abc").expect("reopen");
        assert_eq!(n.create_tag("E", "#e11", "t").expect("e").id, 42);
    }

    #[test]
    fn tags_notes_bookmarks() {
        let dir = tempfile::tempdir().expect("tmp");
        let n = Notes::open(&dir.path().join("case.notes.db"), "abc").expect("open");
        assert_eq!(n.bound_case().as_deref(), Some("abc"));
        let t = n.create_tag("relevant", "#e11", "tester").expect("tag");
        let (r1, r2) = (
            format!("r:{}", "1".repeat(32)),
            format!("r:{}.2", "1".repeat(32)),
        );
        n.set_tag(
            &[r1.clone(), r2.clone(), "bogus".into(), "a:3".into()],
            t.id,
            true,
            "tester",
        )
        .expect("set");
        assert_eq!(n.tags().expect("tags")[0].count, 2);
        assert_eq!(
            n.targets_with_tags(&[]).expect("t"),
            vec![r1.clone(), r2.clone()]
        );
        n.add_note(&r1, "wichtig", "tester").expect("note");
        assert_eq!(n.notes(&r1).expect("notes").len(), 1);
        n.set_bookmark(&r2, true, "tester").expect("bm");
        assert_eq!(n.bookmarks().expect("bm"), vec![r2.clone()]);
        n.set_setting("unblur", "session").expect("set");
        assert_eq!(
            n.setting("unblur").expect("get").as_deref(),
            Some("session")
        );
        n.delete_tag(t.id).expect("del");
        // Remaining are "Lesezeichen" and "Kommentar" (the comment hangs on this tag, ADR 0046).
        assert_eq!(
            n.targets_with_tags(&[]).expect("t"),
            vec![r1.clone(), r2.clone()]
        );
        assert_eq!(n.notes(&r1).expect("notes").len(), 1);
    }

    /// ADR 0046: comments hang on tag assignments.
    #[test]
    fn comments_hang_on_tag_assignments() {
        let dir = tempfile::tempdir().expect("tmp");
        let n = Notes::open(&dir.path().join("case.notes.db"), "abc").expect("open");
        let r1 = format!("r:{}", "1".repeat(32));
        let r2 = format!("r:{}", "2".repeat(32));
        // Without a tag: "Kommentar" is created and assigned.
        let c = n.add_note(&r1, "ohne Tag", "a").expect("note");
        assert_eq!(c.tag_name, COMMENT_TAG);
        assert_eq!(
            n.tags_for(std::slice::from_ref(&r1)).expect("t")[&r1],
            vec![c.tag_id]
        );
        // With a tag: the assignment is created along with it.
        let rel = n.create_tag("Relevant", "#f00", "a").expect("tag");
        n.add_note_tagged(&r1, "weil", "a", Some(rel.id))
            .expect("note");
        n.add_note_tagged(&r2, "auch", "a", Some(rel.id))
            .expect("note");
        assert!(n.tags_for(std::slice::from_ref(&r1)).expect("t")[&r1].contains(&rel.id));
        let notes = n.notes(&r1).expect("notes");
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[1].tag_name, "Relevant");
        assert!(n.add_note_tagged(&r1, "x", "a", Some(999)).is_err());
        // Removing the assignment takes only its comments along, wording into the log.
        let both = [r1.clone(), r2.clone()];
        assert_eq!(
            n.comment_loss(&both, rel.id).expect("loss"),
            CommentLoss {
                targets: 2,
                comments: 2
            }
        );
        n.set_tag(std::slice::from_ref(&r1), rel.id, false, "b")
            .expect("unset");
        let left = n.notes(&r1).expect("notes");
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].text, "ohne Tag");
        let log = n.activity(50, None).expect("log");
        assert!(log.iter().any(|e| e.action == "note.delete"
            && e.author == "b"
            && e.detail.as_deref() == Some("[Relevant] a: weil")));
        // Deleting the tag takes the remaining comments of the tag along.
        assert_eq!(n.delete_tag_by("b", rel.id).expect("del").comments, 1);
        assert!(n.notes(&r2).expect("notes").is_empty());
        // ... with the assignment it removed and the tag itself in the log.
        let log = n.activity(50, None).expect("log");
        assert_eq!(log[0].action, "tag.delete");
        assert_eq!(log[0].detail.as_deref(), Some("Relevant (with 1 comments)"));
        assert!(log.iter().any(|e| e.action == "tag.unset"
            && e.target.as_deref() == Some(r2.as_str())
            && e.detail.as_deref() == Some("Relevant")));
        // Removing a tag that is not assigned changes nothing and logs nothing.
        let before = n.activity(1000, None).expect("log").len();
        n.set_tag(std::slice::from_ref(&r2), c.tag_id, false, "b")
            .expect("unset");
        assert_eq!(n.activity(1000, None).expect("log").len(), before);
        // Deleting a comment leaves the assignment in place.
        n.delete_note_by("b", c.id).expect("del");
        assert_eq!(
            n.tags_for(std::slice::from_ref(&r1)).expect("t")[&r1],
            vec![c.tag_id]
        );
    }

    /// Tagging all hits of a query in chunks: only changes count and are logged; a comment
    /// hangs on the assignment; removing takes the comments along with their wording logged.
    #[test]
    fn bulk_tagging_counts_and_logs_only_changes() {
        let dir = tempfile::tempdir().expect("tmp");
        let n = Notes::open(&dir.path().join("case.notes.db"), "abc").expect("open");
        let t: Vec<String> = (1..=4)
            .map(|i| format!("r:{}", i.to_string().repeat(32)))
            .collect();
        let rel = n.create_tag("Relevant", "#f00", "a").expect("tag");
        n.set_tag(&t[..1], rel.id, true, "a").expect("set");
        let log0 = n.activity(1000, None).expect("log").len();
        let mut with_bad = t.clone();
        with_bad.push("r:nope".into());
        let r = n
            .set_tag_bulk(&with_bad, rel.id, true, "b", None, None)
            .expect("bulk");
        assert_eq!(
            r,
            BulkTagged {
                changed: 3,
                comments: 0
            }
        );
        assert_eq!(n.activity(1000, None).expect("log").len(), log0 + 3);
        // Again: nothing changes, nothing is logged.
        let r = n
            .set_tag_bulk(&t, rel.id, true, "b", None, None)
            .expect("bulk");
        assert_eq!(r.changed, 0);
        assert_eq!(n.activity(1000, None).expect("log").len(), log0 + 3);
        // With a comment on the assignment (default tag of the case left alone).
        let other = n.create_tag("Other", "#0f0", "a").expect("tag");
        let r = n
            .set_tag_bulk(&t[..2], other.id, true, "b", Some("why"), None)
            .expect("bulk");
        assert_eq!(
            r,
            BulkTagged {
                changed: 2,
                comments: 2
            }
        );
        assert_eq!(n.notes(&t[1]).expect("notes")[0].tag_name, "Other");
        // Removing takes the comments along; the wording goes into the log.
        let r = n
            .set_tag_bulk(&t, other.id, false, "c", None, None)
            .expect("bulk");
        assert_eq!(
            r,
            BulkTagged {
                changed: 2,
                comments: 2
            }
        );
        assert!(n.notes(&t[0]).expect("notes").is_empty());
        let log = n.activity(1000, None).expect("log");
        assert_eq!(
            log.iter()
                .filter(|e| e.action == "note.delete" && e.author == "c")
                .count(),
            2
        );
        assert!(
            n.tags_for(&t)
                .expect("t")
                .values()
                .all(|v| v == &vec![rel.id])
        );
        assert!(n.set_tag_bulk(&t, 999, true, "b", None, None).is_err());
    }

    /// ADR 0046: older sidecars without `notes.tag_id` are assigned on opening.
    #[test]
    fn legacy_comments_get_a_tag() {
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("case.notes.db");
        let r1 = format!("r:{}", "1".repeat(32));
        let r2 = format!("r:{}", "2".repeat(32));
        {
            let c = Connection::open(&path).expect("db");
            c.execute_batch(&format!(
                "CREATE TABLE tags (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE, color TEXT NOT NULL, author TEXT NOT NULL, created_at INTEGER NOT NULL);
                 CREATE TABLE tag_links (target TEXT NOT NULL, artifact_id INTEGER, tag_id INTEGER NOT NULL, author TEXT NOT NULL, created_at INTEGER NOT NULL, PRIMARY KEY (target, tag_id));
                 CREATE TABLE notes (id INTEGER PRIMARY KEY, target TEXT NOT NULL, artifact_id INTEGER, text TEXT NOT NULL, author TEXT NOT NULL, created_at INTEGER NOT NULL);
                 INSERT INTO tags VALUES (1, 'Relevant', '#f00', 'a', 0), (2, 'Später', '#00f', 'a', 0);
                 INSERT INTO tag_links VALUES ('{r1}', NULL, 1, 'a', 100), ('{r1}', NULL, 2, 'a', 5000), ('{r2}', NULL, 2, 'b', 300);
                 INSERT INTO notes VALUES (1, '{r1}', NULL, 'nah an Relevant', 'a', 200), (2, '{r2}', NULL, 'ohne Tag', 'a', 300);"
            ))
            .expect("alt");
        }
        let n = Notes::open_unbound(&path).expect("open");
        assert_eq!(n.notes(&r1).expect("n")[0].tag_name, "Relevant");
        let rest = n.notes(&r2).expect("n");
        assert_eq!(rest[0].tag_name, COMMENT_TAG);
        // Another author's tag does not count; the new assignment "Kommentar" stands next to it.
        assert_eq!(
            n.tags_for(std::slice::from_ref(&r2)).expect("t")[&r2],
            vec![2, rest[0].tag_id]
        );
        // Opening a second time changes nothing.
        drop(n);
        let n = Notes::open_unbound(&path).expect("open");
        assert_eq!(n.tags().expect("t").len(), 3);
    }

    #[test]
    fn record_targets_are_validated() {
        let k = "0123456789abcdef0123456789abcdef";
        assert!(valid_target(&format!("r:{k}")));
        assert!(valid_target(&format!("r:{k}.12")));
        assert!(!valid_target(&format!("r:{k}.")));
        assert!(!valid_target(&format!("r:{}", k.to_uppercase())));
        assert!(!valid_target("r:abc"));
        assert!(!valid_target("a:1"));
        assert!(valid_target("t:android/x|Chat"));
    }

    #[test]
    fn legacy_targets_are_migrated_by_row_id() {
        let dir = tempfile::tempdir().expect("tmp");
        let n = Notes::open(&dir.path().join("case.notes.db"), "abc").expect("open");
        let t = n.create_tag("relevant", "#e11", "tester").expect("tag");
        let u = n.create_tag("später", "#11e", "tester").expect("tag");
        // Old sidecars: targets `a:<id>` with artifact_id set.
        for (target, tag) in [("a:1", t.id), ("a:2", t.id), ("a:9", u.id)] {
            n.conn
                .execute(
                    "INSERT INTO tag_links(target, artifact_id, tag_id, author, created_at) VALUES (?1, ?2, ?3, 'x', 0)",
                    params![target, artifact_of(target), tag],
                )
                .expect("legacy");
        }
        n.conn
            .execute(
                "INSERT INTO notes(target, artifact_id, text, author, created_at) VALUES ('a:2', 2, 'n', 'x', 0)",
                [],
            )
            .expect("legacy note");
        n.conn
            .execute(
                "INSERT INTO bookmarks(target, artifact_id, author, created_at) VALUES ('a:1', 1, 'x', 0)",
                [],
            )
            .expect("legacy bookmark");
        // On opening, bookmarks become the tag "Lesezeichen" (simulated by hand here).
        n.migrate_bookmarks().expect("bookmarks");
        // Likewise the old comment gets its tag (ADR 0046): "relevant" of the same author.
        n.migrate_note_tags().expect("note tags");
        let k1 = "a".repeat(32);
        let k2 = "b".repeat(32);
        // A tag already exists at the new target: stays once.
        n.set_tag(&[format!("r:{k1}")], t.id, true, "x")
            .expect("set");
        let case = Connection::open_in_memory().expect("mem");
        case.execute_batch(&format!(
            "CREATE TABLE artifacts (id INTEGER PRIMARY KEY, record_key TEXT); INSERT INTO artifacts VALUES (1, '{k1}'), (2, '{k2}');"
        ))
        .expect("case");
        assert_eq!(n.legacy_targets().expect("legacy").len(), 3);
        let m = n.migrate_legacy_targets(&case).expect("migrate");
        assert_eq!(
            m,
            LegacyMigration {
                migrated: 2,
                remaining: 1
            }
        );
        assert_eq!(
            n.targets_with_tags(&[t.id]).expect("t"),
            vec![format!("r:{k1}"), format!("r:{k2}")]
        );
        // Two tag references plus the bookmark (tag "Lesezeichen").
        assert_eq!(
            n.tags().expect("tags").iter().map(|x| x.count).sum::<i64>(),
            4
        );
        assert_eq!(n.notes(&format!("r:{k2}")).expect("notes").len(), 1);
        assert_eq!(n.bookmarks().expect("bm"), vec![format!("r:{k1}")]);
        assert_eq!(n.legacy_targets().expect("legacy"), vec!["a:9".to_string()]);
        // The duplicate dropped at `a:1` is in the log with what it was.
        let log = n.activity(100, None).expect("log");
        let drop = log
            .iter()
            .find(|e| e.action == "tag.migrate.drop")
            .expect("drop logged");
        assert_eq!(drop.target.as_deref(), Some("a:1"));
        assert_eq!(
            drop.detail.as_deref(),
            Some(format!("duplicate of r:{k1}: [relevant] by x at 0").as_str())
        );
        assert_eq!(
            log.iter()
                .filter(|e| e.action == "tag.migrate.drop")
                .count(),
            1
        );
        // After a re-run `a:9` still belongs to the old case file.
        assert_eq!(n.legacy_case().as_deref(), Some("abc"));
        n.rebind("def").expect("rebind");
        assert_eq!(n.bound_case().as_deref(), Some("def"));
        assert_eq!(n.legacy_case().as_deref(), Some("abc"));
        n.rebind("ghi").expect("rebind");
        assert_eq!(n.legacy_case().as_deref(), Some("abc"));
    }

    #[test]
    fn note_add_logs_the_full_text() {
        let dir = tempfile::tempdir().expect("tmp");
        let n = Notes::open(&dir.path().join("case.notes.db"), "abc").expect("open");
        let target = format!("r:{}", "c".repeat(32));
        let long = "ä".repeat(1500);
        n.add_note(&target, &long, "tester").expect("note");
        n.add_note_to_many(std::slice::from_ref(&target), &long, "tester", None)
            .expect("many");
        let log = n.activity(10, None).expect("log");
        let added: Vec<_> = log.iter().filter(|e| e.action == "note.add").collect();
        assert_eq!(added.len(), 2);
        for e in added {
            assert_eq!(
                e.detail.as_deref(),
                Some(format!("[{COMMENT_TAG}] {long}").as_str())
            );
        }
    }

    #[test]
    fn write_ahead_log_only_while_open() {
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("case.notes.db");
        let mode = |c: &Connection| -> String {
            c.query_row("PRAGMA journal_mode", [], |r| r.get(0))
                .expect("mode")
        };
        {
            let mut n = Notes::open_unbound(&path).expect("open");
            assert!(n.concurrent(true));
            // A reader in the middle of a query does not hold up the writer.
            let reader = Connection::open(&path).expect("reader");
            reader
                .execute_batch("BEGIN; SELECT count(*) FROM tags;")
                .expect("read");
            n.create_tag("A", "#ff0000", "x")
                .expect("write while reading");
            reader.execute_batch("COMMIT;").expect("end");
            assert_eq!(mode(&reader), "wal");
        }
        // Closed: one plain file again.
        let c = Connection::open(&path).expect("reopen");
        assert_eq!(mode(&c), "delete");
        assert!(!dir.path().join("case.notes.db-wal").exists());
        drop(c);
        let mut n = Notes::open_unbound(&path).expect("open");
        assert!(!n.concurrent(false));
        assert_eq!(n.tags().expect("tags").len(), 1);
    }

    /// `settle` while the writer stays alive (a viewer ending with background threads holding
    /// the case): the last tag is in the file itself, no `-wal`/`-shm` remain.
    #[test]
    fn settle_writes_the_log_into_the_file_while_still_open() {
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("case.notes.db");
        let mut n = Notes::open_unbound(&path).expect("open");
        assert!(n.concurrent(true));
        let r = n.readers().expect("readers");
        drop(r.get().expect("reader"));
        n.create_tag("Last", "#ff0000", "x").expect("tag");
        // Another connection attached to it (a query connection) keeps the log.
        let other = Connection::open(&path).expect("other");
        let _: i64 = other
            .query_row("SELECT count(*) FROM tags", [], |r| r.get(0))
            .expect("read");
        assert!(!n.settle());
        drop(other);
        assert!(n.settle());
        assert!(!dir.path().join("case.notes.db-wal").exists());
        let immutable = Connection::open_with_flags(
            format!("file:{}?immutable=1", path.display()),
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
        )
        .expect("immutable");
        let names: i64 = immutable
            .query_row("SELECT count(*) FROM tags WHERE name = 'Last'", [], |r| {
                r.get(0)
            })
            .expect("count");
        assert_eq!(names, 1);
        // Still usable afterwards (rollback journal).
        n.create_tag("After", "#00ff00", "x")
            .expect("tag after settle");
        assert!(n.readers().is_none());
    }

    #[test]
    fn reads_do_not_wait_for_a_running_write() {
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("case.notes.db");
        let mut n = Notes::open_unbound(&path).expect("open");
        assert!(
            n.readers().is_none(),
            "no readers without the write-ahead log"
        );
        assert!(n.concurrent(true));
        let tag = n.create_tag("A", "#ff0000", "x").expect("tag");
        let readers = n.readers().expect("readers");
        let shared = std::sync::Arc::new(Mutex::new(n));
        // The first read takes the read connections from the writer; later ones need no lock.
        read_shared(&shared, |n| n.tags().expect("tags"));
        // A long write: the writer's lock and an open transaction, as while tagging 100 000
        // records.
        let guard = shared.lock().expect("lock");
        guard.conn.execute_batch("BEGIN IMMEDIATE").expect("begin");
        guard
            .conn
            .execute(
                "INSERT INTO tag_links(target, tag_id, author, created_at) VALUES ('r:x', ?1, 'x', 0)",
                [tag.id],
            )
            .expect("write");
        let (tx, rx) = std::sync::mpsc::channel();
        {
            let shared = shared.clone();
            std::thread::spawn(move || {
                let tags = read_shared(&shared, |n| n.tags().expect("tags"));
                let _ = tx.send(tags);
            });
        }
        let tags = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the read waited for the writer");
        assert_eq!(tags.len(), 1);
        assert_eq!(tags[0].count, 0, "only what is committed");
        guard.conn.execute_batch("COMMIT").expect("commit");
        drop(guard);
        let after = read_shared(&shared, |n| n.tags().expect("tags"));
        assert_eq!(after[0].count, 1, "a commit is seen by the next read");
        // A reader cannot write.
        let r = readers.get().expect("reader");
        assert!(r.create_tag("B", "#00ff00", "x").is_err());
        drop(r);
        // Closing the writer closes the readers: one plain file again.
        drop(shared);
        let c = Connection::open(&path).expect("reopen");
        let mode: String = c
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .expect("mode");
        assert_eq!(mode, "delete");
        assert!(readers.get().is_ok(), "a late reader still opens");
    }
}
