//! Embeddings of a case (ADR 0080): `case.vectors` next to the case file.
//!
//! A derived file: everything in it can be computed again from the case and a model, so it is
//! neither evidence nor annotation. It never touches `case.db` or the sidecar.
//!
//! - One vector per distinct content: a text by the hash of its text, an image by the hash of
//!   the media file. Records point to vectors through their stable `record_key` (ADR 0012), so
//!   the file stays valid when the case is processed again.
//! - Vectors are L2-normalised and stored as one signed byte per dimension. The dot product of
//!   two stored vectors is then the cosine similarity (to about two decimal places), in a
//!   quarter of the space of 32-bit floats.
//! - Search is exact: every vector is compared. No index structure to build or to go stale.
//!   The comparison runs on several threads, each over its own ranges of rows on its own
//!   read connection ([`SearchOptions`]); the result does not depend on the number of threads.

use crate::Result;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS vectors (
  id INTEGER PRIMARY KEY,
  kind TEXT NOT NULL,             -- 'text' | 'image'
  key TEXT NOT NULL,              -- text: sha256 of the embedded text; image: sha256 of the media file
  vec BLOB NOT NULL,              -- one signed byte per dimension, L2-normalised × 127
  UNIQUE(kind, key)
);
CREATE TABLE IF NOT EXISTS refs (
  record_key TEXT NOT NULL,
  vector_id INTEGER NOT NULL REFERENCES vectors(id) ON DELETE CASCADE,
  PRIMARY KEY(record_key, vector_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS refs_vector ON refs(vector_id);
"#;

/// Default path: `case.vectors` next to `case.db`.
pub fn default_vectors(case_path: &Path) -> PathBuf {
    crate::store::sibling(case_path, ".vectors")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Text,
    Image,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Text => "text",
            Kind::Image => "image",
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        match s {
            "text" => Some(Kind::Text),
            "image" => Some(Kind::Image),
            _ => None,
        }
    }
}

/// What the vectors were made with; a file holds vectors of exactly one model and dimension.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    pub model: String,
    pub dimensions: usize,
    /// How requests were sent (`messages` or `input`): a query must be asked the same way.
    pub format: String,
    pub instruction: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub vector_id: i64,
    pub kind: Kind,
    /// Content hash (text) or media hash (image).
    pub key: String,
    /// Cosine similarity, −1 … 1.
    pub score: f32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Counts {
    pub texts: i64,
    pub images: i64,
    pub records: i64,
}

/// L2-normalises and quantises a vector to one signed byte per dimension. `None` if the vector
/// is empty, not finite or all zero.
pub fn quantise(v: &[f32]) -> Option<Vec<u8>> {
    let norm = v
        .iter()
        .map(|x| f64::from(*x) * f64::from(*x))
        .sum::<f64>()
        .sqrt();
    if v.is_empty() || !norm.is_finite() || norm == 0.0 {
        return None;
    }
    Some(
        v.iter()
            .map(|x| {
                ((f64::from(*x) / norm) * 127.0)
                    .round()
                    .clamp(-127.0, 127.0) as i8 as u8
            })
            .collect(),
    )
}

/// Cosine similarity of two int8-quantised unit vectors from their dot product, within [-1, 1].
fn score_of(dot: i32) -> f32 {
    (dot as f32 / (127.0 * 127.0)).clamp(-1.0, 1.0)
}

fn dot(a: &[u8], b: &[u8]) -> i32 {
    a.iter()
        .zip(b)
        .map(|(x, y)| i32::from(*x as i8) * i32::from(*y as i8))
        .sum()
}

/// `lo..=hi` in `n` ranges of about equal length (fewer if there are fewer rows).
fn split_ids(lo: i64, hi: i64, n: usize) -> Vec<(i64, i64)> {
    let span = hi.saturating_sub(lo).saturating_add(1).max(1);
    let step = (span / n.max(1) as i64).max(1);
    let mut out = vec![];
    let mut a = lo;
    while a <= hi {
        let b = if out.len() + 1 >= n {
            hi
        } else {
            a.saturating_add(step - 1).min(hi)
        };
        out.push((a, b));
        if b == i64::MAX {
            break;
        }
        a = b + 1;
    }
    out
}

pub struct VectorStore {
    conn: Connection,
    /// The file, for the further read connections of a parallel search.
    path: PathBuf,
}

/// How a search runs.
#[derive(Debug, Clone, Copy)]
pub struct SearchOptions<'a> {
    /// Threads comparing at the same time (each with its own read connection); 0 or 1 = only
    /// the caller's.
    pub threads: usize,
    /// Set by whoever asked when the answer is no longer wanted: the search ends with an
    /// "interrupted" error within a few thousand vectors.
    pub stop: Option<&'a AtomicBool>,
}

