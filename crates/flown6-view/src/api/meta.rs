//! Case meta and the data tree (counts per description and file kind).

use super::*;

/// Descriptions skipped by the run because they need a newer FLOW (ADR 0078):
/// `meta.skipped_descriptions` of the case file, in the case index those of all exhibits
/// (`meta.sources[].skippedDescriptions`); each `(id, sha256)` once, sorted by id.
pub(crate) fn skipped_descriptions(c: &Connection) -> J {
    let mut lists: Vec<J> = flown6_case::meta(c, "skipped_descriptions")
        .and_then(|s| serde_json::from_str(&s).ok())
        .into_iter()
        .collect();
    if let Some(sources) =
        flown6_case::meta(c, "sources").and_then(|s| serde_json::from_str::<Vec<J>>(&s).ok())
    {
        lists.extend(
            sources
                .into_iter()
                .map(|s| s["skippedDescriptions"].clone()),
        );
    }
    let mut seen = std::collections::BTreeMap::new();
    for d in lists.iter().filter_map(J::as_array).flatten() {
        if let (Some(id), Some(sha)) = (d["id"].as_str(), d["sha256"].as_str()) {
            seen.entry((id.to_string(), sha.to_string()))
                .or_insert_with(|| d.clone());
        }
    }
    J::Array(seen.into_values().collect())
}

/// `actor`: who asks; the UI shows the name as the author of new tags and comments.
/// `/api/meta` as JSON value (agent search). The route sends [`meta_bytes`].
pub fn meta_json(c: &Connection, st: &AppState, actor: &str) -> ApiResult<J> {
    let (mut base, descriptions) = meta_parts(c, st, actor)?;
    base["descriptions"] = serde_json::from_slice(&descriptions).unwrap_or(J::Array(vec![]));
    Ok(base)
}

/// `/api/meta` serialized. The descriptions (the whole catalog, most of the response) are
/// serialized once per case and inserted as they are, instead of being copied and serialized
/// again on every call.
pub fn meta_bytes(c: &Connection, st: &AppState, actor: &str) -> ApiResult<Vec<u8>> {
    let (base, descriptions) = meta_parts(c, st, actor)?;
    let mut out = serde_json::to_vec(&base).map_err(ApiError::internal)?;
    if out.last() != Some(&b'}') {
        return Err(ApiError::internal("meta is not an object"));
    }
    out.pop();
    out.reserve(descriptions.len() + 20);
    out.extend_from_slice(b",\"descriptions\":");
    out.extend_from_slice(&descriptions);
    out.push(b'}');
    Ok(out)
}

