//! Split queries: ID sections on several connections, sorted scans, media and duplicates of rows.

use super::*;

/// From this many artifacts in scope, a query that has to read every row (filter or sorting on
/// `data`, `source_ref`, `error`, path; full text with many hits) is split into ID sections and
/// computed on several connections at the same time. The result is the same as in a single
/// pass.
pub(crate) static SCAN_MIN_ROWS: std::sync::atomic::AtomicI64 =
    std::sync::atomic::AtomicI64::new(150_000);

/// Set the threshold for split queries (tests: 0 = always, `i64::MAX` = never).
pub fn set_scan_min_rows(n: i64) {
    SCAN_MIN_ROWS.store(n, std::sync::atomic::Ordering::SeqCst);
}

/// The full-text clause from [`query::artifact_where`].
pub(crate) const FTS_CLAUSE: &str =
    "a.id IN (SELECT rowid FROM artifacts_fts WHERE artifacts_fts MATCH ?)";

/// Up to this many full-text hits a query starts from the hits (looks them up and sorts them);
/// above that it follows the time index and checks the hit set.
pub(crate) const FTS_FEW_HITS: i64 = 20_000;

/// Number of full-text hits of `q` (through the cache); `None` without a search.
pub(crate) fn fts_hits(c: &Connection, st: &AppState, p: &Params) -> ApiResult<Option<i64>> {
    let Some(q) = p.get("q").and_then(|q| query::fts_query(q)) else {
        return Ok(None);
    };
    Ok(Some(cached_count(
        c,
        st,
        "SELECT count(*) FROM artifacts_fts WHERE artifacts_fts MATCH ?",
        &[Value::Text(q)],
    )?))
}

/// Largest page (offset + count) that is sorted split: each section delivers its first rows,
/// together they are sorted once more.
pub(crate) const SCAN_PAGE_MAX: i64 = 5000;

/// ID sections of a split query.
#[derive(Clone)]
pub(crate) struct Scan {
    pub(crate) ranges: Vec<(i64, i64)>,
    /// Full text: the section is in the subquery on `artifacts_fts`.
    pub(crate) fts: bool,
    pub(crate) workers: usize,
}

impl Scan {
    /// FROM for a section: without indexes, so that SQLite reads the ID range (or looks up the
    /// full-text hits) instead of fetching all rows of the scope through an index.
    pub(crate) fn from(text: &str) -> &'static str {
        if query::refs(text, "s") {
            "artifacts a NOT INDEXED CROSS JOIN source_files s ON s.id = a.source_file_id"
        } else {
            "artifacts a NOT INDEXED"
        }
    }

    /// WHERE of section `i` (same values as `w`).
    pub(crate) fn where_sql(&self, w: &Sql, i: usize) -> String {
        let (lo, hi) = self.ranges[i];
        if self.fts {
            w.clauses
                .iter()
                .map(|c| {
                    if c == FTS_CLAUSE {
                        format!(
                            "a.id IN (SELECT rowid FROM artifacts_fts WHERE artifacts_fts MATCH ? AND rowid BETWEEN {lo} AND {hi})"
                        )
                    } else {
                        c.clone()
                    }
                })
                .collect::<Vec<_>>()
                .join(" AND ")
        } else {
            format!("a.id BETWEEN {lo} AND {hi} AND {}", w.sql())
        }
    }
}