impl Default for SearchOptions<'_> {
    fn default() -> Self {
        SearchOptions {
            threads: 1,
            stop: None,
        }
    }
}

/// Below this many rows a search stays on one thread: opening further connections would cost
/// more than it saves.
const PARALLEL_MIN_ROWS: i64 = 20_000;
/// Rows between two looks at the stop flag.
const STOP_EVERY: usize = 2048;

/// A candidate: score, row, image?, key.
type Candidate = (i32, i64, bool, String);

/// The best `limit` candidates, best first: higher score, on equal scores the lower row. This
/// order is total, so splitting the rows over threads gives exactly the same hits as one pass.
struct Best {
    limit: usize,
    list: Vec<Candidate>,
}

impl Best {
    fn new(limit: usize) -> Best {
        Best {
            limit,
            list: Vec::with_capacity(limit + 1),
        }
    }

    /// Would `(score, id)` enter the list?
    fn wants(&self, score: i32, id: i64) -> bool {
        self.limit > 0
            && (self.list.len() < self.limit
                || self
                    .list
                    .last()
                    .is_some_and(|b| score > b.0 || (score == b.0 && id < b.1)))
    }

    fn insert(&mut self, c: Candidate) {
        let at = self
            .list
            .partition_point(|b| b.0 > c.0 || (b.0 == c.0 && b.1 < c.1));
        self.list.insert(at, c);
        self.list.truncate(self.limit);
    }
}

fn interrupted() -> crate::CaseError {
    crate::CaseError::Sql(rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_INTERRUPT),
        Some("vector search cancelled".into()),
    ))
}

impl VectorStore {
    /// Opens or creates the file for writing.
    pub fn open(path: &Path) -> Result<VectorStore> {
        let conn = Connection::open(path)?;
        crate::untrusted_schema(&conn)?;
        conn.busy_timeout(std::time::Duration::from_secs(20))?;
        conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA synchronous = NORMAL;")?;
        conn.execute_batch(SCHEMA)?;
        Ok(VectorStore {
            conn,
            path: path.to_path_buf(),
        })
    }

    /// Opens an existing file read-only; `None` if there is none.
    pub fn open_read(path: &Path) -> Result<Option<VectorStore>> {
        if !path.is_file() {
            return Ok(None);
        }
        Ok(Some(VectorStore {
            conn: Self::reader(path)?,
            path: path.to_path_buf(),
        }))
    }

