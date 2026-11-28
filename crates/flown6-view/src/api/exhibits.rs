//! The "Sources" filter of a case index (ADR 0033) answered from per-exhibit counters instead of
//! a pass over the exhibits' records: histogram of the list, timeline total. Each answer equals
//! the live count; without the counters (index written before them) the live way is taken.

use super::*;

/// Time span and time series of the records of some exhibits of a case index, per description
/// (`exhibit_stats`, `exhibit_time_counts`).
pub(crate) struct ExhibitTimes {
    /// Exhibit identifiers (prefixes) as selected, sorted, without repeats.
    pub names: Vec<String>,
    /// ID ranges of the exhibits' records.
    pub ranges: Vec<(i64, i64)>,
    /// Description → (records with a time, first and last time in ns).
    pub spans: HashMap<String, (i64, Option<i64>, Option<i64>)>,
}

/// `col BETWEEN lo AND hi OR …` for ID ranges (integers only, no values to bind).
pub(crate) fn id_ranges_clause(col: &str, ranges: &[(i64, i64)]) -> String {
    let parts: Vec<String> = ranges
        .iter()
        .map(|(lo, hi)| format!("{col} BETWEEN {lo} AND {hi}"))
        .collect();
    format!("({})", parts.join(" OR "))
}

/// The exhibits named in `sources=` (trimmed, sorted, without repeats).
pub(crate) fn source_names(p: &Params) -> Vec<String> {
    let mut names: Vec<String> = p
        .get("sources")
        .map(|v| {
            v.split(',')
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names.dedup();
    names
}

/// ID ranges of the "Sources" filter when it is the only filter on the records besides "merge
/// duplicates" (`events`: as the timeline builds its filter). `(ranges, dedupe)`.
pub(crate) fn sources_only(
    p: &Params,
    cat: &CaseCatalog,
    events: bool,
) -> Option<(Vec<(i64, i64)>, bool)> {
    let ranges = query::source_id_ranges(p, cat)?;
    if ranges.is_empty() {
        return None;
    }
    let mut others = p.clone();
    others.remove("sources");
    let rest = query::artifact_where(
        &others,
        cat,
        Opts {
            scope: false,
            range: !events,
            columns: true,
            events,
        },
    );
    query::without_dedupe(&rest)
        .clauses
        .is_empty()
        .then(|| (ranges, query::has_dedupe(&rest)))
}

/// The per-exhibit counters of a case index for the "Sources" filter of `p`; `None` without a
/// case index, without that filter, or when an exhibit is not in the counters with its times
/// (an index written before them: counted live until it is rebuilt).
pub(crate) fn exhibit_times(
    c: &Connection,
    st: &AppState,
    p: &Params,
) -> ApiResult<Option<ExhibitTimes>> {
    let Some(ranges) = query::source_id_ranges(p, &st.catalog) else {
        return Ok(None);
    };
    if st.derived.is_none() || ranges.is_empty() {
        return Ok(None);
    }
    let has_columns: i64 = c.query_row(
        "SELECT count(*) FROM pragma_table_info('exhibit_stats') WHERE name IN ('timed', 'min_ts', 'max_ts')",
        [],
        |r| r.get(0),
    )?;
    let has_series = c
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'exhibit_time_counts'",
            [],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if has_columns != 3 || !has_series {
        return Ok(None);
    }
    let names = source_names(p);
    let list = query::placeholders(names.len());
    // Every exhibit with its times (an exhibit without records has no rows: live).
    let (known, untimed): (i64, i64) = c.query_row(
        &format!(
            "SELECT count(DISTINCT prefix), count(*) FILTER (WHERE timed IS NULL) FROM exhibit_stats WHERE prefix IN ({list})"
        ),
        params_from_iter(names.iter()),
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if known != names.len() as i64 || untimed > 0 {
        return Ok(None);
    }
    let mut spans: HashMap<String, (i64, Option<i64>, Option<i64>)> = HashMap::new();
    let mut stmt = c.prepare(&format!(
        "SELECT description_id, timed, min_ts, max_ts FROM exhibit_stats WHERE prefix IN ({list})"
    ))?;
    let rows = stmt.query_map(params_from_iter(names.iter()), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, Option<i64>>(2)?,
            r.get::<_, Option<i64>>(3)?,
        ))
    })?;
    for row in rows {
        let (desc, timed, lo, hi) = row?;
        let e = spans.entry(desc).or_insert((0, None, None));
        e.0 += timed;
        e.1 = match (e.1, lo) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        e.2 = match (e.2, hi) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
    }
    Ok(Some(ExhibitTimes {
        names,
        ranges,
        spans,
    }))
}

