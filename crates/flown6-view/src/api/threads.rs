//! Conversations: list, one conversation, messages, attachments.

use super::*;

pub(crate) fn thread_cols(cat: &CaseCatalog) -> String {
    let target = query::thread_target();
    let (path, sha, parts, count) = if cat.derived {
        (
            "t.path",
            "t.sha256",
            "t.participants",
            "(SELECT count(*) FROM thread_participants tp WHERE tp.thread_id = t.id)",
        )
    } else {
        (
            "(SELECT s.path FROM artifacts x JOIN source_files s ON s.id = x.source_file_id WHERE x.id = t.first_id)",
            "(SELECT s.sha256 FROM artifacts x JOIN source_files s ON s.id = x.source_file_id WHERE x.id = t.first_id)",
            "NULL",
            "NULL",
        )
    };
    format!(
        "t.d, t.thread, t.last_ts / 1000000, t.n, t.att, t.first_id, \
         (SELECT group_concat(tl.tag_id) FROM notes.tag_links tl WHERE tl.target = {target}), \
         (SELECT count(*) FROM notes.notes nt WHERE nt.target = {target}), \
         {path}, {sha}, {parts}, {count}"
    )
}

pub(crate) fn thread_json(r: &Row) -> rusqlite::Result<J> {
    let d = text_lossy(r, 0).unwrap_or_default();
    let thread = text_lossy(r, 1).unwrap_or_default();
    let row = ThreadRow {
        key: format!("{d}|{thread}"),
        description_id: d,
        thread,
        last_activity: opt_int_lossy(r, 2),
        message_count: int_lossy(r, 3),
        attachment_count: int_lossy(r, 4),
        tags: id_list_sorted(text_lossy(r, 6)),
        comments: int_lossy(r, 7),
        path: text_lossy(r, 8),
        source_sha256: text_lossy(r, 9),
        participants: text_lossy(r, 10),
        participant_count: r.get::<_, Option<i64>>(11).ok().flatten(),
    };
    Ok(serde_json::to_value(row).unwrap_or(J::Null))
}

/// Participant line live (case files without `threads`): per field the first 50 names (byte
/// order), merged and sorted. One query per description and field for the whole page instead of per row.
pub(crate) fn fill_participants(
    c: &Connection,
    cat: &CaseCatalog,
    rows: &mut [J],
) -> ApiResult<()> {
    if cat.derived {
        return Ok(());
    }
    let mut by_desc: HashMap<String, Vec<String>> = HashMap::new();
    for r in rows.iter() {
        by_desc
            .entry(r["descriptionId"].as_str().unwrap_or_default().to_string())
            .or_default()
            .push(r["thread"].as_str().unwrap_or_default().to_string());
    }
    let mut names: HashMap<(String, String), Vec<String>> = HashMap::new();
    // All distinct names per conversation, for the count (the line keeps 50 per field).
    let mut all: HashMap<(String, String), std::collections::BTreeSet<String>> = HashMap::new();
    for (d, threads) in &by_desc {
        let Some(chat) = cat.get(d).and_then(|e| e.chat()) else {
            continue;
        };
        for f in [Some(&chat.sender), chat.recipient.as_ref()]
            .into_iter()
            .flatten()
        {
            let mut field: HashMap<&str, std::collections::BTreeSet<String>> = HashMap::new();
            for chunk in threads.chunks(400) {
                let sql = format!(
                    "SELECT DISTINCT coalesce(CAST(json_extract(data, ?2) AS TEXT), ''), CAST(json_extract(data, ?1) AS TEXT) FROM artifacts \
                     WHERE description_id = ?3 AND json_extract(data, ?1) IS NOT NULL AND coalesce(CAST(json_extract(data, ?2) AS TEXT), '') IN ({})",
                    (0..chunk.len())
                        .map(|i| format!("?{}", i + 4))
                        .collect::<Vec<_>>()
                        .join(",")
                );
                let mut values = vec![
                    Value::Text(jpath(f)),
                    Value::Text(jpath(&chat.thread)),
                    Value::Text(d.clone()),
                ];
                values.extend(chunk.iter().map(|t| Value::Text(t.clone())));
                let mut st = c.prepare(&sql)?;
                let mut q = st.query(params_from_iter(values.iter()))?;
                while let Some(r) = q.next()? {
                    let t: String = r.get(0)?;
                    if let Some(key) = chunk.iter().find(|x| **x == t) {
                        field.entry(key.as_str()).or_default().insert(r.get(1)?);
                    }
                }
            }
            for (t, set) in field {
                all.entry((d.clone(), t.to_string()))
                    .or_default()
                    .extend(set.iter().cloned());
                let list = names.entry((d.clone(), t.to_string())).or_default();
                for n in set.into_iter().take(50) {
                    if !list.contains(&n) {
                        list.push(n);
                    }
                }
            }
        }
    }
    for r in rows.iter_mut() {
        let key = (
            r["descriptionId"].as_str().unwrap_or_default().to_string(),
            r["thread"].as_str().unwrap_or_default().to_string(),
        );
        let mut list = names.remove(&key).unwrap_or_default();
        list.sort();
        r["participants"] = J::String(list.join(", "));
        r["participantCount"] = json!(all.get(&key).map_or(0, |s| s.len()));
    }
    Ok(())
}

