//! Derived structures of schema 5 (ADR 0013, `flown6_case::derived`) from the viewer's point of view:
//! counters per description, time fields of the timeline, jobs (`segments`) and the time series in
//! `time_counts`. If they are missing (schema ≤ 4), the viewer computes live; results are the same.
//!
//! The same computations in the sql.js adapter: `web/src/adapter/derived.ts`.

use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, OnceLock};

pub struct DescStat {
    pub id: i64,
    pub description_id: String,
    pub n: i64,
    pub timed: i64,
    pub errors: i64,
    /// Deleted (recovered) artifacts; `None` for schema 5 (then counted live).
    pub deleted: Option<i64>,
    /// Duplicates (schema 8, `duplicates`), of which deleted; `None` before schema 8.
    pub duplicates: Option<(i64, i64)>,
    pub min_ts: Option<i64>,
    pub max_ts: Option<i64>,
}

pub struct EventField {
    pub id: i64,
    pub description_id: String,
    pub field: String,
    pub label: String,
    pub n: i64,
    pub min_id: Option<i64>,
    pub max_id: Option<i64>,
}

#[derive(Clone)]
pub struct Segment {
    /// Shared per description: a large case has millions of jobs, but only hundreds of
    /// descriptions.
    pub description_id: Arc<str>,
    pub source_file_id: i64,
    pub n: i64,
    pub min_id: i64,
    pub max_id: i64,
}

/// Row of `media_sets`: records of a description (per source) with exactly this set of
/// MIME types of their media.
#[derive(Clone)]
pub struct MediaSet {
    pub source: String,
    pub description_id: String,
    /// Records hidden by "Merge duplicates" (`duplicates`).
    pub dup: bool,
    pub mimes: Vec<String>,
    pub n: i64,
}

/// Duplicates' events per time field: times, and record IDs (ascending).
type DupEvents = (HashMap<i64, Vec<i64>>, HashMap<i64, Vec<i64>>);

pub struct Derived {
    pub stats: Vec<DescStat>,
    /// Precomputed media kinds (`media_sets`); `None` for case files without the table.
    pub media_sets: Option<Vec<MediaSet>>,
    stat_by_desc: HashMap<String, usize>,
    pub fields: Vec<EventField>,
    field_by_id: HashMap<i64, usize>,
    /// Case index (ADR 0033): sections of a time field per exhibit, (n, min_id, max_id). A
    /// time field of several exhibits otherwise spans their ID ranges and overlaps other fields.
    pub field_parts: HashMap<i64, Vec<(i64, i64, i64)>>,
    segments: OnceLock<Vec<Segment>>,
    /// Events of duplicate records per time field: times ([`Derived::dup_events`]) and
    /// record IDs, ascending ([`Derived::dup_event_ids`]).
    dup_events: OnceLock<DupEvents>,
    /// Times of duplicate records per description ([`Derived::dup_times`]).
    dup_times: OnceLock<HashMap<String, Vec<i64>>>,
    /// IDs of the duplicate records, ascending ([`Derived::dup_ids`]); `None` above
    /// [`DUP_IDS_MAX`].
    dup_ids: OnceLock<Option<Vec<i64>>>,
    /// Records ranked after another one of their duplicate group ([`Derived::dup_group_ids`]).
    dup_group_ids: OnceLock<Option<Vec<i64>>>,
    /// Jobs in path order ([`Derived::path_order`]).
    path_order: OnceLock<PathOrder>,
    /// Only one build of jobs or path order at a time (background warm-up and
    /// a request would otherwise both compute).
    init: Mutex<()>,
    /// Most recently used runs of the sort by type or path, per scope.
    runs_cache: Mutex<Vec<(String, Arc<Runs>)>>,
}