/// Plan for a split query over the artifacts in scope `scope` with the clauses `w` (`extra`:
/// ORDER BY). `None` if it does not pay off or is not possible: no expensive expression (except
/// `forced`), small scope, clauses that an index serves better (time range, conversation) or
/// that would rebuild a large set per section.
pub(crate) fn scan_plan(
    c: &Connection,
    st: &AppState,
    p: &Params,
    scope: Option<&[String]>,
    w: &Sql,
    extra: &str,
    forced: bool,
) -> ApiResult<Option<Scan>> {
    let Some(d) = &st.derived else {
        return Ok(None);
    };
    let min_rows = SCAN_MIN_ROWS.load(std::sync::atomic::Ordering::SeqCst);
    let workers = scan_workers();
    if workers < 2 && min_rows > 0 {
        return Ok(None);
    }
    const BLOCKED: [&str; 5] = [
        "a.ts >=",
        "a.ts <",
        "thread_messages",
        "artifact_media kam JOIN",
        "GROUP BY",
    ];
    if w.clauses
        .iter()
        .any(|c| BLOCKED.iter().any(|b| c.contains(b)))
    {
        return Ok(None);
    }
    // Descriptions outside the scope narrowed down ("Only with errors", "Only deleted" via the
    // counters per description): the index `artifacts_desc_ts` reads only these, a scan all.
    if scope.is_none()
        && w.clauses
            .iter()
            .any(|c| c.starts_with("a.description_id IN ("))
    {
        return Ok(None);
    }
    // Content index (ADR 0067): its hits drive the query; split, every section would look
    // them up again and read its whole ID range.
    if w.clauses
        .iter()
        .any(|c| c.contains(flown6_case::derived::CONTENT_INDEX) || c == query::HIT_LIST)
    {
        return Ok(None);
    }
    let fts = w
        .clauses
        .iter()
        .filter(|c| c.contains("artifacts_fts"))
        .count();
    if fts > 1 || (fts == 1 && !w.clauses.iter().any(|c| c == FTS_CLAUSE)) {
        return Ok(None);
    }
    let text = format!("{} {extra}", w.sql());
    let costly = forced
        || ["a.data", "a.source_ref", "a.error"]
            .iter()
            .any(|x| text.contains(x))
        || query::refs(&text, "s")
        || crate::folders::split_pays(p, &st.catalog);
    if fts == 1 {
        let Some(hits) = fts_hits(c, st, p)? else {
            return Ok(None);
        };
        // Few hits: looking them up is faster than any split.
        if hits <= min_rows.min(FTS_FEW_HITS) {
            return Ok(None);
        }
    } else if !costly {
        return Ok(None);
    }
    let mut spans: Vec<(i64, i64)> = vec![];
    let mut rows = 0i64;
    for s in d.segments(c)? {
        if s.n > 0 && scope.is_none_or(|sc| sc.iter().any(|x| **x == *s.description_id)) {
            spans.push((s.min_id, s.max_id));
            rows += s.n;
        }
    }
    if rows < min_rows || spans.is_empty() {
        return Ok(None);
    }
    spans.sort_unstable();
    let mut merged: Vec<(i64, i64)> = vec![];
    for (lo, hi) in spans {
        match merged.last_mut() {
            Some(last) if lo <= last.1.saturating_add(1) => last.1 = last.1.max(hi),
            _ => merged.push((lo, hi)),
        }
    }
    // Folder filter (ADR 0069): only the ID ranges it can match; sections outside would read
    // their whole range for nothing.
    if let Some((include, folder)) = crate::folders::id_ranges(p, &st.catalog) {
        merged = crate::folders::restrict(&merged, &folder, include);
        if merged.is_empty() {
            return Ok(None);
        }
    }
    let total: i64 = merged.iter().map(|(lo, hi)| hi - lo + 1).sum();
    let step = (total / (workers as i64 * 4)).max(16_384);
    let mut ranges = vec![];
    for (lo, hi) in merged {
        let mut a = lo;
        while a <= hi {
            let b = a.saturating_add(step - 1).min(hi);
            ranges.push((a, b));
            if b == i64::MAX {
                break;
            }
            a = b + 1;
        }
    }
    Ok(Some(Scan {
        ranges,
        fts: fts == 1,
        workers,
    }))
}

/// Connections a split query is spread over at most.
pub(crate) fn scan_workers() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(8)
}

/// Sorting by a field from `data` (`d.<field>`, a combined column `c.<a>|<b>`): no index. Deep
/// pages then come from the cached full order instead of `OFFSET` (which evaluates the JSON of
/// every skipped row again). The content column is not sortable ([`query::sort_key`]).
pub(crate) fn data_sort_key(key: &str) -> bool {
    (key.starts_with("d.") || key.starts_with("c.")) && query::column(key).is_some()
}

/// Value of a sort key as SQLite returns it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum SortVal<'a> {
    Null,
    Int(i64),
    Real(f64),
    Text(std::borrow::Cow<'a, [u8]>),
    Blob(std::borrow::Cow<'a, [u8]>),
}

impl<'a> SortVal<'a> {
    /// Borrowed from the row (without copy); [`SortVal::into_owned`] detaches the value from it.
    pub(crate) fn read(v: ValueRef<'a>) -> SortVal<'a> {
        use std::borrow::Cow::Borrowed;
        match v {
            ValueRef::Null => SortVal::Null,
            ValueRef::Integer(i) => SortVal::Int(i),
            ValueRef::Real(r) => SortVal::Real(r),
            ValueRef::Text(t) => SortVal::Text(Borrowed(t)),
            ValueRef::Blob(b) => SortVal::Blob(Borrowed(b)),
        }
    }

    pub(crate) fn into_owned(self) -> SortVal<'static> {
        use std::borrow::Cow::Owned;
        match self {
            SortVal::Null => SortVal::Null,
            SortVal::Int(i) => SortVal::Int(i),
            SortVal::Real(r) => SortVal::Real(r),
            SortVal::Text(t) => SortVal::Text(Owned(t.into_owned())),
            SortVal::Blob(b) => SortVal::Blob(Owned(b.into_owned())),
        }
    }

    /// `v IS NULL OR v = ''`.
    pub(crate) fn empty(&self) -> bool {
        match self {
            SortVal::Null => true,
            SortVal::Text(t) => t.is_empty(),
            _ => false,
        }
    }

    /// SQLite's order with `COLLATE NOCASE`: NULL, then numbers (numeric), then text (bytes,
    /// only ASCII letters case-insensitive, with equal prefix the shorter one first), then
    /// blobs.
    pub(crate) fn cmp_nocase(&self, other: &SortVal) -> std::cmp::Ordering {
        use SortVal::*;
        use std::cmp::Ordering::*;
        let class = |v: &SortVal| match v {
            Null => 0,
            Int(_) | Real(_) => 1,
            Text(_) => 2,
            Blob(_) => 3,
        };
        // Integer against float without rounding the integer (like `sqlite3IntFloatCompare`).
        let int_real = |i: i64, r: f64| {
            if r.is_nan() {
                return Greater;
            }
            if r < -9_223_372_036_854_775_808.0 {
                return Greater;
            }
            if r >= 9_223_372_036_854_775_808.0 {
                return Less;
            }
            let y = r as i64;
            i.cmp(&y)
                .then_with(|| (i as f64).partial_cmp(&r).unwrap_or(Equal))
        };
        match (self, other) {
            (Int(a), Int(b)) => a.cmp(b),
            (Real(a), Real(b)) => a.partial_cmp(b).unwrap_or(Equal),
            (Int(a), Real(b)) => int_real(*a, *b),
            (Real(a), Int(b)) => int_real(*b, *a).reverse(),
            (Text(a), Text(b)) => {
                // SQLite NOCASE ends the byte comparison at the first common NUL;
                // on equality the full byte length still decides afterwards.
                // Forensic text fields can contain embedded NUL bytes.
                for (a, b) in a.iter().zip(b.iter()) {
                    let order = a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase());
                    if order != Equal {
                        return order;
                    }
                    if *a == 0 {
                        break;
                    }
                }
                a.len().cmp(&b.len())
            }
            (Blob(a), Blob(b)) => a.cmp(b),
            _ => class(self).cmp(&class(other)),
        }
    }
}

