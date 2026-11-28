//! "Carving" filter (ADR 0028) without a full scan: where in the case file the carved files are.
//!
//! An artifact is carved if its `source_ref` starts with `recovered:file-carved:` or
//! `recovered:file-carved-fragment:` ([`crate::query::CARVED`]). There is no index on
//! `source_ref`; the expression alone reads all rows for every query (seconds with millions of
//! artifacts, `docs/performance.md`). Two properties of the case file make an index
//! unnecessary:
//!
//! - Carved files live under `[deleted]/carved/` or `[deleted]/carved-fragment/`
//!   (`[deleted]/<state>/…`, the same state as in the `source_ref`), and the engine writes the
//!   artifacts per description in path order. Their IDs therefore form few contiguous
//!   ranges; the `segments` table (job = description × source file, schema 5) names them.
//! - Carved files usually have no times, hence no timeline events.
//!
//! [`CarvedIndex`] is computed once on first filtering (jobs of the source files under
//! these folders, then one pass over only these ranges for the counters) and holds until the
//! case is closed; the case file does not change. The filter thus becomes a
//! condition on `a.id` (primary key), and the counters of the tree and the lists come from
//! memory. If the assumptions do not hold for a case file (IDs not contiguous, foreign rows
//! in between), the ranges remain a superset and the expression on `source_ref` is checked
//! additionally: the result is the same as without this structure.
//!
//! The one assumption that cannot be secured this way is the mapping of path and
//! `source_ref`: a carved artifact from a source file outside these folders would lie in
//! no range. Therefore [`CarvedIndex::verify`] checks all remaining rows once in the background
//! (piecewise, cancellable); if a carved artifact is found there, the structure is discarded
//! and the filter again computes only via `source_ref`.
//!
//! Without derived structures (schema ≤ 4, `--live`) and in the HTML export only the expression applies.

use crate::derived::Derived;
use crate::query::{CARVED, CARVED_FRAGMENT};
use rusqlite::Connection;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};

/// Path parts of carved files (`flown6_image::carve`: `[deleted]/<state>/…`, ADR 0028).
const CARVED_DIRS: [&str; 2] = ["[deleted]/carved/", "[deleted]/carved-fragment/"];
/// This many IDs [`CarvedIndex::verify`] checks per query.
const VERIFY_STEP: i64 = 250_000;

const NEW: u8 = 0;
const VERIFYING: u8 = 1;
const VERIFIED: u8 = 2;
const REJECTED: u8 = 3;
/// At most this many ID ranges in one query; more are merged across the smallest gaps
/// (then a superset).
const MAX_RANGES: usize = 24;
/// More fragments when reading the jobs: give up (the filter then computes without ranges).
const MAX_PIECES: usize = 200_000;
/// At most this many ID ranges of fragments in memory (16 bytes per range).
const MAX_FRAGMENT_RANGES: usize = 1_000_000;

/// Selection of the filter (`carved=only|exclude|nofragments`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Only,
    Exclude,
    NoFragments,
}

impl Mode {
    pub fn parse(v: Option<&str>) -> Option<Mode> {
        match v.map(str::trim) {
            Some("only") => Some(Mode::Only),
            Some("exclude") => Some(Mode::Exclude),
            Some("nofragments") => Some(Mode::NoFragments),
            _ => None,
        }
    }
}

/// Carved artifacts of a description.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    /// Carved files, complete ones and fragments.
    pub n: i64,
    /// Of these, fragments.
    pub fragments: i64,
    /// Carved ones with `ts`.
    pub timed: i64,
    /// Fragments with `ts`.
    pub fragments_timed: i64,
}

impl Counts {
    fn add(&mut self, o: &Counts) {
        self.n += o.n;
        self.fragments += o.fragments;
        self.timed += o.timed;
        self.fragments_timed += o.fragments_timed;
    }

    /// How many of `all` artifacts (of which `timed` with time asked?) the filter leaves.
    pub fn apply(&self, mode: Mode, all: i64, timed: bool) -> i64 {
        let (n, f) = if timed {
            (self.timed, self.fragments_timed)
        } else {
            (self.n, self.fragments)
        };
        match mode {
            Mode::Only => n,
            Mode::Exclude => all - n,
            Mode::NoFragments => all - f,
        }
    }
}

