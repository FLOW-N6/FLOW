//! Artifact lists: filters, paging, sorting (also the full sort), column values, histogram.

use super::*;

/// Upper limit for unpaged lists (messages of a conversation, map points).
pub(crate) const UNPAGED_MAX: usize = 20_000;

pub fn artifacts_page(
    c: &Connection,
    st: &AppState,
    p: &Params,
    default_limit: i64,
) -> ApiResult<J> {
    let w = query::artifact_where(p, &st.catalog, query::ALL);
    let (offset, limit) = query::paging(p, default_limit);
    let with_total = include_total(p);
    let take = if with_total { limit } else { limit + 1 };
    // Count first (cache): behind the end there is nothing to look for (otherwise a list without
    // hits would run over the whole index), and the hit density chooses the way to the page.
    let known = if with_total {
        Some(artifact_count(c, st, p, &w)?)
    } else {
        None
    };
    let mut ids = if known.is_some_and(|total| total <= offset) {
        vec![]
    } else {
        cached_page_ids(st, p, offset, take, || {
            artifact_ids(c, st, p, &w, offset, take, known)
        })?
    };
    let (total, has_more) = match known {
        Some(total) => (total, offset + (ids.len() as i64) < total),
        None => (-1, ids.len() as i64 > limit),
    };
    ids.truncate(limit as usize);
    let rows = ordered_rows(c, st, &ids)?;
    Ok(
        json!({ "total": total, "offset": offset, "limit": limit, "hasMore": has_more, "rows": rows }),
    )
}

/// Position of record `id` in the list of the filters `p` (`/api/artifacts/position`): the map
/// moves the list to the record clicked on it (G15). Counted with the list's own filter, for the
/// orders by time (the default, time descending, and time ascending): the rows before it in that
/// order. `index: null` when the record is not in the list or the list has another order.
pub fn artifact_position_json(c: &Connection, st: &AppState, p: &Params) -> ApiResult<J> {
    let Some(id) = p.get("id").and_then(|v| v.parse::<i64>().ok()) else {
        return Err(ApiError::bad("id is missing"));
    };
    let mut q = p.clone();
    for k in ["id", "offset", "limit", "includeTotal"] {
        q.remove(k);
    }
    let asc = match query::sort_key(&q) {
        None | Some(("ts", true)) => false,
        Some(("ts", false)) => true,
        _ => return Ok(json!({ "index": null })),
    };
    let w = query::artifact_where(&q, &st.catalog, query::ALL);
    let from = from_for(&[&w.sql()]);
    let wsql = w.sql();
    let mut values = w.values.clone();
    values.push(Value::Integer(id));
    // The record itself, under the same filter (otherwise it is not in the list).
    let ts: Option<Option<i64>> = c
        .query_row(
            &format!("SELECT a.ts FROM {from} WHERE {wsql} AND a.id = ?"),
            params_from_iter(values.iter()),
            |r| r.get(0),
        )
        .optional()?;
    let Some(ts) = ts else {
        return Ok(json!({ "index": null }));
    };
    // Rows before it: time descending puts empty times last (`a.ts DESC, a.id DESC`), time
    // ascending as well (`a.ts IS NULL, a.ts ASC, a.id ASC`).
    let (before, extra): (&str, Vec<Value>) = match (ts, asc) {
        (Some(t), false) => (
            "(a.ts > ? OR (a.ts = ? AND a.id > ?))",
            vec![Value::Integer(t), Value::Integer(t), Value::Integer(id)],
        ),
        (Some(t), true) => (
            "(a.ts < ? OR (a.ts = ? AND a.id < ?))",
            vec![Value::Integer(t), Value::Integer(t), Value::Integer(id)],
        ),
        (None, false) => ("(a.ts IS NOT NULL OR a.id > ?)", vec![Value::Integer(id)]),
        (None, true) => ("(a.ts IS NOT NULL OR a.id < ?)", vec![Value::Integer(id)]),
    };
    let mut values = w.values.clone();
    values.extend(extra);
    let index = count(
        c,
        &format!("SELECT count(*) FROM {from} WHERE {wsql} AND {before}"),
        &values,
    )?;
    Ok(json!({ "index": index }))
}

/// Records folded away by "each file once" (`fileOnce=1`) and duplicate groups (`dedupe=1`) under
/// the same filters: the count without these two minus the count with them. The examiner sees
/// "N records (M folded)" and knows rows are hidden behind others. Both counts go through
/// [`artifact_count`] (counters, precomputed `duplicates`/`file_once`, count cache): the one with
/// folding is the list's own total and usually cached already. `folded: 0` without folding.
pub fn folded_json(c: &Connection, st: &AppState, p: &Params) -> ApiResult<J> {
    let on = |k: &str| p.get(k).map(String::as_str) == Some("1");
    if !on("dedupe") && !on("fileOnce") {
        return Ok(json!({ "folded": 0 }));
    }
    let mut p = p.clone();
    for k in ["offset", "limit", "sort", "includeTotal"] {
        p.remove(k);
    }
    let w = query::artifact_where(&p, &st.catalog, query::ALL);
    let shown = artifact_count(c, st, &p, &w)?;
    let mut all = p.clone();
    all.remove("dedupe");
    all.remove("fileOnce");
    let w_all = query::artifact_where(&all, &st.catalog, query::ALL);
    let total = artifact_count(c, st, &all, &w_all)?;
    Ok(json!({ "folded": (total - shown).max(0), "total": total }))
}

/// IDs of a list page through the cache when computing them took a while: sorts without an
/// index (`sha256`, `summary`, `data` fields) read every record for each page, also when the
/// same page is asked for again (back in the browser, another tab, re-render). Keyed by all
/// request parameters (the same request gives the same page) and the revision.
pub(crate) fn cached_page_ids(
    st: &AppState,
    p: &Params,
    offset: i64,
    take: i64,
    compute: impl FnOnce() -> ApiResult<Vec<i64>>,
) -> ApiResult<Vec<i64>> {
    let mut params: Vec<(&String, &String)> = p.iter().collect();
    params.sort_unstable();
    let key = crate::cache::key(
        params_revision(st, p),
        &format!("page-ids {offset} {take} {params:?}"),
        &[],
    );
    let cached = || match st.cache.get(&key) {
        Some(J::Array(ids)) => Some(ids.iter().filter_map(J::as_i64).collect::<Vec<i64>>()),
        _ => None,
    };
    if let Some(ids) = cached() {
        return Ok(ids);
    }
    // Identical requests at the same time (a sort without an index reads every record) wait
    // for the first one instead of each reading everything again.
    match st.cache.lead(&key, &request_cancelled) {
        crate::cache::Lead::Leader(flight) => {
            let started = std::time::Instant::now();
            let ids = compute()?;
            if started.elapsed() >= PAGE_CACHE_MIN || flight.awaited() {
                st.cache.put(key.clone(), json!(ids));
            }
            Ok(ids)
        }
        crate::cache::Lead::Waited => match cached() {
            Some(ids) => Ok(ids),
            None => compute(),
        },
        crate::cache::Lead::GaveUp => compute(),
    }
}

/// Pages that took at least this long are kept by [`cached_page_ids`].
pub(crate) const PAGE_CACHE_MIN: std::time::Duration = std::time::Duration::from_millis(50);

/// Only scope (description, category, group), otherwise no filter, not even a time range.
/// "Each file once" counts as a filter: its clause is only built together with the scope, so
/// the scope-less check below does not see it (a sort by type or path then listed the folded
/// records although the total left them out).
pub(crate) fn scope_only(p: &Params, cat: &CaseCatalog) -> bool {
    query::artifact_where(
        p,
        cat,
        Opts {
            scope: false,
            range: true,
            columns: true,
            events: false,
        },
    )
    .clauses
    .is_empty()
        && (p.get("fileOnce").map(String::as_str) != Some("1")
            || !query::artifact_where(p, cat, query::ALL)
                .clauses
                .iter()
                .any(|c| query::is_file_once(c)))
}

/// `w` has "Each file once" in its live form although the case has the precomputed table: the
/// clause filters on its own, no counter knows it. Without the table (older case files) the totals
/// leave it out (ADR 0067).
fn file_once_live(st: &AppState, w: &Sql) -> bool {
    st.catalog.file_once_table
        && w.clauses
            .iter()
            .any(|c| query::is_file_once(c) && !c.contains("FROM file_once fz"))
}