/// `meta` without `descriptions`, and the descriptions serialized.
fn meta_parts(
    c: &Connection,
    st: &AppState,
    actor: &str,
) -> ApiResult<(J, std::sync::Arc<Vec<u8>>)> {
    // Damaged case file: parts that cannot be read fall back to empty/0 instead of preventing
    // the whole UI; the finding is in `caseHealth`.
    let soft = |r: ApiResult<i64>| -> i64 {
        r.unwrap_or_else(|e| {
            if e.1.starts_with(CORRUPT_PREFIX) {
                st.note_corruption(&e.1);
            }
            0
        })
    };
    let mut counts = HashMap::new();
    let (artifacts, errors) = if let Some(d) = &st.derived {
        for s in &d.stats {
            if s.n > 0 {
                counts.insert(s.description_id.clone(), s.n);
            }
        }
        (
            d.stats.iter().map(|s| s.n).sum::<i64>(),
            d.stats.iter().map(|s| s.errors).sum::<i64>(),
        )
    } else {
        let r = (|| -> ApiResult<()> {
            let mut s = c.prepare("SELECT description_id, count(*) FROM artifacts GROUP BY 1")?;
            let mut rows = s.query([])?;
            while let Some(r) = rows.next()? {
                if let (Ok(k), Ok(v)) = (r.get::<_, String>(0), r.get::<_, i64>(1)) {
                    counts.insert(k, v);
                }
            }
            Ok(())
        })();
        soft(r.map(|_| 0));
        (
            soft(count(c, "SELECT count(*) FROM artifacts", &[])),
            soft(count(
                c,
                "SELECT count(*) FROM artifacts WHERE error IS NOT NULL",
                &[],
            )),
        )
    };
    let mut meta = Map::new();
    let r = (|| -> ApiResult<()> {
        let mut s = c.prepare("SELECT key, value FROM meta ORDER BY key")?;
        let mut rows = s.query([])?;
        while let Some(r) = rows.next()? {
            // Values lossy as text (wrong type, not UTF-8): never discard the whole response.
            let text = |i: usize| match r.get_ref(i) {
                Ok(ValueRef::Text(t)) | Ok(ValueRef::Blob(t)) => {
                    Some(String::from_utf8_lossy(t).into_owned())
                }
                Ok(ValueRef::Integer(v)) => Some(v.to_string()),
                Ok(ValueRef::Real(v)) => Some(v.to_string()),
                _ => None,
            };
            if let (Some(k), Some(v)) = (text(0), text(1)) {
                meta.insert(k, J::String(v));
            }
        }
        Ok(())
    })();
    soft(r.map(|_| 0));
    // Two subqueries: this way SQLite reads only the first or last index entry each.
    let (tmin, tmax): (Option<i64>, Option<i64>) = c
        .query_row(
            "SELECT (SELECT min(ts) FROM artifacts) / 1000000, (SELECT max(ts) FROM artifacts) / 1000000",
            [],
            |r| Ok((r.get(0).unwrap_or(None), r.get(1).unwrap_or(None))),
        )
        .map_err(ApiError::from)
        .unwrap_or_else(|e| {
            soft(Err(e));
            (None, None)
        });
    // Counted on write (case file, case index); otherwise here over all rows.
    let stored = |k: &str| meta_value(c, k).and_then(|v| v.parse::<i64>().ok());
    let source_files = stored(flown6_case::META_SOURCE_FILES_COUNT)
        .unwrap_or_else(|| soft(count(c, "SELECT count(*) FROM source_files", &[])));
    let media_count = stored(flown6_case::META_MEDIA_COUNT)
        .unwrap_or_else(|| soft(count(c, "SELECT count(*) FROM media", &[])));
    let hash = st.hash.get();
    let notes = st.notes_status();
    let case_health = {
        let h = st.health();
        let mut v = serde_json::to_value(&h).unwrap_or(J::Null);
        if let Some(o) = v.as_object_mut() {
            o.insert("message".into(), json!(h.message()));
        }
        v
    };
    // Without `excerpt`: the UI shows it only in a record's detail, which carries its own.
    // Without descriptions of platforms the case does not contain (the run skipped them) unless they
    // have records: they are most of the catalog and nothing in the UI shows them.
    let platforms: std::collections::HashSet<String> = crate::verification::sources(c, st)
        .into_iter()
        .flat_map(|s| s.systems.into_iter().map(|(p, _)| p))
        .collect();
    let serialize = |counts: &HashMap<String, i64>| {
        let mut all = st.catalog.descriptions_json_with(counts, false);
        if !platforms.is_empty()
            && let J::Array(list) = &mut all
        {
            list.retain(|d| {
                d["count"].as_i64().unwrap_or(0) > 0
                    || d["platform"].as_str().is_none_or(|p| platforms.contains(p))
            });
        }
        std::sync::Arc::new(serde_json::to_vec(&all).unwrap_or_else(|_| b"[]".to_vec()))
    };
    // With counters from the run (schema 5) built once; counted live (older or damaged
    // case files) anew every time.
    let descriptions = match &st.derived {
        Some(_) => st
            .meta_descriptions
            .get_or_init(|| serialize(&counts))
            .clone(),
        None => serialize(&counts),
    };
    let base = json!({
        "name": match &st.fall {
            Some(f) => f.manifest.name.clone(),
            None => st.case_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        },
        "path": st.opened_path().display().to_string(),
        // Case (ADR 0033): path of the case index; otherwise `path` holds the case file.
        "casePath": st.fall.as_ref().map(|_| st.case_path.display().to_string()),
        "caseSha256": match &hash { crate::state::HashState::Ready(h) => json!(h), _ => J::Null },
        "caseSha256Pending": matches!(hash, crate::state::HashState::Pending),
        "caseSha256Error": match &hash { crate::state::HashState::Failed(e) => json!(e), _ => J::Null },
        // Integrity: SHA-256 recorded in the run report when the case file was written, and whether
        // the file still matches it (null: no run report, or hash still being computed).
        "caseSha256Expected": st.expected_case_sha256(),
        "caseSha256Verified": st.integrity(),
        "meta": meta,
        // Descriptions the run skipped because they need a newer FLOW (ADR 0078).
        "skippedDescriptions": skipped_descriptions(c),
        "groups": catalog::groups_json(),
        // The full-text index folds German spellings (tokenizer `flown6_fold`): the
        // highlighting in the UI folds the same way.
        "ftsFold": flown6_case::fold::search_folds(c),
        "totals": {
            "artifacts": artifacts,
            "sourceFiles": source_files,
            "media": media_count,
            "errors": errors,
        },
        "timeMin": tmin,
        "timeMax": tmax,
        "notes": {
            "available": true,
            "readOnly": false,
            "persistent": st.notes_state.persistent,
            "path": st.notes_state.path.display().to_string(),
            "boundCase": notes.bound_case,
            "warning": notes.warning,
        },
        "image": { "available": st.image.is_some(), "path": st.image_path.as_ref().map(|p| p.display().to_string()) },
        "store": { "path": st.store.display().to_string(), "available": st.has_store(), "paths": st.stores.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(), "zip": st.media_stores.iter().any(|s| s.has_zip()) },
        // Case with several exhibits (ADR 0033).
        "fall": st.fall.as_ref().map(|f| json!({
            "dir": f.dir.display().to_string(),
            "id": f.manifest.id,
            "name": f.manifest.name,
            "reference": f.manifest.reference,
            "exhibits": f.manifest.exhibits,
        })),
        "hashset": { "count": st.hashset.len(), "sources": st.hashset_sources.iter().map(|p| p.display().to_string()).collect::<Vec<_>>() },
        // Sources of a merged case (`flowN6 merge`).
        "sources": meta_value(c, "sources").and_then(|v| serde_json::from_str::<J>(&v).ok()).filter(J::is_array).unwrap_or(json!([])),
        // Hardening: finding on the case file (damaged, salvaged, limited); `message` for the notice.
        "caseHealth": case_health,
        // Processing errors (ADR 0065) from `errors.jsonl`; fields according to
        // canonical-data-layer (Q5: skipped records are reported).
        "problems": run_problems(st),
        "author": actor,
        "mode": "server",
        "session": st.session,
        "version": env!("CARGO_PKG_VERSION"),
    });
    Ok((base, descriptions))
}

