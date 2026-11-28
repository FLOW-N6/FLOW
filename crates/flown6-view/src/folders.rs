//! Folder filter (ADR 0069): restricts records to those read from files in or below displayed
//! folders of the file system view.
//!
//! Parameters: `folders` (JSON array of displayed folder paths), `foldersMode=include|exclude`
//! (default `include`), `foldersRecursive=1|0` (default `1`).
//!
//! A folder becomes rows of the file index ([`crate::files::CaseIndex::folder_rows`]: stacked
//! view, so a folder includes deleted, shadow-copy and earlier versions of its files, carved files
//! lie under `[carved]/`). Rows become record ID ranges via the jobs of the run (`segments`, one
//! gapless ID range per description and source file). No new index is needed: the ranges drive
//! the query like the "Sources" filter does with the exhibit ranges.
//!
//! The SQL depends on the size of the selection:
//! - one range, or a large share of the case: `a.id BETWEEN …` (with `+` for a large share, so
//!   that SQLite reads the time index in list order and checks the ID instead of collecting the
//!   range);
//! - otherwise up to [`MAX_IDS`] records: the IDs as one JSON array ([`crate::query::HIT_LIST`],
//!   the same clause as the kept hits of the content filter: it drives the query, and the event
//!   queries take the sparse path);
//! - otherwise: up to [`MAX_BETWEEN`] ranges as `BETWEEN` terms, beyond that the SQL function
//!   `flown6_folder(set, id)` checks the ID against the ranges kept here (binary search per row).
//!
//! Split queries and counts are narrowed to the ranges ([`id_ranges`]); the folder clause comes
//! after "Each file once", which then stays precomputed (a folder holds for all views of a file).
//!
//! Without derived structures (schema < 5) the source file IDs are compared directly.
//!
//! `GET /api/folders/counts?parent=…&<filters>`: matching records per subfolder of `parent`,
//! for the folder tree in the filter panel, with a time budget.

pub use flown6_query::folders::*;

use crate::api::{ApiError, ApiResult, AppRef, FROM, with_store};
use crate::query::{Params, Sql};
use crate::state::AppState;
use crate::store::StoreRef;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use rusqlite::Connection;
use serde_json::{Value as J, json};
use std::sync::{Arc, Mutex, Weak};

/// Time budget of the counts per folder.
const COUNT_BUDGET: std::time::Duration = std::time::Duration::from_millis(1500);

/// Ties the folder selections of the case to its file index (after the `Arc` exists), and the
/// ID sets of large list filters (G10) to its sidecar.
pub fn bind(st: &Arc<AppState>) {
    let weak = Arc::downgrade(st);
    st.catalog
        .folders
        .bind(Box::new(move |dirs: &[String], recursive: bool| {
            resolve(&weak, dirs, recursive)
        }));
    st.catalog.lists.bind(Box::new(ListHits {
        st: Arc::downgrade(st),
        total: std::sync::OnceLock::new(),
    }));
}

/// Hits of list filters as record IDs ([`flown6_query::list_sets`], G10): read through a pool
/// connection (the sidecar is attached as `notes`).
struct ListHits {
    st: Weak<AppState>,
    total: std::sync::OnceLock<i64>,
}

impl ListHits {
    fn conn<T>(&self, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T, String> {
        let st = self
            .st
            .upgrade()
            .ok_or_else(|| "list filter: case not ready".to_string())?;
        let c = st.pool.connect().map_err(|e| e.to_string())?;
        f(&c).map_err(|e| e.to_string())
    }

    /// `WHERE` over `notes.lists l` for a selection, with its values.
    fn lists_where(
        sel: &flown6_query::list_sets::ListSel,
    ) -> (String, Vec<rusqlite::types::Value>) {
        use flown6_query::list_sets::ListSel;
        use rusqlite::types::Value;
        match sel {
            ListSel::Lists(ids) => (
                format!("l.id IN ({})", crate::query::placeholders(ids.len())),
                ids.iter().map(|i| Value::Integer(*i)).collect(),
            ),
            ListSel::Policy(p) => ("l.policy = ?".into(), vec![Value::Text((*p).to_string())]),
        }
    }
}

impl flown6_query::list_sets::ListResolver for ListHits {
    fn revision(&self, sel: &flown6_query::list_sets::ListSel) -> Result<(String, i64), String> {
        use flown6_query::list_sets::ListSel;
        let st = self
            .st
            .upgrade()
            .ok_or_else(|| "list filter: case not ready".to_string())?;
        // From the sidecar's read connection: asked on every query with a list filter.
        flown6_case::notes::read_shared(&st.notes, |n| match sel {
            ListSel::Lists(ids) => n.lists_revision(ids, None),
            ListSel::Policy(p) => n.lists_revision(&[], Some(p)),
        })
        .map_err(|e| e.to_string())
    }