/// Order `(v IS NULL OR v = ''), v COLLATE NOCASE <direction>, id DESC`.
pub(crate) fn data_order(a: &(SortVal, i64), b: &(SortVal, i64), desc: bool) -> std::cmp::Ordering {
    a.0.empty()
        .cmp(&b.0.empty())
        .then_with(|| {
            let o = a.0.cmp_nocase(&b.0);
            if desc { o.reverse() } else { o }
        })
        .then_with(|| b.1.cmp(&a.1))
}

/// IDs for `w`, sorted by the expression `expr` (values `ev`) like [`data_order`]: each section
/// reads ID and key and sorts them here instead of in SQLite (there the key costs several times
/// as much per row). With `limit` only the first rows.
#[allow(clippy::too_many_arguments)]
pub(crate) fn scan_sorted(
    c: &Connection,
    st: &AppState,
    scan: &Scan,
    w: &Sql,
    expr: &str,
    ev: &[Value],
    desc: bool,
    limit: Option<usize>,
) -> ApiResult<Vec<i64>> {
    let from = Scan::from(&format!("{} {expr}", w.sql()));
    let mut values = ev.to_vec();
    values.extend(w.values.iter().cloned());
    let parts = st
        .pool
        .scatter(c, scan.ranges.len(), scan.workers, &|conn, i| {
            sorted_section(conn, scan, w, i, expr, from, &values, desc, limit, &|| true)
        })?;
    Ok(merge_sorted(parts, desc, limit))
}

/// Rows of a section with their sort key, sorted.
pub(crate) type Keyed = Vec<(SortVal<'static>, i64)>;

/// Section `i` of [`scan_sorted`]: ID and key of its rows in list order (with `limit` only the
/// first rows). `pace` is asked every 65,536 rows; `false` cancels (`SQLITE_INTERRUPT`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn sorted_section(
    conn: &Connection,
    scan: &Scan,
    w: &Sql,
    i: usize,
    expr: &str,
    from: &str,
    values: &[Value],
    desc: bool,
    limit: Option<usize>,
    pace: &dyn Fn() -> bool,
) -> rusqlite::Result<Keyed> {
    let order = |a: &(SortVal<'static>, i64), b: &(SortVal<'static>, i64)| data_order(a, b, desc);
    let mut stmt = conn.prepare(&format!(
        "SELECT a.id, {expr} FROM {from} WHERE {}",
        scan.where_sql(w, i)
    ))?;
    let mut rows = stmt.query(params_from_iter(values.iter()))?;
    let mut out: Keyed = vec![];
    // With `limit`: do not even take rows behind the current last row of the page
    // (the comparison needs no copy of the key).
    let mut last: Option<(SortVal<'static>, i64)> = None;
    let mut n: u32 = 0;
    while let Some(r) = rows.next()? {
        n = n.wrapping_add(1);
        if n.is_multiple_of(65_536) && !pace() {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_INTERRUPT),
                None,
            ));
        }
        let row = (SortVal::read(r.get_ref(1)?), r.get::<_, i64>(0)?);
        if let Some(l) = &last
            && data_order(&row, l, desc) == std::cmp::Ordering::Greater
        {
            continue;
        }
        out.push((row.0.into_owned(), row.1));
        if let Some(k) = limit
            && k > 0
            && out.len() >= 2 * k.max(64)
        {
            out.select_nth_unstable_by(k - 1, order);
            out.truncate(k);
            last = out.last().cloned();
        }
    }
    if let Some(k) = limit
        && k > 0
        && out.len() > k
    {
        out.select_nth_unstable_by(k - 1, order);
        out.truncate(k);
    }
    out.sort_unstable_by(order);
    Ok(out)
}

/// The sorted sections of [`scan_sorted`] as one list of IDs.
pub(crate) fn merge_sorted(parts: Vec<Keyed>, desc: bool, limit: Option<usize>) -> Vec<i64> {
    // Stable sort: uses the already sorted sections.
    let mut all: Keyed = parts.into_iter().flatten().collect();
    all.sort_by(|a, b| data_order(a, b, desc));
    if let Some(k) = limit {
        all.truncate(k);
    }
    all.into_iter().map(|(_, id)| id).collect()
}

