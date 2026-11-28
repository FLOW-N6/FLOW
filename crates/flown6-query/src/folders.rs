//! Folder filter (ADR 0069): the query side. Records read from files in or below folders of the
//! file system view, as record ID ranges, a JSON ID list or source file IDs; the viewer resolves
//! folders to a [`FolderSet`] from its file index ([`FolderSets::bind`]) and serves the folder
//! counts. Full description in `flown6-view/src/folders.rs`.

use crate::catalog::CaseCatalog;
use crate::query::{HIT_LIST, Params, Sql};
use rusqlite::Connection;
use rusqlite::functions::FunctionFlags;
use rusqlite::types::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, RwLock};

/// Folder selections kept.
const KEEP: usize = 16;
/// Up to this many ranges as `BETWEEN` terms.
const MAX_BETWEEN: usize = 64;
/// Up to this many records as an ID list (like the kept hits of the content filter).
const MAX_IDS: i64 = 500_000;

/// Records of a folder selection.
pub struct FolderSet {
    /// Key of the selection in [`SETS`] (SQL function `flown6_folder`).
    key: u64,
    /// Record ID ranges (inclusive), ascending, merged. `None`: not derivable (no `segments`
    /// or a job with gaps); then [`FolderSet::files`] applies.
    ranges: Option<Arc<Vec<(i64, i64)>>>,
    /// Source file IDs, ascending (only without ranges).
    files: Vec<i64>,
    /// Records in the selection and in the whole case (only with ranges).
    records: i64,
    total: i64,
    /// The selection covers every file of the case.
    all: bool,
    /// IDs as a JSON array, built on first use.
    ids: OnceLock<Option<Arc<String>>>,
}

impl Drop for FolderSet {
    fn drop(&mut self) {
        SETS.write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
    }
}

impl FolderSet {
    /// A selection resolved by the viewer: record ID ranges (inclusive, ascending, merged) or,
    /// without them, the source file IDs (ascending); `records`/`total` only with ranges.
    pub fn new(
        ranges: Option<Vec<(i64, i64)>>,
        files: Vec<i64>,
        records: i64,
        total: i64,
        all: bool,
    ) -> FolderSet {
        let key = NEXT.fetch_add(1, Ordering::Relaxed);
        let ranges = ranges.map(Arc::new);
        if let Some(r) = &ranges {
            SETS.write()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key, r.clone());
        }
        FolderSet {
            key,
            ranges,
            files,
            records,
            total,
            all,
            ids: OnceLock::new(),
        }
    }

    fn id_list(&self) -> Option<Arc<String>> {
        self.ids
            .get_or_init(|| {
                let r = self.ranges.as_ref()?;
                if self.records > MAX_IDS {
                    return None;
                }
                let mut s = String::with_capacity(self.records as usize * 9 + 2);
                s.push('[');
                for &(lo, hi) in r.iter() {
                    for id in lo..=hi {
                        if s.len() > 1 {
                            s.push(',');
                        }
                        s.push_str(&id.to_string());
                    }
                }
                s.push(']');
                Some(Arc::new(s))
            })
            .clone()
    }
}

/// Ranges of the selections in use, for the SQL function (all connections, all cases).
/// Sorted, inclusive ID ranges.
pub type IdRanges = Arc<Vec<(i64, i64)>>;

static SETS: LazyLock<RwLock<HashMap<u64, IdRanges>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));
static NEXT: AtomicU64 = AtomicU64::new(1);

/// ID ranges registered for the SQL function `flown6_folder` while this key lives (the ID sets
/// of large list filters use the same function, G10).
pub struct RangeKey(u64);

impl RangeKey {
    pub fn new(ranges: IdRanges) -> RangeKey {
        let key = NEXT.fetch_add(1, Ordering::Relaxed);
        SETS.write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, ranges);
        RangeKey(key)
    }

    /// First argument of `flown6_folder`.
    pub fn key(&self) -> i64 {
        self.0 as i64
    }
}

