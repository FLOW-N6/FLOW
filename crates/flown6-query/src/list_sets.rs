//! List filter for large lists (geo-rel G10): the records of the lists in a filter, resolved once
//! to a set of record IDs and kept in memory, instead of the semi-join
//! `a.record_key IN (SELECT … notes.list_hits …)` that probes the record key index once per hit
//! and sorts afterwards (seconds at 370 000 hits, up to 40 s at 2.35 million).
//!
//! - A selection is the list IDs of the filter (`lists` with `listMode`) or a list policy
//!   (`alerts=only` → `alert`, `known` → `known`).
//! - Its **revision** is read on every query from the small table `notes.lists` (status, match
//!   time, hits and policy of the lists concerned): a new match, a deleted list (also one whose
//!   ID is taken again) or a changed policy gives a new revision and the set is built again.
//! - Only selections with at least [`FAST_MIN_HITS`] hits take this path; smaller lists keep the
//!   SQL, which is fast for them. Without a bound resolver (other users of this crate) or on an
//!   error the SQL is used as well. The HTML export (sql.js) keeps the SQL.
//! - The set is handed to SQLite as a JSON ID list (it drives the query) when it is a small share
//!   of the case, otherwise through the folder filter's function `flown6_folder` over ID ranges.

use crate::folders::{IdRanges, RangeKey, merge};
use crate::query::{HIT_LIST, Sql};
use rusqlite::types::Value;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, OnceLock};

/// From this many hits a selection is resolved to an ID set.
pub const FAST_MIN_HITS: i64 = 100_000;
/// Threshold in force: [`FAST_MIN_HITS`] unless set by [`set_fast_min_hits`].
static MIN_HITS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(FAST_MIN_HITS);

/// Changes the threshold of the fast path for the whole process (tests and measurements: 0 takes
/// it for every list, `i64::MAX` never).
pub fn set_fast_min_hits(n: i64) {
    MIN_HITS.store(n, std::sync::atomic::Ordering::Relaxed);
}

/// Selections kept.
const KEEP: usize = 8;
/// Up to this many records as a JSON ID list.
const MAX_IDS: usize = 500_000;

/// Which list hits a filter refers to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ListSel {
    /// Hits of these lists (ascending, unique).
    Lists(Vec<i64>),
    /// Hits of all lists with this policy (`alert`, `known`).
    Policy(&'static str),
}

/// Reads what the cache needs from the case (bound by the viewer).
pub trait ListResolver: Send + Sync {
    /// Revision of the selection and its number of hits (from `notes.lists`).
    fn revision(&self, sel: &ListSel) -> Result<(String, i64), String>;
    /// Record IDs of the hits, any order.
    fn ids(&self, sel: &ListSel) -> Result<Vec<i64>, String>;
    /// Records of the case (for the choice between ID list and ranges).
    fn total(&self) -> i64;
}

/// Record IDs of one selection at one revision.
pub struct ListSet {
    ranges: IdRanges,
    key: RangeKey,
    records: usize,
    ids: OnceLock<Arc<String>>,
}

impl ListSet {
    fn new(mut ids: Vec<i64>) -> ListSet {
        ids.sort_unstable();
        ids.dedup();
        let records = ids.len();
        let ranges = Arc::new(merge(ids.into_iter().map(|i| (i, i))));
        ListSet {
            key: RangeKey::new(ranges.clone()),
            ranges,
            records,
            ids: OnceLock::new(),
        }
    }

    /// Number of records in the set.
    pub fn records(&self) -> usize {
        self.records
    }

    fn id_list(&self) -> Arc<String> {
        self.ids
            .get_or_init(|| {
                let mut s = String::with_capacity(self.records * 9 + 2);
                s.push('[');
                for &(lo, hi) in self.ranges.iter() {
                    for id in lo..=hi {
                        if s.len() > 1 {
                            s.push(',');
                        }
                        s.push_str(&id.to_string());
                    }
                }
                s.push(']');
                Arc::new(s)
            })
            .clone()
    }
}

type Kept = (ListSel, String, Arc<ListSet>);

/// The ID sets of the list filters of one open case.
#[derive(Default)]
pub struct ListSets {
    resolver: OnceLock<Box<dyn ListResolver>>,
    recent: Mutex<VecDeque<Kept>>,
}