/// Histogram of a list filtered only to exhibits of a case index (with "merge duplicates" and
/// "each file once", as the viewer sends it): span and whole hours and days from the
/// per-exhibit time series, only the edges live, then the duplicates and the files shown once
/// taken off within the exhibits' ID ranges. `None` if other filters are set or the counters
/// are missing. `w` is the full filter of `p`.
pub(crate) fn histogram_exhibits(
    c: &Connection,
    st: &AppState,
    p: &Params,
    w: &Sql,
    buckets: i64,
) -> ApiResult<Option<J>> {
    let Some(d) = &st.derived else {
        return Ok(None);
    };
    if query::has_range(p) {
        return Ok(None);
    }
    let Some((_, dedupe)) = sources_only(p, &st.catalog, false) else {
        return Ok(None);
    };
    if dedupe && !d.stats.iter().all(|s| s.duplicates.is_some()) {
        return Ok(None);
    }
    let Some(ex) = exhibit_times(c, st, p)? else {
        return Ok(None);
    };
    let scope = query::scope_ids(p, &st.catalog);
    let in_scope = |id: &str| scope.as_ref().is_none_or(|s| s.iter().any(|x| x == id));
    let timed: Vec<(&str, Option<i64>, Option<i64>)> = ex
        .spans
        .iter()
        .filter(|(id, (n, _, _))| *n > 0 && in_scope(id))
        .map(|(id, (_, lo, hi))| (id.as_str(), *lo, *hi))
        .collect();
    let min = timed
        .iter()
        .filter_map(|s| s.1)
        .min()
        .map(|t| t / 1_000_000);
    let max = timed
        .iter()
        .filter_map(|s| s.2)
        .max()
        .map(|t| t / 1_000_000);
    let (Some(min), Some(max)) = (min, max) else {
        return Ok(Some(Histogram::json(None, None, vec![])));
    };
    // Series = row of the description in `description_stats` (as in `time_counts`).
    let series: std::collections::HashSet<i64> = timed
        .iter()
        .filter_map(|(id, _, _)| d.stat(id).map(|s| s.id))
        .collect();
    let span = (max - min).max(1) + 1;
    let bounds = crate::derived::bounds(min, span, buckets);
    let mut live = c.prepare(&format!(
        "SELECT ds.id, count(*) FROM artifacts a JOIN description_stats ds ON ds.description_id = a.description_id \
         WHERE a.ts >= ?1 AND a.ts < ?2 AND {} GROUP BY ds.id",
        id_ranges_clause("a.id", &ex.ranges)
    ))?;
    let mut stored = c.prepare(&format!(
        "SELECT series, sum(n) FROM exhibit_time_counts WHERE prefix IN ({}) AND level = ? \
         AND slot >= ? AND slot < ? GROUP BY series",
        query::placeholders(ex.names.len())
    ))?;
    let per = crate::derived::bucket_counts_from(
        &bounds,
        &|s| series.contains(&s),
        &mut |a, b| {
            live.query_map(
                rusqlite::params![crate::derived::ns_lower(a), crate::derived::ns_lower(b)],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
            )?
            .collect::<Result<Vec<_>, _>>()
        },
        &mut |level, from, to| {
            let mut values: Vec<Value> = ex.names.iter().map(|n| Value::Text(n.clone())).collect();
            values.extend([
                Value::Integer(level),
                Value::Integer(from),
                Value::Integer(to),
            ]);
            stored
                .query_map(params_from_iter(values.iter()), |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()
        },
    )?;
    let counts: Vec<i64> = per.iter().map(|m| m.values().sum()).collect();
    let mut h = Histogram::json(Some(min), Some(max), counts);
    // A duplicate has the time of the record that stays, in the same exhibit: the span stays.
    if dedupe {
        let (filter, values): (String, Vec<Value>) = match &scope {
            Some(sc) => (
                " AND a.description_id IN (SELECT value FROM json_each(?))".into(),
                vec![Value::Text(serde_json::to_string(sc).unwrap_or_default())],
            ),
            None => (String::new(), vec![]),
        };
        let mut stmt = c.prepare(&format!(
            "SELECT a.ts / 1000000 FROM duplicates dup CROSS JOIN artifacts a ON a.id = dup.artifact_id \
             WHERE {} AND a.ts IS NOT NULL{filter}",
            id_ranges_clause("dup.artifact_id", &ex.ranges)
        ))?;
        let ts: Vec<i64> = stmt
            .query_map(params_from_iter(values.iter()), |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        take_times(&mut h, &ts, buckets);
    }
    // "Each file once" (precomputed per exhibit): the hidden ones of these exhibits.
    if w.clauses.iter().any(|c| c.contains("FROM file_once fz")) {
        let bit = if dedupe { 2 } else { 1 };
        subtract_times(
            c,
            &mut h,
            &format!(
                "SELECT t FROM file_once WHERE mask & {bit} AND t IS NOT NULL AND {}",
                id_ranges_clause("artifact_id", &ex.ranges)
            ),
            buckets,
        )?;
    }
    Ok(Some(h))
}

/// Timeline total of a case index filtered only to exhibits (and scope, label of the time field,
/// "merge duplicates"): the events per time field and exhibit (`event_field_parts`) minus the
/// duplicates' events in the exhibits' ID ranges. `None` if a time field has no sections or a
/// section is not inside one exhibit (then counted live).
pub(crate) fn exhibit_event_total(
    d: &crate::derived::Derived,
    fields: &[&crate::derived::EventField],
    ranges: &[(i64, i64)],
    dups: Option<&HashMap<i64, Vec<i64>>>,
) -> Option<i64> {
    let mut n = 0i64;
    for f in fields {
        if f.n == 0 {
            continue;
        }
        let parts = d.field_parts.get(&f.id)?;
        if parts.iter().map(|p| p.0).sum::<i64>() != f.n {
            return None;
        }
        let gone = dups.and_then(|m| m.get(&f.id)).map(Vec::as_slice);
        for &(k, lo, hi) in parts {
            let inside = ranges.iter().any(|&(a, b)| lo >= a && hi <= b);
            let overlaps = ranges.iter().any(|&(a, b)| lo <= b && hi >= a);
            if !inside {
                if overlaps {
                    return None;
                }
                continue;
            }
            n += k;
            if let Some(ids) = gone {
                n -= (ids.partition_point(|&x| x <= hi) - ids.partition_point(|&x| x < lo)) as i64;
            }
        }
    }
    Some(n)
}
