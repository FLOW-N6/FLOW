//! Activity log in the sidecar: who added or created what and when (tags, comments,
//! bookmarks, reports, lists, exports). Append-only; entries are never changed or deleted.
//!
//! Entries written by a bulk run (tagging all hits of a query and its undo, ADR 0046) carry the
//! run in `run_id`; the run's headline entry (`tag.query.start`, `tag.query.undo.start`, target
//! `run:<id>`) has none. The grouped view ([`Notes::activity_grouped`]) lists only entries
//! without a run, over a partial index of exactly those, so a run over millions of records is
//! one line there and paging stays a short index range; the run's own entries are paged on
//! demand ([`Notes::run_activity`]).

use crate::Result;
use crate::notes::Notes;
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use sha2::{Digest, Sha256};

pub(crate) const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS activity (
  id INTEGER PRIMARY KEY,
  at INTEGER NOT NULL,
  author TEXT NOT NULL,
  action TEXT NOT NULL,
  target TEXT,
  detail TEXT,
  run_id INTEGER
);
CREATE TRIGGER IF NOT EXISTS activity_no_update BEFORE UPDATE ON activity
BEGIN SELECT RAISE(ABORT, 'Activity log is append-only'); END;
CREATE TRIGGER IF NOT EXISTS activity_no_delete BEFORE DELETE ON activity
BEGIN SELECT RAISE(ABORT, 'Activity log is append-only'); END;
CREATE TABLE IF NOT EXISTS activity_seal (
  id INTEGER PRIMARY KEY,
  upto INTEGER NOT NULL,
  hash BLOB NOT NULL,
  at INTEGER NOT NULL
);
CREATE TRIGGER IF NOT EXISTS activity_seal_no_update BEFORE UPDATE ON activity_seal
BEGIN SELECT RAISE(ABORT, 'Activity seals are append-only'); END;
CREATE TRIGGER IF NOT EXISTS activity_seal_no_delete BEFORE DELETE ON activity_seal
BEGIN SELECT RAISE(ABORT, 'Activity seals are append-only'); END;
"#;

/// Result of [`Notes::verify_activity`].
#[derive(Debug, Clone, Default, Serialize)]
pub struct AuditCheck {
    /// Every seal matches the entries it covers.
    pub ok: bool,
    /// Seals checked.
    pub seals: u64,
    /// Last entry covered by a seal.
    pub sealed_upto: i64,
    /// Entries after the last seal (written by a program that ended before sealing).
    pub unsealed: i64,
    /// Hash of the last seal (hex): the value to note down as anchor.
    pub last_hash: Option<String>,
    /// First seal whose entries do not match (0: entries outside every seal, without any seal).
    pub first_bad_seal: Option<i64>,
}

fn last_seal(conn: &rusqlite::Connection) -> Result<(i64, [u8; 32])> {
    let row: Option<(i64, Vec<u8>)> = conn
        .query_row(
            "SELECT upto, hash FROM activity_seal ORDER BY id DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(match row {
        Some((upto, h)) => {
            let mut a = [0u8; 32];
            if h.len() == 32 {
                a.copy_from_slice(&h);
            }
            (upto, a)
        }
        None => (0, [0u8; 32]),
    })
}

/// Hash of `prev` and the entries with `from < id <= to` (all after `from` without `to`), in
/// order; returns the id of the last entry and the hash.
fn hash_range(
    conn: &rusqlite::Connection,
    from: i64,
    to: Option<i64>,
    prev: &[u8; 32],
) -> Result<(i64, [u8; 32])> {
    let mut h = Sha256::new();
    h.update(prev);
    let mut st = conn.prepare(
        "SELECT id, at, author, action, target, detail, run_id FROM activity WHERE id > ?1 AND id <= ?2 ORDER BY id",
    )?;
    let mut rows = st.query(params![from, to.unwrap_or(i64::MAX)])?;
    let mut last = from;
    while let Some(r) = rows.next()? {
        let id: i64 = r.get(0)?;
        last = id;
        h.update(id.to_le_bytes());
        h.update(r.get::<_, i64>(1)?.to_le_bytes());
        for i in 2..6 {
            feed_text(&mut h, r.get::<_, Option<String>>(i)?.as_deref());
        }
        match r.get::<_, Option<i64>>(6)? {
            Some(v) => {
                h.update([1u8]);
                h.update(v.to_le_bytes());
            }
            None => h.update([0u8]),
        }
    }
    Ok((last, h.finalize().into()))
}