    fn reader(path: &Path) -> Result<Connection> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        crate::untrusted_schema(&conn)?;
        conn.busy_timeout(std::time::Duration::from_secs(20))?;
        Ok(conn)
    }

    fn meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
            .optional()?)
    }

    pub fn model(&self) -> Result<Option<Model>> {
        let (Some(model), Some(dim)) = (self.meta("model")?, self.meta("dimensions")?) else {
            return Ok(None);
        };
        Ok(Some(Model {
            model,
            dimensions: dim.parse().unwrap_or(0),
            format: self.meta("format")?.unwrap_or_default(),
            instruction: self.meta("instruction")?.unwrap_or_default(),
        }))
    }

    pub fn set_model(&self, m: &Model) -> Result<()> {
        for (k, v) in [
            ("model", m.model.clone()),
            ("dimensions", m.dimensions.to_string()),
            ("format", m.format.clone()),
            ("instruction", m.instruction.clone()),
        ] {
            self.conn.execute(
                "INSERT INTO meta(key, value) VALUES (?1, ?2) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![k, v],
            )?;
        }
        Ok(())
    }

    /// Removes all vectors (another model, or computing again).
    pub fn clear(&self) -> Result<()> {
        self.conn
            .execute_batch("DELETE FROM refs; DELETE FROM vectors; DELETE FROM meta; VACUUM;")?;
        Ok(())
    }

    pub fn begin(&self) -> Result<()> {
        Ok(self.conn.execute_batch("BEGIN IMMEDIATE")?)
    }

    pub fn commit(&self) -> Result<()> {
        Ok(self.conn.execute_batch("COMMIT")?)
    }

    pub fn rollback(&self) {
        let _ = self.conn.execute_batch("ROLLBACK");
    }

    pub fn vector_id(&self, kind: Kind, key: &str) -> Result<Option<i64>> {
        Ok(self
            .conn
            .prepare_cached("SELECT id FROM vectors WHERE kind = ?1 AND key = ?2")?
            .query_row(params![kind.as_str(), key], |r| r.get(0))
            .optional()?)
    }

    /// The stored vector of a content, if there is one.
    pub fn vector(&self, kind: Kind, key: &str) -> Result<Option<Vec<u8>>> {
        Ok(self
            .conn
            .prepare_cached("SELECT vec FROM vectors WHERE kind = ?1 AND key = ?2")?
            .query_row(params![kind.as_str(), key], |r| r.get(0))
            .optional()?)
    }

    /// Stores a vector (already [`quantise`]d) and returns its row.
    pub fn insert(&self, kind: Kind, key: &str, vec: &[u8]) -> Result<i64> {
        self.conn
            .prepare_cached(
                "INSERT INTO vectors(kind, key, vec) VALUES (?1, ?2, ?3) \
                 ON CONFLICT(kind, key) DO UPDATE SET vec = excluded.vec",
            )?
            .execute(params![kind.as_str(), key, vec])?;
        Ok(self
            .conn
            .prepare_cached("SELECT id FROM vectors WHERE kind = ?1 AND key = ?2")?
            .query_row(params![kind.as_str(), key], |r| r.get(0))?)
    }

    pub fn add_ref(&self, record_key: &str, vector_id: i64) -> Result<()> {
        self.conn
            .prepare_cached("INSERT OR IGNORE INTO refs(record_key, vector_id) VALUES (?1, ?2)")?
            .execute(params![record_key, vector_id])?;
        Ok(())
    }

    pub fn counts(&self) -> Result<Counts> {
        let n = |sql: &str| -> Result<i64> { Ok(self.conn.query_row(sql, [], |r| r.get(0))?) };
        Ok(Counts {
            texts: n("SELECT count(*) FROM vectors WHERE kind = 'text'")?,
            images: n("SELECT count(*) FROM vectors WHERE kind = 'image'")?,
            records: n("SELECT count(DISTINCT record_key) FROM refs")?,
        })
    }

    /// The `limit` vectors closest to `query` (quantised), best first. `kind`: only texts or
    /// only images. `skip`: vectors to leave out (the one that was asked about). On one thread;
    /// see [`VectorStore::search_with`].
    pub fn search(
        &self,
        query: &[u8],
        kind: Option<Kind>,
        limit: usize,
        skip: &[i64],
    ) -> Result<Vec<Hit>> {
        self.search_with(query, kind, limit, skip, SearchOptions::default())
    }

    /// Like [`VectorStore::search`], on `opts.threads` threads and cancellable. The rows are
    /// split into ranges of row IDs (a few per thread, so a thread whose ranges hold mostly the
    /// other kind does not leave the rest waiting); every thread keeps its own best list over
    /// the ranges it took, and the lists are merged at the end. Ties are broken by the row, so
    /// the hits are the same for any number of threads.
    pub fn search_with(
        &self,
        query: &[u8],
        kind: Option<Kind>,
        limit: usize,
        skip: &[i64],
        opts: SearchOptions<'_>,
    ) -> Result<Vec<Hit>> {
        let (lo, hi): (Option<i64>, Option<i64>) =
            self.conn
                .query_row("SELECT min(id), max(id) FROM vectors", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?;
        let (Some(lo), Some(hi)) = (lo, hi) else {
            return Ok(vec![]);
        };
        let span = hi.saturating_sub(lo).saturating_add(1);
        let threads = if span < PARALLEL_MIN_ROWS {
            1
        } else {
            opts.threads.max(1)
        };
        let ranges = split_ids(lo, hi, if threads > 1 { threads * 4 } else { 1 });
        let next = AtomicUsize::new(0);
        let failed = AtomicBool::new(false);
        let stop = opts.stop;
        let stopped =
            || failed.load(Ordering::Relaxed) || stop.is_some_and(|s| s.load(Ordering::Relaxed));
        let work = |conn: &Connection| -> Result<Best> {
            let mut best = Best::new(limit);
            // `NOT INDEXED`: with a kind, SQLite would otherwise walk the unique index on
            // `(kind, key)` and fetch every row by its ID, i.e. read the table in hash order
            // (random accesses over a file of gigabytes with millions of vectors) instead of once
            // in order. The row ID range is still a lookup on the table itself.
            let mut st = conn.prepare(match kind {
                Some(_) => {
                    "SELECT id, kind, key, vec FROM vectors NOT INDEXED \
                     WHERE id BETWEEN ?2 AND ?3 AND kind = ?1"
                }
                None => "SELECT id, kind, key, vec FROM vectors WHERE id BETWEEN ?2 AND ?3 AND ?1 IS NULL",
            })?;
            loop {
                if stopped() {
                    return Err(interrupted());
                }
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(&(a, b)) = ranges.get(i) else {
                    return Ok(best);
                };
                let mut rows = st.query(params![kind.map(Kind::as_str), a, b])?;
                let mut seen = 0usize;
                while let Some(r) = rows.next()? {
                    seen += 1;
                    if seen.is_multiple_of(STOP_EVERY) && stopped() {
                        return Err(interrupted());
                    }
                    let id: i64 = r.get(0)?;
                    let vec = r.get_ref(3)?.as_blob().unwrap_or(&[]);
                    if vec.len() != query.len() || skip.contains(&id) {
                        continue;
                    }
                    let score = dot(query, vec);
                    if best.wants(score, id) {
                        let image = r.get_ref(1)?.as_str().unwrap_or("") == "image";
                        best.insert((score, id, image, r.get(2)?));
                    }
                }
            }
        };
        let fail = |e| {
            failed.store(true, Ordering::Relaxed);
            e
        };
        let path = self.path.as_path();
        let parts: Vec<Result<Best>> = std::thread::scope(|s| {
            let helpers: Vec<_> = (1..threads.min(ranges.len()))
                .map(|_| {
                    s.spawn(|| {
                        let conn = Self::reader(path).map_err(fail)?;
                        work(&conn).map_err(fail)
                    })
                })
                .collect();
            let mut parts = vec![work(&self.conn).map_err(fail)];
            for h in helpers {
                parts.push(h.join().unwrap_or_else(|_| {
                    Err(crate::CaseError::Other("vector search failed".into()))
                }));
            }
            parts
        });
        let mut best = Best::new(limit);
        for part in parts {
            for c in part?.list {
                if best.wants(c.0, c.1) {
                    best.insert(c);
                }
            }
        }
        Ok(best
            .list
            .into_iter()
            .map(|(score, vector_id, image, key)| Hit {
                vector_id,
                kind: if image { Kind::Image } else { Kind::Text },
                key,
                // Quantised to int8, a vector's own dot product can exceed 127² by rounding:
                // cosine similarity is at most 1.
                score: score_of(score),
            })
            .collect())
    }

    /// Records that carry a vector (a text or an image can belong to many records).
    pub fn records_of(&self, vector_id: i64, limit: usize) -> Result<Vec<String>> {
        let mut st = self.conn.prepare_cached(
            "SELECT record_key FROM refs WHERE vector_id = ?1 ORDER BY record_key LIMIT ?2",
        )?;
        let rows = st.query_map(params![vector_id, limit as i64], |r| r.get(0))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Vectors of a record: `(vector row, kind, stored vector)`.
    pub fn vectors_of(&self, record_key: &str) -> Result<Vec<(i64, Kind, Vec<u8>)>> {
        let mut st = self.conn.prepare_cached(
            "SELECT v.id, v.kind, v.vec FROM refs r JOIN vectors v ON v.id = r.vector_id \
             WHERE r.record_key = ?1 ORDER BY v.kind DESC, v.id",
        )?;
        let rows = st.query_map([record_key], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get(2)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, kind, vec) = row?;
            if let Some(kind) = Kind::parse(&kind) {
                out.push((id, kind, vec));
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn unit(v: &[f32]) -> Vec<u8> {
        quantise(v).unwrap()
    }

    #[test]
    fn quantising_normalises_and_refuses_what_is_no_direction() {
        assert_eq!(quantise(&[3.0, 4.0]).unwrap(), vec![76, 102]);
        assert_eq!(quantise(&[0.0, -2.0]).unwrap(), vec![0, (-127i8) as u8]);
        assert!(quantise(&[]).is_none());
        assert!(quantise(&[0.0, 0.0]).is_none());
        assert!(quantise(&[f32::NAN, 1.0]).is_none());
    }

    #[test]
    fn a_score_never_exceeds_one() {
        // Rounding makes this vector's own dot product 16180 > 127².
        let v = unit(&[3.0, 4.0]);
        let own = dot(&v, &v);
        assert!(own > 127 * 127, "{own}");
        assert_eq!(score_of(own), 1.0);
        assert_eq!(score_of(-own), -1.0);
        assert!((score_of(127 * 127 / 2) - 0.5).abs() < 0.001);
    }

    #[test]
    fn nearest_first_by_kind_with_records_and_survives_reopening() {
        let d = tempfile::tempdir().unwrap();
        let p = default_vectors(&d.path().join("case.db"));
        assert!(p.ends_with("case.vectors"));
        assert!(VectorStore::open_read(&p).unwrap().is_none());
        {
            let s = VectorStore::open(&p).unwrap();
            s.set_model(&Model {
                model: "m".into(),
                dimensions: 3,
                format: "messages".into(),
                instruction: "i".into(),
            })
            .unwrap();
            s.begin().unwrap();
            let a = s.insert(Kind::Text, "a", &unit(&[1.0, 0.0, 0.0])).unwrap();
            let b = s.insert(Kind::Text, "b", &unit(&[0.9, 0.1, 0.0])).unwrap();
            let c = s.insert(Kind::Image, "c", &unit(&[0.0, 1.0, 0.0])).unwrap();
            // The same content again keeps its row.
            assert_eq!(
                s.insert(Kind::Text, "a", &unit(&[1.0, 0.0, 0.0])).unwrap(),
                a
            );
            s.add_ref("r1", a).unwrap();
            s.add_ref("r2", a).unwrap();
            s.add_ref("r2", a).unwrap();
            s.add_ref("r3", b).unwrap();
            s.add_ref("r3", c).unwrap();
            s.commit().unwrap();
        }
        let s = VectorStore::open_read(&p).unwrap().unwrap();
        assert_eq!(s.model().unwrap().unwrap().dimensions, 3);
        assert_eq!(
            s.counts().unwrap(),
            Counts {
                texts: 2,
                images: 1,
                records: 3
            }
        );
        let q = unit(&[1.0, 0.05, 0.0]);
        let hits = s.search(&q, None, 10, &[]).unwrap();
        assert_eq!(
            hits.iter().map(|h| h.key.as_str()).collect::<Vec<_>>(),
            ["a", "b", "c"]
        );
        assert!(hits[0].score > 0.98 && hits[2].score < 0.1, "{hits:?}");
        let images = s.search(&q, Some(Kind::Image), 10, &[]).unwrap();
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].kind, Kind::Image);
        let top = s.search(&q, None, 1, &[hits[0].vector_id]).unwrap();
        assert_eq!(top[0].key, "b", "skipped vector stays out, limit holds");
        assert_eq!(s.records_of(hits[0].vector_id, 10).unwrap(), ["r1", "r2"]);
        let of = s.vectors_of("r3").unwrap();
        assert_eq!(of.len(), 2);
        assert_eq!(of[0].1, Kind::Text);
        // A query of another dimension matches nothing instead of comparing nonsense.
        assert!(
            s.search(&unit(&[1.0, 0.0]), None, 10, &[])
                .unwrap()
                .is_empty()
        );
    }

    /// Split over threads, the search finds exactly the hits of one pass, in the same order,
    /// also with many equal scores at the cut; a set stop flag ends it.
    #[test]
    fn parallel_search_equals_one_pass_and_stops() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("case.vectors");
        let s = VectorStore::open(&p).unwrap();
        let mut x: u64 = 0x2545F4914F6CDD1D;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        s.begin().unwrap();
        // Few distinct values: thousands of vectors share each score.
        for i in 0..(PARALLEL_MIN_ROWS as usize + 5_000) {
            let v: Vec<u8> = (0..4).map(|_| ((next() % 3) as i8 - 1) as u8).collect();
            let kind = if i % 7 == 0 { Kind::Image } else { Kind::Text };
            s.insert(kind, &format!("k{i}"), &v).unwrap();
        }
        s.commit().unwrap();
        drop(s);
        let s = VectorStore::open_read(&p).unwrap().unwrap();
        let q = vec![1u8, 1, 0, (-1i8) as u8];
        for kind in [None, Some(Kind::Image), Some(Kind::Text)] {
            for limit in [1, 30, 200] {
                let one = s.search(&q, kind, limit, &[5, 9]).unwrap();
                assert_eq!(one.len(), limit);
                for threads in [2, 3, 8] {
                    let many = s
                        .search_with(
                            &q,
                            kind,
                            limit,
                            &[5, 9],
                            SearchOptions {
                                threads,
                                stop: None,
                            },
                        )
                        .unwrap();
                    assert_eq!(many, one, "{kind:?} {limit} {threads}");
                }
            }
        }
        let stop = AtomicBool::new(true);
        let err = s
            .search_with(
                &q,
                None,
                10,
                &[],
                SearchOptions {
                    threads: 4,
                    stop: Some(&stop),
                },
            )
            .unwrap_err();
        assert!(err.to_string().contains("cancelled"), "{err}");
        assert_eq!(split_ids(1, 10, 3), [(1, 3), (4, 6), (7, 10)]);
        assert_eq!(split_ids(5, 6, 8), [(5, 5), (6, 6)]);
    }

    /// How long exact search takes on a large case: `cargo test --release -p flown6-case
    /// vectors::tests::search_time -- --ignored --nocapture`. `FLOWN6_VECTORS` sets the number
    /// of vectors (default one million), 512 dimensions.
    #[test]
    #[ignore = "measurement, writes a file of about 0.6 GB per million vectors"]
    fn search_time_on_a_large_case() {
        let n: usize = std::env::var("FLOWN6_VECTORS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1_000_000);
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("case.vectors");
        let s = VectorStore::open(&p).unwrap();
        let mut x: u64 = 0x9E3779B97F4A7C15;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let t = std::time::Instant::now();
        s.begin().unwrap();
        let mut v = vec![0u8; 512];
        for i in 0..n {
            for b in v.iter_mut() {
                *b = ((next() % 23) as i8 - 11) as u8;
            }
            s.insert(
                if i % 10 == 0 { Kind::Image } else { Kind::Text },
                &format!("k{i}"),
                &v,
            )
            .unwrap();
        }
        s.commit().unwrap();
        eprintln!(
            "{n} vectors written in {:.1} s, file {} MB",
            t.elapsed().as_secs_f64(),
            std::fs::metadata(&p).unwrap().len() >> 20
        );
        drop(s);
        let s = VectorStore::open_read(&p).unwrap().unwrap();
        for round in 0..3 {
            let t = std::time::Instant::now();
            let hits = s.search(&v, None, 30, &[]).unwrap();
            eprintln!(
                "search {round}: {} ms, best {:.3}",
                t.elapsed().as_millis(),
                hits[0].score
            );
        }
        for kind in [Kind::Image, Kind::Text] {
            let t = std::time::Instant::now();
            s.search(&v, Some(kind), 30, &[]).unwrap();
            eprintln!("{} only: {} ms", kind.as_str(), t.elapsed().as_millis());
        }
        let one = s.search(&v, None, 30, &[]).unwrap();
        for threads in [2, 4, 8, 16, 32] {
            let opts = SearchOptions {
                threads,
                stop: None,
            };
            let t = std::time::Instant::now();
            let hits = s.search_with(&v, None, 30, &[], opts).unwrap();
            let all = t.elapsed().as_millis();
            let t = std::time::Instant::now();
            s.search_with(&v, Some(Kind::Image), 30, &[], opts).unwrap();
            eprintln!(
                "{threads} threads: {all} ms, images only {} ms",
                t.elapsed().as_millis()
            );
            assert_eq!(hits, one);
        }
    }
}
