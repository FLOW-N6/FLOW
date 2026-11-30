//! Hits of the content filter with the content index (ADR 0067), per value. Looking up the
//! trigrams is fast; checking the candidates with `LIKE` reads every candidate record and took
//! most of the time, once for every query of a view (count, page, each timeline range). The
//! checked hit IDs are kept here and passed to SQLite as one JSON array.

use rusqlite::Connection;
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};

/// Values kept.
const KEEP: usize = 16;
/// More hits are not kept (the JSON array would grow beyond a few MB); the query then checks
/// the candidates itself.
const MAX_HITS: usize = 500_000;

/// Candidates per part when they are checked in parts at the same time.
static SPLIT_MIN_CANDIDATES: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(4096);

/// Set the number of candidates per part (tests: 1 = as many parts as possible).
pub fn set_split_min_candidates(n: i64) {
    SPLIT_MIN_CANDIDATES.store(n, std::sync::atomic::Ordering::SeqCst);
}

/// Threads for one lookup.
fn workers() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(8)
}

/// A read-only connection to the case file with its search files, mapped into memory.
fn open(db: &std::path::Path) -> Option<Connection> {
    let c = flown6_case::open_read_only(db).ok()?;
    c.execute_batch("PRAGMA mmap_size = 68719476736;").ok()?;
    Some(c)
}

/// Longest wait for another caller checking the same value.
const WAIT_MAX: std::time::Duration = std::time::Duration::from_secs(60);

/// Event queries start from the hits up to this many (each hit a few index lookups).
pub const EVENTS_MAX: usize = 50_000;

/// Number of IDs in a kept hit list.
pub fn count(ids: &str) -> usize {
    if ids.len() <= 2 {
        0
    } else {
        ids.bytes().filter(|&b| b == b',').count() + 1
    }
}

type Entry = (String, Option<Arc<String>>);

pub struct ContentHits {
    db: PathBuf,
    /// Subquery "candidate IDs from the content index" with one parameter
    /// (`flown6_case::search::content_match_sql`: a case index keeps it in several files).
    matches: String,
    /// The same per file of a content index in several files (empty: one place); looked up at
    /// the same time on connections of their own.
    parts: Vec<String>,
    recent: Mutex<VecDeque<Entry>>,
    /// Values whose hits are being checked right now. The first call of a common term reads
    /// all its candidates (seconds on a cold drive); every query of a view (count, page,
    /// histogram, timeline ranges) and every user asking at the same time would otherwise
    /// check them again, each on its own connection.
    computing: Mutex<HashSet<String>>,
    computed: Condvar,
}

impl ContentHits {
    pub fn new(db: PathBuf, matches: String) -> ContentHits {
        ContentHits::with_parts(db, matches, vec![])
    }

    /// [`ContentHits::new`] with the lookup per file of a content index in several files
    /// (`flown6_case::search::content_match_parts`).
    pub fn with_parts(db: PathBuf, matches: String, parts: Vec<String>) -> ContentHits {
        ContentHits {
            db,
            matches,
            parts,
            recent: Mutex::new(VecDeque::new()),
            computing: Mutex::new(HashSet::new()),
            computed: Condvar::new(),
        }
    }

    /// Subquery for `a.id IN (…)`: the candidates of one search expression (one parameter).
    pub fn match_sql(&self) -> &str {
        &self.matches
    }

    fn kept(&self, value: &str) -> Option<Option<Arc<String>>> {
        let r = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        r.iter().find(|(k, _)| k == value).map(|(_, v)| v.clone())
    }

    /// Hit IDs of `value` as a JSON array, ascending; `None` if there are too many or the
    /// lookup fails. `trigrams`: the search expression for the index, `like`: the `LIKE` pattern.
    pub fn get(
        &self,
        value: &str,
        trigrams: &str,
        like: &rusqlite::types::Value,
    ) -> Option<Arc<String>> {
        if let Some(v) = self.kept(value) {
            return v;
        }
        // One check per value at a time; the others wait for its result (bounded: a check that
        // takes longer lets them check on their own, as before).
        {
            let mut g = self.computing.lock().unwrap_or_else(|e| e.into_inner());
            let until = std::time::Instant::now() + WAIT_MAX;
            while g.contains(value) {
                let now = std::time::Instant::now();
                if now >= until {
                    break;
                }
                g = self
                    .computed
                    .wait_timeout(g, until - now)
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
            if let Some(v) = self.kept(value) {
                return v;
            }
            g.insert(value.to_string());
        }
        // Released on every way out (also a panic), after the result is kept.
        struct Done<'a>(&'a ContentHits, &'a str);
        impl Drop for Done<'_> {
            fn drop(&mut self) {
                self.0
                    .computing
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(self.1);
                self.0.computed.notify_all();
            }
        }
        let _done = Done(self, value);
        let v = self.compute(trigrams, like).map(Arc::new);
        let mut r = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        if !r.iter().any(|(k, _)| k == value) {
            if r.len() >= KEEP {
                r.pop_front();
            }
            r.push_back((value.to_string(), v.clone()));
        }
        v
    }