impl Drop for RangeKey {
    fn drop(&mut self) {
        SETS.write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

/// Registers the SQL functions of the folder filter on a connection.
pub fn register(conn: &Connection) -> rusqlite::Result<()> {
    conn.create_scalar_function(
        "flown6_folder",
        2,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| {
            // Looked up once per statement (constant argument), not per row.
            let ranges = ctx.get_or_create_aux(0, |v| -> Result<Arc<Vec<(i64, i64)>>, String> {
                let key = v.as_i64().map_err(|e| e.to_string())? as u64;
                SETS.read()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&key)
                    .cloned()
                    .ok_or_else(|| "folder filter: selection no longer available".to_string())
            })?;
            let id: Option<i64> = ctx.get(1)?;
            Ok(id.is_some_and(|id| contains(&ranges, id)))
        },
    )?;
    // Full-text hits checked against the values of the record (G4, `query::VALUES_CHECK`).
    conn.create_scalar_function(
        "flown6_values_match",
        2,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| {
            let data = ctx.get_raw(0);
            let q: String = ctx.get(1)?;
            Ok(match data {
                rusqlite::types::ValueRef::Text(t) => {
                    flown6_case::lists::values_match(&String::from_utf8_lossy(t), &q)
                }
                _ => true,
            })
        },
    )?;
    // Error of the folder filter as an error of the query (instead of a silently empty result).
    conn.create_scalar_function("flown6_fail", 1, FunctionFlags::SQLITE_UTF8, |ctx| {
        let msg: String = ctx.get(0)?;
        Err::<bool, _>(rusqlite::Error::UserFunctionError(msg.into()))
    })
}

/// Whether `id` lies in one of the ascending, inclusive `ranges`.
pub fn contains(ranges: &[(i64, i64)], id: i64) -> bool {
    let i = ranges.partition_point(|r| r.1 < id);
    ranges.get(i).is_some_and(|r| r.0 <= id)
}

/// A kept selection: key and the built set or its error.
type CachedSet = (String, Result<Arc<FolderSet>, String>);

/// Resolves folders of the file system view to a [`FolderSet`] (the viewer's file index):
/// `(folders, recursive)`.
pub type Resolver = dyn Fn(&[String], bool) -> Result<FolderSet, String> + Send + Sync;

/// Kept folder selections of a case.
#[derive(Default)]
pub struct FolderSets {
    resolver: OnceLock<Box<Resolver>>,
    recent: Mutex<VecDeque<CachedSet>>,
}

impl FolderSets {
    /// Ties the selections to the open case (after it exists).
    pub fn bind(&self, resolver: Box<Resolver>) {
        let _ = self.resolver.set(resolver);
    }