impl Derived {
    /// Reads the small tables; `None` for case files without derived structures.
    pub fn load(c: &Connection) -> rusqlite::Result<Option<Derived>> {
        let v = flown6_case::schema_version(c).unwrap_or(0);
        if v < flown6_case::DERIVED_SCHEMA {
            return Ok(None);
        }
        let deleted = if v >= flown6_case::DELETED_SCHEMA {
            "deleted"
        } else {
            "NULL"
        };
        let dups = if v >= flown6_case::DUPLICATES_SCHEMA {
            "duplicates, duplicates_deleted"
        } else {
            "NULL, NULL"
        };
        let stats: Vec<DescStat> = c
            .prepare(&format!("SELECT id, description_id, n, timed, errors, min_ts, max_ts, {deleted}, {dups} FROM description_stats ORDER BY id"))?
            .query_map([], |r| {
                Ok(DescStat {
                    id: r.get(0)?,
                    description_id: r.get(1)?,
                    n: r.get(2)?,
                    timed: r.get(3)?,
                    errors: r.get(4)?,
                    min_ts: r.get(5)?,
                    max_ts: r.get(6)?,
                    deleted: r.get(7)?,
                    duplicates: r
                        .get::<_, Option<i64>>(8)?
                        .zip(r.get::<_, Option<i64>>(9)?),
                })
            })?
            .collect::<Result<_, _>>()?;
        let fields: Vec<EventField> = c
            .prepare("SELECT id, description_id, field, label, n, min_id, max_id FROM event_fields ORDER BY id")?
            .query_map([], |r| {
                Ok(EventField {
                    id: r.get(0)?,
                    description_id: r.get(1)?,
                    field: r.get(2)?,
                    label: r.get(3)?,
                    n: r.get(4)?,
                    min_id: r.get(5)?,
                    max_id: r.get(6)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        let has_parts = c
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'event_field_parts'",
                [],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        let mut field_parts: HashMap<i64, Vec<(i64, i64, i64)>> = HashMap::new();
        if has_parts {
            let mut st = c.prepare(
                "SELECT f, n, min_id, max_id FROM event_field_parts WHERE n > 0 AND min_id IS NOT NULL ORDER BY f, min_id",
            )?;
            let rows = st.query_map([], |r| {
                Ok((r.get::<_, i64>(0)?, (r.get(1)?, r.get(2)?, r.get(3)?)))
            })?;
            for row in rows {
                let (f, part) = row?;
                field_parts.entry(f).or_default().push(part);
            }
        }
        let has_sets = c
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'media_sets'",
                [],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        let media_sets = if has_sets {
            let mut st =
                c.prepare("SELECT source, description_id, dup, mimes, n FROM media_sets")?;
            let rows = st.query_map([], |r| {
                let mimes: String = r.get(3)?;
                Ok(MediaSet {
                    source: r.get(0)?,
                    description_id: r.get(1)?,
                    dup: r.get::<_, i64>(2)? != 0,
                    mimes: serde_json::from_str(&mimes).unwrap_or_default(),
                    n: r.get(4)?,
                })
            })?;
            Some(rows.collect::<Result<Vec<_>, _>>()?)
        } else {
            None
        };
        Ok(Some(Derived {
            media_sets,
            field_parts,
            stat_by_desc: stats
                .iter()
                .enumerate()
                .map(|(i, s)| (s.description_id.clone(), i))
                .collect(),
            field_by_id: fields.iter().enumerate().map(|(i, f)| (f.id, i)).collect(),
            stats,
            fields,
            segments: OnceLock::new(),
            dup_events: OnceLock::new(),
            dup_times: OnceLock::new(),
            dup_ids: OnceLock::new(),
            dup_group_ids: OnceLock::new(),
            path_order: OnceLock::new(),
            init: Mutex::new(()),
            runs_cache: Mutex::new(vec![]),
        }))
    }

    pub fn stat(&self, d: &str) -> Option<&DescStat> {
        self.stat_by_desc.get(d).map(|&i| &self.stats[i])
    }

    pub fn field(&self, id: i64) -> Option<&EventField> {
        self.field_by_id.get(&id).map(|&i| &self.fields[i])
    }

    /// Descriptions in scope (`None` = all).
    pub fn stats_in<'a>(
        &'a self,
        scope: Option<&'a [String]>,
    ) -> impl Iterator<Item = &'a DescStat> + 'a {
        self.stats
            .iter()
            .filter(move |s| scope.is_none_or(|sc| sc.contains(&s.description_id)))
    }

    /// Time fields in scope.
    pub fn fields_in<'a>(
        &'a self,
        scope: Option<&'a [String]>,
    ) -> impl Iterator<Item = &'a EventField> + 'a {
        self.fields
            .iter()
            .filter(move |f| scope.is_none_or(|sc| sc.contains(&f.description_id)))
    }

    /// Timeline events of duplicate records (table `duplicates`) per time field, as their times
    /// (ms): the timeline total and the lanes with "Merge duplicates" are then the precomputed
    /// counts minus these, instead of a pass over all events. Read from the duplicates' side (few compared to all records, in ID order),
    /// one index lookup per record and time field of its description.
    pub fn dup_events(&self, c: &Connection) -> rusqlite::Result<&HashMap<i64, Vec<i64>>> {
        Ok(&self.dup_events_both(c)?.0)
    }

    /// Record IDs of the duplicates' events per time field, ascending (one entry per event): the
    /// timeline sorted by time field with "Merge duplicates" skips them while reading the
    /// index instead of checking every event against the duplicates.
    pub fn dup_event_ids(&self, c: &Connection) -> rusqlite::Result<&HashMap<i64, Vec<i64>>> {
        Ok(&self.dup_events_both(c)?.1)
    }

    fn dup_events_both(&self, c: &Connection) -> rusqlite::Result<&DupEvents> {
        if let Some(m) = self.dup_events.get() {
            return Ok(m);
        }
        let mut by_desc: HashMap<&str, Vec<i64>> = HashMap::new();
        for f in &self.fields {
            by_desc
                .entry(f.description_id.as_str())
                .or_default()
                .push(f.id);
        }
        let mut out: HashMap<i64, Vec<i64>> = HashMap::new();
        let mut ids: HashMap<i64, Vec<i64>> = HashMap::new();
        let mut look = c.prepare(
            "SELECT t FROM events INDEXED BY events_field WHERE f = ?1 AND artifact_id = ?2",
        )?;
        // With duplicate groups (schema 10) the timeline keeps copies of a file at other paths
        // (`query::DEDUPE_EVENTS`).
        let groups = c
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'dup_groups'",
                [],
                |_| Ok(()),
            )
            .is_ok();
        let mut st = c.prepare(if groups {
            "SELECT a.id, a.description_id FROM dup_groups dup \
             CROSS JOIN artifacts a ON a.id = dup.artifact_id WHERE dup.ord > 0 AND dup.by_hash = 0"
        } else {
            "SELECT a.id, a.description_id FROM duplicates dup \
             CROSS JOIN artifacts a ON a.id = dup.artifact_id"
        })?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let id: i64 = r.get(0)?;
            let d: String = r.get(1)?;
            for &f in by_desc.get(d.as_str()).map(Vec::as_slice).unwrap_or(&[]) {
                let mut ts = look.query(rusqlite::params![f, id])?;
                while let Some(t) = ts.next()? {
                    out.entry(f).or_default().push(t.get(0)?);
                    ids.entry(f).or_default().push(id);
                }
            }
        }
        for v in ids.values_mut() {
            v.sort_unstable();
        }
        let _ = self.dup_events.set((out, ids));
        Ok(self.dup_events.get().unwrap_or_else(|| unreachable!()))
    }