impl ListSets {
    /// Ties the sets to the open case.
    pub fn bind(&self, r: Box<dyn ListResolver>) {
        let _ = self.resolver.set(r);
    }

    /// The set of `sel` at its current revision; `None` (use the SQL) for few hits, without a
    /// resolver or on an error.
    pub fn get(&self, sel: &ListSel) -> Option<Arc<ListSet>> {
        let r = self.resolver.get()?;
        let (rev, hits) = r.revision(sel).ok()?;
        if hits < MIN_HITS.load(std::sync::atomic::Ordering::Relaxed) {
            return None;
        }
        {
            let g = self.recent.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((_, _, s)) = g.iter().find(|(k, v, _)| k == sel && *v == rev) {
                return Some(s.clone());
            }
        }
        let set = Arc::new(ListSet::new(r.ids(sel).ok()?));
        let mut g = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        // An older revision of the same selection is of no use any more.
        g.retain(|(k, _, _)| k != sel);
        if g.len() >= KEEP {
            g.pop_front();
        }
        g.push_back((sel.clone(), rev, set.clone()));
        Some(set)
    }

    /// Pushes the clause for `sel` (records in it, or with `negate` not in it) when the fast path
    /// applies; `false`: the caller pushes the SQL.
    pub fn push(&self, w: &mut Sql, sel: &ListSel, negate: bool) -> bool {
        let Some(set) = self.get(sel) else {
            return false;
        };
        let total = self.resolver.get().map_or(0, |r| r.total());
        // A small share of the case: the IDs drive the query; otherwise a check per record.
        let small = set.records <= MAX_IDS && (set.records as i64).saturating_mul(20) <= total;
        if !negate && small {
            w.push(HIT_LIST, vec![Value::Text(set.id_list().to_string())]);
        } else {
            let not = if negate { "NOT " } else { "" };
            w.push(
                format!("{not}flown6_folder(?, a.id)"),
                vec![Value::Integer(set.key.key())],
            );
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Fake {
        rev: Mutex<String>,
        hits: i64,
        built: AtomicUsize,
    }

    impl ListResolver for Arc<Fake> {
        fn revision(&self, _: &ListSel) -> Result<(String, i64), String> {
            Ok((self.rev.lock().expect("rev").clone(), self.hits))
        }
        fn ids(&self, _: &ListSel) -> Result<Vec<i64>, String> {
            self.built.fetch_add(1, Ordering::SeqCst);
            Ok(vec![5, 3, 4, 9, 3])
        }
        fn total(&self) -> i64 {
            1_000_000
        }
    }

    #[test]
    fn sets_are_kept_per_revision_and_only_for_large_lists() {
        let f = Arc::new(Fake {
            rev: Mutex::new("a".into()),
            hits: FAST_MIN_HITS,
            built: AtomicUsize::new(0),
        });
        let sets = ListSets::default();
        let sel = ListSel::Lists(vec![1]);
        assert!(sets.get(&sel).is_none(), "no resolver: SQL");
        sets.bind(Box::new(f.clone()));
        let s = sets.get(&sel).expect("set");
        assert_eq!(s.records(), 4);
        assert_eq!(s.ranges.as_slice(), &[(3, 5), (9, 9)]);
        assert_eq!(s.id_list().as_str(), "[3,4,5,9]");
        sets.get(&sel).expect("kept");
        assert_eq!(f.built.load(Ordering::SeqCst), 1);
        // A new match (revision): built again.
        *f.rev.lock().expect("rev") = "b".into();
        sets.get(&sel).expect("rebuilt");
        assert_eq!(f.built.load(Ordering::SeqCst), 2);
        let mut w = Sql::default();
        assert!(sets.push(&mut w, &sel, false));
        assert_eq!(w.sql(), HIT_LIST);
        let mut w = Sql::default();
        assert!(sets.push(&mut w, &sel, true));
        assert!(
            w.sql().starts_with("NOT flown6_folder(?, a.id)"),
            "{}",
            w.sql()
        );
        // Few hits: the SQL.
        let small = Arc::new(Fake {
            rev: Mutex::new("a".into()),
            hits: FAST_MIN_HITS - 1,
            built: AtomicUsize::new(0),
        });
        let sets = ListSets::default();
        sets.bind(Box::new(small));
        assert!(!sets.push(&mut Sql::default(), &sel, false));
    }
}