/// Number of artifacts for the filter. Without filter (scope only) from the counters (schema 5).
pub(crate) fn artifact_count(c: &Connection, st: &AppState, p: &Params, w: &Sql) -> ApiResult<i64> {
    // "Each file once": the shortcuts via the counters do not know it. Precomputed and otherwise
    // at most "Merge duplicates" or exhibits: count without it minus the hidden ones.
    if let Some(fc) = w.clauses.iter().find(|c| query::is_file_once(c)) {
        let mut q = p.clone();
        q.remove("fileOnce");
        let mut bare = q.clone();
        bare.remove("dedupe");
        bare.remove("sources");
        // The folder filter (ADR 0069) holds or fails for all views of a file alike.
        for k in ["folders", "foldersMode", "foldersRecursive"] {
            bare.remove(k);
        }
        let without: Sql = {
            let mut x = Sql::default();
            for (cl, _) in w.clauses.iter().zip(0..) {
                if !query::is_file_once(cl) {
                    x.clauses.push(cl.clone());
                }
            }
            x.values = w.values.clone();
            x
        };
        let precomputed = fc.contains("FROM file_once fz");
        if precomputed
            && fc_values_free(w)
            && crate::folders::by_id(p, &st.catalog)
            && sources_by_id(p, &st.catalog)
            && query::artifact_where(&bare, &st.catalog, query::ALL)
                .clauses
                .is_empty()
        {
            let base = artifact_count(c, st, &q, &without)?;
            let bit = if query::has_dedupe(w) { 2 } else { 1 };
            let mut sql = format!("SELECT count(*) FROM file_once fz WHERE fz.mask & {bit}");
            if let Some(ranges) = query::source_id_ranges(p, &st.catalog) {
                let parts: Vec<String> = ranges
                    .iter()
                    .map(|(lo, hi)| format!("fz.artifact_id BETWEEN {lo} AND {hi}"))
                    .collect();
                sql.push_str(&format!(" AND ({})", parts.join(" OR ")));
            }
            let mut folder = Sql::default();
            crate::folders::push_clause(&mut folder, p, &st.catalog, "fz.artifact_id", None, false);
            for cl in &folder.clauses {
                sql.push_str(&format!(" AND {cl}"));
            }
            let hidden = cached_count(c, st, &sql, &folder.values)?;
            return Ok((base - hidden).max(0));
        }
        // Count exactly with further filters. Without the table (older case files) the previous
        // way stays; counted live it cost minutes with millions of records.
        if precomputed {
            let scope = query::scope_ids(p, &st.catalog);
            return artifact_count_sql(c, st, p, scope.as_deref(), w);
        }
    }
    // Live clause of "Each file once" in a case with the table (it has further filters): counted
    // as it is below, the counters do not know it.
    let once_live = file_once_live(st, w);
    if let Some(d) = &st.derived
        && !once_live
        && !query::has_range(p)
    {
        // The "Carving" filter (ADR 0028) is counted too when the layout of the carved artifacts
        // is known: counters minus (or only) the carved ones in scope.
        let carved = query::carved_mode(p).zip(query::carved_index(&st.catalog));
        let unfiltered;
        let p = match carved {
            Some(_) => {
                unfiltered = query::without_carved(p);
                &unfiltered
            }
            None => p,
        };
        let rest = query::artifact_where(
            p,
            &st.catalog,
            Opts {
                scope: false,
                range: false,
                columns: true,
                events: false,
            },
        );
        let scope = query::scope_ids(p, &st.catalog);
        // Only scope and sources (case index): sum of the jobs in the ID ranges.
        if carved.is_none()
            && let Some(ranges) = query::source_id_ranges(p, &st.catalog)
        {
            let mut q = p.clone();
            q.remove("sources");
            let others = query::artifact_where(
                &q,
                &st.catalog,
                Opts {
                    scope: false,
                    range: false,
                    columns: true,
                    events: false,
                },
            );
            // With "Merge duplicates" too: minus the precomputed duplicates in the ranges (a
            // range read of `duplicates`; counting the exhibit's records took seconds).
            let dedupe = query::has_dedupe(&others);
            if query::without_dedupe(&others).clauses.is_empty() {
                let in_scope = |id: &str| scope.as_ref().is_none_or(|s| s.iter().any(|x| x == id));
                let mut n: i64 = d
                    .segments(c)?
                    .iter()
                    .filter(|s| in_scope(&s.description_id))
                    .filter(|s| {
                        ranges
                            .iter()
                            .any(|&(lo, hi)| s.min_id >= lo && s.max_id <= hi)
                    })
                    .map(|s| s.n)
                    .sum();
                if dedupe {
                    let parts: Vec<String> = ranges
                        .iter()
                        .map(|(lo, hi)| format!("dup.artifact_id BETWEEN {lo} AND {hi}"))
                        .collect();
                    let mut sql = "SELECT count(*) FROM duplicates dup".to_string();
                    let mut values = vec![];
                    let mut clauses = vec![format!("({})", parts.join(" OR "))];
                    if let Some(sc) = &scope {
                        sql.push_str(" JOIN artifacts a ON a.id = dup.artifact_id");
                        clauses.push("a.description_id IN (SELECT value FROM json_each(?))".into());
                        values.push(Value::Text(serde_json::to_string(sc).unwrap_or_default()));
                    }
                    sql.push_str(&format!(" WHERE {}", clauses.join(" AND ")));
                    n -= cached_count(c, st, &sql, &values)?;
                }
                return Ok(n.max(0));
            }
        }
        // Only scope and the folder filter (ADR 0069), possibly with "Merge duplicates": sum of
        // the jobs in (or outside) its ID ranges, minus the precomputed duplicates there.
        if carved.is_none()
            && let Some((include, ranges)) = crate::folders::id_ranges(p, &st.catalog)
        {
            let mut q = p.clone();
            for k in ["folders", "foldersMode", "foldersRecursive"] {
                q.remove(k);
            }
            let others = query::artifact_where(
                &q,
                &st.catalog,
                Opts {
                    scope: false,
                    range: false,
                    columns: true,
                    events: false,
                },
            );
            let dedupe = query::has_dedupe(&others);
            if query::without_dedupe(&others).clauses.is_empty() {
                let in_scope = |id: &str| scope.as_ref().is_none_or(|s| s.iter().any(|x| x == id));
                let mut n =
                    crate::folders::segment_count(d.segments(c)?, &ranges, include, in_scope);
                if dedupe {
                    let mut f = Sql::default();
                    crate::folders::push_clause(
                        &mut f,
                        p,
                        &st.catalog,
                        "dup.artifact_id",
                        None,
                        false,
                    );
                    let mut sql = "SELECT count(*) FROM duplicates dup".to_string();
                    let mut values = f.values;
                    let mut clauses = f.clauses;
                    if let Some(sc) = &scope {
                        sql.push_str(" JOIN artifacts a ON a.id = dup.artifact_id");
                        clauses.push("a.description_id IN (SELECT value FROM json_each(?))".into());
                        values.push(Value::Text(serde_json::to_string(sc).unwrap_or_default()));
                    }
                    if !clauses.is_empty() {
                        sql.push_str(&format!(" WHERE {}", clauses.join(" AND ")));
                    }
                    n -= cached_count(c, st, &sql, &values)?;
                }
                return Ok(n.max(0));
            }
        }
        // Merge duplicates alone (schema 8): counters minus the precomputed duplicates.
        if carved.is_none()
            && query::has_dedupe(&rest)
            && query::without_dedupe(&rest).clauses.is_empty()
            && d.stats_in(scope.as_deref()).all(|s| s.duplicates.is_some())
        {
            return Ok(d
                .stats_in(scope.as_deref())
                .map(|s| s.n - s.duplicates.map_or(0, |x| x.0))
                .sum());
        }
        // A negated annotation or list filter alone ("without tag", "without comment", …):
        // counters minus the few records that have one (index lookups by record key) instead of
        // checking every record.
        // `NOT IN` also leaves out records without a key: only when there are none (the usual
        // case since schema 4).
        if carved.is_none()
            && rest.clauses.len() == 1
            && rest.clauses[0].starts_with("a.record_key NOT IN (")
            && cached_count(
                c,
                st,
                "SELECT count(*) FROM artifacts WHERE record_key IS NULL",
                &[],
            )? == 0
            && let Some(pos) = w.clauses.iter().position(|cl| *cl == rest.clauses[0])
        {
            let mut with = w.clone();
            with.clauses[pos] =
                rest.clauses[0].replacen("a.record_key NOT IN (", "a.record_key IN (", 1);
            let having = cached_count(
                c,
                st,
                &format!("SELECT count(*) FROM artifacts a WHERE {}", with.sql()),
                &with.values,
            )?;
            let all: i64 = d.stats_in(scope.as_deref()).map(|s| s.n).sum();
            return Ok((all - having).max(0));
        }
        // "With media" alone (or with "Merge duplicates"): from `media_sets`, which counts the
        // records with linked media per description and duplicate flag.
        if carved.is_none()
            && let Some(sets) = &d.media_sets
            && query::without_dedupe(&rest).clauses == [query::HAS_MEDIA]
        {
            let dedupe = query::has_dedupe(&rest);
            return Ok(sets
                .iter()
                .filter(|m| !(dedupe && m.dup))
                .filter(|m| scope.as_ref().is_none_or(|s| s.contains(&m.description_id)))
                .map(|m| m.n)
                .sum());
        }
        // Only "with errors" or "only deleted": also from the counters. The filter alone may
        // carry its narrowing to the affected descriptions (`a.description_id IN (…)`), which
        // the counters imply: compared with what the filter alone produces.
        let alone = |k: &str| {
            let mut q = Params::new();
            q.insert(k.into(), "only".into());
            let x = query::artifact_where(
                &q,
                &st.catalog,
                Opts {
                    scope: false,
                    range: false,
                    columns: true,
                    events: false,
                },
            );
            rest.clauses == x.clauses && rest.values == x.values
        };
        if carved.is_none()
            && (rest.clauses == ["a.error IS NOT NULL"]
                || rest
                    .clauses
                    .last()
                    .is_some_and(|c| c == "a.error IS NOT NULL")
                    && alone("errors"))
        {
            return Ok(d.stats_in(scope.as_deref()).map(|s| s.errors).sum());
        }
        if carved.is_none()
            && (rest.clauses == [query::DELETED]
                || rest.clauses.last().is_some_and(|c| c == query::DELETED) && alone("deleted"))
            && d.stats_in(scope.as_deref()).all(|s| s.deleted.is_some())
        {
            return Ok(d
                .stats_in(scope.as_deref())
                .map(|s| s.deleted.unwrap_or(0))
                .sum());
        }
        let stats = d.stats_in(scope.as_deref());
        let timed = rest.clauses == ["a.ts IS NOT NULL"];
        if rest.clauses.is_empty() || timed {
            let all: i64 = stats.map(|s| if timed { s.timed } else { s.n }).sum();
            return Ok(match carved {
                Some((mode, ix)) => ix.counts_in(scope.as_deref()).apply(mode, all, timed),
                None => all,
            });
        }
    }
    // Full text and "Carving" filter (ADR 0028): hits outside or inside the ID ranges of the
    // carved artifacts, counted directly in the full-text index.
    if w.clauses.len() == 2
        && w.clauses[0].starts_with("a.id IN (SELECT rowid FROM artifacts_fts")
        && let Some((mode, ix)) = query::carved_mode(p).zip(query::carved_index(&st.catalog))
        && let Some(rowids) = ix.rowid_clause(mode)
        && ix.clause(mode, false).as_deref() == Some(w.clauses[1].as_str())
    {
        return cached_count(
            c,
            st,
            &format!("SELECT count(*) FROM artifacts_fts WHERE artifacts_fts MATCH ? AND {rowids}"),
            &w.values,
        );
    }
    // Full text only: each hit is exactly one artifact (FTS content is `artifacts`).
    if w.clauses.len() == 1 && w.clauses[0].starts_with("a.id IN (SELECT rowid FROM artifacts_fts")
    {
        return cached_count(
            c,
            st,
            "SELECT count(*) FROM artifacts_fts WHERE artifacts_fts MATCH ?",
            &w.values,
        );
    }
    // "Merge duplicates" with other filters: the count without it minus the matching duplicates.
    if let Some(apart) = dedupe_apart(c, st, p, w)? {
        let all = artifact_count(c, st, &apart.params, &apart.rest)?;
        if apart.candidates.is_empty() || all == 0 {
            return Ok(all);
        }
        let (sql, values) = apart.left_out_sql(c, st, "count(*)", "")?;
        return Ok((all - cached_count(c, st, &sql, &values)?).max(0));
    }
    let scope = query::scope_ids(p, &st.catalog);
    artifact_count_sql(c, st, p, scope.as_deref(), w)
}