#[derive(Debug, Default)]
pub struct CarvedIndex {
    /// State of the cross-check ([`CarvedIndex::verify`]).
    state: AtomicU8,
    /// ID ranges (both bounds inclusive), ascending, without overlap. Every carved
    /// artifact lies in one of them.
    ranges: Vec<(i64, i64)>,
    /// The ranges contain only carved artifacts: the condition on `a.id` suffices.
    exact: bool,
    by_desc: HashMap<String, Counts>,
    total: Counts,
    /// There are timeline events for artifacts in the ranges.
    has_events: bool,
    /// ID ranges per description, if they are gapless and filled only with carved artifacts of this
    /// description; otherwise empty. Then a page of "Carved only" can be counted off the ranges
    /// without a query ([`CarvedIndex::runs`]).
    dense: DescRanges,
    /// ID ranges of exactly the fragments, ascending; `None` if there are too many.
    fragment_ranges: Option<Vec<(i64, i64)>>,
}

impl CarvedIndex {
    /// Reads the location of the carved artifacts from `segments` and counts them. `None` if the
    /// ranges cannot be determined sensibly (the filter then checks only `source_ref`).
    pub fn load(c: &Connection, d: &Derived) -> rusqlite::Result<Option<CarvedIndex>> {
        // Carved artifacts are deleted (Q3): without deleted ones there are none. Otherwise read only
        // the jobs of the descriptions with deleted artifacts (primary key).
        let stored = d.stats.iter().all(|s| s.deleted.is_some());
        let descs: Vec<&str> = d
            .stats
            .iter()
            .filter(|s| s.n > 0 && s.deleted.is_none_or(|n| n > 0))
            .map(|s| s.description_id.as_str())
            .collect();
        if stored && descs.is_empty() {
            // According to the case file's counters nothing is deleted: nothing to cross-check.
            return Ok(Some(CarvedIndex {
                state: AtomicU8::new(VERIFIED),
                exact: true,
                ..Default::default()
            }));
        }
        let Some(pieces) = carved_pieces(c, &descs)? else {
            return Ok(None);
        };
        let per_desc: DescRanges = pieces.into_iter().map(|(d, p)| (d, merge(p))).collect();
        let all = merge(per_desc.values().flatten().copied().collect());
        let unlimited = all.len() <= MAX_RANGES;
        let mut ix = CarvedIndex {
            ranges: limit_ranges(all, MAX_RANGES),
            exact: false,
            ..Default::default()
        };
        if ix.ranges.is_empty() {
            ix.exact = true;
            return Ok(Some(ix));
        }
        let in_ranges = ix.ranges_sql("a.id");
        // One pass over the ranges: counters per description and the IDs of the fragments.
        let mut st = c.prepare(&format!(
            "SELECT a.id, a.description_id, {CARVED_FRAGMENT}, a.ts IS NOT NULL \
             FROM artifacts a WHERE {in_ranges} AND {CARVED}"
        ))?;
        let mut rows = st.query([])?;
        let mut fragments: Option<Vec<(i64, i64)>> = Some(vec![]);
        while let Some(r) = rows.next()? {
            let id: i64 = r.get(0)?;
            let desc = r.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?;
            let (fragment, timed): (bool, bool) = (r.get(2)?, r.get(3)?);
            let one = Counts {
                n: 1,
                fragments: i64::from(fragment),
                timed: i64::from(timed),
                fragments_timed: i64::from(fragment && timed),
            };
            ix.total.add(&one);
            match ix.by_desc.get_mut(desc) {
                Some(c) => c.add(&one),
                None => {
                    ix.by_desc.insert(desc.to_string(), one);
                }
            }
            if fragment && let Some(f) = &mut fragments {
                let full = f.len() >= MAX_FRAGMENT_RANGES;
                match f.last_mut() {
                    Some(last) if id == last.1 + 1 => last.1 = id,
                    _ if full => fragments = None,
                    _ => f.push((id, id)),
                }
            }
        }
        ix.fragment_ranges = fragments.map(merge);
        let in_all: i64 = c.query_row(
            &format!("SELECT count(*) FROM artifacts a WHERE {in_ranges}"),
            [],
            |r| r.get(0),
        )?;
        ix.exact = in_all == ix.total.n;
        // Gapless: per description as many carved artifacts as its ranges have IDs.
        // With `exact` the ranges of a description then contain only its own artifacts.
        let size = |r: &[(i64, i64)]| r.iter().map(|(a, b)| b - a + 1).sum::<i64>();
        if ix.exact && unlimited && per_desc.iter().all(|(d, r)| size(r) == ix.counts_of(d).n) {
            ix.dense = per_desc;
            ix.dense.retain(|_, r| !r.is_empty());
        }
        if ix.total.n == 0 {
            // Paths under `[deleted]/carved/`, but no carved artifacts.
            ix.ranges.clear();
            ix.exact = true;
            return Ok(Some(ix));
        }
        // Events for artifacts in the ranges, per time field via `events_field`.
        'fields: for f in &d.fields {
            let (Some(lo), Some(hi)) = (f.min_id, f.max_id) else {
                continue;
            };
            for &(a, b) in &ix.ranges {
                if b < lo || a > hi {
                    continue;
                }
                let hit: bool = c.query_row(
                    "SELECT EXISTS (SELECT 1 FROM events e WHERE e.f = ?1 AND e.artifact_id BETWEEN ?2 AND ?3)",
                    rusqlite::params![f.id, a, b],
                    |r| r.get(0),
                )?;
                if hit {
                    ix.has_events = true;
                    break 'fields;
                }
            }
        }
        Ok(Some(ix))
    }

    /// Reserves the cross-check: `true` exactly once while it is pending.
    pub fn claim_verification(&self) -> bool {
        self.state
            .compare_exchange(NEW, VERIFYING, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    /// The cross-check found a carved artifact outside the ranges: do not use.
    pub fn is_rejected(&self) -> bool {
        self.state.load(Ordering::SeqCst) == REJECTED
    }

    /// The cross-check is complete (passed or discarded).
    pub fn is_settled(&self) -> bool {
        matches!(self.state.load(Ordering::SeqCst), VERIFIED | REJECTED)
    }

    /// Cross-check: does every carved artifact really lie in the ranges? Reads all rows
    /// outside, piecewise by ID; `stop` cancels (then the cross-check is pending again).
    /// Returns `false` if the structure was discarded.
    pub fn verify(&self, c: &Connection, stop: &dyn Fn() -> bool) -> rusqlite::Result<bool> {
        let run = || -> rusqlite::Result<Option<bool>> {
            let (lo, hi): (Option<i64>, Option<i64>) =
                c.query_row("SELECT min(id), max(id) FROM artifacts", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?;
            let (Some(lo), Some(hi)) = (lo, hi) else {
                return Ok(Some(true));
            };
            let outside = if self.ranges.is_empty() {
                String::new()
            } else {
                format!("NOT {} AND ", self.ranges_sql("a.id"))
            };
            let mut st = c.prepare(&format!(
                "SELECT EXISTS (SELECT 1 FROM artifacts a WHERE a.id BETWEEN ?1 AND ?2 AND {outside}{CARVED})"
            ))?;
            let mut from = lo;
            while from <= hi {
                if stop() {
                    return Ok(None);
                }
                let to = from.saturating_add(VERIFY_STEP - 1).min(hi);
                // Skip pieces entirely inside a range.
                let covered = self.ranges.iter().any(|&(a, b)| a <= from && to <= b);
                if !covered && st.query_row([from, to], |r| r.get::<_, bool>(0))? {
                    return Ok(Some(false));
                }
                if to == hi {
                    break;
                }
                from = to + 1;
            }
            Ok(Some(true))
        };
        let (state, ok) = match run() {
            Ok(Some(true)) => (VERIFIED, Ok(true)),
            Ok(Some(false)) => (REJECTED, Ok(false)),
            Ok(None) => (NEW, Ok(true)),
            Err(e) => (NEW, Err(e)),
        };
        self.state.store(state, Ordering::SeqCst);
        ok
    }

    /// The ID ranges contain only carved artifacts (the filter works without `source_ref`).
    pub fn is_exact(&self) -> bool {
        self.exact
    }

    /// Carved artifacts in scope (`None` = all descriptions).
    pub fn counts_in(&self, scope: Option<&[String]>) -> Counts {
        match scope {
            None => self.total,
            Some(ids) => {
                let mut c = Counts::default();
                for id in ids {
                    if let Some(x) = self.by_desc.get(id) {
                        c.add(x);
                    }
                }
                c
            }
        }
    }

    pub fn counts_of(&self, description: &str) -> Counts {
        self.by_desc.get(description).copied().unwrap_or_default()
    }

    fn ranges_sql(&self, col: &str) -> String {
        ranges_sql(&self.ranges, col)
    }

    /// WHERE clause of the filter on `artifacts a`; `None` = the filter changes nothing.
    /// `events`: the clause applies to artifacts with a timeline event (join with `events`).
    pub fn clause(&self, mode: Mode, events: bool) -> Option<String> {
        let none = match mode {
            Mode::Only | Mode::Exclude => self.total.n == 0,
            Mode::NoFragments => self.total.fragments == 0,
        } || (events && !self.has_events);
        if none {
            return (mode == Mode::Only).then(|| "0".to_string());
        }
        let ranges = self.ranges_sql("a.id");
        Some(match mode {
            Mode::Only if self.exact => ranges,
            Mode::Only => format!("({ranges} AND {CARVED})"),
            Mode::Exclude if self.exact => format!("NOT {ranges}"),
            Mode::Exclude => format!("NOT ({ranges} AND {CARVED})"),
            Mode::NoFragments => match &self.fragment_ranges {
                Some(f) if f.len() <= MAX_RANGES => format!("NOT {}", ranges_sql(f, "a.id")),
                _ => format!("NOT ({ranges} AND {CARVED_FRAGMENT})"),
            },
        })
    }

    /// Like [`CarvedIndex::clause`] for the full-text index (`rowid` instead of `a.id`), if the clause
    /// works without `source_ref`; this way "full text + carving" counts without looking into `artifacts`.
    pub fn rowid_clause(&self, mode: Mode) -> Option<String> {
        let c = self.clause(mode, false)?;
        (!c.contains("source_ref")).then(|| c.replace("a.id", "rowid"))
    }

    /// "Carved only" in scope as ID runs, ID descending: the order of the list if no
    /// carved artifact has a time (default "time descending" and sorting by time:
    /// empty times by ID descending). `None` if that does not hold for this case.
    pub fn runs(&self, scope: Option<&[String]>) -> Option<crate::derived::Runs> {
        if self.total.n == 0 {
            return Some(vec![]);
        }
        if self.dense.is_empty() || self.total.timed != 0 {
            return None;
        }
        let mut ranges: Vec<(i64, i64)> = self
            .dense
            .iter()
            .filter(|(d, _)| scope.is_none_or(|s| s.contains(d)))
            .flat_map(|(_, r)| r.iter().copied())
            .collect();
        ranges.sort_unstable_by_key(|r| std::cmp::Reverse(r.1));
        Some(ranges.into_iter().map(|(a, b)| (b, b - a + 1)).collect())
    }

    /// Removes the carved artifacts or the fragments from ID runs (sort by type or
    /// path with "Hide carved" or "Hide fragments"). `None` if the ranges
    /// are not known exactly.
    pub fn subtract(
        &self,
        mode: Mode,
        runs: &crate::derived::Runs,
    ) -> Option<crate::derived::Runs> {
        let ranges: &[(i64, i64)] = match mode {
            Mode::Only => return None,
            Mode::Exclude if self.exact => &self.ranges,
            Mode::Exclude => return None,
            Mode::NoFragments => self.fragment_ranges.as_deref()?,
        };
        let mut out = Vec::with_capacity(runs.len());
        for &(hi, n) in runs {
            // The run covers [lo, hi]; output is descending.
            let lo = hi - n + 1;
            let mut top = hi;
            // Ranges touching the run, from top to bottom.
            let end = ranges.partition_point(|r| r.0 <= hi);
            for &(a, b) in ranges[..end].iter().rev() {
                if b < lo {
                    break;
                }
                if b < top {
                    out.push((top, top - b));
                }
                top = a - 1;
                if top < lo {
                    break;
                }
            }
            if top >= lo {
                out.push((top, top - lo + 1));
            }
        }
        Some(out)
    }

    /// The filter changes nothing for queries that only concern artifacts with `ts` (histogram).
    pub fn neutral_for_timed(&self, mode: Mode) -> bool {
        match mode {
            Mode::Only => false,
            Mode::Exclude => self.total.timed == 0,
            Mode::NoFragments => self.total.fragments_timed == 0,
        }
    }
}

/// ID ranges (both bounds inclusive) per description.
type DescRanges = HashMap<String, Vec<(i64, i64)>>;

fn ranges_sql(ranges: &[(i64, i64)], col: &str) -> String {
    let parts: Vec<String> = ranges
        .iter()
        .map(|(a, b)| format!("{col} BETWEEN {a} AND {b}"))
        .collect();
    format!("({})", parts.join(" OR "))
}

/// ID ranges of the jobs whose source file lies under [`CARVED_DIRS`], per description and
/// roughly merged (adjacent in reading order). `None` with too many
/// fragments.
fn carved_pieces(c: &Connection, descs: &[&str]) -> rusqlite::Result<Option<DescRanges>> {
    let marks = vec!["?"; descs.len()].join(", ");
    let carved_path = CARVED_DIRS
        .iter()
        .map(|d| format!("instr(s.path, '{d}') > 0"))
        .collect::<Vec<_>>()
        .join(" OR ");
    let mut st = c.prepare(&format!(
        "SELECT g.description_id, g.min_id, g.max_id FROM segments g \
         WHERE g.description_id IN ({marks}) \
         AND g.source_file_id IN (SELECT s.id FROM source_files s WHERE {carved_path})"
    ))?;
    let mut rows = st.query(rusqlite::params_from_iter(descs.iter()))?;
    let mut out = DescRanges::new();
    let mut pieces = 0usize;
    while let Some(r) = rows.next()? {
        let desc = r.get_ref(0)?.as_str().map_err(rusqlite::Error::from)?;
        let (lo, hi): (i64, i64) = (r.get(1)?, r.get(2)?);
        if hi < lo {
            continue;
        }
        let list = match out.get_mut(desc) {
            Some(l) => l,
            None => out.entry(desc.to_string()).or_default(),
        };
        match list.last_mut() {
            Some(last) if lo >= last.0 && lo <= last.1.saturating_add(1) => {
                last.1 = last.1.max(hi);
            }
            _ => {
                pieces += 1;
                if pieces > MAX_PIECES {
                    return Ok(None);
                }
                list.push((lo, hi));
            }
        }
    }
    Ok(Some(out))
}

/// Sorts and merges overlapping or adjacent ranges.
fn merge(mut pieces: Vec<(i64, i64)>) -> Vec<(i64, i64)> {
    pieces.sort_unstable();
    let mut out: Vec<(i64, i64)> = vec![];
    for (lo, hi) in pieces {
        match out.last_mut() {
            Some(last) if lo <= last.1.saturating_add(1) => last.1 = last.1.max(hi),
            _ => out.push((lo, hi)),
        }
    }
    out
}

/// At most `max` ranges: the smallest gaps are bridged (superset).
fn limit_ranges(ranges: Vec<(i64, i64)>, max: usize) -> Vec<(i64, i64)> {
    if ranges.len() <= max || max == 0 {
        return ranges;
    }
    let mut gaps: Vec<i64> = ranges.windows(2).map(|w| w[1].0 - w[0].1).collect();
    gaps.sort_unstable();
    // Close so many gaps that `max` ranges remain; with equally large gaps more.
    let limit = gaps[ranges.len() - max - 1];
    let mut out: Vec<(i64, i64)> = vec![];
    for (lo, hi) in ranges {
        match out.last_mut() {
            Some(last) if lo - last.1 <= limit => last.1 = hi,
            _ => out.push((lo, hi)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_and_limits_ranges() {
        assert_eq!(
            merge(vec![(10, 12), (1, 3), (4, 5), (20, 20), (11, 15)]),
            vec![(1, 5), (10, 15), (20, 20)]
        );
        let r = vec![(1, 2), (5, 6), (100, 110), (112, 120), (500, 501)];
        assert_eq!(limit_ranges(r.clone(), 5), r);
        assert_eq!(
            limit_ranges(r.clone(), 3),
            vec![(1, 6), (100, 120), (500, 501)]
        );
        assert_eq!(limit_ranges(r, 1), vec![(1, 501)]);
    }

    fn index(exact: bool, has_events: bool) -> CarvedIndex {
        let c = Counts {
            n: 5,
            fragments: 2,
            timed: 0,
            fragments_timed: 0,
        };
        CarvedIndex {
            state: AtomicU8::new(VERIFIED),
            ranges: vec![(7, 9), (20, 21)],
            exact,
            by_desc: HashMap::from([("a/b/c".to_string(), c)]),
            total: c,
            has_events,
            dense: if exact {
                HashMap::from([("a/b/c".to_string(), vec![(7, 9), (20, 21)])])
            } else {
                HashMap::new()
            },
            fragment_ranges: Some(vec![(8, 8), (21, 21)]),
        }
    }

    #[test]
    fn runs_and_subtraction() {
        let ix = index(true, false);
        assert_eq!(ix.runs(None), Some(vec![(21, 2), (9, 3)]));
        let other = ["x/y/z".to_string()];
        assert_eq!(ix.runs(Some(&other)), Some(vec![]));
        assert_eq!(index(false, false).runs(None), None);
        // Runs [18..25], [1..10], [30..30], [7..8] without the ranges 7–9 and 20–21.
        let runs = vec![(25, 8), (10, 10), (30, 1), (8, 2), (21, 2)];
        assert_eq!(
            ix.subtract(Mode::Exclude, &runs),
            Some(vec![(25, 4), (19, 2), (10, 1), (6, 6), (30, 1)])
        );
        assert_eq!(index(false, false).subtract(Mode::Exclude, &runs), None);
        assert_eq!(ix.subtract(Mode::Only, &runs), None);
        // Cross-check over the individual IDs, also for the fragments (8 and 21).
        let all = crate::derived::ids_from_runs(&runs, 0, 100);
        for (mode, gone) in [
            (Mode::Exclude, vec![7, 8, 9, 20, 21]),
            (Mode::NoFragments, vec![8, 21]),
        ] {
            let left = ix.subtract(mode, &runs).unwrap_or_default();
            let want: Vec<i64> = all.iter().copied().filter(|i| !gone.contains(i)).collect();
            assert_eq!(
                crate::derived::ids_from_runs(&left, 0, 100),
                want,
                "{mode:?}"
            );
        }
    }

    #[test]
    fn clauses() {
        let ix = index(true, false);
        let ranges = "(a.id BETWEEN 7 AND 9 OR a.id BETWEEN 20 AND 21)";
        assert_eq!(ix.clause(Mode::Only, false).as_deref(), Some(ranges));
        assert_eq!(
            ix.clause(Mode::Exclude, false),
            Some(format!("NOT {ranges}"))
        );
        assert_eq!(
            ix.clause(Mode::NoFragments, false).as_deref(),
            Some("NOT (a.id BETWEEN 8 AND 8 OR a.id BETWEEN 21 AND 21)")
        );
        assert_eq!(
            ix.rowid_clause(Mode::Exclude).as_deref(),
            Some("NOT (rowid BETWEEN 7 AND 9 OR rowid BETWEEN 20 AND 21)")
        );
        let many = CarvedIndex {
            fragment_ranges: None,
            ..index(true, false)
        };
        assert_eq!(
            many.clause(Mode::NoFragments, false),
            Some(format!("NOT ({ranges} AND {CARVED_FRAGMENT})"))
        );
        assert_eq!(many.rowid_clause(Mode::NoFragments), None);
        // Without events for carved artifacts the filter changes nothing in the timeline.
        assert_eq!(ix.clause(Mode::Only, true).as_deref(), Some("0"));
        assert_eq!(ix.clause(Mode::Exclude, true), None);
        assert_eq!(ix.clause(Mode::NoFragments, true), None);
        assert!(index(true, true).clause(Mode::Exclude, true).is_some());
        // Superset: the expression on `source_ref` stays.
        let ix = index(false, false);
        assert_eq!(
            ix.clause(Mode::Only, false),
            Some(format!("({ranges} AND {CARVED})"))
        );
        assert_eq!(
            ix.clause(Mode::Exclude, false),
            Some(format!("NOT ({ranges} AND {CARVED})"))
        );
        // No carved artifact in the case.
        let none = CarvedIndex {
            exact: true,
            ..Default::default()
        };
        assert_eq!(none.clause(Mode::Only, false).as_deref(), Some("0"));
        assert_eq!(none.clause(Mode::Exclude, false), None);
        assert_eq!(none.clause(Mode::NoFragments, false), None);
    }

    #[test]
    fn counts() {
        let ix = index(true, false);
        let scope = ["a/b/c".to_string(), "x/y/z".to_string()];
        let c = ix.counts_in(Some(&scope));
        assert_eq!(c.apply(Mode::Only, 100, false), 5);
        assert_eq!(c.apply(Mode::Exclude, 100, false), 95);
        assert_eq!(c.apply(Mode::NoFragments, 100, false), 98);
        assert_eq!(c.apply(Mode::Exclude, 40, true), 40);
        assert_eq!(ix.counts_in(Some(&scope[1..])).n, 0);
        assert!(ix.neutral_for_timed(Mode::Exclude));
        assert!(!ix.neutral_for_timed(Mode::Only));
    }
}
