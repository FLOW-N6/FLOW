//! Bulk runs of tagging all hits of a query and their undo (ADR 0046, addendum "Undo of a bulk
//! run").
//!
//! A run (`tag_runs`, kind `tag`) remembers exactly what it changed, one row per changed record
//! in `tag_run_items`: the assignment it newly set, the assignment it removed (with who had set
//! it and when), the comment it added (its ID), and in `tag_run_notes` the comments a removal
//! deleted, with text, author and time. Records that already had (or lacked) the tag are not
//! stored: undo leaves them alone.
//!
//! Storage per changed record: the record key as 16 bytes plus its `.<n>` suffix, not the row
//! number of the case file, because row numbers change when the case is processed again or the
//! case index of a case with several exhibits is rebuilt, while record keys stay (ADR 0012).
//! The table is `WITHOUT ROWID` with key `(run, seq)`, where `seq` counts up within the run, so
//! writing appends at the end of the tree instead of inserting at random places. About
//! 34 bytes per record for a set, 49 for a removal, which also keeps the former author and time
//! of the assignment (measured in docs/performance.md). The rows are kept after an undo: they document what the
//! run did and what the undo reverted.
//!
//! Undo is a run of its own (kind `undo`, `undo_of`) and walks the items in `seq` order in
//! chunks; the position reached is stored with the run (`undo_cursor`), so a cancelled undo
//! continues where it stopped. Per record it reverts only what still matches the run:
//! - a tag the run set is removed only if the assignment is still the run's (same author, set
//!   while the run wrote) and no other comment hangs on it now;
//! - a comment the run added is deleted if it still exists;
//! - a tag the run removed comes back with its former author and time, and its deleted
//!   comments with their text, author, time and (if still free) their former ID, unless
//!   someone has set the tag on that record again meanwhile.
//!
//! Everything else counts as skipped. Every change of the undo is logged per record like any
//! other (`tag.set`, `tag.unset`, `note.add`, `note.delete`), by the person who undoes, with the
//! undo run in `activity.run_id`.

use super::{BulkTagged, Notes, log_note_deletions, now_ms, record_key_of};
use crate::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

