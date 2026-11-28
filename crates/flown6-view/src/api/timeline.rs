//! Timeline: events, lanes, counts.

use super::*;
use std::collections::BTreeMap;

pub fn events_page(c: &Connection, st: &AppState, p: &Params) -> ApiResult<J> {
    if let Some(d) = &st.derived {
        return events_derived(c, st, d, p);
    }

    let (union, uv) = query::events_union(p, &st.catalog);
    let range = query::events_range(p, &st.catalog);
    let (order, ov) = query::order_by(p, true, &st.catalog);
    let (offset, limit) = query::paging(p, 200);
    let with_total = include_total(p);
    let take = if with_total { limit } else { limit + 1 };
    let mut values = uv.clone();
    values.extend(range.values.iter().cloned());
    let total = if with_total {
        cached_count(
            c,
            st,
            &format!("SELECT count(*) FROM {union} WHERE {}", range.sql()),
            &values,
        )?
    } else {
        -1
    };
    values.extend(ov);
    // Events first (ID, field, time), then the rows: this way only small tuples are sorted.
    let join = if query::refs(&order, "a") || query::refs(&order, "s") {
        " JOIN artifacts a ON a.id = e.id JOIN source_files s ON s.id = a.source_file_id"
    } else {
        ""
    };
    let mut stmt = c.prepare(&format!(
        "SELECT e.id, e.field, e.t FROM {union}{join} WHERE {} ORDER BY {order} LIMIT {take} OFFSET {offset}",
        range.sql()
    ))?;
    let events: Vec<(i64, String, i64)> = stmt
        .query_map(params_from_iter(values.iter()), |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<Result<_, _>>()?;
    let has_more = if with_total {
        offset + (events.len() as i64) < total
    } else {
        events.len() as i64 > limit
    };
    let events = &events[..events.len().min(limit as usize)];
    let ids: Vec<i64> = events.iter().map(|e| e.0).collect();
    let by_id = rows_by_ids(c, st, &ids)?;
    let mut rows = vec![];
    for (id, field, t) in events {
        let Some(mut row) = by_id.get(id).cloned() else {
            continue;
        };
        row["field"] = json!(field);
        row["t"] = json!(t);
        rows.push(row);
    }
    Ok(
        json!({ "total": total, "offset": offset, "limit": limit, "hasMore": has_more, "rows": rows }),
    )
}

/// Full text with few hits in the timeline: then the way leads from the hits to their events
/// ([`events_from_artifacts`]) instead of along all events.
pub(crate) fn sparse_fts(
    c: &Connection,
    st: &AppState,
    p: &Params,
    ev: &query::EventsSql,
) -> ApiResult<bool> {
    // Kept hits of the content filter: only in event queries with few enough of them.
    if ev.artifacts.clauses.iter().any(|c| c == query::HIT_LIST) {
        return Ok(true);
    }
    if !ev.artifacts.clauses.iter().any(|c| c == FTS_CLAUSE) {
        return Ok(false);
    }
    let few = TIMELINE_FTS_FEW_HITS.load(std::sync::atomic::Ordering::SeqCst);
    Ok(fts_hits(c, st, p)?.is_some_and(|hits| hits <= few))
}

/// Up to this many full-text hits the timeline starts from the hits ([`FTS_FEW_HITS`]).
static TIMELINE_FTS_FEW_HITS: std::sync::atomic::AtomicI64 =
    std::sync::atomic::AtomicI64::new(FTS_FEW_HITS);

/// Set the threshold of [`sparse_fts`] (tests: 0 = always the split way of many hits).
pub fn set_timeline_fts_few_hits(n: i64) {
    TIMELINE_FTS_FEW_HITS.store(n, std::sync::atomic::Ordering::SeqCst);
}

/// FROM and WHERE of an event query with `artifacts` outer: per artifact the events via the
/// index `events_field (f, artifact_id)`. For that the query names all time fields (each event
/// has one of them); a scope selects them anyway.
pub(crate) fn events_from_artifacts(
    d: &crate::derived::Derived,
    from: &str,
    wsql: &str,
) -> (String, String) {
    const INNER: &str = "events e JOIN artifacts a ON a.id = e.artifact_id";
    if !from.starts_with(INNER) || d.fields.is_empty() {
        return (from.to_string(), wsql.to_string());
    }
    let from = from.replacen(
        INNER,
        "artifacts a CROSS JOIN events e ON e.artifact_id = a.id",
        1,
    );
    let wsql = if wsql.contains("e.f IN (") {
        // `+e.f` would keep SQLite from using the index.
        wsql.replacen("+e.f IN (", "e.f IN (", 1)
    } else {
        // Only the time fields of the artifact's own description: a few index lookups per hit
        // instead of one per time field of the whole case (thousands in a large fall).
        format!(
            "e.f IN (SELECT ef.id FROM event_fields ef WHERE ef.description_id = a.description_id) AND {wsql}"
        )
    };
    (from, wsql)
}

/// Events with filters on the artifacts, counted per (`bucket`, description); `extra` is a
/// further condition without values. For large cases split by time sections, for full text with
/// few hits starting from the artifacts; the result stays in the cache until the next
/// change.
pub(crate) fn grouped_event_counts(
    c: &Connection,
    st: &AppState,
    p: &Params,
    d: &crate::derived::Derived,
    ev: &query::EventsSql,
    bucket: &str,
    extra: &str,
) -> ApiResult<std::collections::BTreeMap<(i64, String), i64>> {
    let (from, wsql, wv) = ev.from_where("");
    let sparse = sparse_fts(c, st, p, ev)?;
    let (from, wsql) = if sparse {
        events_from_artifacts(d, &from, &wsql)
    } else {
        (from, wsql)
    };
    let sql = |from: &str, slice: &str| {
        format!(
            "SELECT {bucket}, ef.description_id, count(*) FROM {from} JOIN event_fields ef ON ef.id = e.f \
             WHERE {slice}{wsql}{extra} GROUP BY 1, 2"
        )
    };
    let single = sql(&from, "");
    let key = st.cache_key(&single, &wv);
    let mut out: std::collections::BTreeMap<(i64, String), i64> = Default::default();
    let cached = |out: &mut std::collections::BTreeMap<(i64, String), i64>| {
        let Some(J::Array(rows)) = st.cache.get(&key) else {
            return false;
        };
        for r in rows {
            if let (Some(b), Some(desc), Some(n)) = (r[0].as_i64(), r[1].as_str(), r[2].as_i64()) {
                out.insert((b, desc.to_string()), n);
            }
        }
        true
    };
    if cached(&mut out) {
        return Ok(out);
    }
    // The same counts asked for at the same time (several users on the timeline) are read once.
    let _flight = match st.cache.lead(&key, &request_cancelled) {
        crate::cache::Lead::Leader(f) => Some(f),
        crate::cache::Lead::Waited if cached(&mut out) => return Ok(out),
        _ => None,
    };
    let read = |conn: &Connection, sql: &str| -> rusqlite::Result<Vec<(i64, String, i64)>> {
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map(params_from_iter(wv.iter()), |r| {
            Ok((
                r.get::<_, i64>(0)?,
                text_lossy(r, 1).unwrap_or_default(),
                r.get::<_, i64>(2)?,
            ))
        })?;
        rows.collect()
    };
    let fts = if sparse {
        None
    } else {
        fts_event_slices(c, st, p, d, ev, &from, &wsql)?
    };
    let slices = if sparse || fts.is_some() {
        None
    } else {
        event_slices(c, st, d, ev)?
    };
    let rows: Vec<(i64, String, i64)> = match (&fts, &slices) {
        // Full text with many hits: by sections of the hits' IDs.
        (Some(fs), _) => st
            .pool
            .scatter(c, fs.wheres.len(), fs.workers, &|conn, i| {
                read(
                    conn,
                    &format!(
                        "SELECT {bucket}, ef.description_id, count(*) FROM {} JOIN event_fields ef ON ef.id = e.f \
                         WHERE {}{extra} GROUP BY 1, 2",
                        fs.from, fs.wheres[i]
                    ),
                )
            })?
            .into_iter()
            .flatten()
            .collect(),
        (None, Some(sl)) => st
            .pool
            .scatter(c, sl.len(), scan_workers(), &|conn, i| {
                read(conn, &sql(&slice_from(&from), &format!("{} AND ", sl[i])))
            })?
            .into_iter()
            .flatten()
            .collect(),
        (None, None) => read(c, &single)?,
    };
    for (b, desc, n) in rows {
        *out.entry((b, desc)).or_default() += n;
    }
    st.cache.put(
        key,
        J::Array(
            out.iter()
                .map(|((b, desc), n)| json!([b, desc, n]))
                .collect(),
        ),
    );
    Ok(out)
}

/// Sections of an event query with full text and many hits ([`fts_event_slices`]).
pub(crate) struct FtsSlices {
    /// FROM: the artifacts outer, their events via `events_field`.
    pub(crate) from: String,
    /// Complete WHERE per section (same values as the unsplit query).
    pub(crate) wheres: Vec<String>,
    pub(crate) workers: usize,
}

/// Counting the events of a full-text search with many hits, split: by time sections every
/// section built the whole hit set again (`a.id IN (SELECT rowid FROM artifacts_fts …)`, a
/// third of a second each for 700,000 hits). By sections of the artifact IDs each one reads only
/// its part of the hit list (`rowid BETWEEN`) and looks up the events of these hits. `None` if
/// the query has no such full-text clause, has few hits (looked up directly) or a clause that
/// blocks splitting ([`scan_plan`]).
pub(crate) fn fts_event_slices(
    c: &Connection,
    st: &AppState,
    p: &Params,
    d: &crate::derived::Derived,
    ev: &query::EventsSql,
    from: &str,
    wsql: &str,
) -> ApiResult<Option<FtsSlices>> {
    if !ev.artifacts.clauses.iter().any(|c| c == FTS_CLAUSE) {
        return Ok(None);
    }
    let scope = query::scope_ids(p, &st.catalog);
    let Some(scan) = scan_plan(c, st, p, scope.as_deref(), &ev.artifacts, "", false)? else {
        return Ok(None);
    };
    if !scan.fts {
        return Ok(None);
    }
    let (from, wsql) = events_from_artifacts(d, from, wsql);
    if !from.starts_with("artifacts a CROSS JOIN events e") || wsql.matches(FTS_CLAUSE).count() != 1
    {
        return Ok(None);
    }
    let wheres = scan
        .ranges
        .iter()
        .map(|(lo, hi)| {
            wsql.replacen(
                FTS_CLAUSE,
                &format!(
                    "a.id IN (SELECT rowid FROM artifacts_fts WHERE artifacts_fts MATCH ? AND rowid BETWEEN {lo} AND {hi})"
                ),
                1,
            )
        })
        .collect();
    Ok(Some(FtsSlices {
        from,
        wheres,
        workers: scan.workers,
    }))
}

/// FROM of a time section: `events` outer (range of the primary key), then the artifact.
pub(crate) fn slice_from(from: &str) -> String {
    from.replace(" JOIN ", " CROSS JOIN ")
}

/// Time sections (`e.t` conditions) for a split query over `events` with filters on the
/// artifacts: about the same number of events per section, from the day counters. `None` if the
/// query needs no look into `artifacts`, the case is small or a clause would rebuild a large
/// set per section.
pub(crate) fn event_slices(
    c: &Connection,
    st: &AppState,
    d: &crate::derived::Derived,
    ev: &query::EventsSql,
) -> ApiResult<Option<Vec<String>>> {
    let min_rows = SCAN_MIN_ROWS.load(std::sync::atomic::Ordering::SeqCst);
    let workers = scan_workers();
    let total: i64 = d.fields.iter().map(|f| f.n).sum();
    const BLOCKED: [&str; 3] = ["thread_messages", "artifact_media kam JOIN", "GROUP BY"];
    if ev.simple()
        || total < min_rows
        || (workers < 2 && min_rows > 0)
        || ev
            .artifacts
            .clauses
            .iter()
            .any(|c| BLOCKED.iter().any(|b| c.contains(b)))
    {
        return Ok(None);
    }
    let key = crate::cache::key(0, &format!("event-slices {workers} {min_rows}"), &[]);
    let bounds: Vec<i64> = match st.cache.get(&key) {
        Some(J::Array(a)) => a.iter().filter_map(J::as_i64).collect(),
        _ => {
            let target = (total / (workers as i64 * 4)).max(1);
            let mut stmt = c.prepare_cached(
                "SELECT slot, sum(n) FROM time_counts WHERE kind = 1 AND level = ?1 GROUP BY slot ORDER BY slot",
            )?;
            let days = stmt
                .query_map([crate::derived::DAY], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let mut bounds = vec![];
            let mut acc = 0i64;
            for (slot, n) in days {
                acc += n;
                if acc >= target {
                    bounds.push(slot.saturating_add(1).saturating_mul(crate::derived::DAY));
                    acc = 0;
                }
            }
            // The last boundary would lie behind all events.
            bounds.pop();
            st.cache.put(key, json!(bounds));
            bounds
        }
    };
    if bounds.is_empty() {
        return Ok(None);
    }
    let mut slices = vec![format!("e.t < {}", bounds[0])];
    for w in bounds.windows(2) {
        slices.push(format!("(e.t >= {} AND e.t < {})", w[0], w[1]));
    }
    slices.push(format!("e.t >= {}", bounds[bounds.len() - 1]));
    Ok(Some(slices))
}

/// Timeline events from `events` (schema 5).
pub(crate) fn events_derived(
    c: &Connection,
    st: &AppState,
    d: &crate::derived::Derived,
    p: &Params,
) -> ApiResult<J> {
    let cat = &st.catalog;
    let ev = query::events_derived(p, cat, d, true, true);
    let (offset, limit) = query::paging(p, 200);
    let with_total = include_total(p);
    let take = if with_total { limit } else { limit + 1 };
    let unranged = !query::has_range(p) && p.get("f.ts").is_none_or(|v| v.trim().is_empty());
    let scope = query::scope_ids(p, cat);
    let fieldless = p.get("f.field").is_none_or(|v| v.trim().is_empty());
    let mut events: Option<Vec<(i64, i64, i64)>> = None;
    // Only "Merge duplicates" (no other filter on the records): the paths without filter, with
    // the duplicates' events skipped.
    let dedupe_only = ev.artifacts.clauses.len() == 1 && query::is_dedupe(&ev.artifacts.clauses[0]);
    if (ev.simple() || dedupe_only)
        && unranged
        && fieldless
        && let Some(("field", desc)) = query::sort_key(p)
    {
        let dups = if dedupe_only {
            Some(d.dup_event_ids(c)?)
        } else {
            None
        };
        events = field_sorted_events(c, d, scope.as_deref(), desc, offset, take, dups)?;
    }
    let (order, ov) = query::events_order(p, cat);
    let (from, wsql, wv) = ev.from_where(&order);
    let sparse = sparse_fts(c, st, p, &ev)?;
    let (from, wsql) = if sparse {
        events_from_artifacts(d, &from, &wsql)
    } else {
        (from, wsql)
    };
    let slices = if sparse {
        None
    } else {
        event_slices(c, st, d, &ev)?
    };
    // Count first (cache): behind the end there is nothing to look for, and the hit density
    // chooses the way to the page.
    // Only "Merge duplicates": field totals minus the duplicates' events.
    let label = p.get("f.field").map(|v| v.trim()).filter(|v| !v.is_empty());
    let matching_fields = || -> ApiResult<Option<std::collections::HashSet<i64>>> {
        Ok(match label {
            Some(v) => Some(
                c.prepare_cached("SELECT id FROM event_fields WHERE label LIKE ?1 ESCAPE '\\'")?
                    .query_map([query::like_value(v)], |r| r.get::<_, i64>(0))?
                    .collect::<Result<_, _>>()?,
            ),
            None => None,
        })
    };
    // Only the "Sources" filter of a case index (and "Merge duplicates"): the events per time
    // field and exhibit minus the duplicates' events there, instead of counting the exhibits'
    // events (seconds on an exhibit with millions of them).
    let exhibit_total: Option<i64> = match sources_only(p, cat, true) {
        Some((ranges, dedupe)) if with_total && unranged => {
            let dups = if dedupe {
                Some(d.dup_event_ids(c)?)
            } else {
                None
            };
            let matching = matching_fields()?;
            let fields: Vec<&crate::derived::EventField> = d
                .fields_in(scope.as_deref())
                .filter(|f| matching.as_ref().is_none_or(|m| m.contains(&f.id)))
                .collect();
            exhibit_event_total(d, &fields, &ranges, dups)
        }
        _ => None,
    };
    let known: Option<i64> = if with_total {
        Some(if let Some(n) = exhibit_total {
            n
        } else if (ev.simple() || dedupe_only) && unranged {
            let dups = if dedupe_only {
                Some(d.dup_events(c)?)
            } else {
                None
            };
            let matching = matching_fields()?;
            d.fields_in(scope.as_deref())
                .filter(|f| matching.as_ref().is_none_or(|m| m.contains(&f.id)))
                .map(|f| {
                    f.n - dups
                        .and_then(|m| m.get(&f.id))
                        .map_or(0, |v| v.len() as i64)
                })
                .sum::<i64>()
        } else {
            let (from, wsql, wv) = ev.from_where("");
            let (from, wsql) = if sparse {
                events_from_artifacts(d, &from, &wsql)
            } else {
                (from, wsql)
            };
            let sql = format!("SELECT count(*) FROM {from} WHERE {wsql}");
            let key = st.cache_key(&sql, &wv);
            match st.cache.get(&key).and_then(|v| v.as_i64()) {
                Some(n) => n,
                None => {
                    let fts = if sparse {
                        None
                    } else {
                        fts_event_slices(c, st, p, d, &ev, &from, &wsql)?
                    };
                    let n = match (&fts, &slices) {
                        // Full text with many hits: split by sections of the hits' IDs.
                        (Some(fs), _) => st
                            .pool
                            .scatter(c, fs.wheres.len(), fs.workers, &|conn, i| {
                                conn.query_row(
                                    &format!(
                                        "SELECT count(*) FROM {} WHERE {}",
                                        fs.from, fs.wheres[i]
                                    ),
                                    params_from_iter(wv.iter()),
                                    |r| r.get::<_, i64>(0),
                                )
                            })?
                            .iter()
                            .sum(),
                        // Split by time sections of the primary key.
                        (None, Some(sl)) => st
                            .pool
                            .scatter(c, sl.len(), scan_workers(), &|conn, i| {
                                conn.query_row(
                                    &format!(
                                        "SELECT count(*) FROM {} WHERE {} AND {wsql}",
                                        slice_from(&from),
                                        sl[i]
                                    ),
                                    params_from_iter(wv.iter()),
                                    |r| r.get::<_, i64>(0),
                                )
                            })?
                            .iter()
                            .sum(),
                        (None, None) => count(c, &sql, &wv)?,
                    };
                    st.cache.put(key, json!(n));
                    n
                }
            }
        })
    } else {
        None
    };
    let ts_sort = match query::sort_key(p) {
        None => Some(true),
        Some(("ts", desc)) => Some(desc),
        _ => None,
    };
    let end = offset.saturating_add(take);
    if known.is_some_and(|n| n <= offset) {
        events = Some(vec![]);
    } else if events.is_none()
        && let (Some(sl), Some(desc)) = (&slices, ts_sort)
        && end <= SCAN_PAGE_MAX
        && known.is_none_or(|n| n < 2 * scan_workers() as i64 * end)
    {
        // Few hits: the way along the time order would run over almost all events. Each time
        // section delivers its first rows, sorted together like `events_order`.
        let dir = if desc { "DESC" } else { "ASC" };
        let parts = st.pool.scatter(c, sl.len(), scan_workers(), &|conn, i| {
            let mut stmt = conn.prepare(&format!(
                "SELECT e.artifact_id, e.f, e.t FROM {} WHERE {} AND {wsql} \
                     ORDER BY e.t {dir}, e.artifact_id DESC, e.f LIMIT {end}",
                slice_from(&from),
                sl[i]
            ))?;
            let rows = stmt.query_map(params_from_iter(wv.iter()), |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })?;
            rows.collect::<Result<Vec<_>, _>>()
        })?;
        let mut all: Vec<(i64, i64, i64)> = parts.into_iter().flatten().collect();
        all.sort_by(|a, b| {
            let t = if desc { b.2.cmp(&a.2) } else { a.2.cmp(&b.2) };
            t.then(b.0.cmp(&a.0)).then(a.1.cmp(&b.1))
        });
        events = Some(
            all.into_iter()
                .skip(offset as usize)
                .take(take as usize)
                .collect(),
        );
    }
    if events.is_none() && query::sort_key(p) == Some(("ts", false)) {
        events = Some(events_ts_asc(c, &from, &wsql, &wv, offset, take)?);
    }
    let events = match events {
        Some(e) => e,
        None => {
            let mut values = wv.clone();
            values.extend(ov);
            let mut stmt = c.prepare(&format!(
                "SELECT e.artifact_id, e.f, e.t FROM {from} WHERE {wsql} ORDER BY {order} LIMIT {take} OFFSET {offset}"
            ))?;
            let rows = stmt.query_map(params_from_iter(values.iter()), |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?;
            rows.collect::<Result<Vec<_>, _>>()?
        }
    };
    let (total, has_more) = match known {
        Some(total) => (total, offset + (events.len() as i64) < total),
        None => (-1, events.len() as i64 > limit),
    };
    let events = &events[..events.len().min(limit as usize)];
    let ids: Vec<i64> = events.iter().map(|e| e.0).collect();
    let by_id = rows_by_ids(c, st, &ids)?;
    let mut rows = vec![];
    for (id, f, t) in events {
        let Some(mut row) = by_id.get(id).cloned() else {
            continue;
        };
        row["field"] = d.field(*f).map(|x| json!(x.field)).unwrap_or(J::Null);
        row["t"] = json!(t);
        rows.push(row);
    }
    Ok(
        json!({ "total": total, "offset": offset, "limit": limit, "hasMore": has_more, "rows": rows }),
    )
}

/// Time ascending, on equal time ID descending: the primary key delivers the time order (on
/// equal time ID ascending, field descending). Equal times occupy the same positions in both
/// orders, and within one time the wanted order is exactly the reverse of the key order: each
/// group of the page is read from the other end (the key backwards, `LIMIT`/`OFFSET` inside the
/// group) instead of loading whole groups, which held millions of events with the same time
/// (e.g. 0) in memory.
pub(crate) fn events_ts_asc(
    c: &Connection,
    from: &str,
    wsql: &str,
    wv: &[Value],
    offset: i64,
    take: i64,
) -> ApiResult<Vec<(i64, i64, i64)>> {
    let read = |sql: &str, values: &[Value]| -> ApiResult<Vec<(i64, i64, i64)>> {
        let mut stmt = c.prepare(sql)?;
        let rows = stmt.query_map(params_from_iter(values.iter()), |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    };
    let page = read(
        &format!(
            "SELECT e.artifact_id, e.f, e.t FROM {from} WHERE {wsql} ORDER BY e.t, e.artifact_id, e.f DESC LIMIT {take} OFFSET {offset}"
        ),
        wv,
    )?;
    let Some(&first) = page.first() else {
        return Ok(page);
    };
    // Events of the first group before the page (key order): the group starts that far before
    // `offset`; every later group of the page starts inside it.
    let before: i64 = {
        let mut values = wv.to_vec();
        values.extend([
            Value::Integer(first.2),
            Value::Integer(first.0),
            Value::Integer(first.0),
            Value::Integer(first.1),
        ]);
        c.query_row(
            &format!(
                "SELECT count(*) FROM {from} WHERE {wsql} AND e.t = ? \
                 AND (e.artifact_id < ? OR (e.artifact_id = ? AND e.f > ?))"
            ),
            params_from_iter(values.iter()),
            |r| r.get(0),
        )?
    };
    let mut out = Vec::with_capacity(page.len());
    let mut a = 0usize;
    while a < page.len() {
        let t = page[a].2;
        let b = a + page[a..].iter().take_while(|e| e.2 == t).count();
        // Position in the wanted order inside the group of the first wanted element.
        let skip = if a == 0 { before } else { 0 };
        // Whole group in the page (starts and ends inside it): reversing it is enough.
        if a > 0 && b < page.len() {
            out.extend(page[a..b].iter().rev());
        } else {
            let mut values = wv.to_vec();
            values.push(Value::Integer(t));
            out.extend(read(
                &format!(
                    "SELECT e.artifact_id, e.f, e.t FROM {from} WHERE {wsql} AND e.t = ? \
                     ORDER BY e.artifact_id DESC, e.f ASC LIMIT {} OFFSET {skip}",
                    b - a
                ),
                &values,
            )?);
        }
        a = b;
    }
    Ok(out)
}

/// Sorting by time field without filter: per label (case-insensitive) the fields in ID order
/// descending; if the ID ranges of two fields of one label overlap, SQLite sorts (`None`). The
/// index `events_field` reads each field backwards. `dups` ("Merge duplicates"): record IDs of
/// the duplicates' events per field, ascending; they are skipped, and the position in a section
/// is found by counting them instead of checking every event before the page.
pub(crate) fn field_sorted_events(
    c: &Connection,
    d: &crate::derived::Derived,
    scope: Option<&[String]>,
    desc: bool,
    offset: i64,
    take: i64,
    dups: Option<&HashMap<i64, Vec<i64>>>,
) -> ApiResult<Option<Vec<(i64, i64, i64)>>> {
    let mut groups: std::collections::BTreeMap<(bool, Vec<u8>), Vec<&crate::derived::EventField>> =
        Default::default();
    for f in d.fields_in(scope).filter(|f| f.n > 0) {
        groups
            .entry((f.label.is_empty(), crate::derived::nocase(&f.label)))
            .or_default()
            .push(f);
    }
    let (mut filled, empty): (Vec<_>, Vec<_>) = groups.into_iter().partition(|((e, _), _)| !e);
    if desc {
        filled.reverse();
    }
    // Sections (field, n, min_id, max_id): one field, in the case index one per exhibit.
    let mut order: Vec<(i64, i64, Option<i64>, Option<i64>)> = vec![];
    for (_, g) in filled.into_iter().chain(empty) {
        let mut parts: Vec<(i64, i64, Option<i64>, Option<i64>)> = vec![];
        for f in g {
            match d.field_parts.get(&f.id) {
                Some(p) => parts.extend(p.iter().map(|&(n, lo, hi)| (f.id, n, Some(lo), Some(hi)))),
                None => parts.push((f.id, f.n, f.min_id, f.max_id)),
            }
        }
        parts.sort_by_key(|p| std::cmp::Reverse(p.3));
        for w in parts.windows(2) {
            if w[1].3 >= w[0].2 {
                return Ok(None);
            }
        }
        order.extend(parts);
    }
    let mut stmt = c.prepare_cached(
        "SELECT artifact_id, t FROM events WHERE f = ?1 AND artifact_id BETWEEN ?2 AND ?3 ORDER BY artifact_id DESC LIMIT ?4 OFFSET ?5",
    )?;
    let mut out = vec![];
    let mut skip = offset;
    for (fid, n, lo, hi) in order {
        if out.len() as i64 >= take {
            break;
        }
        let (lo, hi) = (lo.unwrap_or(i64::MIN), hi.unwrap_or(i64::MAX));
        // Duplicates' events of this section (record IDs, ascending).
        let gone: &[i64] = match dups.and_then(|m| m.get(&fid)) {
            Some(ids) => {
                let a = ids.partition_point(|&x| x < lo);
                let b = ids.partition_point(|&x| x <= hi);
                &ids[a..b]
            }
            None => &[],
        };
        let n = n - gone.len() as i64;
        if skip >= n {
            skip -= n;
            continue;
        }
        let want = take - out.len() as i64;
        if gone.is_empty() {
            let rows = stmt.query_map(rusqlite::params![fid, lo, hi, want, skip], |r| {
                Ok((r.get::<_, i64>(0)?, fid, r.get::<_, i64>(1)?))
            })?;
            out.extend(rows.collect::<Result<Vec<_>, _>>()?);
            skip = 0;
            continue;
        }
        // Position in the index (descending IDs) of the `skip`-th kept event: `skip` plus the
        // duplicates before it. Read the ID there, count the duplicates above it, repeat until
        // the position holds (it only grows, at most by the number of duplicates).
        let above = |id: i64| (gone.len() - gone.partition_point(|&x| x <= id)) as i64;
        let mut pos = skip;
        loop {
            let id: Option<i64> = stmt
                .query_row(rusqlite::params![fid, lo, hi, 1, pos], |r| r.get(0))
                .optional()?;
            let Some(id) = id else { break };
            let next = skip + above(id);
            if next == pos {
                break;
            }
            pos = next;
        }
        // From there the page, with room for the duplicates still ahead.
        let ahead = gone.len() as i64;
        let rows = stmt.query_map(rusqlite::params![fid, lo, hi, want + ahead, pos], |r| {
            Ok((r.get::<_, i64>(0)?, fid, r.get::<_, i64>(1)?))
        })?;
        let kept = rows
            .filter(|r| {
                r.as_ref()
                    .map_or(true, |(id, _, _)| gone.binary_search(id).is_err())
            })
            .take(want as usize);
        out.extend(kept.collect::<Result<Vec<_>, _>>()?);
        skip = 0;
    }
    Ok(Some(out))
}

pub(crate) async fn timeline_events(
    State(st): State<StoreRef>,
    Query(p): Query<Params>,
) -> ApiResult<Json<J>> {
    with_store(&st, move |s| Ok(Json(s.timeline_events(&p)?))).await
}

pub fn lanes_json(c: &Connection, st: &AppState, p: &Params) -> ApiResult<J> {
    if let Some(d) = &st.derived {
        return lanes_derived(c, st, d, p);
    }

    let base = without(p, &["from", "to", "f.ts"]);
    let (union, uv) = query::events_union(&base, &st.catalog);
    let (min, max): (Option<i64>, Option<i64>) = c.query_row(
        &format!("SELECT min(e.t), max(e.t) FROM {union}"),
        params_from_iter(uv.iter()),
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let (from, to, buckets) = lanes_params(p, min, max);
    let span = to.saturating_sub(from).max(1);
    let sql = format!(
        "SELECT a.description_id, ((e.t - ?) * {buckets}) / ? AS b, count(*) FROM {union} JOIN artifacts a ON a.id = e.id \
         WHERE e.t >= ? AND e.t < ? GROUP BY 1, 2"
    );
    let mut values = vec![Value::Integer(from), Value::Integer(span)];
    values.extend(uv);
    values.push(Value::Integer(from));
    values.push(Value::Integer(to));
    let mut lanes: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    let mut stmt = c.prepare(&sql)?;
    let mut rows = stmt.query(params_from_iter(values.iter()))?;
    while let Some(r) = rows.next()? {
        let d: String = r.get(0)?;
        let b: i64 = r.get(1)?;
        let n: i64 = r.get(2)?;
        let group = st.catalog.get(&d).map(|e| e.group()).unwrap_or("other");
        let arr = lanes
            .entry(group.to_string())
            .or_insert_with(|| vec![0; buckets as usize]);
        if let Some(slot) = arr
            .get_mut(b as usize)
            .filter(|_| (0..buckets).contains(&b))
        {
            *slot += n;
        }
    }
    Ok(Lanes {
        from,
        to,
        buckets,
        min,
        max,
        lanes,
    }
    .json())
}

/// Largest absolute value of `from`/`to` of the tracks in milliseconds (about ±126,000 years): this
/// keeps `(t - from) * buckets` and the bucket boundaries in `i64`, even with nonsensical request values.
pub(crate) const LANES_MAX_MS: i64 = 4_000_000_000_000_000;

pub(crate) fn lanes_params(p: &Params, min: Option<i64>, max: Option<i64>) -> (i64, i64, i64) {
    let num = |k: &str| {
        p.get(k)
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .map(|v| v as i64)
    };
    let clamp = |v: i64| v.clamp(-LANES_MAX_MS, LANES_MAX_MS);
    let from = clamp(num("from").or(min).unwrap_or(0));
    let to = clamp(num("to").or(max.map(|m| m.saturating_add(1))).unwrap_or(1));
    let buckets = p
        .get("buckets")
        .and_then(|b| b.parse().ok())
        .unwrap_or(120i64)
        .clamp(10, 600);
    (from, to, buckets)
}

/// Tracks from `events` and the time series (schema 5). Like the live query: track = group of
/// the description, order of the tracks by first description (ID) with events.
pub(crate) fn lanes_derived(
    c: &Connection,
    st: &AppState,
    d: &crate::derived::Derived,
    p: &Params,
) -> ApiResult<J> {
    let base = without(p, &["from", "to", "f.ts"]);
    let sorted: std::collections::BTreeMap<&String, &String> = p.iter().collect();
    let key = crate::cache::key(params_revision(st, p), &format!("lanes {sorted:?}"), &[]);
    if let Some(h) = st.cache.get(&key) {
        return Ok(h);
    }
    let ev = query::events_derived(&base, &st.catalog, d, false, false);
    let (from_sql, wsql, wv) = ev.from_where("");
    // Full text with few hits: first and last event starting from the hits, instead of running
    // along the time order up to the first hit.
    let (from_sql, wsql) = if sparse_fts(c, st, &base, &ev)? {
        events_from_artifacts(d, &from_sql, &wsql)
    } else {
        (from_sql, wsql)
    };
    // First and last event at the same time (each a pass up to the first hit on its end).
    let edges = st.pool.scatter(c, 2, 2, &|conn, i| {
        let dir = if i == 0 { "ASC" } else { "DESC" };
        crate::derived::opt_i64(
            conn,
            &format!("SELECT e.t FROM {from_sql} WHERE {wsql} ORDER BY e.t {dir} LIMIT 1"),
            &wv,
        )
    })?;
    let (min, max) = (edges[0], edges[1]);
    let (from, to, buckets) = lanes_params(p, min, max);
    let span = to.saturating_sub(from).max(1);
    // Counters per (description, bucket)
    let mut per_desc: std::collections::BTreeMap<String, Vec<i64>> = Default::default();
    // Only "Merge duplicates": the precomputed counts minus the duplicates' events.
    let dedupe_only = ev.artifacts.clauses.len() == 1 && query::is_dedupe(&ev.artifacts.clauses[0]);
    if ev.simple() || dedupe_only {
        let scope = query::scope_ids(&base, &st.catalog);
        let keep: std::collections::HashSet<i64> =
            d.fields_in(scope.as_deref()).map(|f| f.id).collect();
        let bounds = crate::derived::bounds(from, span, buckets);
        let mut live =
            c.prepare_cached("SELECT f, count(*) FROM events WHERE t >= ?1 AND t < ?2 GROUP BY f")?;
        let per =
            crate::derived::bucket_counts(c, 1, &bounds, &|s| keep.contains(&s), &mut |a, b| {
                live.query_map(rusqlite::params![a, b], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()
            })?;
        for (i, m) in per.iter().enumerate() {
            for (f, n) in m {
                if *n == 0 {
                    continue;
                }
                let Some(field) = d.field(*f) else { continue };
                per_desc
                    .entry(field.description_id.clone())
                    .or_insert_with(|| vec![0; buckets as usize])[i] += n;
            }
        }
        if dedupe_only {
            for (f, ts) in d.dup_events(c)? {
                let Some(field) = d.field(*f).filter(|_| keep.contains(f)) else {
                    continue;
                };
                let Some(lane) = per_desc.get_mut(&field.description_id) else {
                    continue;
                };
                for &t in ts {
                    if t >= from && t < to {
                        let b = (((t - from) as i128 * buckets as i128) / span as i128) as usize;
                        if let Some(n) = lane.get_mut(b) {
                            *n = (*n - 1).max(0);
                        }
                    }
                }
            }
            // Descriptions whose events were all duplicates: no lane of their own.
            per_desc.retain(|_, v| v.iter().any(|&n| n > 0));
        }
    } else {
        let counts = grouped_event_counts(
            c,
            st,
            p,
            d,
            &ev,
            &format!("((e.t - ({from})) * {buckets}) / {span}"),
            &format!(" AND e.t >= {from} AND e.t < {to}"),
        )?;
        for ((b, desc), n) in counts {
            if (0..buckets).contains(&b) {
                per_desc
                    .entry(desc)
                    .or_insert_with(|| vec![0; buckets as usize])[b as usize] += n;
            }
        }
    }
    let mut lanes: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    for (desc, counts) in per_desc {
        let group = st.catalog.get(&desc).map(|e| e.group()).unwrap_or("other");
        let arr = lanes
            .entry(group.to_string())
            .or_insert_with(|| vec![0; buckets as usize]);
        for (i, n) in counts.into_iter().enumerate() {
            if let Some(slot) = arr.get_mut(i) {
                *slot += n;
            }
        }
    }
    let out = Lanes {
        from,
        to,
        buckets,
        min,
        max,
        lanes,
    }
    .json();
    st.cache.put(key, out.clone());
    Ok(out)
}

pub(crate) async fn timeline_lanes(
    State(st): State<StoreRef>,
    Query(p): Query<Params>,
) -> ApiResult<Json<J>> {
    with_store(&st, move |s| Ok(Json(s.timeline_lanes(&p)?))).await
}

/// `GET /api/timeline?bucket=hour|day&from=&to=`: counts per bucket and description file over
/// all datetime fields of the timeline (milliseconds, UTC buckets).
pub fn timeline_json(c: &Connection, st: &AppState, p: &Params) -> ApiResult<J> {
    if let Some(d) = &st.derived {
        return timeline_derived(c, st, d, p);
    }

    let bucket = match p.get("bucket").map(String::as_str) {
        Some("hour") => ("hour", 3_600_000i64),
        Some("day") | None => ("day", 86_400_000i64),
        Some(_) => return Err(ApiError::bad("bucket: hour or day")),
    };
    let (union, uv) = query::events_union(&without(p, &["from", "to"]), &st.catalog);
    let range = query::events_range(p, &st.catalog);
    let mut values = uv;
    values.extend(range.values.iter().cloned());
    let b = bucket.1;
    let rows = load(
        c,
        &format!(
            "SELECT ((e.t - ((e.t % {b}) + {b}) % {b})) AS bt, a.description_id, count(*) FROM {union} JOIN artifacts a ON a.id = e.id \
             WHERE {} GROUP BY 1, 2 ORDER BY 1, 2",
            range.sql()
        ),
        &values,
        |r| {
            Ok(TimelineCount {
                t: int_lossy(r, 0),
                description_id: text_lossy(r, 1).unwrap_or_default(),
                count: int_lossy(r, 2),
            })
        },
    )?;
    Ok(TimelineCounts::json(bucket.0, rows))
}

/// Counts per hour or day from `time_counts` (schema 5); the first and last slot can be cut by
/// the time range and are counted live. With filters on artifacts via `events`.
pub(crate) fn timeline_derived(
    c: &Connection,
    st: &AppState,
    d: &crate::derived::Derived,
    p: &Params,
) -> ApiResult<J> {
    let bucket = match p.get("bucket").map(String::as_str) {
        Some("hour") => ("hour", 3_600_000i64),
        Some("day") | None => ("day", 86_400_000i64),
        Some(_) => return Err(ApiError::bad("bucket: hour or day")),
    };
    let b = bucket.1;
    let ev = query::events_derived(p, &st.catalog, d, true, true);
    let (from_sql, wsql, wv) = ev.from_where("");
    if !ev.simple() {
        let counts = grouped_event_counts(
            c,
            st,
            p,
            d,
            &ev,
            &format!("((e.t - ((e.t % {b}) + {b}) % {b}))"),
            "",
        )?;
        return Ok(TimelineCounts::from_map(bucket.0, counts));
    }
    let edge = |dir: &str| -> ApiResult<Option<i64>> {
        Ok(crate::derived::opt_i64(
            c,
            &format!("SELECT e.t FROM {from_sql} WHERE {wsql} ORDER BY e.t {dir} LIMIT 1"),
            &wv,
        )?)
    };
    let mut counts: std::collections::BTreeMap<(i64, String), i64> = Default::default();
    if let (Some(first_t), Some(last_t)) = (edge("ASC")?, edge("DESC")?) {
        // Fields in scope, with a matching label.
        let scope = query::scope_ids(p, &st.catalog);
        let labelled: Option<std::collections::HashSet<i64>> =
            match p.get("f.field").map(|v| v.trim()).filter(|v| !v.is_empty()) {
                Some(v) => Some(
                    c.prepare("SELECT id FROM event_fields WHERE label LIKE ?1 ESCAPE '\\'")?
                        .query_map([query::like_value(v)], |r| r.get::<_, i64>(0))?
                        .collect::<Result<_, _>>()?,
                ),
                None => None,
            };
        let fields: std::collections::HashSet<i64> = d
            .fields_in(scope.as_deref())
            .filter(|f| labelled.as_ref().is_none_or(|m| m.contains(&f.id)))
            .map(|f| f.id)
            .collect();
        // Time range from `from`/`to` and `f.ts` (half-open).
        let mut lo = query::param_ms(p, "from").unwrap_or(i64::MIN);
        let mut hi = query::param_ms(p, "to").unwrap_or(i64::MAX);
        if let Some((x, y)) = p.get("f.ts").and_then(|v| query::parse_range(v.trim())) {
            lo = lo.max(x);
            hi = hi.min(y);
        }
        let mut add = |slot: i64, f: i64, n: i64| {
            if n > 0
                && fields.contains(&f)
                && let Some(x) = d.field(f)
            {
                *counts
                    .entry((slot * b, x.description_id.clone()))
                    .or_default() += n;
            }
        };
        let (first, last) = (first_t.div_euclid(b), last_t.div_euclid(b));
        let mut live =
            c.prepare_cached("SELECT f, count(*) FROM events WHERE t >= ?1 AND t < ?2 GROUP BY f")?;
        for slot in if first == last {
            vec![first]
        } else {
            vec![first, last]
        } {
            let (a, z) = ((slot * b).max(lo), (slot * b + b).min(hi));
            if a < z {
                for r in live.query_map(rusqlite::params![a, z], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
                })? {
                    let (f, n) = r?;
                    add(slot, f, n);
                }
            }
        }
        // In between there are only whole slots inside the time range.
        if last - first >= 2 {
            let mut level = c.prepare_cached(
                "SELECT slot, series, n FROM time_counts WHERE kind = 1 AND level = ?1 AND slot > ?2 AND slot < ?3",
            )?;
            for r in level.query_map(rusqlite::params![b, first, last], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })? {
                let (slot, f, n) = r?;
                add(slot, f, n);
            }
        }
    }
    Ok(TimelineCounts::from_map(bucket.0, counts))
}

pub(crate) async fn timeline(
    State(st): State<StoreRef>,
    Query(p): Query<Params>,
) -> ApiResult<Json<J>> {
    with_store(&st, move |s| Ok(Json(s.timeline(&p)?))).await
}