fn feed_text(h: &mut Sha256, v: Option<&str>) {
    match v {
        Some(s) => {
            h.update([1u8]);
            h.update((s.len() as u64).to_le_bytes());
            h.update(s.as_bytes());
        }
        None => h.update([0u8]),
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// An entry of the case's activity log.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../../../web/src/adapter/generated/"))]
pub struct Activity {
    #[cfg_attr(test, ts(type = "number"))]
    pub id: i64,
    /// Milliseconds (UTC).
    #[cfg_attr(test, ts(type = "number"))]
    pub at: i64,
    pub author: String,
    pub action: String,
    pub target: Option<String>,
    pub detail: Option<String>,
}

impl Notes {
    /// Appends an entry. `action` is a fixed key (`tag.set`, `note.add`, …).
    pub fn log(
        &self,
        author: &str,
        action: &str,
        target: Option<&str>,
        detail: Option<&str>,
    ) -> Result<()> {
        self.conn().execute(
            "INSERT INTO activity(at, author, action, target, detail) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![crate::notes::now_ms(), author, action, target, detail],
        )?;
        self.seal_activity()?;
        Ok(())
    }

    /// Seals the entries written since the last seal (ADR 0090 §3, ADR 0091 phase 6): a new row
    /// in `activity_seal` with `hash = SHA-256(previous hash, every new entry)`. Bulk writes
    /// (`INSERT … SELECT`) are covered by the next seal; [`Notes`] also seals when it is closed.
    /// Returns the id of the last sealed entry, `None` if there was nothing new.
    pub fn seal_activity(&self) -> Result<Option<i64>> {
        let conn = self.conn();
        // Inside a transaction of the caller the seal is part of it; otherwise its own, with the
        // write lock taken first, so two writers never seal on the same predecessor.
        let own = conn.is_autocommit();
        if own {
            conn.execute_batch("BEGIN IMMEDIATE")?;
        }
        let r = (|| -> Result<Option<i64>> {
            let (upto, prev) = last_seal(conn)?;
            let (last, hash) = hash_range(conn, upto, None, &prev)?;
            if last == upto {
                return Ok(None);
            }
            conn.execute(
                "INSERT INTO activity_seal(upto, hash, at) VALUES (?1, ?2, ?3)",
                params![last, hash.to_vec(), crate::notes::now_ms()],
            )?;
            Ok(Some(last))
        })();
        if own {
            match &r {
                Ok(_) => conn.execute_batch("COMMIT")?,
                Err(_) => {
                    let _ = conn.execute_batch("ROLLBACK");
                }
            }
        }
        r
    }

    /// Recomputes every seal from the first entry on (`flowN6 audit verify`).
    pub fn verify_activity(&self) -> Result<AuditCheck> {
        verify_activity(self.conn())
    }
}

/// [`Notes::verify_activity`] on any connection to a sidecar, also a read-only one: checking
/// never seals or changes anything.
pub fn verify_activity(conn: &rusqlite::Connection) -> Result<AuditCheck> {
    let mut st = conn.prepare("SELECT id, upto, hash FROM activity_seal ORDER BY id")?;
    let seals: Vec<(i64, i64, Vec<u8>)> = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut prev = [0u8; 32];
    let mut from = 0i64;
    let mut check = AuditCheck::default();
    // Entries are numbered from 1 on and the seals cover only those: an entry with a lower number
    // was put in by hand, outside every seal. It counts against the first seal.
    let slipped_in: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM activity WHERE id <= 0)",
        [],
        |r| r.get(0),
    )?;
    if slipped_in {
        check.first_bad_seal = Some(seals.first().map_or(0, |(id, _, _)| *id));
        return Ok(check);
    }
    for (id, upto, stored) in &seals {
        let (last, hash) = hash_range(conn, from, Some(*upto), &prev)?;
        check.seals += 1;
        if hash.as_slice() != stored.as_slice() || last != *upto {
            check.first_bad_seal = Some(*id);
            check.ok = false;
            return Ok(check);
        }
        prev = hash;
        from = *upto;
    }
    check.ok = true;
    check.sealed_upto = from;
    check.last_hash = (!seals.is_empty()).then(|| hex(&prev));
    check.unsealed =
        conn.query_row("SELECT count(*) FROM activity WHERE id > ?1", [from], |r| {
            r.get(0)
        })?;
    Ok(check)
}