pub(super) const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS tag_runs (
  id INTEGER PRIMARY KEY,
  kind TEXT NOT NULL,
  undo_of INTEGER,
  author TEXT NOT NULL,
  at INTEGER NOT NULL,
  ended_at INTEGER,
  updated_at INTEGER NOT NULL,
  state TEXT NOT NULL,
  tag_id INTEGER NOT NULL,
  tag_name TEXT NOT NULL,
  tag_created_at INTEGER,
  adds INTEGER NOT NULL,
  comment TEXT,
  query TEXT NOT NULL,
  total INTEGER NOT NULL DEFAULT 0,
  hits INTEGER NOT NULL DEFAULT 0,
  duplicates INTEGER NOT NULL DEFAULT 0,
  done INTEGER NOT NULL DEFAULT 0,
  changed INTEGER NOT NULL DEFAULT 0,
  comments INTEGER NOT NULL DEFAULT 0,
  skipped INTEGER NOT NULL DEFAULT 0,
  items INTEGER NOT NULL DEFAULT 0,
  log_from INTEGER,
  log_to INTEGER,
  undo_run INTEGER,
  undo_state TEXT,
  undo_cursor INTEGER NOT NULL DEFAULT 0,
  undo_done INTEGER NOT NULL DEFAULT 0,
  undo_skipped INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS tag_runs_kind ON tag_runs(kind, id);
CREATE TABLE IF NOT EXISTS tag_run_items (
  run INTEGER NOT NULL,
  seq INTEGER NOT NULL,
  key BLOB NOT NULL,
  change INTEGER NOT NULL,
  note INTEGER,
  prev_author TEXT,
  prev_at INTEGER,
  PRIMARY KEY (run, seq)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS tag_run_notes (
  run INTEGER NOT NULL,
  seq INTEGER NOT NULL,
  note INTEGER NOT NULL,
  text TEXT NOT NULL,
  author TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (run, seq, note)
) WITHOUT ROWID;
"#;

/// What a run changed on a record (`tag_run_items.change`, bits).
pub(super) const TAG_SET: i64 = 1;
pub(super) const TAG_REMOVED: i64 = 2;
pub(super) const COMMENT_ADDED: i64 = 4;
pub(super) const COMMENTS_DELETED: i64 = 8;

/// A run marked as writing whose last progress is older than this was left by a process that
/// ended (crash, power loss): it counts as interrupted. A chunk takes well under a second.
const STALE_MS: i64 = 120_000;

/// The record key of a target `r:<32 hex>[.<n>]` as 16 bytes plus the suffix as written.
pub(super) fn key_blob(target: &str) -> Option<Vec<u8>> {
    let key = record_key_of(target)?;
    let (hex, rest) = key.split_at(32);
    let mut b = Vec::with_capacity(16 + rest.len());
    for i in 0..16 {
        b.push(u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok()?);
    }
    b.extend_from_slice(rest.as_bytes());
    Some(b)
}

/// The target of a stored key ([`key_blob`]).
pub(super) fn target_of(blob: &[u8]) -> Option<String> {
    use std::fmt::Write as _;
    let (bytes, rest) = (blob.get(..16)?, blob.get(16..)?);
    let mut s = String::with_capacity(2 + 32 + rest.len());
    s.push_str("r:");
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s.push_str(std::str::from_utf8(rest).ok()?);
    Some(s)
}

/// Records the changes of one chunk of a run ([`Notes::set_tag_bulk`]).
pub(super) struct ItemWriter<'c> {
    conn: &'c Connection,
    run: Option<i64>,
    seq: i64,
    added: u64,
}

impl<'c> ItemWriter<'c> {
    pub(super) fn new(conn: &'c Connection, run: Option<i64>) -> Result<Self> {
        let seq = match run {
            // The last key of the run: one step down the tree.
            Some(r) => conn
                .prepare_cached("SELECT coalesce(max(seq), 0) FROM tag_run_items WHERE run = ?1")?
                .query_row([r], |r| r.get(0))?,
            None => 0,
        };
        Ok(Self {
            conn,
            run,
            seq,
            added: 0,
        })
    }

    /// The `seq` the next [`ItemWriter::add`] uses.
    pub(super) fn next_seq(&self) -> i64 {
        self.seq + 1
    }

    pub(super) fn add(
        &mut self,
        target: &str,
        change: i64,
        note: Option<i64>,
        before: Option<(String, i64)>,
    ) -> Result<()> {
        let Some(run) = self.run else {
            return Ok(());
        };
        // Bulk runs tag records only; a target without a record key could not be undone.
        let Some(key) = key_blob(target) else {
            return Ok(());
        };
        self.seq += 1;
        let (prev_author, prev_at) = before.unzip();
        self.conn
            .prepare_cached(
                "INSERT INTO tag_run_items(run, seq, key, change, note, prev_author, prev_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?
            .execute(params![
                run,
                self.seq,
                key,
                change,
                note,
                prev_author,
                prev_at
            ])?;
        self.added += 1;
        Ok(())
    }

    /// Progress of the run after the chunk, in the chunk's transaction.
    pub(super) fn finish(&self, records: u64, out: BulkTagged) -> Result<()> {
        let Some(run) = self.run else {
            return Ok(());
        };
        self.conn
            .prepare_cached(
                "UPDATE tag_runs SET done = done + ?1, changed = changed + ?2, comments = comments + ?3, \
                 items = items + ?4, updated_at = ?5 WHERE id = ?6",
            )?
            .execute(params![
                records as i64,
                out.changed as i64,
                out.comments as i64,
                self.added as i64,
                now_ms(),
                run
            ])?;
        Ok(())
    }
}

/// A new run of tagging all hits ([`Notes::begin_tag_run`]).
#[derive(Debug, Clone)]
pub struct NewTagRun<'a> {
    pub author: &'a str,
    pub tag_id: i64,
    pub on: bool,
    pub comment: Option<&'a str>,
    /// The filter as logged.
    pub query: &'a str,
    pub total: u64,
    pub hits: u64,
    pub duplicates: u64,
}

/// Undo state of a run.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunUndo {
    /// The latest undo run.
    pub run: i64,
    pub by: String,
    pub at: i64,
    pub ended_at: Option<i64>,
    /// `running`, `partial` (stopped before the end; can be continued) or `undone`.
    pub state: String,
    /// Records gone through, and of those skipped because they changed after the run.
    pub done: i64,
    pub skipped: i64,
}