    /// Times (ms) of the duplicate records with a time, per description (histogram with "Merge
    /// duplicates").
    pub fn dup_times(&self, c: &Connection) -> rusqlite::Result<&HashMap<String, Vec<i64>>> {
        if let Some(m) = self.dup_times.get() {
            return Ok(m);
        }
        let mut out: HashMap<String, Vec<i64>> = HashMap::new();
        let mut st = c.prepare(
            "SELECT a.description_id, a.ts / 1000000 FROM duplicates dup \
             CROSS JOIN artifacts a ON a.id = dup.artifact_id WHERE a.ts IS NOT NULL",
        )?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            out.entry(r.get(0)?).or_default().push(r.get(1)?);
        }
        let _ = self.dup_times.set(out);
        Ok(self.dup_times.get().unwrap_or_else(|| unreachable!()))
    }

    /// IDs of all duplicate records (table `duplicates`), ascending, read once: the sort by type
    /// or path with "Merge duplicates" takes the ID runs of the jobs and leaves these out
    /// ([`subtract_ids`]) instead of sorting with `ORDER BY … OFFSET` per page. `None` for case
    /// files without the table or with more than [`DUP_IDS_MAX`] duplicates (then SQLite sorts).
    pub fn dup_ids(&self, c: &Connection) -> rusqlite::Result<Option<&[i64]>> {
        if let Some(ids) = self.dup_ids.get() {
            return Ok(ids.as_deref());
        }
        let known: Option<i64> = self
            .stats
            .iter()
            .map(|s| s.duplicates.map(|(n, _)| n))
            .sum();
        let ids = match known {
            Some(n) if n <= DUP_IDS_MAX => {
                let mut st = c.prepare("SELECT artifact_id FROM duplicates")?;
                let mut ids: Vec<i64> =
                    st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
                ids.sort_unstable();
                ids.dedup();
                Some(ids)
            }
            _ => None,
        };
        let _ = self.dup_ids.set(ids);
        Ok(self
            .dup_ids
            .get()
            .unwrap_or_else(|| unreachable!())
            .as_deref())
    }

    /// IDs of the records ranked after another one in their duplicate group (`dup_groups.ord >
    /// 0`, schema 10), ascending, read once: only these can be left out by "Merge duplicates"
    /// with filters (ADR 0072). `None` without the table or with more than [`DUP_IDS_MAX`].
    pub fn dup_group_ids(&self, c: &Connection) -> rusqlite::Result<Option<&[i64]>> {
        if let Some(ids) = self.dup_group_ids.get() {
            return Ok(ids.as_deref());
        }
        let exists = c
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'dup_groups'",
                [],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        let ids = if exists {
            let n: i64 = c.query_row(
                "SELECT count(*) FROM (SELECT 1 FROM dup_groups WHERE ord > 0 LIMIT ?1)",
                [DUP_IDS_MAX + 1],
                |r| r.get(0),
            )?;
            if n <= DUP_IDS_MAX {
                let mut st = c.prepare("SELECT artifact_id FROM dup_groups WHERE ord > 0")?;
                let mut ids: Vec<i64> =
                    st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
                ids.sort_unstable();
                ids.dedup();
                Some(ids)
            } else {
                None
            }
        } else {
            None
        };
        let _ = self.dup_group_ids.set(ids);
        Ok(self
            .dup_group_ids
            .get()
            .unwrap_or_else(|| unreachable!())
            .as_deref())
    }

    /// Jobs (description × source file), read once.
    pub fn segments(&self, c: &Connection) -> rusqlite::Result<&[Segment]> {
        if let Some(s) = self.segments.get() {
            return Ok(s);
        }
        let _guard = self.init.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = self.segments.get() {
            return Ok(s);
        }
        let mut names: HashMap<String, Arc<str>> = HashMap::new();
        let mut st =
            c.prepare("SELECT description_id, source_file_id, n, min_id, max_id FROM segments")?;
        let mut rows = st.query([])?;
        let mut s: Vec<Segment> = vec![];
        while let Some(r) = rows.next()? {
            let d: String = r.get(0)?;
            let description_id = match names.get(&d) {
                Some(a) => a.clone(),
                None => {
                    let a: Arc<str> = Arc::from(d.as_str());
                    names.insert(d, a.clone());
                    a
                }
            };
            s.push(Segment {
                description_id,
                source_file_id: r.get(1)?,
                n: r.get(2)?,
                min_id: r.get(3)?,
                max_id: r.get(4)?,
            });
        }
        Ok(self.segments.get_or_init(|| s))
    }

    /// Jobs sorted like `(s.path IS NULL OR s.path = ''), s.path COLLATE NOCASE` with rank
    /// (same rank = same path ignoring case), computed once. SQLite
    /// sorts the paths; only indices and ranks stay in memory, no paths.
    pub fn path_order(&self, c: &Connection) -> rusqlite::Result<&PathOrder> {
        if let Some(o) = self.path_order.get() {
            return Ok(o);
        }
        let segs = self.segments(c)?;
        let _guard = self.init.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(o) = self.path_order.get() {
            return Ok(o);
        }
        // Rank per source file; empty paths get ranks after all others.
        let (max_id, count): (i64, i64) = c.query_row(
            "SELECT coalesce(max(id), 0), count(*) FROM source_files",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        // A damaged file with a huge ID must not size the vector: sparse IDs use a map.
        let mut rank = Ranks::new(max_id, count);
        let mut empty_from: Option<u32> = None;
        // Precomputed when writing (`path_ranks`, optional): read in ID order instead of sorting
        // all paths. Only if it covers the same source files (largest ID and number).
        let precomputed = {
            let has: bool = c.query_row(
                "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'path_ranks'",
                [],
                |r| r.get::<_, i64>(0),
            )? > 0;
            let from: Option<i64> = if has {
                c.query_row(
                    "SELECT CAST(value AS INTEGER) FROM meta WHERE key = ?1",
                    [flown6_case::derived::META_PATH_EMPTY_FROM],
                    |r| r.get(0),
                )
                .optional()?
            } else {
                None
            };
            match from {
                Some(from)
                    if c.query_row("SELECT coalesce(max(id), 0) FROM path_ranks", [], |r| {
                        r.get::<_, i64>(0)
                    })? == max_id =>
                {
                    Some(from)
                }
                _ => None,
            }
        };
        if let Some(from) = precomputed {
            let mut st = c.prepare("SELECT id, rank FROM path_ranks")?;
            let mut rows = st.query([])?;
            while let Some(row) = rows.next()? {
                let id: i64 = row.get(0)?;
                let r: i64 = row.get(1)?;
                rank.set(id, u32::try_from(r).unwrap_or(u32::MAX - 1));
            }
            empty_from = u32::try_from(from).ok();
        } else {
            let mut st = c.prepare(
                "SELECT id, path FROM source_files ORDER BY (path IS NULL OR path = ''), path COLLATE NOCASE",
            )?;
            let mut rows = st.query([])?;
            let mut prev: Option<Vec<u8>> = None;
            let mut r: u32 = 0;
            while let Some(row) = rows.next()? {
                let id: i64 = row.get(0)?;
                let path: Option<String> = row.get(1)?;
                let key = nocase(path.as_deref().unwrap_or(""));
                if prev.as_ref().is_some_and(|p| *p != key) {
                    r += 1;
                }
                if key.is_empty() && empty_from.is_none() {
                    empty_from = Some(r);
                }
                prev = Some(key);
                rank.set(id, r);
            }
        }
        let empty_from = empty_from.unwrap_or(u32::MAX);
        let rank_of = |id: i64| rank.get(id).filter(|&r| r != u32::MAX);
        let mut order: Vec<(u32, u32)> = segs
            .iter()
            .enumerate()
            .filter_map(|(i, s)| rank_of(s.source_file_id).map(|r| (r, i as u32)))
            .collect();
        drop(rank);
        let complete = order.len() == segs.len();
        order.sort_unstable();
        let o = PathOrder {
            complete,
            empty_from,
            ranks: order.iter().map(|x| x.0).collect(),
            segs: order.into_iter().map(|x| x.1).collect(),
        };
        Ok(self.path_order.get_or_init(|| o))
    }

    /// Runs from the cache or computed with `make` and remembered.
    pub fn cached_runs(
        &self,
        key: &str,
        make: impl FnOnce() -> rusqlite::Result<Option<Runs>>,
    ) -> rusqlite::Result<Option<Arc<Runs>>> {
        if let Ok(cache) = self.runs_cache.lock()
            && let Some((_, r)) = cache.iter().find(|(k, _)| k == key)
        {
            return Ok(Some(r.clone()));
        }
        let Some(r) = make()? else {
            return Ok(None);
        };
        let r = Arc::new(r);
        if let Ok(mut cache) = self.runs_cache.lock() {
            if cache.len() >= 16 {
                cache.remove(0);
            }
            cache.push((key.to_string(), r.clone()));
        }
        Ok(Some(r))
    }
}