/// `errors.jsonl` of the case (with several exhibits: of all) summarized: `import_error` (short
/// text or null), `import_skipped_count` (errors that cost data), `import_error_samples` (largest
/// groups), plus totals per kind for the optional display.
pub(crate) fn run_problems(st: &AppState) -> J {
    // The error log of this case file (`errors.jsonl` next to `case.db`, `<name>.errors.jsonl`
    // otherwise; never the log of another case file in the same folder).
    let mut paths: Vec<_> = flown6_case::store::errors_log_of(&st.case_path)
        .into_iter()
        .collect();
    if let Some(f) = &st.fall {
        paths = f
            .manifest
            .exhibits
            .iter()
            .filter_map(|e| {
                flown6_case::store::errors_log_of(&flown6_case::fall::resolve_stored(
                    &f.dir, &e.case,
                ))
            })
            .collect();
        // Damaged exhibits while building the case index (ADR 0065).
        paths.push(f.dir.join(flown6_case::fall::INDEX_ERRORS));
    }
    let mut total = flown6_guard::problems::Summary::default();
    let mut found = false;
    for p in paths {
        let Ok(s) = flown6_guard::problems::read_summary(&p) else {
            continue;
        };
        found = true;
        total.total += s.total;
        for (k, v) in s.by_kind {
            *total.by_kind.entry(k).or_default() += v;
        }
        for (k, v) in s.by_stage {
            *total.by_stage.entry(k).or_default() += v;
        }
        total.groups.extend(s.groups);
    }
    if !found {
        return J::Null;
    }
    // Notices, uncovered structures and case files that differ from their run report (shown as
    // case problems of their own) cost no data.
    let skipped: u64 = total
        .by_kind
        .iter()
        .filter(|(k, _)| {
            !matches!(k.as_str(), "warning" | "uncovered")
                && k.as_str() != flown6_case::fall::PROBLEM_INTEGRITY
        })
        .map(|(_, v)| *v)
        .sum();
    total.groups.sort_by_key(|g| std::cmp::Reverse(g.count));
    let samples: Vec<J> = total
        .groups
        .iter()
        .take(10)
        .map(|g| {
            json!({
                "stage": g.stage, "kind": g.kind, "source": g.source,
                "count": g.count, "example": g.example,
            })
        })
        .collect();
    // Notices of the image access (unreadable ranges read as zeros, incomplete segment series,
    // partitions or file systems left out): the evidence was not read completely. Shown always,
    // not only with the optional error display.
    let image_samples: Vec<J> = total
        .groups
        .iter()
        .filter(|g| g.stage == "image")
        .take(5)
        .map(|g| json!(g.example))
        .collect();
    json!({
        "import_error": (skipped > 0).then(|| if st.fall.is_some() {
            format!(
                "{skipped} errors during processing; the affected files or records are missing (details: errors.jsonl of the exhibits and fall.errors.jsonl of the case)"
            )
        } else {
            format!(
                "{skipped} errors during processing; the affected files or records are missing (details: errors.jsonl)"
            )
        }),
        "import_skipped_count": skipped,
        "import_error_samples": samples,
        "total": total.total,
        "byKind": total.by_kind,
        "imageWarnings": total.by_stage.get("image").copied().unwrap_or(0),
        "imageWarningSamples": image_samples,
    })
}

pub(crate) async fn meta(State(st): State<StoreRef>, Actor(actor): Actor) -> ApiResult<Response> {
    let body = with_store(&st, move |s| s.meta_bytes(&actor)).await?;
    Ok((
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )],
        body,
    )
        .into_response())
}

/// Navigation counters of a case index filtered to some exhibits, from `exhibit_stats`; `None`
/// if other filters are set, the table is missing (older index) or an exhibit is not in it.
/// Duplicate groups never span exhibits, so the per-exhibit duplicates are exact.
fn exhibit_tree(c: &Connection, st: &AppState, p: &Params) -> ApiResult<Option<Vec<J>>> {
    let Some(ranges) = query::source_id_ranges(p, &st.catalog) else {
        return Ok(None);
    };
    if st.derived.is_none() || ranges.is_empty() {
        return Ok(None);
    }
    let mut rest = p.clone();
    rest.remove("sources");
    let all = query::artifact_where(&rest, &st.catalog, query::ALL);
    if !query::without_dedupe(&all).clauses.is_empty() {
        return Ok(None);
    }
    let dedupe = query::has_dedupe(&all);
    let has_table = c
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'exhibit_stats'",
            [],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if !has_table {
        return Ok(None);
    }
    let names: Vec<String> = p
        .get("sources")
        .map(|v| {
            v.split(',')
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let known: i64 = c.query_row(
        &format!(
            "SELECT count(DISTINCT prefix) FROM exhibit_stats WHERE prefix IN ({})",
            query::placeholders(names.len())
        ),
        params_from_iter(names.iter()),
        |r| r.get(0),
    )?;
    if known != names.len() as i64 {
        return Ok(None);
    }
    let mut stmt = c.prepare(&format!(
        "SELECT description_id, sum(n), sum(deleted), sum(duplicates), sum(duplicates_deleted) \
         FROM exhibit_stats WHERE prefix IN ({}) GROUP BY 1 ORDER BY 1",
        query::placeholders(names.len())
    ))?;
    let rows = stmt.query_map(params_from_iter(names.iter()), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, i64>(4)?,
        ))
    })?;
    let mut items = vec![];
    for row in rows {
        let (desc, n, del, dup, dup_del) = row?;
        let (n, del) = if dedupe {
            (n - dup, del - dup_del)
        } else {
            (n, del)
        };
        if n > 0 {
            let mut item = json!({ "descriptionId": desc, "count": n, "deleted": del.max(0) });
            if dedupe && dup > 0 {
                item["duplicates"] = json!(dup);
            }
            items.push(item);
        }
    }
    Ok(Some(items))
}