    fn ids(&self, sel: &flown6_query::list_sets::ListSel) -> Result<Vec<i64>, String> {
        let (w, v) = Self::lists_where(sel);
        let sql = format!(
            "SELECT a.id FROM notes.list_hits lh JOIN notes.lists l ON l.id = lh.list_id \
             JOIN artifacts a ON a.record_key = lh.record_key WHERE {w}"
        );
        self.conn(|c| {
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(v.iter()), |r| r.get(0))?;
            rows.collect()
        })
    }

    fn total(&self) -> i64 {
        *self.total.get_or_init(|| {
            self.conn(|c| {
                c.query_row("SELECT coalesce(max(id), 0) FROM artifacts", [], |r| {
                    r.get(0)
                })
            })
            .unwrap_or(0)
        })
    }
}

/// Folders → records: rows of the file index, then the jobs of the run (`segments`) as ID ranges.
fn resolve(st: &Weak<AppState>, dirs: &[String], recursive: bool) -> Result<FolderSet, String> {
    let st = st
        .upgrade()
        .ok_or_else(|| "folder filter: case not ready".to_string())?;
    let idx = crate::files::case_index_for(&st).map_err(|e| e.1)?;
    let mut rows: Vec<(u32, u32)> = dirs
        .iter()
        .filter_map(|d| idx.folder_rows(d, recursive))
        .flatten()
        .collect();
    rows.sort_unstable();
    let rows = merge(rows.into_iter().map(|(a, b)| (a as i64, b as i64 - 1)));
    let all = rows
        .first()
        .is_some_and(|r| r.0 <= 0 && r.1 + 1 >= idx.len() as i64);
    let in_rows = |r: u32| contains(&rows, r as i64);
    let (mut ranges, mut records, mut total) = (None, 0, 0);
    if let Some(d) = st.derived.as_ref().filter(|_| forced() != "files") {
        let conn = st.pool.connect().map_err(|e| e.to_string())?;
        let segs = d.segments(&conn).map_err(|e| e.to_string())?;
        let mut out: Vec<(i64, i64)> = vec![];
        let mut gapless = true;
        for s in segs {
            total += s.n;
            if idx.row_of_id(s.source_file_id).is_some_and(in_rows) {
                records += s.n;
                gapless &= s.max_id - s.min_id + 1 == s.n;
                out.push((s.min_id, s.max_id));
            }
        }
        if gapless {
            out.sort_unstable();
            ranges = Some(merge(out));
        }
    }
    let mut files = vec![];
    if ranges.is_none() {
        for &(a, b) in &rows {
            for r in a..=b {
                files.push(idx.source_file_id(r as u32));
            }
        }
        files.sort_unstable();
    }
    Ok(FolderSet::new(ranges, files, records, total, all))
}

pub fn store_routes() -> Router<StoreRef> {
    Router::new().route("/api/folders/counts", get(counts))
}

async fn counts(State(st): State<StoreRef>, Query(p): Query<Params>) -> ApiResult<Json<J>> {
    with_store(&st, move |s| Ok(Json(s.folder_counts(&p)?))).await
}

