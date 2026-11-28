//! Deep pages of the list in its default order (newest first) without a pass over the rows
//! before the page: the day counters of the time series (`time_counts`, kind 0) tell which day
//! the page starts on, the records folded away by "merge duplicates" / "each file once" (a short
//! precomputed list) are taken off per day. Only the rows of that day before the page are then
//! skipped with `OFFSET`.
//!
//! Before, a page in the middle of a large list walked half the time index (with the default
//! folding checking every row against `duplicates` and `file_once`): 0.6 s for 3.3 million rows,
//! 2 s on a real case of 17 million. Seek anchors ([`crate::anchors`]) only help once their pass
//! in the background is done; this way needs no pass at all.

use super::*;
use std::collections::BTreeMap;

/// From this offset on a page is found via the day counters; before it `OFFSET` is cheap.
static DAY_SEEK_MIN_OFFSET: std::sync::atomic::AtomicI64 =
    std::sync::atomic::AtomicI64::new(crate::anchors::STEP);

/// Set the offset from which [`day_seek_ids`] is used (tests: 0 = every page).
pub fn set_day_seek_min_offset(n: i64) {
    DAY_SEEK_MIN_OFFSET.store(n, std::sync::atomic::Ordering::SeqCst);
}

/// Folded records of a list: their day (`None` without time) and description series.
struct Folded {
    /// (day slot or `i64::MIN` without time, series) per folded record.
    rows: Arc<Vec<i64>>,
}

impl Folded {
    /// Folded records per day slot (and without time: key `None`) within the series `keep`.
    fn per_day(&self, keep: &std::collections::HashSet<i64>) -> BTreeMap<Option<i64>, i64> {
        let mut out: BTreeMap<Option<i64>, i64> = BTreeMap::new();
        for pair in self.rows.as_chunks::<2>().0 {
            if keep.contains(&pair[1]) {
                let day = (pair[0] != i64::MIN).then_some(pair[0]);
                *out.entry(day).or_default() += 1;
            }
        }
        out
    }
}

/// Day slot of a time in ns, as the time series count it (`flown6_case::derived`): the time in
/// whole milliseconds (towards zero), then days (towards minus infinity).
pub(crate) fn day_of_ns(ts: i64) -> i64 {
    (ts / 1_000_000).div_euclid(crate::derived::DAY)
}

/// The folded records of `hidden_sql` (IDs) with their day and series, read once per revision.
fn folded(
    c: &Connection,
    st: &AppState,
    d: &crate::derived::Derived,
    hidden_sql: &str,
) -> ApiResult<Folded> {
    let sql = format!(
        "SELECT a.ts, a.description_id FROM artifacts a WHERE a.id IN ({})",
        hidden_sql.trim_end_matches(" ORDER BY 1")
    );
    let key = st.cache_key(&format!("day-seek {sql}"), &[]);
    if let Some(rows) = st.id_lists.get(&key) {
        return Ok(Folded { rows });
    }
    let mut stmt = c.prepare(&sql)?;
    let mut q = stmt.query([])?;
    let mut rows = vec![];
    while let Some(r) = q.next()? {
        let ts: Option<i64> = r.get(0)?;
        let desc = r.get_ref(1)?.as_str().unwrap_or_default();
        // A description without counters: no series (never in scope; then the counters do not
        // add up and the caller falls back).
        let series = d.stat(desc).map_or(i64::MIN, |s| s.id);
        rows.push(ts.map_or(i64::MIN, day_of_ns));
        rows.push(series);
    }
    Ok(Folded {
        rows: st.id_lists.put(key, rows),
    })
}