/// Number of artifacts for `w`, counted per section.
pub(crate) fn scan_count(c: &Connection, st: &AppState, scan: &Scan, w: &Sql) -> ApiResult<i64> {
    let from = Scan::from(&w.sql());
    let parts = st
        .pool
        .scatter(c, scan.ranges.len(), scan.workers, &|conn, i| {
            conn.query_row(
                &format!("SELECT count(*) FROM {from} WHERE {}", scan.where_sql(w, i)),
                params_from_iter(w.values.iter()),
                |r| r.get::<_, i64>(0),
            )
        })?;
    Ok(parts.iter().sum())
}

/// IDs of a page: each section delivers its first `offset + take` rows in the order `order`;
/// these candidates are sorted together with the same expression. The order is unique (ends
/// with the ID), the result is that of the unsplit query.
#[allow(clippy::too_many_arguments)]
pub(crate) fn scan_page(
    c: &Connection,
    st: &AppState,
    scan: &Scan,
    w: &Sql,
    order: &str,
    ov: &[Value],
    offset: i64,
    take: i64,
) -> ApiResult<Vec<i64>> {
    let k = offset + take;
    let from = Scan::from(&format!("{} {order}", w.sql()));
    let mut values = w.values.clone();
    values.extend(ov.iter().cloned());
    let parts = st
        .pool
        .scatter(c, scan.ranges.len(), scan.workers, &|conn, i| {
            let mut stmt = conn.prepare(&format!(
                "SELECT a.id FROM {from} WHERE {} ORDER BY {order} LIMIT {k}",
                scan.where_sql(w, i)
            ))?;
            let rows = stmt.query_map(params_from_iter(values.iter()), |r| r.get::<_, i64>(0))?;
            rows.collect::<Result<Vec<_>, _>>()
        })?;
    let candidates: Vec<i64> = parts.into_iter().flatten().collect();
    if candidates.is_empty() {
        return Ok(vec![]);
    }
    let mut values = vec![Value::Text(
        serde_json::to_string(&candidates).map_err(ApiError::internal)?,
    )];
    values.extend(ov.iter().cloned());
    id_list(
        c,
        &format!(
            "SELECT a.id FROM {} WHERE a.id IN (SELECT value FROM json_each(?)) ORDER BY {order} LIMIT {take} OFFSET {offset}",
            from_for(&[order])
        ),
        &values,
    )
}

/// Times (ms) of all artifacts with a time for `w`, in any order.
pub(crate) fn scan_times(
    c: &Connection,
    st: &AppState,
    scan: &Scan,
    w: &Sql,
) -> ApiResult<Vec<i64>> {
    let from = Scan::from(&w.sql());
    let parts = st
        .pool
        .scatter(c, scan.ranges.len(), scan.workers, &|conn, i| {
            let mut stmt = conn.prepare(&format!(
                "SELECT a.ts / 1000000 FROM {from} WHERE {} AND a.ts IS NOT NULL",
                scan.where_sql(w, i)
            ))?;
            let rows = stmt.query_map(params_from_iter(w.values.iter()), |r| r.get::<_, i64>(0))?;
            rows.collect::<Result<Vec<_>, _>>()
        })?;
    Ok(parts.into_iter().flatten().collect())
}

/// Like [`cached_count`] for `SELECT count(*) FROM artifacts … WHERE w`, split if possible.
pub(crate) fn artifact_count_sql(
    c: &Connection,
    st: &AppState,
    p: &Params,
    scope: Option<&[String]>,
    w: &Sql,
) -> ApiResult<i64> {
    // "With media": count from the links (same set, a fraction of the rows).
    let media_count;
    let (w, media) = if w.clauses.iter().any(|c| c == query::HAS_MEDIA) {
        let mut x = w.clone();
        for c in x.clauses.iter_mut() {
            if c == query::HAS_MEDIA {
                *c = query::HAS_MEDIA_COUNT.to_string();
            }
        }
        media_count = x;
        (&media_count, true)
    } else {
        (w, false)
    };
    let from = from_for(&[&w.sql()]);
    let sql = format!("SELECT count(*) FROM {from} WHERE {}", w.sql());
    let key = st.cache_key(&sql, &w.values);
    if let Some(n) = st.cache.get(&key).and_then(|v| v.as_i64()) {
        return Ok(n);
    }
    let plan = if media {
        None
    } else {
        scan_plan(c, st, p, scope, w, "", false)?
    };
    let n = match plan {
        Some(scan) => scan_count(c, st, &scan, w)?,
        None => count(c, &sql, &w.values)?,
    };
    st.cache.put(key, json!(n));
    Ok(n)
}

/// `includeTotal=false`: do not count (`total: -1`), `hasMore` via one extra row.
pub(crate) fn include_total(p: &Params) -> bool {
    !matches!(
        p.get("includeTotal").map(String::as_str),
        Some("false") | Some("0")
    )
}