/// Jobs in path order: `segs[i]` is an index into [`Derived::segments`], `ranks[i]` its
/// path rank (ascending); ranks from `empty_from` on are empty paths. `complete`: every job has
/// a source file.
/// Rank per source file id for [`Derived::path_order`]. Dense ids: a vector (12 M entries at
/// 4 bytes each instead of a hash map); ids far beyond the number of rows (damaged file): a map,
/// so a single huge id never sizes an allocation.
enum Ranks {
    Dense(Vec<u32>),
    Sparse(HashMap<i64, u32>),
}

impl Ranks {
    fn new(max_id: i64, count: i64) -> Self {
        let max_id = max_id.max(0);
        if max_id <= count.max(0).saturating_mul(2).max(1 << 20) {
            Ranks::Dense(vec![u32::MAX; usize::try_from(max_id).unwrap_or(0) + 1])
        } else {
            Ranks::Sparse(HashMap::new())
        }
    }

    fn set(&mut self, id: i64, r: u32) {
        match self {
            Ranks::Dense(v) => {
                if let Some(slot) = usize::try_from(id).ok().and_then(|i| v.get_mut(i)) {
                    *slot = r;
                }
            }
            Ranks::Sparse(m) => {
                m.insert(id, r);
            }
        }
    }

    fn get(&self, id: i64) -> Option<u32> {
        match self {
            Ranks::Dense(v) => usize::try_from(id).ok().and_then(|i| v.get(i)).copied(),
            Ranks::Sparse(m) => m.get(&id).copied(),
        }
    }
}