/// The "Sources" filter in `p` (if any) is given by ID ranges alone: otherwise the hidden
/// records of "Each file once" cannot be restricted to it (an exhibit without a range is matched
/// by path).
pub(crate) fn sources_by_id(p: &Params, cat: &crate::catalog::CaseCatalog) -> bool {
    let mut only = Params::new();
    if let Some(v) = p.get("sources") {
        only.insert("sources".into(), v.clone());
    }
    query::artifact_where(&only, cat, query::ALL)
        .clauses
        .is_empty()
        || query::source_id_ranges(p, cat).is_some()
}

/// The precomputed clause "Each file once" binds no values; `w.values` then belong entirely to
/// the other clauses (the count without it may take them over).
pub(crate) fn fc_values_free(w: &Sql) -> bool {
    w.clauses
        .iter()
        .filter(|c| query::is_file_once(c))
        .all(|c| !c.contains('?'))
}

/// At most this many candidates are subtracted as a JSON list ([`dedupe_apart`]).
pub(crate) const DUP_APART_MAX: usize = 50_000;

/// "Merge duplicates" taken apart from the other filters ([`dedupe_apart`]).
pub(crate) struct Apart<'a> {
    /// The parameters without `dedupe`.
    pub(crate) params: Params,
    /// The clauses without the duplicate clause.
    pub(crate) rest: Sql,
    /// The duplicate clause with its values.
    pub(crate) clause: Sql,
    /// The only records the clause can leave out, ascending.
    pub(crate) candidates: &'a [i64],
}

impl Apart<'_> {
    /// `SELECT {cols} …` over the candidates that satisfy the other filters but are left out by
    /// the duplicate clause (few rows: driven by the list), with its values. A search in it is
    /// answered from the few duplicate-group members that match ([`members_matching`]): SQLite
    /// would otherwise collect every hit of the search first (seconds for a short word).
    pub(crate) fn left_out_sql(
        &self,
        c: &Connection,
        st: &AppState,
        cols: &str,
        tail: &str,
    ) -> ApiResult<(String, Vec<Value>)> {
        let mut text = format!("{} AND NOT ({})", self.rest.sql(), self.clause.sql());
        let mut values: Vec<Value> = self.rest.values.clone();
        values.extend(self.clause.values.iter().cloned());
        let search = |t: &str| {
            format!("{t}.id IN (SELECT rowid FROM artifacts_fts WHERE artifacts_fts MATCH ?)")
        };
        let mut out = String::with_capacity(text.len());
        let mut at = 0usize;
        loop {
            let next = ["a", "b"]
                .iter()
                .filter_map(|t| text.find(&search(t)).map(|i| (i, *t)))
                .min();
            let Some((i, t)) = next else {
                out.push_str(&text);
                break;
            };
            at += text[..i].matches('?').count();
            out.push_str(&text[..i]);
            out.push_str(&format!("{t}.id IN (SELECT value FROM json_each(?))"));
            if let Some(Value::Text(q)) = values.get(at).cloned() {
                values[at] = Value::Text(members_matching(c, st, &q, self.candidates)?);
            }
            at += 1;
            text = text[i + search(t).len()..].to_string();
        }
        let join = if query::refs(&out, "s") {
            " CROSS JOIN source_files s ON s.id = a.source_file_id"
        } else {
            ""
        };
        let mut all = vec![Value::Text(
            serde_json::to_string(self.candidates).unwrap_or_else(|_| "[]".into()),
        )];
        all.extend(values);
        Ok((
            format!(
                "SELECT {cols} FROM json_each(?) dj CROSS JOIN artifacts a ON a.id = dj.value{join} \
                 WHERE {out}{tail}"
            ),
            all,
        ))
    }
}

/// The records of duplicate groups (and the `candidates`) that the full-text search `q` finds, as
/// a JSON array: one pass over the hits of the search, kept per search and revision.
fn members_matching(
    c: &Connection,
    st: &AppState,
    q: &str,
    candidates: &[i64],
) -> ApiResult<String> {
    let key = st.cache_key("dup-members-matching", &[Value::Text(q.to_string())]);
    if let Some(J::String(s)) = st.cache.get(&key) {
        return Ok(s);
    }
    let mut members: std::collections::HashSet<i64> = candidates.iter().copied().collect();
    if st.catalog.dup_groups {
        let mut stmt = c.prepare("SELECT artifact_id FROM dup_groups")?;
        for id in stmt.query_map([], |r| r.get::<_, i64>(0))? {
            members.insert(id?);
        }
    }
    let mut stmt = c.prepare("SELECT rowid FROM artifacts_fts WHERE artifacts_fts MATCH ?1")?;
    let mut hits = vec![];
    for id in stmt.query_map([q], |r| r.get::<_, i64>(0))? {
        let id = id?;
        if members.contains(&id) {
            hits.push(id);
        }
    }
    let s = serde_json::to_string(&hits).unwrap_or_else(|_| "[]".into());
    st.cache.put(key, J::String(s.clone()));
    Ok(s)
}

/// "Merge duplicates" together with other filters, e.g. a search: checking the duplicate clause
/// ([`query::DEDUPE`], or [`query::DEDUPE_PER_FILTER`] with filters, ADR 0072) for every hit
/// doubled the time of a broad search (millions of hits, a handful of duplicates). The clause can
/// only leave out a few known records (the duplicates, or the records ranked after another one
/// of their group): counts, tree and histogram are computed without it and the candidates it
/// leaves out are taken off afterwards. `None` without the clause, with many candidates or when
/// "Each file once" depends on it.
pub(crate) fn dedupe_apart<'a>(
    c: &Connection,
    st: &'a AppState,
    p: &Params,
    w: &Sql,
) -> ApiResult<Option<Apart<'a>>> {
    let Some(d) = &st.derived else {
        return Ok(None);
    };
    if w.clauses.iter().any(|cl| query::is_file_once(cl)) {
        return Ok(None);
    }
    let Some(at) = w
        .clauses
        .iter()
        .position(|cl| cl == query::DEDUPE || cl.starts_with(query::DEDUPE_PER_FILTER))
    else {
        return Ok(None);
    };
    // Values per clause, in order (a `?` inside a literal would shift them: then not).
    let mut from = 0usize;
    let mut slices = Vec::with_capacity(w.clauses.len());
    for cl in &w.clauses {
        let n = cl.matches('?').count();
        slices.push((from, n));
        from += n;
    }
    if from != w.values.len() {
        return Ok(None);
    }
    let candidates = if w.clauses[at] == query::DEDUPE {
        d.dup_ids(c)?
    } else {
        d.dup_group_ids(c)?
    };
    let Some(candidates) = candidates.filter(|ids| ids.len() <= DUP_APART_MAX) else {
        return Ok(None);
    };
    let mut rest = Sql::default();
    let mut clause = Sql::default();
    for (k, cl) in w.clauses.iter().enumerate() {
        let (f, n) = slices[k];
        let values = w.values[f..f + n].to_vec();
        if k == at {
            clause.push(cl.clone(), values);
        } else {
            rest.push(cl.clone(), values);
        }
    }
    let mut params = p.clone();
    params.remove("dedupe");
    Ok(Some(Apart {
        params,
        rest,
        clause,
        candidates,
    }))
}