/// Artifacts for IDs, in the order of the IDs (duplicate IDs loaded once).
pub(crate) fn rows_by_ids(
    c: &Connection,
    st: &AppState,
    ids: &[i64],
) -> ApiResult<HashMap<i64, J>> {
    let mut uniq: Vec<i64> = ids.to_vec();
    uniq.sort_unstable();
    uniq.dedup();
    let mut out = HashMap::new();
    for chunk in uniq.chunks(500) {
        let values: Vec<Value> = chunk.iter().map(|i| Value::Integer(*i)).collect();
        let rows = load(
            c,
            &format!(
                "SELECT {ARTIFACT_COLS} FROM {FROM} WHERE a.id IN ({})",
                query::placeholders(chunk.len())
            ),
            &values,
            |r| artifact_json(r, 0),
        )?;
        for r in rows {
            if let Some(id) = r["id"].as_i64() {
                out.insert(id, r);
            }
        }
    }
    let mut list: Vec<J> = out.into_values().collect();
    fill_media(c, st, &mut list)?;
    Ok(list
        .into_iter()
        .filter_map(|r| Some((r["id"].as_i64()?, r)))
        .collect())
}

pub(crate) fn ordered_rows(c: &Connection, st: &AppState, ids: &[i64]) -> ApiResult<Vec<J>> {
    let mut by_id = rows_by_ids(c, st, ids)?;
    Ok(ids.iter().filter_map(|id| by_id.remove(id)).collect())
}

/// Availability of a medium: store, image (not checked in advance) or not present.
pub(crate) fn availability(st: &AppState, sha: &str, has_source: bool) -> Option<String> {
    if st.media_file(sha).is_some() {
        Some("store".into())
    } else if st.image.is_some() && has_source {
        Some("image".into())
    } else {
        None
    }
}

/// Timestamps of a medium's filmstrip (`m`) as comma list in frame order; without table NULL.
pub(crate) fn frames_expr(filmstrip: bool) -> &'static str {
    if filmstrip {
        "(SELECT group_concat(vf.t_ms) FROM (SELECT t_ms FROM video_frames WHERE sha256 = am.media_sha256 ORDER BY idx) vf)"
    } else {
        "NULL"
    }
}

pub fn media_refs(
    conn: &Connection,
    st: &AppState,
    artifact_ids: &[i64],
) -> ApiResult<HashMap<i64, Vec<J>>> {
    let mut out: HashMap<i64, Vec<J>> = HashMap::new();
    let sim = st.similarity_if_ready();
    for chunk in artifact_ids.chunks(400) {
        let sql = format!(
            "SELECT am.artifact_id, am.media_sha256, am.field, NULLIF(m.md5, ''), m.mime, m.size, m.thumb IS NOT NULL, sm.path, m.source_file_id IS NOT NULL, \
             am.match_method, am.match_candidates, \
             (SELECT group_concat(DISTINCT lf.list_id) FROM notes.list_file_hits lf WHERE lf.sha256 = am.media_sha256), \
             {frames}, \
             CASE WHEN json_valid(a.data) THEN a.data -> ('$.\"' || replace(am.field, '\"', '') || '\"') END, sa.path, m.offset IS NOT NULL \
             FROM artifact_media am LEFT JOIN media m ON m.sha256 = am.media_sha256 LEFT JOIN source_files sm ON sm.id = m.source_file_id \
             LEFT JOIN artifacts a ON a.id = am.artifact_id LEFT JOIN source_files sa ON sa.id = a.source_file_id \
             WHERE am.artifact_id IN ({}) ORDER BY am.artifact_id, am.rowid",
            query::placeholders(chunk.len()),
            frames = frames_expr(st.catalog.filmstrip),
        );
        let values: Vec<Value> = chunk.iter().map(|i| Value::Integer(*i)).collect();
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query(params_from_iter(values.iter()))?;
        while let Some(r) = rows.next()? {
            let id: i64 = r.get(0)?;
            let sha: String = r.get(1)?;
            let md5: Option<String> = r.get(3)?;
            let has_source = r.get::<_, Option<i64>>(8)?.unwrap_or(0) == 1;
            let blocked = st.blocked(&sha, md5.as_deref());
            let available = if blocked {
                None
            } else {
                availability(st, &sha, has_source)
            };
            let stack = crate::similarity_api::stack_json(sim.as_deref(), &sha);
            // Provenance: the copy this record points to, not the one location stored per hash
            // (`media.source_file_id`, where the bytes are read from). Embedded and carved media
            // lie in their container; that location is the record's own.
            let stored_path = text_lossy(r, 7);
            let carved = r.get::<_, Option<i64>>(15)?.unwrap_or(0) == 1;
            let path = if carved {
                stored_path
            } else {
                own_media_path(
                    conn,
                    &sha,
                    text_lossy(r, 13).as_deref(),
                    text_lossy(r, 14).as_deref(),
                    stored_path.as_deref(),
                )?
                .or(stored_path)
            };
            let media = MediaRef {
                sha256: sha,
                field: text_lossy(r, 2).unwrap_or_default(),
                md5,
                mime: text_lossy(r, 4),
                size: opt_int_lossy(r, 5),
                has_thumb: r.get::<_, Option<i64>>(6)?.unwrap_or(0) == 1,
                path,
                blocked,
                available,
                r#match: text_lossy(r, 9),
                candidates: opt_int_lossy(r, 10),
                lists: id_list_sorted(text_lossy(r, 11)),
                stack,
                // Filmstrip (schema 9): timestamps of the stills in ms, in frame order.
                frames: if blocked {
                    Vec::new()
                } else {
                    ms_values(r.get::<_, Option<String>>(12)?)
                },
            };
            out.entry(id)
                .or_default()
                .push(serde_json::to_value(media).unwrap_or(J::Null));
        }
    }
    Ok(out)
}