/// Records per day slot (descending) of the series `keep`, from `time_counts`; `None` if they
/// do not add up to the records with a time in the counters (then the caller counts as before).
fn day_counts(
    c: &Connection,
    d: &crate::derived::Derived,
    keep: &std::collections::HashSet<i64>,
) -> ApiResult<Option<Vec<(i64, i64)>>> {
    let mut per: BTreeMap<i64, i64> = BTreeMap::new();
    let mut stmt =
        c.prepare_cached("SELECT slot, series, n FROM time_counts WHERE kind = 0 AND level = ?1")?;
    let mut q = stmt.query([crate::derived::DAY])?;
    while let Some(r) = q.next()? {
        let series: i64 = r.get(1)?;
        if keep.contains(&series) {
            *per.entry(r.get(0)?).or_default() += r.get::<_, i64>(2)?;
        }
    }
    let counted: i64 = per.values().sum();
    let timed: i64 = d
        .stats
        .iter()
        .filter(|s| keep.contains(&s.id))
        .map(|s| s.timed)
        .sum();
    if counted != timed {
        return Ok(None);
    }
    Ok(Some(per.into_iter().rev().collect()))
}

/// IDs of the page `offset..offset + take` of a list in the default order (`a.ts DESC, a.id
/// DESC`, rows without time last) that is filtered only by a scope and the folding of "merge
/// duplicates" / "each file once" (`w` as [`query::artifact_where`] builds it). `None` if the
/// list has other filters, the case has no time series, or the page is near the start.
pub(crate) fn day_seek_ids(
    c: &Connection,
    st: &AppState,
    p: &Params,
    w: &Sql,
    offset: i64,
    take: i64,
) -> ApiResult<Option<Vec<i64>>> {
    let Some(d) = &st.derived else {
        return Ok(None);
    };
    if offset < DAY_SEEK_MIN_OFFSET.load(std::sync::atomic::Ordering::SeqCst)
        || query::carved_mode(p).is_some()
    {
        return Ok(None);
    }
    let mut rest = p.clone();
    rest.remove("dedupe");
    rest.remove("fileOnce");
    if !scope_only(&rest, &st.catalog) {
        return Ok(None);
    }
    // Clauses besides the scope: only the folding, with its records known.
    let base = query::artifact_where(&rest, &st.catalog, query::ALL);
    let folds = w.clauses.iter().any(|cl| !base.clauses.contains(cl));
    let hidden_sql = match folded_ids_sql(p, w, &st.catalog) {
        Some(sql) => Some(sql),
        None if folds => return Ok(None),
        None => None,
    };
    let scope = query::scope_ids(p, &st.catalog);
    let keep: std::collections::HashSet<i64> = d.stats_in(scope.as_deref()).map(|s| s.id).collect();
    let Some(days) = day_counts(c, d, &keep)? else {
        return Ok(None);
    };
    let hidden = match &hidden_sql {
        Some(sql) => folded(c, st, d, sql)?.per_day(&keep),
        None => BTreeMap::new(),
    };
    let from = from_for(&[&w.sql()]);
    let read = |extra: &str, bound: Option<i64>, order: &str, n: i64, skip: i64| {
        let mut values = w.values.clone();
        values.extend(bound.map(Value::Integer));
        id_list(
            c,
            &format!(
                "SELECT a.id FROM {from} WHERE {} AND {extra} ORDER BY {order} LIMIT {n} OFFSET {skip}",
                w.sql()
            ),
            &values,
        )
    };
    // The day the page starts on: the rows of all newer days lie before it.
    let mut before = 0i64;
    for (day, n) in days {
        let kept = n - hidden.get(&Some(day)).copied().unwrap_or(0);
        if before + kept > offset {
            let end = crate::derived::ns_lower((day + 1).saturating_mul(crate::derived::DAY));
            let mut ids = read(
                "a.ts < ?",
                Some(end),
                "a.ts DESC, a.id DESC",
                take,
                offset - before,
            )?;
            // The page runs past the oldest time: the rows without time follow.
            if (ids.len() as i64) < take {
                ids.extend(read(
                    "a.ts IS NULL",
                    None,
                    "a.id DESC",
                    take - ids.len() as i64,
                    0,
                )?);
            }
            return Ok(Some(ids));
        }
        before += kept;
    }
    // Among the rows without time.
    Ok(Some(read(
        "a.ts IS NULL",
        None,
        "a.id DESC",
        take,
        offset - before,
    )?))
}
