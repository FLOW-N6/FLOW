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
"#;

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
        Ok(())
    }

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