/// The path of the copy a record's `media_ref` value points to: the reference (`value`, the
/// field's JSON: a path or a list of paths) resolved like the matching does (exactly, then
/// relative to the ancestors of the record's file `record_path`), where a source file with these
/// bytes (`sha`) lies. `None` if none is found that way (name match, embedded): then the stored
/// location stands.
pub(crate) fn own_media_path(
    conn: &Connection,
    sha: &str,
    value: Option<&str>,
    record_path: Option<&str>,
    stored: Option<&str>,
) -> ApiResult<Option<String>> {
    /// Longer values are no paths (embedded content).
    const MAX_REF: usize = 4096;
    const MAX_LOOKUPS: usize = 64;
    let (Some(value), Some(record_path)) = (value, record_path) else {
        return Ok(None);
    };
    let refs: Vec<String> = match serde_json::from_str::<J>(value) {
        Ok(J::String(s)) => vec![s],
        Ok(J::Array(l)) => l
            .into_iter()
            .filter_map(|v| match v {
                J::String(s) => Some(s),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    let per_ref: Vec<Vec<String>> = refs
        .iter()
        .filter(|r| r.len() <= MAX_REF)
        .map(|r| flown6_engine::runner::media_ref_paths(record_path, r))
        .collect();
    // The usual case: the stored location is the record's own (no lookup).
    if let Some(s) = stored
        && per_ref.iter().flatten().any(|c| c == s)
    {
        return Ok(Some(s.to_string()));
    }
    // Several references (a mail's attachment list): the exact paths of all of them first, then
    // the candidates relative to ancestors; at most MAX_LOOKUPS indexed lookups per medium.
    let depth = per_ref.iter().map(Vec::len).max().unwrap_or(0);
    let candidates = (0..depth)
        .flat_map(|i| per_ref.iter().filter_map(move |c| c.get(i)))
        .take(MAX_LOOKUPS);
    let mut st =
        conn.prepare_cached("SELECT path FROM source_files WHERE path = ?1 AND sha256 = ?2")?;
    for c in candidates {
        if let Some(p) = st
            .query_row(rusqlite::params![c, sha], |r| r.get::<_, String>(0))
            .optional()?
        {
            return Ok(Some(p));
        }
    }
    Ok(None)
}

pub(crate) fn fill_media(conn: &Connection, st: &AppState, rows: &mut [J]) -> ApiResult<()> {
    let ids: Vec<i64> = rows.iter().filter_map(|r| r["id"].as_i64()).collect();
    let mut media = media_refs(conn, st, &ids)?;
    for r in rows.iter_mut() {
        if let Some(m) = r["id"].as_i64().and_then(|id| media.remove(&id)) {
            r["media"] = J::Array(m);
        }
    }
    fill_duplicates(conn, st, rows, &ids)?;
    fill_local_times(conn, st, rows)?;
    Ok(())
}

/// Columns for [`LocalTimes::read`] of a query over [`FROM`]; `NULL` for case files without them.
pub(crate) fn local_time_cols(conn: &Connection) -> String {
    let record = if flown6_case::has_column(conn, "artifacts", "ts_field") {
        "a.local_times, a.ts_field"
    } else {
        "NULL, NULL"
    };
    let file = if flown6_case::has_column(conn, "source_files", "local_times") {
        "s.local_times"
    } else {
        "NULL"
    };
    format!("{record}, {file}")
}

/// Which times of one record are local wall-clock time without zone (as `localTimes` of
/// [`fill_local_times`]), for output row by row (CSV export, report).
#[derive(Default)]
pub(crate) struct LocalTimes {
    pub(crate) fields: Vec<String>,
    /// The record's time (`ts`) comes from such a field.
    pub(crate) ts: bool,
}

impl LocalTimes {
    /// From the columns [`local_time_cols`] at index `o` of a record of description `did`.
    pub(crate) fn read(cat: &CaseCatalog, did: &str, r: &Row, o: usize) -> LocalTimes {
        let record = text_lossy(r, o);
        let file = text_lossy(r, o + 2);
        if record.is_none() && file.is_none() {
            return LocalTimes::default();
        }
        let entry = cat.get(did);
        // The times of the file only belong to a record that is the file itself.
        let file = file.filter(|_| {
            entry
                .and_then(|e| e.parsed.as_ref())
                .is_some_and(|d| d.source.kind == flown6_catalog::SourceKind::File)
        });
        let fields: Vec<String> = [record, file]
            .iter()
            .flatten()
            .flat_map(|l| l.split(','))
            .filter(|f| !f.is_empty())
            .map(str::to_string)
            .collect();
        let ts = !fields.is_empty()
            && text_lossy(r, o + 1)
                .filter(|f| !f.is_empty())
                .or_else(|| entry.and_then(|e| e.primary_time()))
                .is_some_and(|f| fields.contains(&f));
        LocalTimes { fields, ts }
    }

    /// The record's time as text: without `Z` when its zone is unknown.
    pub(crate) fn iso(&self, ms: i64) -> String {
        if self.ts {
            time::wall_from_ms(ms)
        } else {
            time::iso_from_ms(ms)
        }
    }

    /// Takes the `Z` off the local times in `data` (they are stored as if UTC).
    pub(crate) fn strip(&self, data: &mut J) {
        for f in &self.fields {
            if let Some(J::String(s)) = data.get_mut(f.as_str())
                && s.ends_with('Z')
            {
                s.pop();
            }
        }
    }
}

/// `localTimes` (ADR 0088) and `tsField` (schema 12) of the rows: which times are local
/// wall-clock time without zone – fields declared `tz: local` (`artifacts.local_times`) and, for
/// rows that are a file itself, the file-system times of their source file stored so – and the
/// field a fallback `ts` came from. Two primary-key queries per page, only for case files with
/// the columns.
pub(crate) fn fill_local_times(conn: &Connection, st: &AppState, rows: &mut [J]) -> ApiResult<()> {
    let mut local: HashMap<i64, Vec<String>> = HashMap::new();
    // Record fields (schema 12).
    if flown6_case::has_column(conn, "artifacts", "ts_field") {
        let ids: Vec<i64> = rows.iter().filter_map(|r| r["id"].as_i64()).collect();
        if !ids.is_empty() {
            let list = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
            let mut stmt = conn.prepare(&format!(
                "SELECT id, local_times, ts_field FROM artifacts WHERE id IN ({list}) \
                 AND (local_times IS NOT NULL OR ts_field IS NOT NULL)"
            ))?;
            let found: Vec<(i64, Option<String>, Option<String>)> = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        text_lossy(r, 1),
                        text_lossy(r, 2).filter(|t| !t.is_empty()),
                    ))
                })?
                .collect::<Result<_, _>>()?;
            let mut fields: HashMap<i64, String> = HashMap::new();
            for (id, l, f) in found {
                if let Some(l) = l {
                    local
                        .entry(id)
                        .or_default()
                        .extend(l.split(',').filter(|x| !x.is_empty()).map(str::to_string));
                }
                if let Some(f) = f {
                    fields.insert(id, f);
                }
            }
            for r in rows.iter_mut() {
                if let Some(f) = r["id"].as_i64().and_then(|id| fields.remove(&id)) {
                    r["tsField"] = J::String(f);
                }
            }
        }
    }
    // File-system times of the rows that are a file itself (schema 11).
    let is_file = |r: &J| {
        r["descriptionId"]
            .as_str()
            .and_then(|d| st.catalog.get(d))
            .and_then(|e| e.parsed.as_ref())
            .is_some_and(|d| d.source.kind == flown6_catalog::SourceKind::File)
    };
    let mut files: Vec<i64> = rows
        .iter()
        .filter(|r| is_file(r))
        .filter_map(|r| r["sourceFileId"].as_i64())
        .collect();
    if !files.is_empty() && flown6_case::has_column(conn, "source_files", "local_times") {
        files.sort_unstable();
        files.dedup();
        let list = files
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let mut stmt = conn.prepare(&format!(
            "SELECT id, local_times FROM source_files WHERE id IN ({list}) AND local_times IS NOT NULL AND local_times <> ''"
        ))?;
        let by_file: HashMap<i64, Vec<String>> = stmt
            .query_map([], |r| {
                let names: String = r.get(1)?;
                Ok((
                    r.get::<_, i64>(0)?,
                    names
                        .split(',')
                        .filter(|x| !x.is_empty())
                        .map(str::to_string)
                        .collect(),
                ))
            })?
            .collect::<Result<_, _>>()?;
        for r in rows.iter() {
            if is_file(r)
                && let (Some(id), Some(l)) = (
                    r["id"].as_i64(),
                    r["sourceFileId"].as_i64().and_then(|f| by_file.get(&f)),
                )
            {
                local.entry(id).or_default().extend(l.iter().cloned());
            }
        }
    }
    if local.is_empty() {
        return Ok(());
    }
    for r in rows.iter_mut() {
        if let Some(mut l) = r["id"].as_i64().and_then(|id| local.remove(&id)) {
            l.sort_unstable();
            l.dedup();
            r["localTimes"] = json!(l);
        }
    }
    Ok(())
}