/// Page via a split query ([`scan_page`]) when the list has to read every row (sorting by a
/// field from `data`, expensive filter with few hits). `None`: the previous way is better or
/// required.
#[allow(clippy::too_many_arguments)]
pub(crate) fn scan_page_ids(
    c: &Connection,
    st: &AppState,
    p: &Params,
    w: &Sql,
    sort: Option<(&str, bool)>,
    offset: i64,
    take: i64,
    known_total: Option<i64>,
) -> ApiResult<Option<Vec<i64>>> {
    if offset.saturating_add(take) > SCAN_PAGE_MAX {
        return Ok(None);
    }
    // By time the index reads in list order and stops after the page: faster when the hits are
    // dense (known count; an index step costs about three times a row in the pass, which is
    // spread over the helpers) or the full text provides the set.
    if matches!(sort, None | Some(("ts", _)))
        && (w.clauses.iter().any(|c| c == FTS_CLAUSE)
            || known_total.is_some_and(|n| n >= 2 * scan_workers() as i64 * (offset + take)))
    {
        return Ok(None);
    }
    // Fields from `data` are sorted by [`scan_sorted`].
    if sort.is_some_and(|(k, _)| data_sort_key(k)) {
        return Ok(None);
    }
    let (order, ov) = query::order_by(p, false, &st.catalog);
    let scope = query::scope_ids(p, &st.catalog);
    let Some(scan) = scan_plan(c, st, p, scope.as_deref(), w, &order, false)? else {
        return Ok(None);
    };
    Ok(Some(scan_page(c, st, &scan, w, &order, &ov, offset, take)?))
}

/// Everything a background pass ([`crate::full_sort`]) needs for the full order of a
/// data-field sort.
pub(crate) struct FullSort {
    /// Key in [`crate::cache::IdLists`] (contains the revision).
    pub(crate) key: String,
    pub(crate) scan: Option<Scan>,
    pub(crate) w: Sql,
    pub(crate) expr: String,
    pub(crate) ev: Vec<Value>,
    pub(crate) desc: bool,
    /// Unsplit query of the whole order and its values.
    pub(crate) base: String,
    pub(crate) values: Vec<Value>,
}

/// Starts the background pass for the full order of `job` after its first page was served,
/// unless the order is cached, the pass already runs, or the list would not fit the cache
/// budget (`known_total`, otherwise the scan's ID ranges as upper bound).
pub(crate) fn start_full_sort(st: &AppState, job: FullSort, known_total: Option<i64>) {
    if st.id_lists.get(&job.key).is_some() {
        return;
    }
    let bound = known_total.or_else(|| {
        job.scan
            .as_ref()
            .map(|s| s.ranges.iter().map(|(lo, hi)| hi - lo + 1).sum())
    });
    // Short lists: a deep page sorts them quickly by itself.
    if bound.is_none_or(|n| n < FULL_SORT_MIN_ROWS || !crate::cache::IdLists::fits(n as usize)) {
        return;
    }
    let Some(me) = st.me.get().cloned() else {
        return;
    };
    let Some(slot) = st.full_sorts.claim(&job.key) else {
        return;
    };
    // The order depends on the sidecar only if its query reads it (tag filter …).
    let rev = st.rev_for(&job.base);
    let base = job.base.clone();
    let spawned = std::thread::Builder::new().name("full-sort".into()).spawn({
        let slot = slot.clone();
        move || {
            // Not while the user waits for something (the page that started it, or the next
            // request); the pass yields to every request ([`crate::activity`]).
            crate::activity::wait_quiet(std::time::Duration::from_millis(300), &|| {
                slot.cancelled() || slot.urgent()
            });
            if let Some(st) = me.upgrade() {
                let pace: Pace = Arc::new({
                    let (me, slot, base) = (me.clone(), slot.clone(), base.clone());
                    move || {
                        if !slot.urgent() {
                            crate::activity::wait_quiet(
                                std::time::Duration::from_millis(300),
                                &|| slot.cancelled() || slot.urgent(),
                            );
                        }
                        // Two references are this pass's own: with no other, the case was
                        // closed.
                        !slot.cancelled()
                            && me.upgrade().is_some_and(|s| {
                                s.rev_for(&base) == rev
                                    && !s.stop.load(std::sync::atomic::Ordering::Relaxed)
                                    && Arc::strong_count(&s) > 2
                            })
                    }
                });
                if pace()
                    && let Some(list) = full_sort_ids(&st, &job, &pace)
                    && pace()
                {
                    st.id_lists.put(job.key.clone(), list);
                }
            }
            if let Some(st) = me.upgrade() {
                st.full_sorts.finish(&slot);
            }
        }
    });
    if spawned.is_err() {
        st.full_sorts.finish(&slot);
    }
}

/// Asked by a background pass every few thousand rows: waits while requests run, `false` stops.
pub(crate) type Pace = Arc<dyn Fn() -> bool + Send + Sync>;

/// Below this many rows in a list no background pass is started.
pub(crate) const FULL_SORT_MIN_ROWS: i64 = 20_000;

/// The full order of `job` on own connections (not the pool's: requests keep theirs), at most
/// half of the split query's helpers. `None` on error or cancellation (`pace` false).
pub(crate) fn full_sort_ids(st: &AppState, job: &FullSort, pace: &Pace) -> Option<Vec<i64>> {
    let Some(scan) = &job.scan else {
        // Unsplit: one query; SQLite asks `pace` every million steps.
        let mut c = st.pool.connect().ok()?;
        let p = std::panic::AssertUnwindSafe(pace.clone());
        c.progress_handler(1_000_000, Some(move || !(p.0)())).ok()?;
        let ids = id_list(&c, &job.base, &job.values).ok();
        let _ = c.progress_handler(0, None::<fn() -> bool>);
        return ids;
    };
    let workers = (scan.workers / 2).clamp(1, scan.ranges.len().max(1));
    let conns: Vec<Connection> = (0..workers)
        .filter_map(|_| st.pool.connect().ok())
        .collect();
    if conns.is_empty() {
        return None;
    }
    let from = Scan::from(&format!("{} {}", job.w.sql(), job.expr));
    let mut values = job.ev.clone();
    values.extend(job.w.values.iter().cloned());
    let next = std::sync::atomic::AtomicUsize::new(0);
    let failed = std::sync::atomic::AtomicBool::new(false);
    let slots: Vec<std::sync::Mutex<Option<Keyed>>> = (0..scan.ranges.len())
        .map(|_| std::sync::Mutex::new(None))
        .collect();
    std::thread::scope(|s| {
        for conn in conns {
            let (next, failed, slots, values) = (&next, &failed, &slots, &values);
            s.spawn(move || {
                use std::sync::atomic::Ordering::Relaxed;
                loop {
                    let i = next.fetch_add(1, Relaxed);
                    if i >= scan.ranges.len() || failed.load(Relaxed) || !pace() {
                        return;
                    }
                    let r = sorted_section(
                        &conn, scan, &job.w, i, &job.expr, from, values, job.desc, None, &**pace,
                    );
                    match r {
                        Ok(part) => {
                            *slots[i].lock().unwrap_or_else(|e| e.into_inner()) = Some(part);
                        }
                        Err(_) => {
                            failed.store(true, Relaxed);
                            return;
                        }
                    }
                }
            });
        }
    });
    let parts: Option<Vec<Keyed>> = slots
        .into_iter()
        .map(|m| m.into_inner().unwrap_or_else(|e| e.into_inner()))
        .collect();
    Some(merge_sorted(parts?, job.desc, None))
}