pub fn tree_json(c: &Connection, st: &AppState, p: &Params) -> ApiResult<J> {
    let opts = |range| Opts {
        scope: false,
        range,
        columns: false,
        events: false,
    };
    let w = query::artifact_where(p, &st.catalog, opts(true));
    // "Carving" filter alone (ADR 0028): counters minus the carved ones per description.
    let carved = query::carved_mode(p).zip(query::carved_index(&st.catalog));
    let unfiltered = match carved {
        Some(_) => query::without_carved(p),
        None => p.clone(),
    };
    if let (Some(d), Some((mode, ix))) = (&st.derived, carved)
        && query::artifact_where(&unfiltered, &st.catalog, opts(true))
            .clauses
            .is_empty()
        && d.stats.iter().all(|s| s.deleted.is_some())
    {
        let mut items = vec![];
        for s in d.stats.iter().filter(|s| s.n > 0) {
            let cv = ix.counts_of(&s.description_id);
            let n = cv.apply(mode, s.n, false);
            // Carved artifacts are deleted (Q3).
            let del = cv.apply(mode, s.deleted.unwrap_or(0), false);
            if n > 0 {
                items
                    .push(json!({ "descriptionId": s.description_id, "count": n, "deleted": del }));
            }
        }
        add_alert_counts(c, st, &w, &mut items)?;
        let (kinds, groups) = kind_counts(c, st, &w)?;
        return Ok(json!({ "items": items, "kinds": kinds, "groups": groups }));
    }
    // Only the "Sources" filter of a case index (with or without "merge duplicates"): from the
    // counters per exhibit (`exhibit_stats`) instead of counting the exhibits' records (seconds
    // on an exhibit with ten million records).
    if carved.is_none()
        && let Some(mut items) = exhibit_tree(c, st, p)?
    {
        add_alert_counts(c, st, &w, &mut items)?;
        // File kinds from the media sets of these exhibits (one more pass over their records
        // otherwise).
        let sets = st.derived.as_ref().and_then(|d| d.media_sets.as_ref());
        let names: Vec<String> = p
            .get("sources")
            .map(|v| {
                v.split(',')
                    .map(str::trim)
                    .filter(|x| !x.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let counts: HashMap<&str, i64> = items
            .iter()
            .filter_map(|i| Some((i["descriptionId"].as_str()?, i["count"].as_i64()?)))
            .collect();
        let dedupe = query::has_dedupe(&w);
        let (kinds, groups) = match sets
            .and_then(|sets| kinds_from_sets(c, st, &counts, sets, dedupe, Some(&names)))
        {
            Some(r) => r,
            None => kind_counts(c, st, &w)?,
        };
        return Ok(json!({ "items": items, "kinds": kinds, "groups": groups }));
    }
    if let Some(d) = &st.derived
        && query::without_dedupe(&query::artifact_where(
            &unfiltered,
            &st.catalog,
            opts(false),
        ))
        .clauses
        .is_empty()
    {
        // Without filter from the counters, with time range per description via `artifacts_desc_ts`.
        // Merge duplicates (schema 8): counters minus the precomputed duplicates.
        let dedupe = query::has_dedupe(&w);
        let w_all = w.clone();
        let w = if dedupe
            && query::without_dedupe(&w).clauses.is_empty()
            && d.stats.iter().all(|s| s.duplicates.is_some())
        {
            query::without_dedupe(&w)
        } else {
            w_all.clone()
        };
        let sub = |s: &crate::derived::DescStat| {
            if dedupe && w.clauses.is_empty() {
                s.duplicates.unwrap_or((0, 0))
            } else {
                (0, 0)
            }
        };
        let mut items = vec![];
        let range = w.clauses.join(" AND ");
        let stored = w.clauses.is_empty() && d.stats.iter().all(|s| s.deleted.is_some());
        let deleted = if stored {
            HashMap::new()
        } else {
            deleted_counts(c, st, &w)?
        };
        // Only a time range: whole hours and days from the time series (`time_counts`), only
        // the edges counted live, like the histogram. Counting the records of each description in
        // a range over most of the case read millions of index entries (seconds).
        let ranged = range_counts(c, d, p, &w)?;
        for s in d.stats.iter().filter(|s| s.n > 0) {
            let n = if w.clauses.is_empty() {
                s.n - sub(s).0
            } else if let Some(r) = &ranged {
                r.get(&s.id).copied().unwrap_or(0)
            } else {
                let mut values = vec![Value::Text(s.description_id.clone())];
                values.extend(w.values.iter().cloned());
                count(
                    c,
                    &format!(
                        "SELECT count(*) FROM artifacts a WHERE a.description_id = ? AND {range}"
                    ),
                    &values,
                )?
            };
            if n > 0 {
                let del = if stored {
                    s.deleted.unwrap_or(0) - sub(s).1
                } else {
                    deleted.get(&s.description_id).copied().unwrap_or(0)
                };
                let mut item =
                    json!({ "descriptionId": s.description_id, "count": n, "deleted": del });
                // Hidden duplicates (ADR 0072), for the tooltip of the navigation.
                if sub(s).0 > 0 {
                    item["duplicates"] = json!(sub(s).0);
                }
                items.push(item);
            }
        }
        add_alert_counts(c, st, &w_all, &mut items)?;
        let (kinds, groups) = kind_counts(c, st, &w_all)?;
        return Ok(json!({ "items": items, "kinds": kinds, "groups": groups }));
    }
    // "Merge duplicates" with other filters (a search): counted without the clause, the matching
    // duplicates taken off per description afterwards (`dedupe_apart`).
    let w_shown = w.clone();
    let apart = dedupe_apart(c, st, p, &w)?;
    let (p, w) = match &apart {
        Some(a) => (&a.params, a.rest.clone()),
        None => (p, w),
    };
    let from = from_for(&[&w.sql()]);
    let sql = format!(
        "SELECT a.description_id, count(*), total({}) FROM {from} WHERE {} GROUP BY 1 ORDER BY 1",
        query::DELETED,
        w.sql()
    );
    let key = st.cache_key(&sql, &w.values);
    let scan = scan_plan(c, st, p, None, &w, "", false)?;
    let mut rows = match (st.cache.get(&key), &scan) {
        (Some(J::Array(rows)), _) => rows,
        // Split: group per section, add up the groups (order as with `ORDER BY 1`).
        (_, Some(scan)) => {
            let from = Scan::from(&w.sql());
            let parts = st
                .pool
                .scatter(c, scan.ranges.len(), scan.workers, &|conn, i| {
                    let mut stmt = conn.prepare(&format!(
                        "SELECT a.description_id, count(*), total({}) FROM {from} WHERE {} GROUP BY 1",
                        query::DELETED,
                        scan.where_sql(&w, i)
                    ))?;
                    let rows = stmt.query_map(params_from_iter(w.values.iter()), |r| {
                        Ok((
                            text_lossy(r, 0).unwrap_or_default(),
                            r.get::<_, i64>(1)?,
                            r.get::<_, f64>(2)?,
                        ))
                    })?;
                    rows.collect::<Result<Vec<_>, _>>()
                })?;
            let mut by_desc: std::collections::BTreeMap<String, (i64, f64)> = Default::default();
            for (d, n, del) in parts.into_iter().flatten() {
                let e = by_desc.entry(d).or_default();
                e.0 += n;
                e.1 += del;
            }
            let rows: Vec<J> = by_desc
                .into_iter()
                .map(|(d, (n, del))| json!({ "descriptionId": d, "count": n, "deleted": del as i64 }))
                .collect();
            st.cache.put(key, J::Array(rows.clone()));
            rows
        }
        _ => cached_rows(c, st, &sql, &w.values, |r| {
            Ok(
                json!({ "descriptionId": cell(r, 0), "count": cell(r, 1), "deleted": r.get::<_, f64>(2)? as i64 }),
            )
        })?,
    };
    if let Some(apart) = &apart
        && !apart.candidates.is_empty()
    {
        let (sql, values) = apart.left_out_sql(
            c,
            st,
            &format!("a.description_id, count(*), total({})", query::DELETED),
            " GROUP BY 1",
        )?;
        let mut stmt = c.prepare(&sql)?;
        let off: HashMap<String, (i64, i64)> = stmt
            .query_map(params_from_iter(values.iter()), |r| {
                Ok((
                    text_lossy(r, 0).unwrap_or_default(),
                    (r.get::<_, i64>(1)?, r.get::<_, f64>(2)? as i64),
                ))
            })?
            .collect::<Result<_, _>>()?;
        if !off.is_empty() {
            rows = rows
                .into_iter()
                .filter_map(|mut r| {
                    if let Some(&(n, del)) = r["descriptionId"].as_str().and_then(|d| off.get(d)) {
                        let left = r["count"].as_i64().unwrap_or(0) - n;
                        if left <= 0 {
                            return None;
                        }
                        r["count"] = json!(left);
                        r["deleted"] = json!((r["deleted"].as_i64().unwrap_or(0) - del).max(0));
                    }
                    Some(r)
                })
                .collect();
        }
    }
    // File kinds: the pass over the media without the clause too, the left-out records skipped.
    let mut left_out = std::collections::HashSet::new();
    if let Some(apart) = &apart
        && !apart.candidates.is_empty()
    {
        let (sql, values) = apart.left_out_sql(c, st, "a.id", "")?;
        let mut stmt = c.prepare(&sql)?;
        for id in stmt.query_map(params_from_iter(values.iter()), |r| r.get::<_, i64>(0))? {
            left_out.insert(id?);
        }
    }
    add_alert_counts(c, st, &w_shown, &mut rows)?;
    // The file kinds of the matching records: one more pass over all hits (with a tag filter on
    // a million records, seconds). Cached like the counters above, under the same revision.
    let kinds_key = st.cache_key(
        &format!("tree kinds: {} apart {}", w.sql(), left_out.len()),
        &w.values,
    );
    let kinds = st
        .cache
        .get_or_compute(&kinds_key, &request_cancelled, || {
            let (kinds, groups) = kind_counts_of(c, st, &w, &rows, scan.as_ref(), &left_out)?;
            Ok::<_, ApiError>(json!([kinds, groups]))
        })?;
    Ok(json!({ "items": rows, "kinds": kinds[0], "groups": kinds[1] }))
}

/// Like [`kind_counts`] with filters, when the counters per description (`items`) are already
/// known: one pass over the media of the matching records instead of five queries over all
/// hits. The subcategory counters are derived from it in memory; same rules as
/// [`query::kind_clause`].
pub(crate) fn kind_counts_of(
    c: &Connection,
    st: &AppState,
    w: &query::Sql,
    items: &[J],
    scan: Option<&Scan>,
    skip: &std::collections::HashSet<i64>,
) -> ApiResult<(J, J)> {
    let counts: HashMap<&str, i64> = items
        .iter()
        .filter_map(|r| Some((r["descriptionId"].as_str()?, r["count"].as_i64()?)))
        .collect();
    let matching: i64 = counts.values().sum();
    let linked = cached_count(c, st, "SELECT count(*) FROM artifact_media", &[])?;
    let cols = format!(
        "a.id, a.description_id, km.sha256 IS NOT NULL, {}",
        query::KIND_EXPR
    );
    let media = "JOIN artifact_media kam ON kam.artifact_id = a.id LEFT JOIN media km ON km.sha256 = kam.media_sha256";
    type MediaRow = (i64, String, bool, String);
    let read = |r: &Row| -> rusqlite::Result<MediaRow> {
        Ok((
            r.get(0)?,
            text_lossy(r, 1).unwrap_or_default(),
            r.get::<_, i64>(2)? == 1,
            text_lossy(r, 3).unwrap_or_default(),
        ))
    };
    let rows: Vec<MediaRow> = if linked < matching {
        // Few media, many hits: start from the links, filters checked per row.
        let join_s = if query::refs(&w.sql(), "s") {
            " CROSS JOIN source_files s ON s.id = a.source_file_id"
        } else {
            ""
        };
        let mut stmt = c.prepare(&format!(
            "SELECT {cols} FROM artifact_media kam CROSS JOIN artifacts a ON a.id = kam.artifact_id{join_s} \
             LEFT JOIN media km ON km.sha256 = kam.media_sha256 WHERE {}",
            w.sql()
        ))?;
        stmt.query_map(params_from_iter(w.values.iter()), read)?
            .collect::<Result<_, _>>()?
    } else if let Some(scan) = scan {
        let from = Scan::from(&w.sql());
        st.pool
            .scatter(c, scan.ranges.len(), scan.workers, &|conn, i| {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {cols} FROM {from} {media} WHERE {}",
                    scan.where_sql(w, i)
                ))?;
                let rows = stmt.query_map(params_from_iter(w.values.iter()), read)?;
                rows.collect::<Result<Vec<_>, _>>()
            })?
            .into_iter()
            .flatten()
            .collect()
    } else {
        let mut stmt = c.prepare(&format!(
            "SELECT {cols} FROM {} {media} WHERE {}",
            from_for(&[&w.sql()]),
            w.sql()
        ))?;
        stmt.query_map(params_from_iter(w.values.iter()), read)?
            .collect::<Result<_, _>>()?
    };
    // Per record with medium: description and file kinds of its media.
    let mut by_artifact: HashMap<i64, (String, u32)> = HashMap::new();
    // `skip`: records the caller's filters leave out after the pass (duplicates, `dedupe_apart`).
    for (id, desc, has_media, kind) in rows.into_iter().filter(|r| !skip.contains(&r.0)) {
        let e = by_artifact.entry(id).or_insert((desc, 0));
        if has_media {
            e.1 |= kind_bit(&kind).unwrap_or(0);
        }
    }
    let entries = by_artifact
        .into_values()
        .map(|(d, m)| (d, m, 1))
        .collect::<Vec<_>>();
    Ok(kinds_from_masks(st, &counts, &entries))
}

/// File kinds of "Media" and "Documents" in a fixed bit order.
pub(crate) fn all_kinds() -> Vec<&'static str> {
    query::MEDIA_KINDS
        .iter()
        .chain(query::DOCUMENT_KINDS.iter())
        .copied()
        .collect()
}