/// Matching records per subfolder of `parent` (and directly in it), under all other filters.
pub(crate) fn counts_blocking(c: &Connection, s2: &AppRef, p: &Params) -> ApiResult<J> {
    let parent = p
        .get("parent")
        .map(|s| s.trim_matches('/').to_string())
        .unwrap_or_default();
    let idx = crate::files::case_index_for(s2)?;
    let Some((kids, direct)) = idx.children(&parent) else {
        return Err(ApiError(StatusCode::NOT_FOUND, "folder not found".into()));
    };
    let mut q = p.clone();
    for k in ["parent", "folders", "foldersMode", "foldersRecursive"] {
        q.remove(k);
    }
    if !parent.is_empty() {
        q.insert("folders".into(), json!([parent]).to_string());
    }
    let w = crate::query::artifact_where(&q, &s2.catalog, crate::query::ALL);
    let sql = format!("SELECT a.source_file_id FROM {FROM} WHERE {}", w.sql());
    // A pass reads every matching record (0.4 s for 2 M): the same folder and filters again
    // (back in the tree, other tab) come from the cache.
    let key = s2.cache_key(
        &format!("folders {:p} {parent:?} {sql}", Arc::as_ptr(&idx)),
        &w.values,
    );
    if let Some(hit) = s2.cache.get(&key) {
        return Ok(hit);
    }
    // Split into ID sections on several connections (like the list's split queries): every
    // matching record is read, single-threaded that ran into the budget for the whole case
    // (3.3 M records: 1.5 s, then "incomplete" and nothing cached). Without the join on
    // `source_files` unless a filter needs it.
    let scope = crate::query::scope_ids(&q, &s2.catalog);
    let scan = crate::api::scan_plan(c, s2, &q, scope.as_deref(), &w, "", true)?;
    let timer = Budget::start(c, COUNT_BUDGET);
    let counted = match &scan {
        Some(scan) => s2
            .pool
            .scatter(c, scan.ranges.len(), scan.workers, &|conn, i| {
                let sql = format!(
                    "SELECT a.source_file_id FROM {} WHERE {}",
                    crate::api::Scan::from(&w.sql()),
                    scan.where_sql(&w, i)
                );
                count_rows(conn, &sql, &w, &idx, &kids, &direct)
            })
            .map(|parts| {
                let mut per_kid = vec![0i64; kids.len()];
                let mut here = 0;
                for (k, h) in parts {
                    for (a, b) in per_kid.iter_mut().zip(k) {
                        *a += b;
                    }
                    here += h;
                }
                (per_kid, here)
            }),
        None => {
            let from = if crate::query::refs(&w.sql(), "s") {
                FROM
            } else {
                "artifacts a"
            };
            let sql = format!("SELECT a.source_file_id FROM {from} WHERE {}", w.sql());
            count_rows(c, &sql, &w, &idx, &kids, &direct)
        }
    };
    let expired = timer.stop();
    let (per_kid, here) = match counted {
        Ok(x) => x,
        Err(rusqlite::Error::SqliteFailure(e, _))
            if e.code == rusqlite::ErrorCode::OperationInterrupted && expired =>
        {
            return Ok(json!({ "parent": parent, "complete": false, "folders": [], "here": null }));
        }
        Err(e) => return Err(e.into()),
    };
    let folders: Vec<J> = kids
        .iter()
        .zip(per_kid)
        .map(|(k, n)| json!({ "name": k.name, "path": k.path, "files": k.files, "n": n }))
        .collect();
    let out = json!({ "parent": parent, "complete": true, "folders": folders, "here": here });
    s2.cache.put(key, out.clone());
    Ok(out)
}

/// Interrupts the query on the connection when the budget runs out (unless stopped before).
struct Budget {
    state: Arc<(Mutex<(bool, bool)>, std::sync::Condvar)>,
}

impl Budget {
    fn start(c: &Connection, budget: std::time::Duration) -> Budget {
        // (stopped, expired)
        let state = Arc::new((Mutex::new((false, false)), std::sync::Condvar::new()));
        let s2 = state.clone();
        let handle = c.get_interrupt_handle();
        // Helpers of a split count hang on the request's cancellation.
        let cancel = crate::pool::current();
        std::thread::spawn(move || {
            let (m, cv) = &*s2;
            let g = m.lock().unwrap_or_else(|e| e.into_inner());
            let (mut g, _) = cv
                .wait_timeout_while(g, budget, |x| !x.0)
                .unwrap_or_else(|e| e.into_inner());
            // Under the lock: after `stop` the connection may already run the next query.
            if !g.0 {
                g.1 = true;
                handle.interrupt();
                if let Some(c) = &cancel {
                    c.interrupt_extra();
                }
            }
        });
        Budget { state }
    }

    /// Stops the timer; `true` if the budget ran out (the query was interrupted).
    fn stop(self) -> bool {
        let (m, cv) = &*self.state;
        let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
        g.0 = true;
        cv.notify_all();
        g.1
    }
}

fn count_rows(
    c: &Connection,
    sql: &str,
    w: &Sql,
    idx: &crate::files::CaseIndex,
    kids: &[crate::files::ChildRows],
    direct: &[(u32, u32)],
) -> rusqlite::Result<(Vec<i64>, i64)> {
    let mut per_kid = vec![0i64; kids.len()];
    let mut here = 0i64;
    let mut st = c.prepare(sql)?;
    let mut rows = st.query(rusqlite::params_from_iter(w.values.iter()))?;
    // Consecutive records mostly come from the same file.
    let mut last: Option<(i64, Option<usize>, bool)> = None;
    while let Some(r) = rows.next()? {
        let Some(file) = r.get::<_, Option<i64>>(0)? else {
            continue;
        };
        let (slot, direct_hit) = match last {
            Some((f, s, d)) if f == file => (s, d),
            _ => {
                let row = idx.row_of_id(file);
                let slot = row.and_then(|row| {
                    let i = kids.partition_point(|k| k.rows.1 <= row);
                    kids.get(i).filter(|k| k.rows.0 <= row).map(|_| i)
                });
                let d = slot.is_none()
                    && row.is_some_and(|row| {
                        let i = direct.partition_point(|x| x.1 <= row);
                        direct.get(i).is_some_and(|x| x.0 <= row)
                    });
                last = Some((file, slot, d));
                (slot, d)
            }
        };
        match slot {
            Some(i) => per_kid[i] += 1,
            None if direct_hit => here += 1,
            None => {}
        }
    }
    Ok((per_kid, here))
}