pub struct PathOrder {
    pub complete: bool,
    pub empty_from: u32,
    pub ranks: Vec<u32>,
    pub segs: Vec<u32>,
}

/// Runs of consecutive IDs in output order: (largest ID, count), descending.
pub type Runs = Vec<(i64, i64)>;

/// Chains groups (already sorted) into runs. Within each group "ID descending" applies; that works without
/// a query if every member has gapless IDs and the members do not overlap.
/// `None` if that does not hold (then SQLite sorts).
pub fn runs_of(groups: Vec<Vec<(i64, i64, i64)>>) -> Option<Runs> {
    let mut out = vec![];
    for mut g in groups {
        // (min_id, max_id, n)
        g.sort_by_key(|a| std::cmp::Reverse(a.1));
        let mut prev_min: Option<i64> = None;
        for (lo, hi, n) in g {
            if n != hi - lo + 1 || prev_min.is_some_and(|p| hi >= p) {
                return None;
            }
            prev_min = Some(lo);
            out.push((hi, n));
        }
    }
    Some(out)
}

/// At most this many duplicate IDs are held for [`Derived::dup_ids`] (8 bytes each).
pub const DUP_IDS_MAX: i64 = 2_000_000;

/// `runs` without the IDs in `ids` (ascending, no repeats): every run is split around the IDs
/// that fall into it. The order of the remaining IDs does not change.
pub fn subtract_ids(runs: &Runs, ids: &[i64]) -> Runs {
    let mut out = Vec::with_capacity(runs.len());
    for &(hi, n) in runs {
        let lo = hi - n + 1;
        // IDs inside [lo, hi], from top to bottom.
        let from = ids.partition_point(|&x| x < lo);
        let to = ids.partition_point(|&x| x <= hi);
        let mut top = hi;
        for &x in ids[from..to].iter().rev() {
            if x < top {
                out.push((top, top - x));
            }
            top = x - 1;
        }
        if top >= lo {
            out.push((top, top - lo + 1));
        }
    }
    out
}