pub(crate) fn kind_bit(k: &str) -> Option<u32> {
    all_kinds().iter().position(|x| *x == k).map(|i| 1u32 << i)
}

pub(crate) fn kind_mask(ks: &[&str]) -> u32 {
    ks.iter()
        .filter_map(|k| kind_bit(k))
        .fold(0u32, |a, b| a | b)
}

/// Counters of the subcategories and groups from records with media, summarized as
/// (description, bit mask of the file kinds of its media, count), and the hits per description
/// (`counts`). Same rules as [`query::kind_clause`].
pub(crate) fn kinds_from_masks(
    st: &AppState,
    counts: &HashMap<&str, i64>,
    entries: &[(String, u32, i64)],
) -> (J, J) {
    let all_kinds = all_kinds();
    let mut with_media: HashMap<&str, i64> = HashMap::new();
    for (desc, _, n) in entries {
        *with_media.entry(desc.as_str()).or_default() += n;
    }
    // Records of the category without a linked medium.
    let in_category = |category: &str| st.catalog.ids_where(|d| d.category() == category);
    let without_media = |category: &str| -> i64 {
        in_category(category)
            .iter()
            .map(|d| {
                let n = counts.get(d.as_str()).copied().unwrap_or(0);
                (n - with_media.get(d.as_str()).copied().unwrap_or(0)).max(0)
            })
            .sum()
    };
    let having = |mask: u32| -> i64 {
        entries
            .iter()
            .filter(|(_, m, _)| m & mask != 0)
            .map(|(_, _, n)| n)
            .sum()
    };
    let mut kinds: std::collections::BTreeMap<String, i64> = Default::default();
    for k in &all_kinds {
        let mut n = having(kind_mask(&[k]));
        match *k {
            "media-other" => n += without_media("media"),
            "documents-other" => n += without_media("documents"),
            _ => {}
        }
        if n > 0 {
            kinds.insert(k.to_string(), n);
        }
    }
    let notes: std::collections::HashSet<String> = in_category("notes").into_iter().collect();
    let doc_mask = kind_mask(&query::DOCUMENT_KINDS);
    let documents = entries
        .iter()
        .filter(|(d, m, _)| m & doc_mask != 0 && !notes.contains(d))
        .map(|(_, _, n)| n)
        .sum::<i64>()
        + notes
            .iter()
            .map(|d| counts.get(d.as_str()).copied().unwrap_or(0))
            .sum::<i64>()
        + without_media("documents");
    let mut groups = Map::new();
    groups.insert(
        "media".into(),
        json!(having(kind_mask(&query::MEDIA_KINDS)) + without_media("media")),
    );
    groups.insert("documents".into(), json!(documents));
    (json!(kinds), J::Object(groups))
}