/// A bulk run as the API shows it (`/api/annotate/runs`, grouped activity log).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TagRun {
    pub id: i64,
    /// `tag` or `undo`.
    pub kind: String,
    pub undo_of: Option<i64>,
    pub author: String,
    pub at: i64,
    pub ended_at: Option<i64>,
    /// `running`, `done`, `cancelled`, `failed` or `interrupted` (the writing process ended).
    pub state: String,
    pub tag_id: i64,
    /// Name of the tag at the time of the run.
    pub tag: String,
    /// The tag of the run still exists (not deleted, and its ID not reused by a newer tag).
    pub tag_exists: bool,
    pub on: bool,
    pub comment: Option<String>,
    pub query: String,
    pub total: i64,
    pub hits: i64,
    pub duplicates: i64,
    pub done: i64,
    pub changed: i64,
    pub comments: i64,
    /// Undo run: records skipped because they changed after the run.
    pub skipped: i64,
    /// Records with a stored change (what an undo goes through).
    pub items: i64,
    pub undo: Option<RunUndo>,
    pub undoable: bool,
    /// Why it cannot be undone: `undo`, `running`, `undoing`, `undone`, `tagDeleted`, `empty`.
    pub blocked: Option<&'static str>,
    #[serde(skip)]
    pub(super) undo_cursor: i64,
}

impl TagRun {
    /// Whether the run is still writing. `live`: the caller knows it is (a job of this
    /// process); otherwise the stored state with its last progress decides.
    pub fn is_running(&self) -> bool {
        self.state == "running"
    }

    fn settle(&mut self) {
        self.blocked = if self.kind != "tag" {
            Some("undo")
        } else if self.state == "running" {
            Some("running")
        } else if self.undo.as_ref().is_some_and(|u| u.state == "running") {
            Some("undoing")
        } else if self.undo.as_ref().is_some_and(|u| u.state == "undone") {
            Some("undone")
        } else if !self.tag_exists {
            Some("tagDeleted")
        } else if self.items == 0 {
            Some("empty")
        } else {
            None
        };
        self.undoable = self.blocked.is_none();
    }

    /// Marks the run (or its undo) as writing because a job of this process is on it.
    pub fn mark_live(&mut self, run: bool, undo: bool) {
        if run {
            self.state = "running".into();
        }
        if undo && let Some(u) = &mut self.undo {
            u.state = "running".into();
        }
        self.settle();
    }
}

const RUN_SELECT: &str = "SELECT r.id, r.kind, r.undo_of, r.author, r.at, r.ended_at, r.state, r.updated_at, \
     r.tag_id, r.tag_name, r.adds, r.comment, r.query, r.total, r.hits, r.duplicates, r.done, r.changed, \
     r.comments, r.skipped, r.items, r.undo_run, r.undo_state, r.undo_done, r.undo_skipped, r.undo_cursor, \
     u.author, u.at, u.ended_at, u.state, u.updated_at, \
     EXISTS (SELECT 1 FROM tags t WHERE t.id = r.tag_id AND t.created_at IS r.tag_created_at) \
     FROM tag_runs r LEFT JOIN tag_runs u ON u.id = r.undo_run";

fn live_state(state: String, updated_at: i64, now: i64) -> String {
    if state == "running" && now - updated_at > STALE_MS {
        "interrupted".into()
    } else {
        state
    }
}

fn run_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<TagRun> {
    let now = now_ms();
    let undo_run: Option<i64> = r.get(21)?;
    let undo = match undo_run {
        Some(run) => {
            let u_state: Option<String> = r.get(29)?;
            let u_updated: Option<i64> = r.get(30)?;
            let stored: Option<String> = r.get(22)?;
            let running =
                u_state.as_deref() == Some("running") && now - u_updated.unwrap_or(0) <= STALE_MS;
            Some(RunUndo {
                run,
                by: r.get::<_, Option<String>>(26)?.unwrap_or_default(),
                at: r.get::<_, Option<i64>>(27)?.unwrap_or_default(),
                ended_at: r.get(28)?,
                state: if running {
                    "running".into()
                } else {
                    stored.unwrap_or_else(|| "partial".into())
                },
                done: r.get(23)?,
                skipped: r.get(24)?,
            })
        }
        None => None,
    };
    let mut run = TagRun {
        id: r.get(0)?,
        kind: r.get(1)?,
        undo_of: r.get(2)?,
        author: r.get(3)?,
        at: r.get(4)?,
        ended_at: r.get(5)?,
        state: live_state(r.get(6)?, r.get(7)?, now),
        tag_id: r.get(8)?,
        tag: r.get(9)?,
        on: r.get(10)?,
        comment: r.get(11)?,
        query: r.get(12)?,
        total: r.get(13)?,
        hits: r.get(14)?,
        duplicates: r.get(15)?,
        done: r.get(16)?,
        changed: r.get(17)?,
        comments: r.get(18)?,
        skipped: r.get(19)?,
        items: r.get(20)?,
        undo,
        undo_cursor: r.get(25)?,
        tag_exists: r.get(31)?,
        undoable: false,
        blocked: None,
    };
    run.settle();
    Ok(run)
}