/// The `take` IDs from `offset` out of runs.
pub fn ids_from_runs(runs: &Runs, offset: i64, take: i64) -> Vec<i64> {
    let mut ids = vec![];
    let mut skip = offset;
    for &(hi, n) in runs {
        if ids.len() as i64 >= take {
            break;
        }
        if skip >= n {
            skip -= n;
            continue;
        }
        let mut k = skip;
        skip = 0;
        while k < n && (ids.len() as i64) < take {
            ids.push(hi - k);
            k += 1;
        }
    }
    ids
}

/// Like [`ids_from_runs`], but without the IDs in `hidden` (ascending): records folded away by
/// "merge duplicates" or "each file once" are skipped without materializing new runs. Costs one
/// binary search per run plus the hidden IDs inside the runs it passes.
pub fn ids_from_runs_without(runs: &Runs, hidden: &[i64], offset: i64, take: i64) -> Vec<i64> {
    let mut ids = vec![];
    let mut skip = offset;
    for &(hi, n) in runs {
        if ids.len() as i64 >= take {
            break;
        }
        let lo = hi - n + 1;
        let a = hidden.partition_point(|&x| x < lo);
        let b = hidden.partition_point(|&x| x <= hi);
        let visible = n - (b - a) as i64;
        if skip >= visible {
            skip -= visible;
            continue;
        }
        // Gaps between the hidden IDs, from the top of the run down.
        let mut top = hi;
        let mut gaps: Vec<(i64, i64)> = Vec::with_capacity(b - a + 1);
        for &x in hidden[a..b].iter().rev() {
            if x < top {
                gaps.push((x + 1, top));
            }
            top = x - 1;
        }
        if top >= lo {
            gaps.push((lo, top));
        }
        for (g_lo, g_hi) in gaps {
            let len = g_hi - g_lo + 1;
            if skip >= len {
                skip -= len;
                continue;
            }
            let mut id = g_hi - skip;
            skip = 0;
            while id >= g_lo && (ids.len() as i64) < take {
                ids.push(id);
                id -= 1;
            }
            if ids.len() as i64 >= take {
                break;
            }
        }
    }
    ids
}

/// Sort key like `COLLATE NOCASE` (only ASCII is folded).
pub fn nocase(s: &str) -> Vec<u8> {
    s.bytes().map(|b| b.to_ascii_lowercase()).collect()
}

// ------------------------------------------------------------------ Time series

pub const HOUR: i64 = 3_600_000;
pub const DAY: i64 = 86_400_000;

fn floor_to(v: i64, step: i64) -> i64 {
    v.div_euclid(step) * step
}

fn ceil_to(v: i64, step: i64) -> i64 {
    -floor_to(-v, step)
}

/// Boundaries of `buckets` buckets from `min` over `span` milliseconds, exactly as
/// `((t - min) * buckets) / span` forms them: bucket k = [bounds[k], bounds[k + 1]).
pub fn bounds(min: i64, span: i64, buckets: i64) -> Vec<i64> {
    (0..=buckets)
        .map(|k| {
            let num = k.saturating_mul(span);
            min.saturating_add(num.div_euclid(buckets) + i64::from(num.rem_euclid(buckets) != 0))
        })
        .collect()
}

/// A piece of a bucket: counted live (`level` 0) or from `time_counts` (hours, days).
#[derive(Debug, PartialEq)]
pub struct Piece {
    pub level: i64,
    pub from: i64,
    pub to: i64,
}