pub(crate) fn id_list(c: &Connection, sql: &str, values: &[Value]) -> ApiResult<Vec<i64>> {
    let mut stmt = c.prepare(sql)?;
    let rows = stmt.query_map(params_from_iter(values.iter()), |r| r.get::<_, i64>(0))?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// IDs of a page in list order. First the IDs (via indexes, without `data`), then the rows.
pub(crate) fn artifact_ids(
    c: &Connection,
    st: &AppState,
    p: &Params,
    w: &Sql,
    offset: i64,
    take: i64,
    known_total: Option<i64>,
) -> ApiResult<Vec<i64>> {
    let sort = query::sort_key(p);
    // Another sort chosen: the background pass of a previous data-field sort is not needed
    // any more (lists in the default order, e.g. side panels, leave it running).
    if offset == 0 && p.contains_key("sort") && sort.is_none_or(|(k, _)| !data_sort_key(k)) {
        st.full_sorts.cancel();
    }
    // "Merge duplicates" (default in the viewer) with the ID runs below: the runs without the
    // duplicate IDs (few, held in memory) instead of `ORDER BY … OFFSET` per page.
    let dups = match &st.derived {
        Some(d)
            if (matches!(sort, Some(("description" | "path", _)))
                || query::carved_mode(p).is_some())
                && w.clauses.iter().any(|c| c == query::DEDUPE) =>
        {
            d.dup_ids(c)?
        }
        _ => None,
    };
    let undup = |p: &Params| -> Params {
        let mut p = p.clone();
        if dups.is_some() {
            p.remove("dedupe");
        }
        p
    };
    let undup_runs = |runs: crate::derived::Runs| match dups {
        Some(ids) => crate::derived::subtract_ids(&runs, ids),
        None => runs,
    };
    // "Carving" filter alone (ADR 0028) via the ID ranges of the carved artifacts.
    let carved = query::carved_mode(p).zip(query::carved_index(&st.catalog));
    if let Some((mode, ix)) = carved {
        use crate::carved::Mode;
        let rest = undup(&query::without_carved(p));
        if scope_only(&rest, &st.catalog) {
            let scope = query::scope_ids(p, &st.catalog);
            // Only carved ones, by time: they have none, so ID descending (time ascending
            // mirrors it: ID ascending, the reversed page from the other end).
            if mode == Mode::Only
                && matches!(sort, None | Some(("ts", _)))
                && let Some(runs) = ix.runs(scope.as_deref())
            {
                let runs = undup_runs(runs);
                if sort == Some(("ts", false)) {
                    let n: i64 = runs.iter().map(|r| r.1).sum();
                    let end = (n - offset).max(0);
                    let start = (end - take).max(0);
                    let mut ids = crate::derived::ids_from_runs(&runs, start, end - start);
                    ids.reverse();
                    return Ok(ids);
                }
                return Ok(crate::derived::ids_from_runs(&runs, offset, take));
            }
            // Without carved ones or without fragments, by type or path: the runs without their IDs.
            if let (
                Some(d),
                Mode::Exclude | Mode::NoFragments,
                Some((key @ ("description" | "path"), desc)),
            ) = (&st.derived, mode, sort)
                && let Some(runs) = sorted_runs(c, st, d, &rest, key, desc)?
                && let Some(runs) = ix.subtract(mode, &runs)
            {
                return Ok(crate::derived::ids_from_runs(
                    &undup_runs(runs),
                    offset,
                    take,
                ));
            }
        }
    }
    if let (Some(d), Some((key @ ("description" | "path"), desc))) = (&st.derived, sort) {
        let rest = undup(p);
        if scope_only(&rest, &st.catalog)
            && let Some(runs) = sorted_runs(c, st, d, &rest, key, desc)?
        {
            return Ok(crate::derived::ids_from_runs(
                &undup_runs(runs),
                offset,
                take,
            ));
        }
    }
    // "Merge duplicates" and "each file once" (both on by default) with nothing else but a
    // scope: the runs of the scope minus the folded records (a short precomputed list). Without
    // this a sort by type or path read every record of the case on each click (seconds).
    if let (Some(d), Some((key @ ("description" | "path"), desc))) = (&st.derived, sort)
        && query::carved_mode(p).is_none()
        && let Some(hidden_sql) = folded_ids_sql(p, w, &st.catalog)
    {
        let mut rest = p.clone();
        rest.remove("dedupe");
        rest.remove("fileOnce");
        if scope_only(&rest, &st.catalog)
            && let Some(runs) = sorted_runs(c, st, d, &rest, key, desc)?
        {
            let key = st.cache_key(&hidden_sql, &[]);
            let hidden = match st.id_lists.get(&key) {
                Some(l) => l,
                None => st.id_lists.put(key, id_list(c, &hidden_sql, &[])?),
            };
            return Ok(crate::derived::ids_from_runs_without(
                &runs, &hidden, offset, take,
            ));
        }
    }
    // Likewise with the "Sources" filter in the case index: only the jobs in the ID ranges.
    if let (Some(d), Some((key @ ("description" | "path"), desc))) = (&st.derived, sort)
        && query::carved_mode(p).is_none()
        && let Some(ranges) = query::source_id_ranges(p, &st.catalog)
    {
        let mut rest = undup(p);
        rest.remove("sources");
        if scope_only(&rest, &st.catalog)
            && let Some(runs) = sorted_runs_in(c, st, d, &rest, key, desc, Some(&ranges))?
        {
            return Ok(crate::derived::ids_from_runs(
                &undup_runs(runs),
                offset,
                take,
            ));
        }
    }
    if let Some(ids) = scan_page_ids(c, st, p, w, sort, offset, take, known_total)? {
        return Ok(ids);
    }
    if sort == Some(("ts", false)) {
        return ts_asc_ids(c, st, p, w, offset, take, known_total);
    }
    // Columns from `data` (no index): compute the key once per row, cache the whole order for
    // further pages of the same list.
    if let Some((key, desc)) = sort
        && data_sort_key(key)
        && let Some((expr, ev)) = query::column(key)
    {
        // Large scope: read the sections at the same time and sort here; the first pages
        // without holding the whole order.
        let scope = query::scope_ids(p, &st.catalog);
        let scan = scan_plan(c, st, p, scope.as_deref(), w, &expr, true)?;
        let end = offset.saturating_add(take);
        let from = from_for(&[&w.sql()]);
        let dir = if desc { "DESC" } else { "ASC" };
        let mut values = ev.clone();
        values.extend(w.values.iter().cloned());
        let base = format!(
            "WITH k AS MATERIALIZED (SELECT a.id AS id, {expr} AS v FROM {from} WHERE {}) \
             SELECT id FROM k ORDER BY (v IS NULL OR v = ''), v COLLATE NOCASE {dir}, id DESC",
            w.sql()
        );
        let key = st.cache_key(&base, &values);
        let full = FullSort {
            key: key.clone(),
            scan: scan.clone(),
            w: w.clone(),
            expr: expr.clone(),
            ev: ev.clone(),
            desc,
            base: base.clone(),
            values: values.clone(),
        };
        if let Some(scan) = &scan
            && end <= SCAN_PAGE_MAX
        {
            let ids = scan_sorted(c, st, scan, w, &expr, &ev, desc, Some(end as usize))?;
            start_full_sort(st, full, known_total);
            return Ok(ids.into_iter().skip(offset as usize).collect());
        }
        if offset == 0 {
            let ids = id_list(c, &format!("{base} LIMIT {take}"), &values)?;
            start_full_sort(st, full, known_total);
            return Ok(ids);
        }
        // The background pass for this order is running: its result instead of a second pass.
        if st.id_lists.get(&key).is_none() {
            let cancel = crate::pool::current();
            st.full_sorts
                .wait(&key, std::time::Duration::from_secs(60), &|| {
                    cancel.as_ref().is_some_and(|c| c.is_cancelled())
                });
        }
        let sort_all = || -> ApiResult<Arc<Vec<i64>>> {
            let l = match &scan {
                Some(scan) => scan_sorted(c, st, scan, w, &expr, &ev, desc, None)?,
                None => id_list(c, &base, &values)?,
            };
            Ok(st.id_lists.put(key.clone(), l))
        };
        let all = match st.id_lists.get(&key) {
            Some(l) => l,
            // One full sort at a time per order: concurrent deep pages of the same list (several
            // users, quick paging) would each hold the whole order with its sort keys in memory.
            None => match st.cache.lead(&format!("id-list {key}"), &request_cancelled) {
                crate::cache::Lead::Leader(_flight) => sort_all()?,
                crate::cache::Lead::Waited => match st.id_lists.get(&key) {
                    Some(l) => l,
                    None => sort_all()?,
                },
                crate::cache::Lead::GaveUp => sort_all()?,
            },
        };
        let from = (offset as usize).min(all.len());
        let to = (from + take as usize).min(all.len());
        return Ok(all[from..to].to_vec());
    }
    let (order, ov) = query::order_by(p, false, &st.catalog);
    let from = from_for(&[&w.sql(), &order]);
    let mut values = w.values.clone();
    values.extend(ov);
    let by_time = sort.is_none() || sort == Some(("ts", true));
    let wsql = if by_time {
        fts_hint(c, st, p, w)?
    } else {
        w.sql()
    };
    if by_time && order == "a.ts DESC, a.id DESC" {
        // Only a scope and the folding: the day counters find the page (no pass needed).
        if let Some(ids) = day_seek_ids(c, st, p, w, offset, take)? {
            return Ok(ids);
        }
        if let Some(ids) = anchored_ids(c, st, from, &wsql, &w.values, offset, take, known_total)? {
            return Ok(ids);
        }
    }
    id_list(
        c,
        &format!(
            "SELECT a.id FROM {from} WHERE {wsql} ORDER BY {order} LIMIT {take} OFFSET {offset}"
        ),
        &values,
    )
}

/// The IDs folded away by "merge duplicates" / "each file once" (ascending), when `w` holds
/// nothing else than these precomputed clauses and the clauses of the filters without them.
/// `None` if another clause is involved or nothing is folded.
pub(crate) fn folded_ids_sql(p: &Params, w: &Sql, cat: &CaseCatalog) -> Option<String> {
    let on = |k: &str| p.get(k).map(String::as_str) == Some("1");
    if !on("dedupe") && !on("fileOnce") {
        return None;
    }
    let mut rest = p.clone();
    rest.remove("dedupe");
    rest.remove("fileOnce");
    let base = query::artifact_where(&rest, cat, query::ALL);
    const FILE_ONCE: &str =
        "NOT EXISTS (SELECT 1 FROM file_once fz WHERE fz.artifact_id = a.id AND fz.mask & ";
    let mut parts = vec![];
    for cl in &w.clauses {
        if base.clauses.contains(cl) {
            continue;
        }
        if cl == query::DEDUPE {
            parts.push("SELECT artifact_id FROM duplicates".to_string());
        } else {
            let bit = cl
                .strip_prefix(FILE_ONCE)
                .and_then(|r| r.strip_suffix(')'))
                .filter(|b| !b.is_empty() && b.bytes().all(|x| x.is_ascii_digit()))?;
            parts.push(format!(
                "SELECT artifact_id FROM file_once WHERE mask & {bit}"
            ));
        }
    }
    (!parts.is_empty()).then(|| format!("{} ORDER BY 1", parts.join(" UNION ")))
}

/// Deep page of a time-sorted list via seek anchors ([`crate::anchors`]). Without anchors yet
/// (large list) their build starts in the background and `None` lets the caller use OFFSET.
#[allow(clippy::too_many_arguments)]
pub(crate) fn anchored_ids(
    c: &Connection,
    st: &AppState,
    from: &str,
    wsql: &str,
    values: &[Value],
    offset: i64,
    take: i64,
    known_total: Option<i64>,
) -> ApiResult<Option<Vec<i64>>> {
    use crate::anchors::{MIN_ROWS, STEP};
    // Pages near the start need no anchors; large lists get them as soon as someone pages.
    let large = known_total.is_none_or(|n| n >= MIN_ROWS);
    if !large || (offset < STEP && known_total.is_none_or(|n| n < 5 * MIN_ROWS)) {
        return Ok(None);
    }
    let base = format!("SELECT a.ts, a.id FROM {from} WHERE {wsql} ORDER BY a.ts DESC, a.id DESC");
    let key = st.cache_key(&base, values);
    let Some(anchors) = st.anchors.get(&key) else {
        st.anchors.start(
            key,
            || st.pool.connect().ok(),
            base,
            values.to_vec(),
            st.stop.clone(),
        );
        return Ok(None);
    };
    if offset < STEP {
        return Ok(None);
    }
    let page = |seek: crate::anchors::Seek, n: i64| -> ApiResult<Vec<i64>> {
        let mut v = values.to_vec();
        v.extend(seek.values);
        let order = if seek.timed {
            "a.ts DESC, a.id DESC"
        } else {
            "a.id DESC"
        };
        id_list(
            c,
            &format!(
                "SELECT a.id FROM {from} WHERE {wsql} AND {} ORDER BY {order} LIMIT {n} OFFSET {}",
                seek.clause, seek.skip
            ),
            &v,
        )
    };
    let seek = anchors.seek(offset);
    let timed = seek.timed;
    let mut ids = page(seek, take)?;
    if timed && (ids.len() as i64) < take {
        let rest = take - ids.len() as i64;
        ids.extend(page(anchors.seek(anchors.n_timed), rest)?);
    }
    Ok(Some(ids))
}

/// Many full-text hits: instead of looking up every hit in `artifacts` and sorting all of them,
/// SQLite reads the index `artifacts_ts` in time order and checks the hit set (`+` steers the
/// choice). Few hits: look up and sort.
pub(crate) fn fts_hint(c: &Connection, st: &AppState, p: &Params, w: &Sql) -> ApiResult<String> {
    let sql = w.sql();
    let Some(hits) = fts_hits(c, st, p)? else {
        return Ok(sql);
    };
    Ok(if hits > FTS_FEW_HITS {
        sql.replacen(
            "a.id IN (SELECT rowid FROM artifacts_fts",
            "+a.id IN (SELECT rowid FROM artifacts_fts",
            1,
        )
    } else {
        sql
    })
}

/// Time ascending, empty times last, equal time by ID ascending: the exact reverse of the
/// default order (`a.ts DESC, a.id DESC`) within the timed and the untimed block. A page is the
/// mirrored page of the default order, so the seek anchors of that order ([`anchored_ids`])
/// serve deep pages in both directions; without anchors the shorter of the two OFFSET walks.
#[allow(clippy::too_many_arguments)]
pub(crate) fn ts_asc_ids(
    c: &Connection,
    st: &AppState,
    p: &Params,
    w: &Sql,
    offset: i64,
    take: i64,
    known_total: Option<i64>,
) -> ApiResult<Vec<i64>> {
    let part = |extra: &str| {
        let mut x = Sql {
            clauses: w.clauses.clone(),
            values: w.values.clone(),
        };
        x.push(extra, vec![]);
        x
    };
    let timed = part("a.ts IS NOT NULL");
    let from = from_for(&[&w.sql()]);
    // Same WHERE text as the default order, so both share its anchors.
    let wsql = fts_hint(c, st, p, w)?;
    let n_timed = {
        let mut q = p.clone();
        q.insert("timed".into(), "1".into());
        artifact_count(c, st, &q, &timed)?
    };
    // `n` rows from position `pos` of a block with `len` rows that starts at `start` in the
    // default order; `block` is the extra clause and `asc` the order of the block ascending.
    let mirrored = |start: i64, len: i64, pos: i64, n: i64, block: &str, asc: &str| {
        let back = len - pos - n;
        if let Some(mut ids) =
            anchored_ids(c, st, from, &wsql, &w.values, start + back, n, known_total)?
            && ids.len() as i64 == n
        {
            ids.reverse();
            return Ok(ids);
        }
        let (order, skip, reverse) = if back < pos {
            (asc.replace("ASC", "DESC"), back, true)
        } else {
            (asc.to_string(), pos, false)
        };
        let mut ids = id_list(
            c,
            &format!(
                "SELECT a.id FROM {from} WHERE {wsql} AND {block} ORDER BY {order} LIMIT {n} OFFSET {skip}"
            ),
            &w.values,
        )?;
        if reverse {
            ids.reverse();
        }
        ApiResult::Ok(ids)
    };
    let mut ids = vec![];
    if offset < n_timed {
        let n = take.min(n_timed - offset);
        ids = mirrored(
            0,
            n_timed,
            offset,
            n,
            "a.ts IS NOT NULL",
            "a.ts ASC, a.id ASC",
        )?;
    }
    let rest = take - ids.len() as i64;
    if rest > 0 {
        let total = match known_total {
            Some(n) => n,
            None => artifact_count(c, st, p, w)?,
        };
        let n_untimed = (total - n_timed).max(0);
        let skip = (offset - n_timed).max(0);
        if skip < n_untimed {
            let n = rest.min(n_untimed - skip);
            ids.extend(mirrored(
                n_timed,
                n_untimed,
                skip,
                n,
                "a.ts IS NULL",
                "a.id ASC",
            )?);
        }
    }
    Ok(ids)
}

/// Sorting by type or path without filter (schema 5): the artifacts of a job (description ×
/// source file) have contiguous IDs; the order "type or path, then ID descending" is then a
/// sequence of ID runs. `None` if that does not hold for this case.
pub(crate) fn sorted_runs(
    c: &Connection,
    st: &AppState,
    d: &crate::derived::Derived,
    p: &Params,
    key: &str,
    desc: bool,
) -> ApiResult<Option<crate::derived::Runs>> {
    sorted_runs_in(c, st, d, p, key, desc, None)
}

/// Like [`sorted_runs`], only jobs in the ID ranges `ranges` (exhibits in the case index).
pub(crate) fn sorted_runs_in(
    c: &Connection,
    st: &AppState,
    d: &crate::derived::Derived,
    p: &Params,
    key: &str,
    desc: bool,
    ranges: Option<&[(i64, i64)]>,
) -> ApiResult<Option<crate::derived::Runs>> {
    let scope = query::scope_ids(p, &st.catalog);
    let in_scope = |s: &crate::derived::Segment| {
        scope
            .as_ref()
            .is_none_or(|sc| sc.iter().any(|x| **x == *s.description_id))
            && ranges.is_none_or(|r| r.iter().any(|&(lo, hi)| s.min_id >= lo && s.max_id <= hi))
    };
    // Same scope, same sorting: the runs from the cache (they depend only on the case file,
    // not on notes).
    let cache_key = format!("{key}|{desc}|{scope:?}|{ranges:?}");
    let runs = d.cached_runs(&cache_key, || {
        let segs = d.segments(c)?;
        let groups: Vec<Vec<(i64, i64, i64)>> = if key == "description" {
            let mut by_desc: HashMap<&str, Vec<(i64, i64, i64)>> = HashMap::new();
            for s in segs.iter().filter(|s| in_scope(s)) {
                by_desc
                    .entry(&s.description_id)
                    .or_default()
                    .push((s.min_id, s.max_id, s.n));
            }
            let mut order = query::title_order(&st.catalog);
            if by_desc.keys().any(|k| !order.iter().any(|o| o == k)) {
                return Ok(None);
            }
            if desc {
                order.reverse();
            }
            order
                .iter()
                .filter_map(|id| by_desc.remove(id.as_str()))
                .collect()
        } else {
            let po = d.path_order(c)?;
            if !po.complete {
                return Ok(None);
            }
            // Groups of equal rank (same path case-insensitive); empty paths are last in both
            // directions.
            let mut filled: Vec<Vec<(i64, i64, i64)>> = vec![];
            let mut empty: Vec<Vec<(i64, i64, i64)>> = vec![];
            let mut last: Option<u32> = None;
            for (&r, &i) in po.ranks.iter().zip(&po.segs) {
                let s = &segs[i as usize];
                if !in_scope(s) {
                    continue;
                }
                let target = if r >= po.empty_from {
                    &mut empty
                } else {
                    &mut filled
                };
                if last != Some(r) || target.is_empty() {
                    target.push(vec![]);
                    last = Some(r);
                }
                if let Some(g) = target.last_mut() {
                    g.push((s.min_id, s.max_id, s.n));
                }
            }
            if desc {
                filled.reverse();
            }
            filled.into_iter().chain(empty).collect()
        };
        Ok(crate::derived::runs_of(groups))
    })?;
    Ok(runs.map(|r| (*r).clone()))
}

pub(crate) async fn artifacts(
    State(st): State<StoreRef>,
    Query(p): Query<Params>,
) -> ApiResult<Json<J>> {
    with_store(&st, move |s| Ok(Json(s.artifacts(&p)?))).await
}

pub(crate) async fn artifacts_folded(
    State(st): State<StoreRef>,
    Query(p): Query<Params>,
) -> ApiResult<Json<J>> {
    with_store(&st, move |s| Ok(Json(s.artifacts_folded(&p)?))).await
}

/// Most distinct values of a column offered as a choice; more and the filter stays a text field.
pub const VALUES_MAX: i64 = 25;
/// Up to this many records in the selection the values of a column are counted; above that every
/// column would read every record once (the filter then stays a text field).
pub const VALUES_SCAN_MAX: i64 = 200_000;

/// Values of a column in the current selection with their counts (`column=d.<field>` or
/// `c.<f1>|<f2>`), for column filters that offer a choice. The filter on the column itself is left
/// out, so the choice shows what else could be picked. `values` is null when the column has more
/// than [`VALUES_MAX`] values or the selection is larger than [`VALUES_SCAN_MAX`].
pub fn values_json(c: &Connection, st: &AppState, p: &Params) -> ApiResult<J> {
    let none = |distinct: Option<i64>| ColumnValues::json(None, distinct);
    let Some(key) = p.get("column").map(|s| s.trim().to_string()) else {
        return Ok(none(None));
    };
    if !(key.starts_with("d.") || key.starts_with("c.")) {
        return Ok(none(None));
    }
    let Some((expr, vals)) = query::column(&key) else {
        return Ok(none(None));
    };
    let p = without(
        p,
        &[
            "column",
            "sort",
            "offset",
            "limit",
            "includeTotal",
            &format!("f.{key}"),
        ],
    );
    let w = query::artifact_where(&p, &st.catalog, query::ALL);
    if artifact_count(c, st, &p, &w)? > VALUES_SCAN_MAX {
        return Ok(none(None));
    }
    let cache_key = st.cache_key(&format!("values {key} {}", w.sql()), &w.values);
    if let Some(v) = st.cache.get(&cache_key) {
        return Ok(v);
    }
    let sql = format!(
        "SELECT v, n, count(*) OVER () FROM (SELECT coalesce(CAST({expr} AS TEXT), '') AS v, count(*) AS n \
         FROM {} WHERE {} GROUP BY 1) ORDER BY n DESC, v LIMIT {}",
        from_for(&[&w.sql(), &expr]),
        w.sql(),
        VALUES_MAX
    );
    let mut all: Vec<Value> = vals;
    all.extend(w.values.iter().cloned());
    let mut stmt = c.prepare(&sql)?;
    let rows: Vec<(String, i64, i64)> = stmt
        .query_map(params_from_iter(all.iter()), |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<Result<_, _>>()?;
    let distinct = rows.first().map_or(0, |r| r.2);
    let out = if distinct > VALUES_MAX {
        none(Some(distinct))
    } else {
        ColumnValues::json(
            Some(
                rows.into_iter()
                    .map(|(value, count, _)| ValueCount { value, count })
                    .collect(),
            ),
            Some(distinct),
        )
    };
    st.cache.put(cache_key, out.clone());
    Ok(out)
}

pub(crate) async fn column_values(
    State(st): State<StoreRef>,
    Query(p): Query<Params>,
) -> ApiResult<Json<J>> {
    with_store(&st, move |s| Ok(Json(s.artifact_values(&p)?))).await
}

pub fn histogram_json(c: &Connection, st: &AppState, p: &Params, buckets: i64) -> ApiResult<J> {
    // Carved files usually have no time: then hiding them changes nothing in the histogram,
    // and it still comes from the time series.
    let unfiltered;
    let p = match query::carved_mode(p).zip(query::carved_index(&st.catalog)) {
        Some((mode, ix)) if ix.neutral_for_timed(mode) => {
            unfiltered = query::without_carved(p);
            &unfiltered
        }
        _ => p,
    };
    let w = query::artifact_where(p, &st.catalog, query::ALL);
    let key = st.cache_key(&format!("hist {buckets} {}", w.sql()), &w.values);
    if let Some(h) = st.cache.get(&key) {
        return Ok(h);
    }
    let rest = query::artifact_where(
        p,
        &st.catalog,
        Opts {
            scope: false,
            range: true,
            columns: true,
            events: false,
        },
    );
    let core = query::without_dedupe(&rest);
    let once_live = file_once_live(st, &w);
    let simple = !once_live && (core.clauses.is_empty() || core.clauses == ["a.ts IS NOT NULL"]);
    if !once_live && let Some(h) = histogram_exhibits(c, st, p, &w, buckets)? {
        st.cache.put(key, h.clone());
        return Ok(h);
    }
    let h = match &st.derived {
        Some(d)
            if simple
                && !query::has_range(p)
                && (!query::has_dedupe(&rest)
                    || d.stats.iter().all(|s| s.duplicates.is_some())) =>
        {
            let scope = query::scope_ids(p, &st.catalog);
            let mut h = histogram_derived(c, d, scope.as_deref(), buckets)?;
            if query::has_dedupe(&rest) {
                subtract_duplicates(c, st.derived.as_ref(), &mut h, scope.as_deref(), buckets)?;
            }
            // "Each file once" (precomputed): subtract the hidden ones.
            if w.clauses.iter().any(|c| c.contains("FROM file_once fz")) {
                let bit = if query::has_dedupe(&rest) { 2 } else { 1 };
                subtract_times(
                    c,
                    &mut h,
                    &format!("SELECT t FROM file_once WHERE mask & {bit} AND t IS NOT NULL"),
                    buckets,
                )?;
            }
            h
        }
        _ => {
            let scope = query::scope_ids(p, &st.catalog);
            // "Merge duplicates" with other filters: without the clause, then the records it
            // leaves out taken off; only when they lie inside the span (copies of a file keep
            // their own times and may be the first or last one).
            let plain = |q: &Params, base: &Sql| -> ApiResult<J> {
                Ok(
                    match scan_plan(c, st, q, scope.as_deref(), base, "", false)? {
                        Some(scan) => buckets_of(scan_times(c, st, &scan, base)?, buckets),
                        None => histogram(
                            c,
                            from_for(&[&base.sql()]),
                            "(a.ts / 1000000)",
                            base,
                            buckets,
                        )?,
                    },
                )
            };
            let mut h = None;
            if let Some(apart) = dedupe_apart(c, st, p, &w)? {
                let mut base = plain(&apart.params, &apart.rest)?;
                let (sql, values) =
                    apart.left_out_sql(c, st, "a.ts / 1000000", " AND a.ts IS NOT NULL")?;
                let mut stmt = c.prepare(&sql)?;
                let ts: Vec<i64> = stmt
                    .query_map(params_from_iter(values.iter()), |r| r.get(0))?
                    .collect::<Result<_, _>>()?;
                let (min, max) = (base["min"].as_i64(), base["max"].as_i64());
                if ts.iter().all(|&t| Some(t) != min && Some(t) != max) {
                    take_times(&mut base, &ts, buckets);
                    h = Some(base);
                }
            }
            match h {
                Some(h) => h,
                None => plain(p, &w)?,
            }
        }
    };
    st.cache.put(key, h.clone());
    Ok(h)
}

/// Histogram over `artifacts.ts` from the time series (schema 5): time span from the counters,
/// whole days and hours from `time_counts`, only the edges live via the index.
pub(crate) fn histogram_derived(
    c: &Connection,
    d: &crate::derived::Derived,
    scope: Option<&[String]>,
    buckets: i64,
) -> ApiResult<J> {
    let stats: Vec<&crate::derived::DescStat> = d.stats_in(scope).filter(|s| s.timed > 0).collect();
    let min = stats
        .iter()
        .filter_map(|s| s.min_ts)
        .min()
        .map(|t| t / 1_000_000);
    let max = stats
        .iter()
        .filter_map(|s| s.max_ts)
        .max()
        .map(|t| t / 1_000_000);
    let (Some(min), Some(max)) = (min, max) else {
        return Ok(Histogram::json(None, None, vec![]));
    };
    let series: std::collections::HashSet<i64> = stats.iter().map(|s| s.id).collect();
    let span = (max - min).max(1) + 1;
    let bounds = crate::derived::bounds(min, span, buckets);
    let mut live = c.prepare_cached(
        "SELECT ds.id, count(*) FROM artifacts a JOIN description_stats ds ON ds.description_id = a.description_id \
         WHERE a.ts >= ?1 AND a.ts < ?2 GROUP BY ds.id",
    )?;
    let per =
        crate::derived::bucket_counts(c, 0, &bounds, &|s| series.contains(&s), &mut |a, b| {
            live.query_map(
                rusqlite::params![crate::derived::ns_lower(a), crate::derived::ns_lower(b)],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
            )?
            .collect::<Result<Vec<_>, _>>()
        })?;
    let counts: Vec<i64> = per.iter().map(|m| m.values().sum()).collect();
    Ok(Histogram::json(Some(min), Some(max), counts))
}

/// Far outliers at the edges of a histogram (`counts` over `min..=max`): a few records (at most
/// 1 %) separated from the rest by an empty stretch of at least a quarter of the buckets, e.g. one
/// date of 1970 before years of data. The half-open range of the rest (ms) and how many records
/// lie before and after it. Same rule as `histogramOutliers` in `web/src/outliers.ts`.
pub(crate) fn histogram_outliers(
    min: Option<i64>,
    max: Option<i64>,
    counts: &[i64],
) -> Option<(i64, i64, i64, i64)> {
    let (min, max) = (min?, max?);
    let n = counts.len();
    if n < 8 {
        return None;
    }
    let total: i64 = counts.iter().sum();
    let gap = n.div_ceil(4);
    let few = total as f64 / 100.0;
    // Position of the first bar after an edge cluster and a long empty stretch.
    let cut = |it: &mut dyn Iterator<Item = &i64>| -> Option<(usize, i64)> {
        let (mut sum, mut empty) = (0i64, 0usize);
        for (i, &c) in it.enumerate() {
            if c == 0 {
                empty += 1;
                continue;
            }
            if sum > 0 && empty >= gap {
                return Some((i, sum));
            }
            sum += c;
            empty = 0;
            if sum as f64 > few {
                return None;
            }
        }
        None
    };
    let left = cut(&mut counts.iter());
    let right = cut(&mut counts.iter().rev());
    if left.is_none() && right.is_none() {
        return None;
    }
    let a = left.map_or(0, |l| l.0);
    let b = right.map_or(n - 1, |r| n - 1 - r.0);
    if a > b {
        return None;
    }
    let span = i128::from((max - min).max(1)) + 1;
    let (min128, n128) = (i128::from(min), n as i128);
    let clamp = |v: i128| v.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
    let from = match left {
        Some(_) => clamp(min128 + (a as i128 * span).div_euclid(n128)),
        None => min,
    };
    let to = match right {
        Some(_) => clamp(min128 + ((b as i128 + 1) * span + n128 - 1).div_euclid(n128)),
        None => max.saturating_add(1),
    };
    Some((from, to, left.map_or(0, |l| l.1), right.map_or(0, |r| r.1)))
}

/// Histogram of the list; with `trim=1` without far outliers ([`histogram_outliers`]): computed
/// again for the range of the rest, at most three rounds, with `before`/`after` counting the
/// records left out. One request instead of up to four round trips from the browser.
pub fn histogram_trimmed(c: &Connection, st: &AppState, p: &Params, buckets: i64) -> ApiResult<J> {
    let mut h = histogram_json(c, st, p, buckets)?;
    if p.get("trim").map(String::as_str) != Some("1") {
        return Ok(h);
    }
    let (mut before, mut after) = (0i64, 0i64);
    for _ in 0..3 {
        let counts: Vec<i64> = h["counts"]
            .as_array()
            .map(|a| a.iter().filter_map(J::as_i64).collect())
            .unwrap_or_default();
        let Some((from, to, b, a)) =
            histogram_outliers(h["min"].as_i64(), h["max"].as_i64(), &counts)
        else {
            break;
        };
        before += b;
        after += a;
        let mut q = p.clone();
        q.insert("from".into(), from.to_string());
        q.insert("to".into(), to.to_string());
        h = histogram_json(c, st, &q, buckets)?;
    }
    h["before"] = json!(before);
    h["after"] = json!(after);
    Ok(h)
}

/// Remove duplicates (schema 8) from a histogram of the time series. A duplicate has the same
/// content and thus the same time as the record that stays: span and buckets do not change.
pub(crate) fn subtract_duplicates(
    c: &Connection,
    derived: Option<&crate::derived::Derived>,
    h: &mut J,
    scope: Option<&[String]>,
    buckets: i64,
) -> ApiResult<()> {
    let (Some(min), Some(max)) = (h["min"].as_i64(), h["max"].as_i64()) else {
        return Ok(());
    };
    let span = (max - min).max(1) + 1;
    let (filter, values): (String, Vec<Value>) = match scope {
        Some(ids) => (
            format!(
                " AND a.description_id IN ({})",
                query::placeholders(ids.len())
            ),
            ids.iter().map(|s| Value::Text(s.clone())).collect(),
        ),
        None => (String::new(), vec![]),
    };
    // Derived structures: the times from memory (read once).
    let ts: Vec<i64> = match derived {
        Some(d) => d
            .dup_times(c)?
            .iter()
            .filter(|(k, _)| scope.is_none_or(|sc| sc.iter().any(|x| x == *k)))
            .flat_map(|(_, v)| v.iter().copied())
            .collect(),
        None => {
            let mut stmt = c.prepare(&format!(
                "SELECT a.ts / 1000000 FROM duplicates dup JOIN artifacts a ON a.id = dup.artifact_id \
                 WHERE a.ts IS NOT NULL{filter}"
            ))?;
            stmt.query_map(params_from_iter(values.iter()), |r| r.get(0))?
                .collect::<Result<_, _>>()?
        }
    };
    if let Some(counts) = h["counts"].as_array_mut() {
        for t in ts {
            let b = ((t - min) * buckets) / span;
            if let Some(n) = usize::try_from(b).ok().and_then(|b| counts.get_mut(b)) {
                *n = json!((n.as_i64().unwrap_or(0) - 1).max(0));
            }
        }
    }
    Ok(())
}

/// Takes the times `ts` (ms, inside the span of `h`) off the bars of the histogram `h`.
pub(crate) fn take_times(h: &mut J, ts: &[i64], buckets: i64) {
    let (Some(min), Some(max)) = (h["min"].as_i64(), h["max"].as_i64()) else {
        return;
    };
    let span = (max - min).max(1) + 1;
    if let Some(counts) = h["counts"].as_array_mut() {
        for &t in ts {
            let b = ((t - min) * buckets) / span;
            if let Some(n) = usize::try_from(b).ok().and_then(|b| counts.get_mut(b)) {
                *n = json!((n.as_i64().unwrap_or(0) - 1).max(0));
            }
        }
    }
}

/// Subtracts the times (ms) from `sql` from the bars of the histogram `h`.
pub(crate) fn subtract_times(c: &Connection, h: &mut J, sql: &str, buckets: i64) -> ApiResult<()> {
    let (Some(min), Some(max)) = (h["min"].as_i64(), h["max"].as_i64()) else {
        return Ok(());
    };
    let span = (max - min).max(1) + 1;
    let mut stmt = c.prepare(sql)?;
    let ts: Vec<i64> = stmt
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    if let Some(counts) = h["counts"].as_array_mut() {
        for t in ts {
            let b = ((t - min) * buckets) / span;
            if let Some(n) = usize::try_from(b).ok().and_then(|b| counts.get_mut(b)) {
                *n = json!((n.as_i64().unwrap_or(0) - 1).max(0));
            }
        }
    }
    Ok(())
}

pub(crate) async fn histogram_handler(
    State(st): State<StoreRef>,
    Query(p): Query<Params>,
) -> ApiResult<Json<J>> {
    let buckets = p
        .get("buckets")
        .and_then(|b| b.parse().ok())
        .unwrap_or(36i64)
        .clamp(4, 400);
    with_store(&st, move |s| Ok(Json(s.artifact_histogram(&p, buckets)?))).await
}