/// `duplicateCount` (ADR 0072): the number of further records in the duplicate group of each row
/// (schema ≥ 10); missing for records without duplicates.
pub(crate) fn fill_duplicates(
    conn: &Connection,
    st: &AppState,
    rows: &mut [J],
    ids: &[i64],
) -> ApiResult<()> {
    if !st.catalog.dup_groups || ids.is_empty() {
        return Ok(());
    }
    let list = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
    let mut stmt = conn.prepare(&format!(
        "SELECT artifact_id, n FROM dup_groups WHERE artifact_id IN ({list})"
    ))?;
    let n: HashMap<i64, i64> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for r in rows.iter_mut() {
        if let Some(&k) = r["id"].as_i64().and_then(|id| n.get(&id)) {
            r["duplicateCount"] = json!(k - 1);
        }
    }
    Ok(())
}

/// The other records of the duplicate group of `id` (ADR 0072), in the order of the group
/// (representative first), at most `limit`. Older case files (without `dup_groups`): the
/// records of the same description with identical content.
pub fn duplicates_json(c: &Connection, st: &AppState, id: i64, limit: i64) -> ApiResult<J> {
    let (sql, values): (String, Vec<Value>) = if st.catalog.dup_groups {
        (
            format!(
                "SELECT {ARTIFACT_COLS} FROM dup_groups g JOIN dup_groups m ON m.rep = g.rep \
                 JOIN artifacts a ON a.id = m.artifact_id JOIN source_files s ON s.id = a.source_file_id \
                 WHERE g.artifact_id = ?1 AND m.artifact_id <> ?1 ORDER BY m.ord LIMIT ?2"
            ),
            vec![Value::Integer(id), Value::Integer(limit + 1)],
        )
    } else {
        // Precomputed `duplicates` (schema 8/9): every group member except its representative
        // is listed there. A description without duplicates has none at all; for a record
        // that is itself a representative (not listed) the others are all in the table, so only
        // the full pass over the description (seconds in a large one) remains for a listed one.
        let (desc, listed) = match &st.catalog.dup_descs {
            Some(set) => {
                let Some((desc, listed)) = c
                    .query_row(
                        "SELECT description_id, EXISTS (SELECT 1 FROM duplicates WHERE artifact_id = ?1) \
                         FROM artifacts WHERE id = ?1",
                        [id],
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)),
                    )
                    .optional()?
                else {
                    return Ok(json!({ "rows": [], "hasMore": false }));
                };
                if !set.contains(&desc) {
                    return Ok(json!({ "rows": [], "hasMore": false }));
                }
                (Some(desc), listed)
            }
            None => (None, true),
        };
        // Reading the listed records beats reading the description only if there are fewer.
        let fewer_listed = desc.as_deref().is_some_and(|desc| {
            st.derived.as_ref().is_some_and(|d| {
                let all: i64 = d
                    .stats
                    .iter()
                    .filter_map(|s| s.duplicates.map(|x| x.0))
                    .sum();
                d.stats
                    .iter()
                    .any(|s| s.description_id == desc && all < s.n)
            })
        });
        let from = if fewer_listed && !listed {
            "FROM artifacts o CROSS JOIN duplicates u CROSS JOIN artifacts a ON a.id = u.artifact_id \
             AND a.description_id = o.description_id AND a.data = o.data"
        } else {
            "FROM artifacts o JOIN artifacts a ON a.description_id = o.description_id AND a.data = o.data"
        };
        (
            format!(
                "SELECT {ARTIFACT_COLS} {from} JOIN source_files s ON s.id = a.source_file_id \
                 WHERE o.id = ?1 AND a.id <> ?1 ORDER BY a.id LIMIT ?2"
            ),
            vec![Value::Integer(id), Value::Integer(limit + 1)],
        )
    };
    let mut rows = load(c, &sql, &values, |r| artifact_json(r, 0))?;
    let more = rows.len() as i64 > limit;
    rows.truncate(limit as usize);
    fill_media(c, st, &mut rows)?;
    Ok(json!({ "rows": rows, "hasMore": more }))
}