    /// Checks the candidates of `trigrams` with `like`. The trigram lookup is fast; checking
    /// reads every candidate record (a few hundred milliseconds for tens of thousands of them on
    /// one connection), so many candidates are checked in parts at the same time, each on a
    /// connection of its own with the case file mapped into memory like the viewer's.
    fn compute(&self, trigrams: &str, like: &rusqlite::types::Value) -> Option<String> {
        let started = std::time::Instant::now();
        let c = open(&self.db)?;
        let lookup = |conn: &Connection, sql: &str| -> Option<Vec<i64>> {
            let mut st = conn.prepare(sql).ok()?;
            let rows = st.query_map([trigrams], |r| r.get::<_, i64>(0)).ok()?;
            rows.collect::<Result<_, _>>().ok()
        };
        let candidates: Vec<i64> = if self.parts.len() > 1 && workers() > 1 {
            // Each file of the content index on a connection of its own (the first one here).
            let mut all: Vec<i64> = std::thread::scope(|s| {
                let handles: Vec<_> = self.parts[1..]
                    .iter()
                    .map(|sql| {
                        let lookup = &lookup;
                        let db = &self.db;
                        s.spawn(move || lookup(&open(db)?, sql))
                    })
                    .collect();
                let mut found = vec![lookup(&c, &self.parts[0])];
                found.extend(handles.into_iter().map(|h| h.join().ok().flatten()));
                found
                    .into_iter()
                    .collect::<Option<Vec<_>>>()
                    .map(|v| v.concat())
            })?;
            all.sort_unstable();
            all.dedup();
            all
        } else {
            lookup(&c, &format!("SELECT * FROM ({}) ORDER BY 1", self.matches))?
        };
        let found = started.elapsed();
        let workers = workers();
        let min = usize::try_from(SPLIT_MIN_CANDIDATES.load(std::sync::atomic::Ordering::SeqCst))
            .unwrap_or(0)
            .max(1);
        let parts_n = if workers < 2 {
            1
        } else {
            (candidates.len() / min).clamp(1, workers)
        };
        // Hits of all parts so far: past the limit every part stops (the list is not kept).
        let total = std::sync::atomic::AtomicUsize::new(0);
        let check = |conn: &Connection, ids: &[i64]| -> Option<Vec<i64>> {
            let list = serde_json::to_string(ids).ok()?;
            // The text in a value, not only in a field name (decision R2).
            let mut st = conn
                .prepare(&format!(
                    "SELECT a.id FROM artifacts a WHERE a.id IN (SELECT value FROM json_each(?1)) \
                     AND CAST(a.data AS TEXT) LIKE ?2 ESCAPE '\\' AND {} ORDER BY a.id",
                    crate::query::SUMMARY_VALUES.replace("LIKE ?", "LIKE ?2")
                ))
                .ok()?;
            let rows = st
                .query_map(rusqlite::params![list, like], |r| r.get::<_, i64>(0))
                .ok()?;
            let mut out = vec![];
            for id in rows {
                out.push(id.ok()?);
                if out.len() % 1024 == 0
                    && total.fetch_add(1024, std::sync::atomic::Ordering::Relaxed) + 1024 > MAX_HITS
                {
                    return None;
                }
            }
            Some(out)
        };
        let chunk = candidates.len().div_ceil(parts_n).max(1);
        let parts: Vec<Vec<i64>> = if parts_n <= 1 {
            vec![check(&c, &candidates)?]
        } else {
            let mut chunks = candidates.chunks(chunk);
            let first = chunks.next().unwrap_or_default();
            std::thread::scope(|s| {
                // The other parts on connections of their own, the first one here.
                let handles: Vec<_> = chunks
                    .map(|ids| {
                        let check = &check;
                        let db = &self.db;
                        s.spawn(move || check(&open(db)?, ids))
                    })
                    .collect();
                let mut parts = vec![check(&c, first)];
                parts.extend(handles.into_iter().map(|h| h.join().ok().flatten()));
                parts.into_iter().collect::<Option<Vec<_>>>()
            })?
        };
        let n: usize = parts.iter().map(Vec::len).sum();
        if std::env::var_os("FLOWN6_TIMING").is_some() {
            // Developer timing (FLOWN6_TIMING): terminal only.
            flown6_log::say(&format!(
                "[timing] {:>6} ms content hits: {} candidates in {} ms, {n} hits, {parts_n} parts",
                started.elapsed().as_millis(),
                candidates.len(),
                found.as_millis()
            ));
        }
        if n > MAX_HITS {
            return None;
        }
        let mut out = String::with_capacity(n * 8 + 2);
        out.push('[');
        for (i, id) in parts.iter().flatten().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&id.to_string());
        }
        out.push(']');
        Some(out)
    }
}

/// The content index of the open case file, if complete.
pub fn for_case(conn: &Connection) -> Option<ContentHits> {
    if !flown6_case::derived::content_index_complete(conn) {
        return None;
    }
    let path = conn.path().filter(|p| !p.is_empty())?;
    Some(ContentHits::with_parts(
        PathBuf::from(path),
        flown6_case::search::content_match_sql(conn),
        flown6_case::search::content_match_parts(conn),
    ))
}