/// [`kind_counts`] without filter (at most "Merge duplicates") from the precomputed table
/// `media_sets`; `None` if it is missing or the counters per description are incomplete.
pub(crate) fn kind_counts_precomputed(
    c: &Connection,
    st: &AppState,
    dedupe: bool,
) -> Option<(J, J)> {
    let d = st.derived.as_ref()?;
    let sets = d.media_sets.as_ref()?;
    if dedupe && d.stats.iter().any(|s| s.duplicates.is_none()) {
        return None;
    }
    let counts: HashMap<&str, i64> = d
        .stats
        .iter()
        .filter(|s| s.n > 0)
        .map(|s| {
            let dups = if dedupe {
                s.duplicates.map(|x| x.0).unwrap_or(0)
            } else {
                0
            };
            (s.description_id.as_str(), s.n - dups)
        })
        .collect();
    kinds_from_sets(c, st, &counts, sets, dedupe, None)
}

/// File kinds from the precomputed media sets: `counts` are the records per description in the
/// counted part; `sources`: only the sets of these exhibits (case index), else all.
fn kinds_from_sets(
    c: &Connection,
    st: &AppState,
    counts: &HashMap<&str, i64>,
    sets: &[flown6_query::derived::MediaSet],
    dedupe: bool,
    sources: Option<&[String]>,
) -> Option<(J, J)> {
    // MIME type → file kind with the same SQL expression as the live count.
    let mut kind_of: HashMap<&str, u32> = HashMap::new();
    let mut stmt = c
        .prepare(&format!(
            "SELECT {} FROM (SELECT ?1 AS mime) km",
            query::KIND_EXPR
        ))
        .ok()?;
    let mut entries: Vec<(String, u32, i64)> = vec![];
    for s in sets
        .iter()
        .filter(|s| !(dedupe && s.dup))
        .filter(|s| sources.is_none_or(|list| list.contains(&s.source)))
    {
        let mut mask = 0u32;
        for m in &s.mimes {
            let bit = match kind_of.get(m.as_str()) {
                Some(b) => *b,
                None => {
                    let k: String = stmt.query_row([m], |r| r.get(0)).ok()?;
                    let b = kind_bit(&k).unwrap_or(0);
                    kind_of.insert(m.as_str(), b);
                    b
                }
            };
            mask |= bit;
        }
        entries.push((s.description_id.clone(), mask, s.n));
    }
    Some(kinds_from_masks(st, counts, &entries))
}