pub(crate) async fn artifact_duplicates(
    State(st): State<StoreRef>,
    Path(id): Path<i64>,
    Query(p): Query<Params>,
) -> ApiResult<Json<J>> {
    let limit = p
        .get("limit")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(1000)
        .clamp(1, 5000);
    with_store(&st, move |s| Ok(Json(s.artifact_duplicates(id, limit)?))).await
}

/// `?key=<record_key>` → `{ "id": … }`: where a link to a record points today.
pub(crate) async fn record_by_key(
    State(st): State<StoreRef>,
    Query(p): Query<Params>,
) -> ApiResult<Json<J>> {
    let key = p.get("key").cloned().unwrap_or_default();
    if key.is_empty() || key.len() > 200 {
        return Err(ApiError::bad("key is missing"));
    }
    with_store(&st, move |s| match s.record_id(&key)? {
        Some(id) => Ok(Json(json!({ "id": id }))),
        None => Err(ApiError(StatusCode::NOT_FOUND, "Record not found".into())),
    })
    .await
}

pub(crate) fn histogram(
    c: &Connection,
    from_sql: &str,
    time_expr: &str,
    w: &Sql,
    buckets: i64,
) -> ApiResult<J> {
    // One pass: with filters SQLite reads all matching rows anyway; span and buckets are
    // computed in memory afterwards (same calculation as `((t - min) * buckets) / span`).
    let mut stmt = c.prepare(&format!(
        "SELECT {time_expr} FROM {from_sql} WHERE {} AND {time_expr} IS NOT NULL",
        w.sql()
    ))?;
    let ts: Vec<i64> = stmt
        .query_map(params_from_iter(w.values.iter()), |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(buckets_of(ts, buckets))
}

/// Histogram from times (ms): span and `buckets` counters.
pub(crate) fn buckets_of(ts: Vec<i64>, buckets: i64) -> J {
    let (Some(&min), Some(&max)) = (ts.iter().min(), ts.iter().max()) else {
        return Histogram::json(None, None, vec![]);
    };
    let span = (max - min).max(1) + 1;
    let mut counts = vec![0i64; buckets as usize];
    for t in ts {
        let b = ((t - min) * buckets) / span;
        if (0..buckets).contains(&b) {
            counts[b as usize] += 1;
        }
    }
    Histogram::json(Some(min), Some(max), counts)
}

pub(crate) fn without(p: &Params, keys: &[&str]) -> Params {
    let mut q = p.clone();
    for k in keys {
        q.remove(*k);
    }
    q
}