    fn get(&self, dirs: &[String], recursive: bool) -> Result<Arc<FolderSet>, String> {
        let key = format!(
            "{}\u{0}{}\u{0}{}",
            forced(),
            u8::from(recursive),
            dirs.join("\u{0}")
        );
        {
            let r = self.recent.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((_, v)) = r.iter().find(|(k, _)| *k == key) {
                return v.clone();
            }
        }
        let v = match self.resolver.get() {
            Some(f) => f(dirs, recursive).map(Arc::new),
            None => Err("folder filter: case not ready".to_string()),
        };
        // A cancelled request (time budget) is not remembered: the next one tries again.
        if v.is_ok() {
            let mut r = self.recent.lock().unwrap_or_else(|e| e.into_inner());
            if !r.iter().any(|(k, _)| *k == key) {
                if r.len() >= KEEP {
                    r.pop_front();
                }
                r.push_back((key, v.clone()));
            }
        }
        v
    }
}

/// `FLOWN6_FOLDER_SQL=ids|between|function|files`: one SQL variant for every selection (tests,
/// measurements); `files` compares source file IDs as for case files without `segments`.
pub fn forced() -> String {
    std::env::var("FLOWN6_FOLDER_SQL").unwrap_or_default()
}

/// Merges ascending inclusive ranges that overlap or touch.
pub fn merge(sorted: impl IntoIterator<Item = (i64, i64)>) -> Vec<(i64, i64)> {
    let mut out: Vec<(i64, i64)> = vec![];
    for (a, b) in sorted {
        match out.last_mut() {
            Some(l) if a <= l.1 + 1 => l.1 = l.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

/// Parameters of the folder filter: (folders, include, recursive); `None` without filter.
pub fn params(p: &Params) -> Option<(Vec<String>, bool, bool)> {
    let raw = p
        .get("folders")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())?;
    let mut dirs: Vec<String> = serde_json::from_str::<Vec<String>>(raw)
        .unwrap_or_else(|_| vec![raw.to_string()])
        .into_iter()
        .map(|d| d.trim_matches('/').to_string())
        .collect();
    dirs.sort();
    dirs.dedup();
    if dirs.is_empty() {
        return None;
    }
    let include = p.get("foldersMode").map(String::as_str) != Some("exclude");
    let recursive = p.get("foldersRecursive").map(String::as_str) != Some("0");
    Some((dirs, include, recursive))
}

/// Record ID ranges of the folder filter in `p`: (`include`, ranges). `None` without a folder
/// filter, for a selection of the whole case, or when the selection has no ranges. Used to
/// narrow split queries and counts to the IDs the filter can match.
pub fn id_ranges(p: &Params, cat: &CaseCatalog) -> Option<(bool, IdRanges)> {
    let (dirs, include, recursive) = params(p)?;
    let set = cat.folders.get(&dirs, recursive).ok()?;
    if set.all {
        return None;
    }
    Some((include, set.ranges.clone()?))
}

/// Whether the folder filter in `p` includes many records spread over several ranges that are
/// still a small share of the case (no ID list, no `+a.id`): such a list is read in parallel
/// sections over the folder's ranges instead of along the time index.
pub fn split_pays(p: &Params, cat: &CaseCatalog) -> bool {
    let Some((dirs, include, recursive)) = params(p) else {
        return false;
    };
    let Ok(set) = cat.folders.get(&dirs, recursive) else {
        return false;
    };
    include
        && !set.all
        && set.ranges.as_ref().is_some_and(|r| r.len() > 1)
        && set.records > MAX_IDS
        && set.records.saturating_mul(20) <= set.total
}

/// Whether the folder filter in `p` (if any) can be expressed on a record ID alone (selection
/// with ID ranges, or of the whole case), see [`push_clause`] with `file: None`.
pub fn by_id(p: &Params, cat: &CaseCatalog) -> bool {
    let Some((dirs, _, recursive)) = params(p) else {
        return true;
    };
    cat.folders
        .get(&dirs, recursive)
        .is_ok_and(|s| s.all || s.ranges.is_some())
}

/// `spans` (ascending, disjoint, inclusive) restricted to `ranges` (`include`) or to what lies
/// outside them.
pub fn restrict(spans: &[(i64, i64)], ranges: &[(i64, i64)], include: bool) -> Vec<(i64, i64)> {
    let mut out = vec![];
    for &(lo, hi) in spans {
        // First range that may overlap.
        let mut i = ranges.partition_point(|r| r.1 < lo);
        let mut cur = lo;
        while cur <= hi {
            match ranges.get(i) {
                Some(&(a, b)) if a <= hi => {
                    if include {
                        out.push((a.max(cur), b.min(hi)));
                    } else if a > cur {
                        out.push((cur, a - 1));
                    }
                    cur = b.saturating_add(1);
                    i += 1;
                }
                _ => {
                    if !include {
                        out.push((cur, hi));
                    }
                    break;
                }
            }
        }
    }
    out
}

/// Records of the jobs whose IDs lie in (`include`) or outside the ranges of the folder filter,
/// for descriptions accepted by `in_scope`. Jobs lie entirely inside or outside the ranges
/// (the ranges are built from whole jobs).
pub fn segment_count(
    segs: &[crate::derived::Segment],
    ranges: &[(i64, i64)],
    include: bool,
    in_scope: impl Fn(&str) -> bool,
) -> i64 {
    segs.iter()
        .filter(|s| s.n > 0 && in_scope(&s.description_id))
        .filter(|s| contains(ranges, s.min_id) == include)
        .map(|s| s.n)
        .sum()
}

/// Pushes the clause of the folder filter. `id`: expression of the record ID (`a.id`, for
/// conversations `t.first_id`); `file`: expression of the source file ID or `None` if the query
/// has none; `events`: event query (timeline).
pub fn push_clause(
    w: &mut Sql,
    p: &Params,
    cat: &CaseCatalog,
    id: &str,
    file: Option<&str>,
    events: bool,
) {
    let Some((dirs, include, recursive)) = params(p) else {
        return;
    };
    let set = match cat.folders.get(&dirs, recursive) {
        Ok(s) => s,
        Err(msg) => {
            w.push("flown6_fail(?)", vec![Value::Text(msg)]);
            return;
        }
    };
    if set.all {
        if !include {
            w.push("0", vec![]);
        }
        return;
    }
    let Some(ranges) = &set.ranges else {
        let list = Value::Text(serde_json::to_string(&set.files).unwrap_or_default());
        let Some(file) = file else {
            w.push(
                "flown6_fail(?)",
                vec![Value::Text(
                    "folder filter: not available for this query".into(),
                )],
            );
            return;
        };
        if include {
            w.push(
                format!("+{file} IN (SELECT value FROM json_each(?))"),
                vec![list],
            );
        } else {
            w.push(
                format!("({file} IS NULL OR +{file} NOT IN (SELECT value FROM json_each(?)))"),
                vec![list],
            );
        }
        return;
    };
    if ranges.is_empty() {
        if include {
            w.push("0", vec![]);
        }
        return;
    }
    let large = set.records.saturating_mul(20) > set.total;
    let between = |plus: bool| {
        let e = if plus {
            format!("+{id}")
        } else {
            id.to_string()
        };
        let terms: Vec<String> = ranges
            .iter()
            .map(|_| format!("{e} BETWEEN ? AND ?"))
            .collect();
        let values: Vec<Value> = ranges
            .iter()
            .flat_map(|&(a, b)| [Value::Integer(a), Value::Integer(b)])
            .collect();
        (format!("({})", terms.join(" OR ")), values)
    };
    let function = || {
        (
            format!("flown6_folder(?, {id})"),
            vec![Value::Integer(set.key as i64)],
        )
    };
    let forced = forced();
    if include {
        // The IDs as a list: the timeline with few records (from the records to their events, as
        // for the content hits), and lists with several ranges and no large share of the case.
        // With several `BETWEEN … OR …` SQLite reads the time index in list order and checks every
        // record (on a case with tens of millions of records: seconds for a few hits); the list drives the query instead.
        let as_ids = match forced.as_str() {
            "ids" => true,
            "function" | "between" => false,
            _ if events => set.records <= crate::content_hits::EVENTS_MAX as i64,
            _ => ranges.len() > 1 && !large,
        };
        if as_ids
            && id == "a.id"
            && let Some(ids) = set.id_list()
        {
            w.push(HIT_LIST, vec![Value::Text(ids.to_string())]);
            return;
        }
        let (c, v) = if ranges.len() <= MAX_BETWEEN && forced != "function" {
            between(large)
        } else {
            function()
        };
        w.push(c, v);
    } else {
        if forced == "ids"
            && let Some(ids) = set.id_list()
        {
            w.push(
                format!("{id} NOT IN (SELECT value FROM json_each(?))"),
                vec![Value::Text(ids.to_string())],
            );
            return;
        }
        let (c, v) = if ranges.len() <= MAX_BETWEEN && forced != "function" {
            between(true)
        } else {
            function()
        };
        w.push(format!("NOT {c}"), v);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn merges_touching_ranges() {
        assert_eq!(
            merge([(1, 3), (4, 5), (7, 9), (8, 12)]),
            vec![(1, 5), (7, 12)]
        );
    }

    #[test]
    fn contains_checks_inclusive_ranges() {
        let r = [(1, 3), (7, 9)];
        assert!(contains(&r, 1) && contains(&r, 3) && contains(&r, 8));
        assert!(!contains(&r, 0) && !contains(&r, 5) && !contains(&r, 10));
    }

    #[test]
    fn params_parse_json_and_defaults() {
        let mut p = Params::new();
        assert!(params(&p).is_none());
        p.insert("folders".into(), r#"["/a/b/", "a/b", "c"]"#.into());
        let (d, include, recursive) = params(&p).unwrap();
        assert_eq!(d, vec!["a/b".to_string(), "c".to_string()]);
        assert!(include && recursive);
        p.insert("foldersMode".into(), "exclude".into());
        p.insert("foldersRecursive".into(), "0".into());
        let (_, include, recursive) = params(&p).unwrap();
        assert!(!include && !recursive);
    }
}