/// Splits [lo, hi) into whole days, whole hours and remainders (live).
pub fn pieces(lo: i64, hi: i64) -> Vec<Piece> {
    let mut out = vec![];
    if hi <= lo {
        return out;
    }
    let (h0, h1) = (ceil_to(lo, HOUR), floor_to(hi, HOUR));
    if h0 >= h1 {
        out.push(Piece {
            level: 0,
            from: lo,
            to: hi,
        });
        return out;
    }
    if lo < h0 {
        out.push(Piece {
            level: 0,
            from: lo,
            to: h0,
        });
    }
    let (d0, d1) = (ceil_to(h0, DAY), floor_to(h1, DAY));
    if d0 < d1 {
        if h0 < d0 {
            out.push(Piece {
                level: HOUR,
                from: h0,
                to: d0,
            });
        }
        out.push(Piece {
            level: DAY,
            from: d0,
            to: d1,
        });
        if d1 < h1 {
            out.push(Piece {
                level: HOUR,
                from: d1,
                to: h1,
            });
        }
    } else {
        out.push(Piece {
            level: HOUR,
            from: h0,
            to: h1,
        });
    }
    if h1 < hi {
        out.push(Piece {
            level: 0,
            from: h1,
            to: hi,
        });
    }
    out
}

/// Counts per bucket and series (`time_counts.kind`). `live(a, b)` counts [a, b) milliseconds directly
/// and returns (series, count); series outside `keep` do not count.
pub fn bucket_counts(
    c: &Connection,
    kind: i64,
    bounds: &[i64],
    keep: &dyn Fn(i64) -> bool,
    live: &mut dyn FnMut(i64, i64) -> rusqlite::Result<Vec<(i64, i64)>>,
) -> rusqlite::Result<Vec<BTreeMap<i64, i64>>> {
    let mut st = c.prepare_cached(
        "SELECT series, sum(n) FROM time_counts WHERE kind = ?1 AND level = ?2 AND slot >= ?3 AND slot < ?4 GROUP BY series",
    )?;
    bucket_counts_from(bounds, keep, live, &mut |level, from, to| {
        st.query_map(params![kind, level, from, to], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
        })?
        .collect()
    })
}

/// [`bucket_counts`] with the stored counts from `stored(level, first slot, end slot)` (series,
/// count), e.g. the time series of some exhibits of a case index.
pub fn bucket_counts_from(
    bounds: &[i64],
    keep: &dyn Fn(i64) -> bool,
    live: &mut dyn FnMut(i64, i64) -> rusqlite::Result<Vec<(i64, i64)>>,
    stored: &mut dyn FnMut(i64, i64, i64) -> rusqlite::Result<Vec<(i64, i64)>>,
) -> rusqlite::Result<Vec<BTreeMap<i64, i64>>> {
    let mut out = vec![];
    for w in bounds.windows(2) {
        let mut m: BTreeMap<i64, i64> = BTreeMap::new();
        for p in pieces(w[0], w[1]) {
            let rows = if p.level == 0 {
                live(p.from, p.to)?
            } else {
                stored(p.level, p.from / p.level, p.to / p.level)?
            };
            for (s, n) in rows {
                if keep(s) {
                    *m.entry(s).or_default() += n;
                }
            }
        }
        out.push(m);
    }
    Ok(out)
}

/// Smallest nanosecond value whose `ts / 1000000` (SQLite: integer, rounded towards zero)
/// is at least `ms`. This turns a range in milliseconds into an index range on `ts`.
pub fn ns_lower(ms: i64) -> i64 {
    if ms > 0 {
        ms.saturating_mul(1_000_000)
    } else {
        (ms - 1).saturating_mul(1_000_000).saturating_add(1)
    }
}