/// Result of one chunk of an undo ([`Notes::undo_step`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct UndoStep {
    /// Records gone through.
    pub done: u64,
    /// Records whose change was reverted completely.
    pub reverted: u64,
    /// Records left (in part) as they are because they changed after the run.
    pub skipped: u64,
    /// Comments deleted or restored.
    pub comments: u64,
    /// No records left.
    pub finished: bool,
}

impl Notes {
    /// Starts a run of tagging all hits: the run row and the headline entry of the log
    /// (`tag.query.start`, target `run:<id>`, without `run_id`, so the grouped log shows it).
    pub fn begin_tag_run(&self, r: &NewTagRun<'_>, detail: &str) -> Result<i64> {
        let tx = self.conn.unchecked_transaction()?;
        let (name, created): (String, Option<i64>) = tx
            .query_row(
                "SELECT name, created_at FROM tags WHERE id = ?1",
                [r.tag_id],
                |x| Ok((x.get(0)?, x.get(1)?)),
            )
            .optional()?
            .ok_or_else(|| crate::CaseError::Input(format!("Unknown tag {}", r.tag_id)))?;
        let now = now_ms();
        tx.execute(
            "INSERT INTO tag_runs(kind, author, at, updated_at, state, tag_id, tag_name, tag_created_at, adds, \
             comment, query, total, hits, duplicates) \
             VALUES ('tag', ?1, ?2, ?2, 'running', ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                r.author,
                now,
                r.tag_id,
                name,
                created,
                r.on,
                r.comment,
                r.query,
                r.total as i64,
                r.hits as i64,
                r.duplicates as i64
            ],
        )?;
        let id = tx.last_insert_rowid();
        let entry = head_entry(&tx, now, r.author, "tag.query.start", id, detail)?;
        tx.execute(
            "UPDATE tag_runs SET log_from = ?1 WHERE id = ?2",
            params![entry, id],
        )?;
        tx.commit()?;
        Ok(id)
    }

    /// Ends a run (or an undo run): its end entry in the log (with the run, inside the group),
    /// the final state, and for an undo whether the original run is now undone completely.
    pub fn end_run(&self, run: i64, state: &str, author: &str, detail: &str) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        let (kind, undo_of): (String, Option<i64>) = tx.query_row(
            "SELECT kind, undo_of FROM tag_runs WHERE id = ?1",
            [run],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let action = if kind == "undo" {
            "tag.query.undo.end"
        } else {
            "tag.query.end"
        };
        let now = now_ms();
        tx.execute(
            "INSERT INTO activity(at, author, action, target, detail, run_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![now, author, action, format!("run:{run}"), detail, run],
        )?;
        let entry = tx.last_insert_rowid();
        tx.execute(
            "UPDATE tag_runs SET state = ?1, ended_at = ?2, updated_at = ?2, log_to = ?3 WHERE id = ?4",
            params![state, now, entry, run],
        )?;
        if let Some(orig) = undo_of {
            tx.execute(
                "UPDATE tag_runs SET undo_state = CASE WHEN undo_cursor >= \
                   (SELECT coalesce(max(seq), 0) FROM tag_run_items WHERE run = ?1) \
                 THEN 'undone' ELSE 'partial' END WHERE id = ?1",
                [orig],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// One run with its undo state.
    pub fn tag_run(&self, id: i64) -> Result<Option<TagRun>> {
        Ok(self
            .conn
            .prepare_cached(&format!("{RUN_SELECT} WHERE r.id = ?1"))?
            .query_row([id], run_row)
            .optional()?)
    }

    /// Runs of tagging all hits (not their undo runs), newest first; `before` for paging.
    pub fn tag_runs(&self, limit: usize, before: Option<i64>) -> Result<Vec<TagRun>> {
        let mut st = self.conn.prepare_cached(&format!(
            "{RUN_SELECT} WHERE r.kind = 'tag' AND r.id < ?1 ORDER BY r.id DESC LIMIT ?2"
        ))?;
        let v = st
            .query_map(params![before.unwrap_or(i64::MAX), limit as i64], run_row)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }

    /// Starts undoing `run`: checks in the transaction that it can be undone (not writing, not
    /// being undone, not undone, tag still there, something to undo), creates the undo run and
    /// its headline entry (`tag.query.undo.start`). `Ok(Err(reason))` with the code of
    /// [`TagRun::blocked`] if it cannot.
    pub fn begin_undo(
        &self,
        run: i64,
        author: &str,
        detail: &str,
    ) -> Result<std::result::Result<(i64, TagRun), &'static str>> {
        let tx = self.conn.unchecked_transaction()?;
        let Some(orig) = self.tag_run(run)? else {
            return Ok(Err("unknown"));
        };
        if let Some(b) = orig.blocked {
            return Ok(Err(b));
        }
        let remaining: i64 = tx.query_row(
            "SELECT count(*) FROM tag_run_items WHERE run = ?1 AND seq > ?2",
            params![run, orig.undo_cursor],
            |r| r.get(0),
        )?;
        let now = now_ms();
        tx.execute(
            "INSERT INTO tag_runs(kind, undo_of, author, at, updated_at, state, tag_id, tag_name, tag_created_at, \
             adds, comment, query, total) \
             SELECT 'undo', id, ?1, ?2, ?2, 'running', tag_id, tag_name, tag_created_at, 1 - adds, NULL, query, ?3 \
             FROM tag_runs WHERE id = ?4",
            params![author, now, remaining, run],
        )?;
        let id = tx.last_insert_rowid();
        let entry = head_entry(&tx, now, author, "tag.query.undo.start", id, detail)?;
        tx.execute(
            "UPDATE tag_runs SET log_from = ?1 WHERE id = ?2",
            params![entry, id],
        )?;
        tx.execute(
            "UPDATE tag_runs SET undo_run = ?1, undo_state = 'partial' WHERE id = ?2",
            params![id, run],
        )?;
        tx.commit()?;
        Ok(Ok((id, orig)))
    }

    /// Reverts the next `limit` changes of `orig` (from where the last undo step stopped) in
    /// one transaction; see the module documentation for what is reverted and what skipped.
    pub fn undo_step(
        &self,
        orig: &TagRun,
        undo_run: i64,
        author: &str,
        limit: usize,
    ) -> Result<UndoStep> {
        let tx = self.conn.unchecked_transaction()?;
        let cursor: i64 = tx.query_row(
            "SELECT undo_cursor FROM tag_runs WHERE id = ?1",
            [orig.id],
            |r| r.get(0),
        )?;
        type Item = (i64, Vec<u8>, i64, Option<i64>, Option<String>, Option<i64>);
        let items: Vec<Item> = tx
            .prepare_cached(
                "SELECT seq, key, change, note, prev_author, prev_at FROM tag_run_items \
                 WHERE run = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3",
            )?
            .query_map(params![orig.id, cursor, limit as i64], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut out = UndoStep {
            finished: items.len() < limit,
            ..UndoStep::default()
        };
        let now = now_ms();
        let tag = orig.tag_id;
        let name: String = tx
            .query_row("SELECT name FROM tags WHERE id = ?1", [tag], |r| r.get(0))
            .optional()?
            .unwrap_or_else(|| orig.tag.clone());
        // The run's own assignments were set while it wrote.
        let run_end = orig.ended_at.unwrap_or(now);
        let undo = Some(undo_run);
        let mut last = cursor;
        {
            let mut log = tx.prepare_cached(
                "INSERT INTO activity(at, author, action, target, detail, run_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            let mut link_of = tx.prepare_cached(
                "SELECT author, created_at FROM tag_links WHERE target = ?1 AND tag_id = ?2",
            )?;
            for (seq, key, change, note, prev_author, prev_at) in items {
                last = seq;
                out.done += 1;
                let Some(t) = target_of(&key) else {
                    out.skipped += 1;
                    continue;
                };
                let link: Option<(String, i64)> = link_of
                    .query_row(params![t, tag], |r| Ok((r.get(0)?, r.get(1)?)))
                    .optional()?;
                if change & (TAG_REMOVED | COMMENTS_DELETED) != 0 {
                    // Set again meanwhile: that assignment is someone's decision now.
                    if link.is_some() {
                        out.skipped += 1;
                        continue;
                    }
                    tx.prepare_cached(
                        "INSERT INTO tag_links(target, tag_id, author, created_at) VALUES (?1, ?2, ?3, ?4)",
                    )?
                    .execute(params![
                        t,
                        tag,
                        prev_author.as_deref().unwrap_or(author),
                        prev_at.unwrap_or(now)
                    ])?;
                    log.execute(params![now, author, "tag.set", t, name, undo])?;
                    let gone: Vec<(i64, String, String, i64)> = tx
                        .prepare_cached(
                            "SELECT note, text, author, created_at FROM tag_run_notes \
                             WHERE run = ?1 AND seq = ?2 ORDER BY note",
                        )?
                        .query_map(params![orig.id, seq], |r| {
                            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                        })?
                        .collect::<rusqlite::Result<_>>()?;
                    for (id, text, by, created) in gone {
                        // The former ID if still free: references to the comment stay valid.
                        let taken = tx
                            .prepare_cached("SELECT 1 FROM notes WHERE id = ?1")?
                            .exists([id])?;
                        tx.prepare_cached(
                            "INSERT INTO notes(id, target, text, author, created_at, tag_id) \
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        )?
                        .execute(params![
                            (!taken).then_some(id),
                            t,
                            text,
                            by,
                            created,
                            tag
                        ])?;
                        log.execute(params![
                            now,
                            author,
                            "note.add",
                            t,
                            format!("[{name}] {text}"),
                            undo
                        ])?;
                        out.comments += 1;
                    }
                    out.reverted += 1;
                    continue;
                }
                let mut whole = true;
                if change & COMMENT_ADDED != 0 {
                    let found = note.is_some_and(|id| {
                        tx.prepare_cached(
                            "SELECT 1 FROM notes WHERE id = ?1 AND target = ?2 AND tag_id = ?3",
                        )
                        .and_then(|mut s| s.exists(params![id, t, tag]))
                        .unwrap_or(false)
                    });
                    if let (true, Some(id)) = (found, note) {
                        log_note_deletions(&tx, author, "WHERE id = ?1", params![id], undo)?;
                        tx.prepare_cached("DELETE FROM notes WHERE id = ?1")?
                            .execute([id])?;
                        out.comments += 1;
                    } else {
                        whole = false;
                    }
                }
                if change & TAG_SET != 0 {
                    let ours = link.as_ref().is_some_and(|(by, at)| {
                        by == &orig.author && *at >= orig.at && *at <= run_end
                    });
                    let commented = tx
                        .prepare_cached("SELECT 1 FROM notes WHERE target = ?1 AND tag_id = ?2")?
                        .exists(params![t, tag])?;
                    if ours && !commented {
                        tx.prepare_cached(
                            "DELETE FROM tag_links WHERE target = ?1 AND tag_id = ?2",
                        )?
                        .execute(params![t, tag])?;
                        log.execute(params![now, author, "tag.unset", t, name, undo])?;
                    } else {
                        whole = false;
                    }
                }
                if whole {
                    out.reverted += 1;
                } else {
                    out.skipped += 1;
                }
            }
        }
        tx.execute(
            "UPDATE tag_runs SET undo_cursor = ?1, undo_done = undo_done + ?2, undo_skipped = undo_skipped + ?3 \
             WHERE id = ?4",
            params![last, out.done as i64, out.skipped as i64, orig.id],
        )?;
        tx.execute(
            "UPDATE tag_runs SET done = done + ?1, changed = changed + ?2, skipped = skipped + ?3, \
             comments = comments + ?4, updated_at = ?5 WHERE id = ?6",
            params![
                out.done as i64,
                out.reverted as i64,
                out.skipped as i64,
                out.comments as i64,
                now,
                undo_run
            ],
        )?;
        tx.commit()?;
        Ok(out)
    }

    /// Size of what runs keep for undo: rows of changed records and of deleted comments.
    pub fn run_storage(&self, run: i64) -> Result<(i64, i64)> {
        Ok(self.conn.query_row(
            "SELECT (SELECT count(*) FROM tag_run_items WHERE run = ?1), \
                    (SELECT count(*) FROM tag_run_notes WHERE run = ?1)",
            [run],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }
}

/// The headline entry of a run in the log: no `run_id`, target `run:<id>`. Returns its ID.
fn head_entry(
    tx: &Connection,
    at: i64,
    author: &str,
    action: &str,
    run: i64,
    detail: &str,
) -> Result<i64> {
    tx.execute(
        "INSERT INTO activity(at, author, action, target, detail, run_id) VALUES (?1, ?2, ?3, ?4, ?5, NULL)",
        params![at, author, action, format!("run:{run}"), detail],
    )?;
    Ok(tx.last_insert_rowid())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn targets(n: usize) -> Vec<String> {
        (1..=n).map(|i| format!("r:{:032x}", i * 7919)).collect()
    }

    fn run(
        n: &Notes,
        tag: i64,
        on: bool,
        author: &str,
        t: &[String],
        comment: Option<&str>,
    ) -> i64 {
        let id = n
            .begin_tag_run(
                &NewTagRun {
                    author,
                    tag_id: tag,
                    on,
                    comment,
                    query: "(all records)",
                    total: t.len() as u64,
                    hits: t.len() as u64,
                    duplicates: 0,
                },
                "start",
            )
            .expect("begin");
        for c in t.chunks(3) {
            n.set_tag_bulk(
                c,
                tag,
                on,
                author,
                comment,
                Some(super::super::RunChunk {
                    run: id,
                    records: c.len() as u64,
                }),
            )
            .expect("chunk");
        }
        n.end_run(id, "done", author, "end").expect("end");
        id
    }

    fn undo(n: &Notes, id: i64, author: &str, limit: usize) -> UndoStep {
        let (u, orig) = n
            .begin_undo(id, author, "undo")
            .expect("begin")
            .expect("undoable");
        let mut total = UndoStep::default();
        loop {
            let s = n.undo_step(&orig, u, author, limit).expect("step");
            total.done += s.done;
            total.reverted += s.reverted;
            total.skipped += s.skipped;
            total.comments += s.comments;
            if s.finished {
                break;
            }
        }
        n.end_run(u, "done", author, "end").expect("end");
        total
    }

    /// Per target: its tags and its comments (ID, text, author, time).
    type State = Vec<(String, Vec<i64>, Vec<(i64, String, String, i64)>)>;

    fn state(n: &Notes, t: &[String]) -> State {
        t.iter()
            .map(|x| {
                let tags = n
                    .tags_for(std::slice::from_ref(x))
                    .expect("tags")
                    .remove(x)
                    .unwrap_or_default();
                let notes = n
                    .notes(x)
                    .expect("notes")
                    .into_iter()
                    .map(|k| (k.id, k.text, k.author, k.created_at))
                    .collect();
                (x.clone(), tags, notes)
            })
            .collect()
    }

    #[test]
    fn keys_round_trip() {
        for t in [
            "r:0123456789abcdef0123456789abcdef",
            "r:0123456789abcdef0123456789abcdef.12",
        ] {
            let b = key_blob(t).expect("key");
            assert_eq!(b.len(), 16 + t.len() - 34);
            assert_eq!(target_of(&b).as_deref(), Some(t));
        }
        assert!(key_blob("t:x|y").is_none());
    }

    /// Set with a comment, then undo: exactly the prior state, records tagged before stay.
    #[test]
    fn undo_restores_the_state_before_a_set() {
        let dir = tempfile::tempdir().expect("tmp");
        let n = Notes::open(&dir.path().join("n.db"), "abc").expect("open");
        let t = targets(8);
        let tag = n.create_tag("X", "#f00", "a").expect("tag").id;
        n.set_tag(&t[..2], tag, true, "a").expect("pre");
        n.add_note_tagged(&t[0], "before", "a", Some(tag))
            .expect("note");
        let before = state(&n, &t);
        let id = run(&n, tag, true, "b", &t, Some("bulk"));
        let r = n.tag_run(id).expect("run").expect("found");
        assert_eq!((r.items, r.changed, r.comments, r.done), (8, 6, 8, 8));
        assert!(r.undoable);
        let s = undo(&n, id, "c", 3);
        assert_eq!((s.done, s.reverted, s.skipped), (8, 8, 0));
        assert_eq!(state(&n, &t), before);
        let r = n.tag_run(id).expect("run").expect("found");
        assert_eq!(r.undo.as_ref().map(|u| u.state.as_str()), Some("undone"));
        assert_eq!(r.blocked, Some("undone"));
        assert!(matches!(
            n.begin_undo(id, "c", "x").expect("b"),
            Err("undone")
        ));
    }

    /// Removal deleting comments, then undo: assignments and comments come back with author,
    /// time and ID; records changed since are skipped.
    #[test]
    fn undo_restores_removed_tags_and_comments_and_skips_later_changes() {
        let dir = tempfile::tempdir().expect("tmp");
        let n = Notes::open(&dir.path().join("n.db"), "abc").expect("open");
        let t = targets(6);
        let tag = n.create_tag("X", "#f00", "a").expect("tag").id;
        n.set_tag(&t[..5], tag, true, "a").expect("pre");
        n.add_note_tagged(&t[1], "one", "a", Some(tag))
            .expect("note");
        n.add_note_tagged(&t[1], "two", "z", Some(tag))
            .expect("note");
        let links_before: Vec<(String, i64)> = t[..5]
            .iter()
            .map(|x| {
                n.conn()
                    .query_row(
                        "SELECT author, created_at FROM tag_links WHERE target = ?1 AND tag_id = ?2",
                        params![x, tag],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .expect("link")
            })
            .collect();
        let before = state(&n, &t);
        let id = run(&n, tag, false, "b", &t, None);
        let r = n.tag_run(id).expect("run").expect("found");
        assert_eq!((r.items, r.changed, r.comments), (5, 5, 2));
        // Someone sets the tag on one record again.
        n.set_tag(&t[4..5], tag, true, "d").expect("again");
        let s = undo(&n, id, "c", 100);
        assert_eq!((s.done, s.reverted, s.skipped, s.comments), (5, 4, 1, 2));
        let after = state(&n, &t);
        assert_eq!(after[..4], before[..4]);
        for (x, (by, at)) in t[..4].iter().zip(&links_before) {
            let got: (String, i64) = n
                .conn()
                .query_row(
                    "SELECT author, created_at FROM tag_links WHERE target = ?1 AND tag_id = ?2",
                    params![x, tag],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .expect("link");
            assert_eq!(&got, &(by.clone(), *at));
        }
        let r = n.tag_run(id).expect("run").expect("found");
        let u = r.undo.expect("undo");
        assert_eq!((u.state.as_str(), u.done, u.skipped), ("undone", 5, 1));
        // The log: per-record entries carry the undo run and are folded in the grouped view.
        let grouped = n.activity_grouped(100, None).expect("grouped");
        // Only the assignment set by hand ("a", "d") is a line of its own.
        assert!(
            grouped
                .iter()
                .filter(|e| e.action == "tag.set")
                .all(|e| e.author == "a" || e.author == "d")
        );
        assert_eq!(
            grouped
                .iter()
                .filter(|e| e.action == "tag.query.undo.start")
                .count(),
            1
        );
        let entries = n.run_activity(u.run, None, 100).expect("run log");
        assert_eq!(entries.iter().filter(|e| e.action == "tag.set").count(), 4);
        assert_eq!(entries.iter().filter(|e| e.action == "note.add").count(), 2);
        assert_eq!(
            entries.last().map(|e| e.action.as_str()),
            Some("tag.query.undo.end")
        );
        let page = n.run_activity(id, None, 3).expect("page");
        let next = n
            .run_activity(id, page.last().map(|e| e.id), 100)
            .expect("next");
        assert_eq!(page.len() + next.len(), 5 + 2 + 1);
    }

    /// A cancelled undo continues where it stopped; manual changes after the run are skipped.
    #[test]
    fn partial_undo_continues_and_skips_manual_changes() {
        let dir = tempfile::tempdir().expect("tmp");
        let n = Notes::open(&dir.path().join("n.db"), "abc").expect("open");
        let t = targets(7);
        let tag = n.create_tag("X", "#f00", "a").expect("tag").id;
        let id = run(&n, tag, true, "b", &t, None);
        // Removed by hand, and on another record a comment added since.
        n.set_tag(&t[0..1], tag, false, "d").expect("unset");
        n.add_note_tagged(&t[1], "mine", "d", Some(tag))
            .expect("note");
        let (u, orig) = n.begin_undo(id, "c", "undo").expect("b").expect("ok");
        let s = n.undo_step(&orig, u, "c", 3).expect("step");
        assert!(!s.finished);
        n.end_run(u, "cancelled", "c", "end").expect("end");
        let r = n.tag_run(id).expect("r").expect("f");
        assert_eq!(r.undo.as_ref().map(|u| u.state.as_str()), Some("partial"));
        assert!(r.undoable);
        let s2 = undo(&n, id, "c", 100);
        assert_eq!(s.done + s2.done, 7);
        assert_eq!(s.skipped + s2.skipped, 2);
        let tags = n.tags_for(&t).expect("tags");
        assert_eq!(tags.len(), 1, "only the commented record keeps the tag");
        assert!(tags.contains_key(&t[1]));
    }

    /// A run whose tag was deleted (or its ID reused) cannot be undone.
    #[test]
    fn deleted_tag_blocks_undo() {
        let dir = tempfile::tempdir().expect("tmp");
        let n = Notes::open(&dir.path().join("n.db"), "abc").expect("open");
        let t = targets(3);
        let tag = n.create_tag("X", "#f00", "a").expect("tag").id;
        let id = run(&n, tag, true, "b", &t, None);
        n.delete_tag(tag).expect("delete");
        let r = n.tag_run(id).expect("r").expect("f");
        assert_eq!(r.blocked, Some("tagDeleted"));
        assert!(matches!(
            n.begin_undo(id, "c", "x").expect("b"),
            Err("tagDeleted")
        ));
    }
}