/// Counters of the subcategories of "Media" and "Documents" under the clauses `w`: per file kind
/// ([`query::KIND_EXPR`]) the records with such a medium – across all descriptions, i.e. also
/// chat attachments –, plus per group the records in total (a record with image and video
/// counts in both subcategories, in the group once). Only entries with hits.
pub(crate) fn kind_counts(c: &Connection, st: &AppState, w: &query::Sql) -> ApiResult<(J, J)> {
    // Without filter (or only "Merge duplicates"): precomputed instead of over all records.
    let dedupe = query::has_dedupe(w);
    if query::without_dedupe(w).clauses.is_empty()
        && let Some(r) = kind_counts_precomputed(c, st, dedupe)
    {
        return Ok(r);
    }
    let kind = query::KIND_EXPR;
    let sql = if w.clauses.is_empty() {
        format!(
            "SELECT {kind}, count(DISTINCT kam.artifact_id) FROM artifact_media kam \
             JOIN media km ON km.sha256 = kam.media_sha256 GROUP BY 1 ORDER BY 1"
        )
    } else {
        format!(
            "SELECT {kind}, count(DISTINCT a.id) FROM {} JOIN artifact_media kam ON kam.artifact_id = a.id \
             JOIN media km ON km.sha256 = kam.media_sha256 WHERE {} GROUP BY 1 ORDER BY 1",
            from_for(&[&w.sql()]),
            w.sql()
        )
    };
    let rows = cached_rows(c, st, &sql, &w.values, |r| {
        Ok(json!([cell(r, 0), cell(r, 1)]))
    })?;
    let mut kinds: std::collections::BTreeMap<String, i64> = rows
        .iter()
        .filter_map(|r| Some((r[0].as_str()?.to_string(), r[1].as_i64()?)))
        .collect();
    let under = |list: &str| -> ApiResult<i64> {
        let Some((clause, values)) = query::kind_clause(list, &st.catalog) else {
            return Ok(0);
        };
        let mut all = Sql {
            clauses: w.clauses.clone(),
            values: w.values.clone(),
        };
        all.push(clause, values);
        cached_count(
            c,
            st,
            &format!(
                "SELECT count(*) FROM {} WHERE {}",
                from_for(&[&all.sql()]),
                all.sql()
            ),
            &all.values,
        )
    };
    // "Other" includes the records of the category without a linked medium.
    for k in ["media-other", "documents-other"] {
        let n = under(k)?;
        if n > 0 {
            kinds.insert(k.to_string(), n);
        } else {
            kinds.remove(k);
        }
    }
    let mut groups = Map::new();
    for (group, list) in [
        ("media", query::MEDIA_KINDS.join(",")),
        (
            "documents",
            format!("{},notes", query::DOCUMENT_KINDS.join(",")),
        ),
    ] {
        groups.insert(group.to_string(), json!(under(&list)?));
    }
    Ok((json!(kinds), J::Object(groups)))
}