/// Single value or `None`.
pub fn opt_i64(
    c: &Connection,
    sql: &str,
    values: &[rusqlite::types::Value],
) -> rusqlite::Result<Option<i64>> {
    Ok(
        c.query_row(sql, rusqlite::params_from_iter(values.iter()), |r| {
            r.get::<_, Option<i64>>(0)
        })
        .optional()?
        .flatten(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subtract_ids_keeps_order_and_drops_ids() {
        // Runs 20..=11 and 5..=1 (descending), then 30..=26 after them (sorted by type/path).
        let runs: Runs = vec![(20, 10), (5, 5), (30, 5)];
        let ids = [1, 11, 15, 16, 20, 28, 40];
        let all = ids_from_runs(&runs, 0, 100);
        let want: Vec<i64> = all.iter().copied().filter(|x| !ids.contains(x)).collect();
        let got = subtract_ids(&runs, &ids);
        assert_eq!(ids_from_runs(&got, 0, 100), want);
        // Paging over the result matches slicing the full order.
        for off in 0..want.len() as i64 {
            assert_eq!(
                ids_from_runs(&got, off, 3),
                want.iter()
                    .skip(off as usize)
                    .take(3)
                    .copied()
                    .collect::<Vec<_>>()
            );
        }
        assert_eq!(subtract_ids(&runs, &[]), runs);
        assert!(subtract_ids(&vec![(3, 3)], &[1, 2, 3]).is_empty());
    }

    #[test]
    fn bounds_match_integer_division() {
        for (min, span, b) in [
            (0i64, 100i64, 7i64),
            (-50, 13, 4),
            (1_000, 1, 3),
            (5, 86_400_001, 36),
        ] {
            let bs = bounds(min, span, b);
            for t in min..min + span.min(500) {
                let k = ((t - min) * b) / span;
                assert!(
                    bs[k as usize] <= t && t < bs[k as usize + 1],
                    "{min} {span} {b} {t}"
                );
            }
        }
    }

    #[test]
    fn pieces_cover_exactly() {
        for (lo, hi) in [
            (5, 10),
            (HOUR - 3, 3 * HOUR + 7),
            (-DAY - 5, 2 * DAY + HOUR + 1),
            (0, DAY),
            (17, 5 * DAY),
        ] {
            let ps = pieces(lo, hi);
            let mut at = lo;
            for p in &ps {
                assert_eq!(p.from, at);
                if p.level > 0 {
                    assert_eq!(p.from.rem_euclid(p.level), 0);
                    assert_eq!(p.to.rem_euclid(p.level), 0);
                }
                at = p.to;
            }
            assert_eq!(at, hi);
        }
    }

    #[test]
    fn ns_lower_matches_truncation() {
        for ms in [-3i64, -1, 0, 1, 2] {
            let ns = ns_lower(ms);
            assert!(ns / 1_000_000 >= ms);
            assert!((ns - 1) / 1_000_000 < ms);
        }
    }

    #[test]
    fn ranks_sparse_for_huge_ids() {
        let mut r = Ranks::new(i64::MAX, 3);
        assert!(matches!(r, Ranks::Sparse(_)));
        r.set(i64::MAX, 2);
        r.set(-1, 1);
        assert_eq!(r.get(i64::MAX), Some(2));
        assert_eq!(r.get(5), None);
        let mut d = Ranks::new(10, 10);
        assert!(matches!(d, Ranks::Dense(_)));
        d.set(10, 4);
        d.set(11, 4);
        d.set(-1, 4);
        assert_eq!(d.get(10), Some(4));
        assert_eq!(d.get(3), Some(u32::MAX));
        assert_eq!(d.get(11), None);
    }

    #[test]
    fn runs() {
        let r = runs_of(vec![vec![(1, 3, 3), (10, 12, 3)], vec![(4, 5, 2)]]).expect("runs");
        assert_eq!(r, vec![(12, 3), (3, 3), (5, 2)]);
        assert_eq!(ids_from_runs(&r, 2, 4), vec![10, 3, 2, 1]);
        assert!(runs_of(vec![vec![(1, 3, 2)]]).is_none(), "gap");
        assert!(
            runs_of(vec![vec![(1, 5, 5), (3, 7, 5)]]).is_none(),
            "overlap"
        );
    }

    /// Paging over runs minus hidden IDs gives the same pages as filtering the full order.
    #[test]
    fn runs_without_hidden() {
        let r: Runs = vec![(12, 3), (3, 3), (5, 2), (40, 15)];
        let full = ids_from_runs(&r, 0, i64::MAX);
        for hidden in [
            vec![],
            vec![2],
            vec![1, 3, 10, 11, 12],
            vec![4, 5],
            vec![26, 30, 31, 40, 99],
        ] {
            let want: Vec<i64> = full
                .iter()
                .copied()
                .filter(|x| !hidden.contains(x))
                .collect();
            for offset in 0..=want.len() as i64 + 1 {
                for take in [1, 2, 3, 7, 100] {
                    let expect: Vec<i64> = want
                        .iter()
                        .copied()
                        .skip(offset as usize)
                        .take(take as usize)
                        .collect();
                    assert_eq!(
                        ids_from_runs_without(&r, &hidden, offset, take),
                        expect,
                        "hidden {hidden:?} offset {offset} take {take}"
                    );
                }
            }
        }
    }
}