impl Notes {
    /// Adds `run_id` to logs from before bulk runs were grouped, and the partial index of the
    /// entries without a run. Once per sidecar: on a long log the index is built in one pass.
    pub(crate) fn migrate_activity_runs(&self) -> Result<()> {
        let has_col: bool = self
            .conn()
            .prepare("SELECT 1 FROM pragma_table_info('activity') WHERE name = 'run_id'")?
            .exists([])?;
        if !has_col {
            // Adding a column is no UPDATE: the append-only triggers do not fire.
            self.conn()
                .execute_batch("ALTER TABLE activity ADD COLUMN run_id INTEGER")?;
        }
        self.conn().execute_batch(
            "CREATE INDEX IF NOT EXISTS activity_head ON activity(id) WHERE run_id IS NULL",
        )?;
        Ok(())
    }

    /// Entries, newest first; `before` = only entries with a smaller ID (paging).
    pub fn activity(&self, limit: usize, before: Option<i64>) -> Result<Vec<Activity>> {
        // `id < ?1` alone is a range on the row id; with `?1 IS NULL OR …` SQLite walks the
        // whole log from the newest entry down, so a page deep in a long log (every sign-in
        // and every tag of every person ends up here) cost as much as reading the log.
        let mut st = self.conn().prepare_cached(
            "SELECT id, at, author, action, target, detail FROM activity WHERE id < ?1 ORDER BY id DESC LIMIT ?2",
        )?;
        let v = st
            .query_map(params![before.unwrap_or(i64::MAX), limit as i64], row)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }

    /// Like [`Notes::activity`], but the entries of bulk runs folded into their headline entry
    /// (target `run:<id>`): the log a person reads, not millions of per-record lines.
    pub fn activity_grouped(&self, limit: usize, before: Option<i64>) -> Result<Vec<Activity>> {
        // `INDEXED BY` the partial index: on the row id SQLite would walk past every per-record
        // entry of a run to fill a page.
        let mut st = self.conn().prepare_cached(
            "SELECT id, at, author, action, target, detail FROM activity INDEXED BY activity_head \
             WHERE run_id IS NULL AND id < ?1 ORDER BY id DESC LIMIT ?2",
        )?;
        let v = st
            .query_map(params![before.unwrap_or(i64::MAX), limit as i64], row)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }

    /// The entries of one bulk run in order (per record plus its end entry), after `after`.
    /// A range of row IDs between the run's first and last entry, so a page costs about as much
    /// as its entries even in a log of many millions.
    pub fn run_activity(
        &self,
        run: i64,
        after: Option<i64>,
        limit: usize,
    ) -> Result<Vec<Activity>> {
        let range: Option<(Option<i64>, Option<i64>)> = self
            .conn()
            .query_row(
                "SELECT log_from, log_to FROM tag_runs WHERE id = ?1",
                [run],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((Some(from), to)) = range else {
            return Ok(Vec::new());
        };
        let mut st = self.conn().prepare_cached(
            "SELECT id, at, author, action, target, detail FROM activity \
             WHERE id > ?1 AND id <= ?2 AND run_id = ?3 ORDER BY id LIMIT ?4",
        )?;
        let v = st
            .query_map(
                params![
                    after.unwrap_or(0).max(from),
                    to.unwrap_or(i64::MAX),
                    run,
                    limit as i64
                ],
                row,
            )?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }
}

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Activity> {
    Ok(Activity {
        id: r.get(0)?,
        at: r.get(1)?,
        author: r.get(2)?,
        action: r.get(3)?,
        target: r.get(4)?,
        detail: r.get(5)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_numbered_below_the_seals_are_found() {
        let dir = tempfile::tempdir().expect("tmp");
        for id in [0i64, -5] {
            let n = Notes::open_unbound(&dir.path().join(format!("n{id}.db"))).expect("notes");
            n.log("ann", "tag.set", Some("r:1"), None).expect("log");
            assert!(n.verify_activity().expect("verify").ok);
            n.conn()
                .execute(
                    "INSERT INTO activity(id, at, author, action) VALUES (?1, 0, 'ann', 'tag.set')",
                    [id],
                )
                .expect("slip in");
            let c = n.verify_activity().expect("verify");
            assert!(!c.ok, "entry {id}");
            assert_eq!(c.first_bad_seal, Some(1));
        }
    }

    #[test]
    fn seals_detect_changed_entries() {
        let dir = tempfile::tempdir().expect("tmp");
        let p = dir.path().join("n.db");
        {
            let n = crate::notes::Notes::open_unbound(&p).expect("notes");
            n.log("a", "tag.set", Some("r:x"), Some("relevant"))
                .expect("log");
            n.log("b", "note.add", Some("r:y"), None).expect("log");
            // A bulk write without `log`: sealed by the next seal.
            n.conn()
                .execute(
                    "INSERT INTO activity(at, author, action) VALUES (5, 'c', 'tag.query.end')",
                    [],
                )
                .expect("bulk");
            assert_eq!(n.seal_activity().expect("seal"), Some(3));
            assert_eq!(n.seal_activity().expect("seal"), None);
            let c = n.verify_activity().expect("verify");
            assert!(
                c.ok && c.seals == 3 && c.sealed_upto == 3 && c.unsealed == 0,
                "{c:?}"
            );
            assert!(c.last_hash.is_some());
        }
        // Someone drops the trigger and changes an entry.
        let raw = rusqlite::Connection::open(&p).expect("raw");
        raw.execute_batch(
            "DROP TRIGGER activity_no_update; UPDATE activity SET author = 'x' WHERE id = 2;",
        )
        .expect("tamper");
        drop(raw);
        let n = crate::notes::Notes::open_unbound(&p).expect("notes");
        let c = n.verify_activity().expect("verify");
        assert!(!c.ok, "{c:?}");
        assert_eq!(c.first_bad_seal, Some(2));
    }

    #[test]
    fn log_is_append_only() {
        let dir = tempfile::tempdir().expect("tmp");
        let n = crate::notes::Notes::open_unbound(&dir.path().join("n.db")).expect("notes");
        n.log("a", "tag.set", Some("r:x"), Some("relevant"))
            .expect("log");
        let v = n.activity(10, None).expect("list");
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].action, "tag.set");
        assert!(n.conn().execute("DELETE FROM activity", []).is_err());
        assert!(
            n.conn()
                .execute("UPDATE activity SET author = 'b'", [])
                .is_err()
        );
    }

    /// Logs from before runs were grouped get `run_id` and the partial index on opening; the
    /// grouped view then reads them like any other.
    #[test]
    fn older_logs_are_migrated() {
        let dir = tempfile::tempdir().expect("tmp");
        let p = dir.path().join("n.db");
        {
            let c = rusqlite::Connection::open(&p).expect("db");
            c.execute_batch(
                "CREATE TABLE activity (id INTEGER PRIMARY KEY, at INTEGER NOT NULL, author TEXT NOT NULL, \
                 action TEXT NOT NULL, target TEXT, detail TEXT); \
                 INSERT INTO activity(at, author, action) VALUES (1, 'a', 'tag.create');",
            )
            .expect("old");
        }
        let n = crate::notes::Notes::open_unbound(&p).expect("notes");
        n.log("a", "tag.set", Some("r:x"), None).expect("log");
        let v = n.activity_grouped(10, None).expect("grouped");
        assert_eq!(v.len(), 2);
        let plan: String = n
            .conn()
            .query_row(
                "EXPLAIN QUERY PLAN SELECT id FROM activity INDEXED BY activity_head \
                 WHERE run_id IS NULL AND id < 5 ORDER BY id DESC LIMIT 2",
                [],
                |r| r.get(3),
            )
            .expect("plan");
        assert!(plan.contains("activity_head"), "{plan}");
    }
}