/// Puts the set of conversations in place of [`query::THREAD_HITS_CHECKED`]: computed once per
/// search (cached), split into ID sections over several connections.
fn split_hits(c: &Connection, st: &AppState, w: &mut Sql) -> ApiResult<()> {
    // The full text is the first clause: its values are the first two.
    let Some(clause) = w
        .clauses
        .first_mut()
        .filter(|x| x.contains(query::THREAD_HITS_CHECKED))
    else {
        return Ok(());
    };
    let Some(Value::Text(fts)) = w.values.first().cloned() else {
        return Ok(());
    };
    let key = st.cache_key("thread hits checked", &[Value::Text(fts.clone())]);
    let ids = st.cache.get_or_compute(&key, &request_cancelled, || {
        Ok::<_, ApiError>(json!(checked_threads(c, st, &fts)?))
    })?;
    *clause = clause.replace(
        query::THREAD_HITS_CHECKED,
        "t.id IN (SELECT value FROM json_each(?))",
    );
    w.values.splice(0..2, [Value::Text(ids.to_string())]);
    Ok(())
}

/// Conversations with a message whose values match `fts`. Only messages of conversations not
/// found yet are compared.
fn checked_threads(c: &Connection, st: &AppState, fts: &str) -> ApiResult<Vec<i64>> {
    let (lo, hi): (Option<i64>, Option<i64>) = c.query_row(
        "SELECT (SELECT min(artifact_id) FROM thread_messages), (SELECT max(artifact_id) FROM thread_messages)",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let (Some(lo), Some(hi)) = (lo, hi) else {
        return Ok(vec![]);
    };
    let workers = scan_workers();
    // Values from the case file: the span must not overflow.
    let step = (hi.saturating_sub(lo) / (workers as i64 * 4)).max(16_384);
    let mut ranges = vec![];
    let mut a = lo;
    loop {
        let b = a.saturating_add(step - 1).min(hi);
        ranges.push((a, b));
        if b >= hi {
            break;
        }
        a = b + 1;
    }
    let found = std::sync::RwLock::new(std::collections::HashSet::<i64>::new());
    st.pool.scatter(c, ranges.len(), workers, &|conn, i| {
        let (lo, hi) = ranges[i];
        let mut stmt = conn.prepare(
            "SELECT tm.thread_id, a.data FROM thread_messages tm CROSS JOIN artifacts a ON a.id = tm.artifact_id \
             WHERE tm.artifact_id BETWEEN ?2 AND ?3 AND tm.artifact_id IN \
             (SELECT rowid FROM artifacts_fts WHERE artifacts_fts MATCH ?1 AND rowid BETWEEN ?2 AND ?3)",
        )?;
        let mut rows = stmt.query(rusqlite::params![fts, lo, hi])?;
        while let Some(r) = rows.next()? {
            let id: i64 = r.get(0)?;
            let known = || found.read().unwrap_or_else(|e| e.into_inner()).contains(&id);
            if !known()
                && flown6_case::lists::values_match(&text_lossy(r, 1).unwrap_or_default(), fts)
            {
                found.write().unwrap_or_else(|e| e.into_inner()).insert(id);
            }
        }
        Ok(())
    })?;
    let mut ids: Vec<i64> = found
        .into_inner()
        .unwrap_or_else(|e| e.into_inner())
        .into_iter()
        .collect();
    ids.sort_unstable();
    Ok(ids)
}

pub fn threads_page(c: &Connection, st: &AppState, p: &Params) -> ApiResult<J> {
    let cat = &st.catalog;
    let mut tq = query::thread_query(p, cat, true);
    split_hits(c, st, &mut tq.filter)?;
    let mut values = tq.from_values.clone();
    values.extend(tq.filter.values.iter().cloned());
    let (offset, limit) = query::paging(p, 500);
    let with_total = include_total(p);
    let sums = cached_rows(
        c,
        st,
        &format!(
            "SELECT count(*), coalesce(sum(t.n), 0) FROM {} WHERE {}",
            tq.from,
            tq.filter.sql()
        ),
        &values,
        |r| Ok(json!([cell(r, 0), cell(r, 1)])),
    )?;
    let total = sums.first().and_then(|v| v[0].as_i64()).unwrap_or(0);
    let messages = sums.first().and_then(|v| v[1].as_i64()).unwrap_or(0);
    let all_q = query::thread_query(p, cat, false);
    let all = cached_count(
        c,
        st,
        &format!("SELECT count(*) FROM {}", all_q.from),
        &all_q.from_values,
    )?;
    let mut rows = load(
        c,
        &format!(
            "SELECT {} FROM {} WHERE {} ORDER BY {} LIMIT {limit} OFFSET {offset}",
            thread_cols(cat),
            tq.from,
            tq.filter.sql(),
            query::thread_order(p, cat)
        ),
        &values,
        thread_json,
    )?;
    fill_participants(c, cat, &mut rows)?;
    let mut hq = query::thread_query(&without(p, &["from", "to"]), cat, true);
    split_hits(c, st, &mut hq.filter)?;
    let mut hv = hq.from_values.clone();
    hv.extend(hq.filter.values.iter().cloned());
    let hw = Sql {
        clauses: hq.filter.clauses.clone(),
        values: hv,
    };
    let hkey = st.cache_key(&format!("thist {} {}", hq.from, hw.sql()), &hw.values);
    let hist = match st.cache.get(&hkey) {
        Some(h) => h,
        None => {
            let h = histogram(c, &hq.from, "(t.last_ts / 1000000)", &hw, 36)?;
            st.cache.put(hkey, h.clone());
            h
        }
    };
    let has_more = offset + (rows.len() as i64) < total;
    Ok(
        json!({ "total": if with_total { total } else { -1 }, "all": all, "messages": messages, "offset": offset, "limit": limit, "hasMore": has_more, "rows": rows, "histogram": hist }),
    )
}

pub(crate) async fn threads(
    State(st): State<StoreRef>,
    Query(p): Query<Params>,
) -> ApiResult<Json<J>> {
    with_store(&st, move |s| Ok(Json(s.threads(&p)?))).await
}

pub(crate) fn split_key(p: &Params) -> ApiResult<(String, String)> {
    let key = p.get("key").ok_or_else(|| ApiError::bad("key missing"))?;
    let (d, t) = key
        .split_once('|')
        .ok_or_else(|| ApiError::bad("key: <description>|<thread>"))?;
    Ok((d.to_string(), t.to_string()))
}

pub fn thread_one(c: &Connection, st: &AppState, d: &str, t: &str) -> ApiResult<J> {
    let mut p = Params::new();
    p.insert("description".into(), d.to_string());
    let tq = query::thread_query(&p, &st.catalog, false);
    let mut values = tq.from_values.clone();
    values.push(Value::Text(t.to_string()));
    let mut row = c.query_row(
        &format!(
            "SELECT {} FROM {} WHERE t.thread = ?",
            thread_cols(&st.catalog),
            tq.from
        ),
        params_from_iter(values.iter()),
        thread_json,
    )?;
    fill_participants(c, &st.catalog, std::slice::from_mut(&mut row))?;
    Ok(row)
}

pub(crate) async fn thread_detail(
    State(st): State<StoreRef>,
    Actor(actor): Actor,
    Query(p): Query<Params>,
) -> ApiResult<Json<J>> {
    let (d, t) = split_key(&p)?;
    with_store(&st, move |s| {
        let r = s.thread(&d, &t)?;
        s.viewed(&actor, crate::audit::THREAD, &format!("t:{d}|{t}"));
        Ok(Json(r))
    })
    .await
}

pub(crate) fn thread_where(st: &AppState, d: &str, t: &str) -> Sql {
    let mut p = Params::new();
    p.insert("thread".into(), format!("{d}|{t}"));
    query::artifact_where(&p, &st.catalog, query::ALL)
}

/// Messages of a conversation, paged and newest first (exactly reversed to
/// `a.ts IS NULL, a.ts, a.id`): even conversations with tens of thousands of messages are fully
/// reachable, each page costs only its own rows.
pub fn thread_messages_json(
    c: &Connection,
    st: &AppState,
    d: &str,
    t: &str,
    p: &Params,
) -> ApiResult<J> {
    let w = thread_where(st, d, t);
    let (offset, limit) = query::paging(p, 300);
    // Determine the order of the whole conversation (IDs only) once and remember it for further
    // pages: otherwise each page looked up all messages to sort and count them. Then load only
    // the rows of the page.
    let order_sql = format!(
        "SELECT a.id FROM artifacts a WHERE {} ORDER BY a.ts IS NULL DESC, a.ts DESC, a.id DESC",
        w.sql()
    );
    let key = st.cache_key(&order_sql, &w.values);
    let all = match st.id_lists.get(&key) {
        Some(l) => l,
        None => st.id_lists.put(key, id_list(c, &order_sql, &w.values)?),
    };
    let total = all.len() as i64;
    // `around=<artifact id>`: the page that contains this message (a few newer ones above it),
    // so a message opened from a list shows up in its conversation without loading all before it.
    // `at=<ms>`: the oldest message at or after this time (jump to a day); after the newest
    // message the newest one.
    let at = match p.get("at").and_then(|v| v.parse::<i64>().ok()) {
        Some(ms) => {
            let mut values = w.values.clone();
            values.push(Value::Integer(ms.saturating_mul(1_000_000)));
            c.query_row(
                &format!(
                    "SELECT a.id FROM artifacts a WHERE {} AND a.ts >= ? ORDER BY a.ts, a.id LIMIT 1",
                    w.sql()
                ),
                params_from_iter(values.iter()),
                |r| r.get::<_, i64>(0),
            )
            .optional()?
            .or_else(|| all.first().copied())
        }
        None => None,
    };
    let focus = at
        .or_else(|| p.get("around").and_then(|v| v.parse::<i64>().ok()))
        .and_then(|id| all.iter().position(|&x| x == id).map(|i| (id, i)));
    let offset = match focus {
        Some((_, i)) => (i as i64 - (limit / 6).min(50)).max(0),
        None => offset,
    };
    let start = usize::try_from(offset).unwrap_or(usize::MAX).min(all.len());
    let end = start.saturating_add(limit as usize).min(all.len());
    let ids: Vec<i64> = all[start..end].to_vec();
    let mut rows = if ids.is_empty() {
        vec![]
    } else {
        let list = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
        let mut by_id: std::collections::HashMap<i64, J> = load(
            c,
            &format!("SELECT {ARTIFACT_COLS} FROM {FROM} WHERE a.id IN ({list})"),
            &[],
            |r| artifact_json(r, 0),
        )?
        .into_iter()
        .filter_map(|r| r["id"].as_i64().map(|id| (id, r)))
        .collect();
        ids.iter().filter_map(|id| by_id.remove(id)).collect()
    };
    fill_media(c, st, &mut rows)?;
    let n = rows.len() as i64;
    Ok(json!({
        "messages": rows,
        "total": total,
        "offset": offset,
        "limit": limit,
        "hasMore": offset + n < total,
        "focus": focus.map(|(id, _)| id),
    }))
}

/// Attachments of a conversation, paged by message and in the order of the history (newest
/// first): `offset`/`limit` count the messages with media (default 60). The order of these
/// messages (IDs only) is determined once and kept, like the history's; a page loads only its own
/// rows, so a conversation with thousands of attachments neither loads them all at once nor stops
/// at a cap.
pub fn thread_attachments_json(
    c: &Connection,
    st: &AppState,
    d: &str,
    t: &str,
    p: &Params,
) -> ApiResult<J> {
    let w = thread_where(st, d, t);
    let (offset, limit) = query::paging(p, 60);
    let order_sql = format!(
        "SELECT a.id FROM artifacts a WHERE {} \
         AND EXISTS (SELECT 1 FROM artifact_media am WHERE am.artifact_id = a.id) \
         ORDER BY a.ts IS NULL DESC, a.ts DESC, a.id DESC",
        w.sql()
    );
    let key = st.cache_key(&order_sql, &w.values);
    let all = match st.id_lists.get(&key) {
        Some(l) => l,
        None => st.id_lists.put(key, id_list(c, &order_sql, &w.values)?),
    };
    let total = all.len() as i64;
    let start = usize::try_from(offset).unwrap_or(usize::MAX).min(all.len());
    let end = start.saturating_add(limit as usize).min(all.len());
    let ids: Vec<i64> = all[start..end].to_vec();
    let mut rows = if ids.is_empty() {
        vec![]
    } else {
        let list = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
        let mut by_id: HashMap<i64, J> = load(
            c,
            &format!("SELECT {ARTIFACT_COLS} FROM {FROM} WHERE a.id IN ({list})"),
            &[],
            |r| artifact_json(r, 0),
        )?
        .into_iter()
        .filter_map(|r| r["id"].as_i64().map(|id| (id, r)))
        .collect();
        ids.iter().filter_map(|id| by_id.remove(id)).collect()
    };
    fill_media(c, st, &mut rows)?;
    let mut attachments = vec![];
    for r in &rows {
        for m in r["media"].as_array().into_iter().flatten() {
            let mut m = m.clone();
            m["artifactId"] = r["id"].clone();
            m["ts"] = r["ts"].clone();
            attachments.push(m);
        }
    }
    Ok(json!({
        "attachments": attachments,
        "messages": total,
        "offset": offset,
        "limit": limit,
        "hasMore": (end as i64) < total,
    }))
}

pub(crate) async fn thread_messages(
    State(st): State<StoreRef>,
    Query(p): Query<Params>,
) -> ApiResult<Json<J>> {
    let (d, t) = split_key(&p)?;
    with_store(&st, move |s| Ok(Json(s.thread_messages(&d, &t, &p)?))).await
}

pub(crate) async fn thread_attachments(
    State(st): State<StoreRef>,
    Query(p): Query<Params>,
) -> ApiResult<Json<J>> {
    let (d, t) = split_key(&p)?;
    with_store(&st, move |s| Ok(Json(s.thread_attachments(&d, &t, &p)?))).await
}