/// Hits of lists with effect "Highlight" per description (ADR 0019) under the clauses `w`;
/// sets `alerts` on the entries of the tree if there are such hits.
pub(crate) fn add_alert_counts(
    c: &Connection,
    st: &AppState,
    w: &query::Sql,
    items: &mut [J],
) -> ApiResult<()> {
    let any: bool = c
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM notes.lists WHERE policy = 'alert' AND hits > 0)",
            [],
            |r| r.get(0),
        )
        .unwrap_or(false);
    if !any {
        return Ok(());
    }
    let from = from_for(&[&w.sql()]);
    let rows = cached_rows(
        c,
        st,
        &format!(
            "SELECT a.description_id, count(*) FROM {from} WHERE {} AND a.record_key IN \
             (SELECT lh.record_key FROM notes.list_hits lh JOIN notes.lists ll ON ll.id = lh.list_id WHERE ll.policy = 'alert') \
             GROUP BY 1",
            w.sql()
        ),
        &w.values,
        |r| Ok(json!([cell(r, 0), cell(r, 1)])),
    )?;
    let counts: HashMap<String, i64> = rows
        .iter()
        .filter_map(|r| Some((r[0].as_str()?.to_string(), r[1].as_i64()?)))
        .collect();
    for it in items.iter_mut() {
        if let Some(n) = it["descriptionId"].as_str().and_then(|d| counts.get(d)) {
            it["alerts"] = json!(n);
        }
    }
    Ok(())
}

/// Deleted artifacts per description under the clauses `w` (older case files or time range).
/// Records per description (`description_stats.id`) in the time range of `p` from the time series,
/// if `w` is only that range (`from`/`to` not before 1970: there `a.ts >= from * 10^6` and the
/// millisecond slots of the series round differently).
fn range_counts(
    c: &Connection,
    d: &crate::derived::Derived,
    p: &Params,
    w: &query::Sql,
) -> ApiResult<Option<HashMap<i64, i64>>> {
    let (from, to) = (query::param_ms(p, "from"), query::param_ms(p, "to"));
    let only_range = !w.clauses.is_empty()
        && w.clauses
            .iter()
            .all(|c| c == "a.ts >= ?" || c == "a.ts < ?")
        && w.clauses.len() == usize::from(from.is_some()) + usize::from(to.is_some());
    if !only_range || from.is_some_and(|v| v < 0) || to.is_some_and(|v| v < 0) {
        return Ok(None);
    }
    let timed = || d.stats.iter().filter(|s| s.timed > 0);
    let lo = from.or_else(|| {
        timed()
            .filter_map(|s| s.min_ts)
            .min()
            .map(|t| t / 1_000_000)
    });
    let hi = to.or_else(|| {
        timed()
            .filter_map(|s| s.max_ts)
            .max()
            .map(|t| t / 1_000_000 + 1)
    });
    let (Some(lo), Some(hi)) = (lo, hi) else {
        return Ok(Some(HashMap::new()));
    };
    if hi <= lo || lo < 0 {
        return Ok(Some(HashMap::new()));
    }
    let mut live = c.prepare_cached(
        "SELECT ds.id, count(*) FROM artifacts a JOIN description_stats ds ON ds.description_id = a.description_id \
         WHERE a.ts >= ?1 AND a.ts < ?2 GROUP BY ds.id",
    )?;
    let per = crate::derived::bucket_counts(c, 0, &[lo, hi], &|_| true, &mut |a, b| {
        live.query_map(
            rusqlite::params![a.saturating_mul(1_000_000), b.saturating_mul(1_000_000)],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )?
        .collect::<Result<Vec<_>, _>>()
    })?;
    Ok(Some(
        per.into_iter()
            .next()
            .map(|m| m.into_iter().collect())
            .unwrap_or_default(),
    ))
}

pub(crate) fn deleted_counts(
    c: &Connection,
    st: &AppState,
    w: &query::Sql,
) -> ApiResult<HashMap<String, i64>> {
    let mut clauses = w.clauses.clone();
    clauses.push(query::DELETED.to_string());
    let mut values = w.values.clone();
    // Only the descriptions that have deleted records at all (counted by the run): with a time
    // range over most of the case, checking every record in it took seconds, while deleted
    // records sit in few descriptions (often none).
    if let Some(d) = &st.derived
        && d.stats.iter().all(|s| s.deleted.is_some())
    {
        let with: Vec<&str> = d
            .stats
            .iter()
            .filter(|s| s.deleted.unwrap_or(0) > 0)
            .map(|s| s.description_id.as_str())
            .collect();
        if with.is_empty() {
            return Ok(HashMap::new());
        }
        clauses.push(format!(
            "a.description_id IN ({})",
            query::placeholders(with.len())
        ));
        values.extend(with.into_iter().map(|d| Value::Text(d.to_string())));
    }
    let rows = cached_rows(
        c,
        st,
        &format!(
            "SELECT a.description_id, count(*) FROM artifacts a WHERE {} GROUP BY 1",
            clauses.join(" AND ")
        ),
        &values,
        |r| Ok(json!([cell(r, 0), cell(r, 1)])),
    )?;
    Ok(rows
        .iter()
        .filter_map(|r| Some((r[0].as_str()?.to_string(), r[1].as_i64()?)))
        .collect())
}

pub(crate) async fn tree(
    State(st): State<StoreRef>,
    Query(p): Query<Params>,
) -> ApiResult<Json<J>> {
    with_store(&st, move |s| Ok(Json(s.tree(&p)?))).await
}
