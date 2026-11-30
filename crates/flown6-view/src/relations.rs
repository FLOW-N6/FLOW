//! Relations (ADR 0030), the viewer side: reading the facts of a selection from the case file,
//! the caches per case and the HTTP handlers. The analysis itself (facts, graph, excerpts) is in
//! `flown6_query::relations`.

pub use flown6_query::relations::*;

use crate::api::{Actor, ApiError, ApiResult, with_store};
use crate::query::{self, Params};
use crate::state::AppState;
use crate::store::StoreRef;
use axum::Json;
use axum::extract::{Query, State};
use flown6_case::relations::Curation;
use rusqlite::Connection;
use serde_json::{Value as J, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Cache: facts per selection and assembled graphs (ADR 0013). Few entries, the facts of a
/// large case are extensive.
#[derive(Default)]
pub struct RelState {
    bases: Mutex<VecDeque<(String, Arc<Base>)>>,
    /// Preparation per facts and sidecar state ([`Prep`]).
    preps: Mutex<VecDeque<(String, Arc<Prep>)>>,
    graphs: Mutex<VecDeque<(String, Arc<Graph>)>>,
    /// Only one pass over the records at a time.
    building: Mutex<()>,
    /// Rows read per description ([`Log`]); the facts of every selection are built from them.
    logs: RelLogs,
    rows_read: AtomicU64,
    /// A warm-up ([`warm`]) is running.
    warming: std::sync::atomic::AtomicBool,
}

impl RelState {
    /// Rows read from the case file (records and map points) since startup. If the number stays
    /// the same across a request, everything came from the cache.
    pub fn rows_read(&self) -> u64 {
        self.rows_read.load(Ordering::Relaxed)
    }
}

const KEEP_BASES: usize = 3;
const KEEP_GRAPHS: usize = 8;

/// The logs of one case, bounded in bytes by the process-wide share
/// [`crate::budget::Shares::relations`] (about 40 bytes per message: a share of 512 MiB holds
/// roughly ten million). One case alone may fill the share; above it, the least recently used
/// logs are dropped and re-read when needed. Between cases the share takes from the case used
/// least recently.
pub struct RelLogs {
    core: Arc<LogsCore>,
}

struct LogsCore {
    inner: Mutex<LogsInner>,
    share: Arc<crate::budget::Share>,
}

#[derive(Default)]
struct LogsInner {
    cache: LogCache,
    /// Bytes reported to the share.
    accounted: u64,
    /// Sidecar revision of the last trim (what [`LogCache::trim`] keeps).
    revision: u64,
    /// Tick of the share at the last use of this case's logs.
    last_use: u64,
}

impl LogsInner {
    /// Marks a use: entries read or put from now on count as the most recent of all cases.
    fn touch(&mut self, share: &crate::budget::Share) {
        self.cache.tick = share.tick();
        self.last_use = self.cache.tick;
    }

    /// Drops what belongs to an older sidecar state and what exceeds the share, and reports
    /// the bytes to the share.
    fn settle(&mut self, revision: u64, share: &crate::budget::Share) {
        self.revision = revision;
        self.cache.trim(
            revision,
            usize::try_from(share.limit()).unwrap_or(usize::MAX),
        );
        self.account(share);
    }

    fn account(&mut self, share: &crate::budget::Share) {
        let now = self.cache.bytes() as u64;
        share.adjust(self.accounted, now);
        self.accounted = now;
    }
}

impl crate::budget::Member for LogsCore {
    fn oldest(&self) -> Option<u64> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        (g.accounted > 0).then_some(g.last_use)
    }

    fn evict_oldest(&self) -> bool {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let bytes = g.cache.bytes();
        if bytes == 0 {
            g.account(&self.share);
            return false;
        }
        // Drops the least recently used log of this case (at least one).
        let revision = g.revision;
        g.cache.trim(revision, bytes - 1);
        g.account(&self.share);
        true
    }
}

impl Drop for LogsCore {
    fn drop(&mut self) {
        let g = self.inner.get_mut().unwrap_or_else(|e| e.into_inner());
        self.share.adjust(g.accounted, 0);
    }
}

impl Default for RelLogs {
    fn default() -> Self {
        let share = crate::budget::shares().relations.clone();
        let core = Arc::new(LogsCore {
            inner: Mutex::default(),
            share: share.clone(),
        });
        let weak: std::sync::Weak<dyn crate::budget::Member> =
            Arc::downgrade(&(core.clone() as Arc<dyn crate::budget::Member>));
        share.register(weak);
        RelLogs { core }
    }
}

impl RelLogs {
    fn lock(&self) -> std::sync::MutexGuard<'_, LogsInner> {
        self.core.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn share(&self) -> &crate::budget::Share {
        &self.core.share
    }
}

/// ID sections of the records of the descriptions `list` and the number of connections for a
/// split pass with the clauses `w`. `None`: read in one pass – the case has no
/// jobs (old schema), the amount is small, or a clause would have to rebuild a large set per
/// section (full text, grouping) and is better left to steer the query itself.
#[allow(clippy::type_complexity)]
fn split(
    c: &Connection,
    st: &AppState,
    w: &query::Sql,
    list: &[String],
) -> rusqlite::Result<Option<(Vec<(i64, i64)>, usize)>> {
    const SINGLE: [&str; 4] = [
        "artifacts_fts",
        "GROUP BY",
        "thread_messages",
        "artifact_media kam JOIN",
    ];
    let Some(d) = &st.derived else {
        return Ok(None);
    };
    let min_rows = split_min_rows();
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(8);
    if (workers < 2 && min_rows > 0)
        || w.clauses
            .iter()
            .any(|c| SINGLE.iter().any(|s| c.contains(s)))
    {
        return Ok(None);
    }
    let wanted: HashSet<&str> = list.iter().map(String::as_str).collect();
    let mut spans: Vec<(i64, i64)> = vec![];
    let mut rows = 0i64;
    for s in d.segments(c)? {
        if s.n > 0 && wanted.contains(&*s.description_id) {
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
    let total: i64 = merged
        .iter()
        .map(|(lo, hi)| hi.saturating_sub(*lo).saturating_add(1))
        .sum();
    // Tests (threshold 0) split even a small case into several sections.
    let step = (total / (workers as i64 * 4)).max(if min_rows == 0 { 16 } else { 4096 });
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
    Ok(Some((ranges, workers.max(2))))
}

/// Logs of the descriptions `list` under the clauses `w`, in this order: from the
/// cache, otherwise read (only the missing ones) and stored there.
fn logs_for(
    c: &Connection,
    st: &AppState,
    b: &Builder,
    w: &query::Sql,
    revision: u64,
    list: &[String],
) -> ApiResult<Vec<Arc<DescLog>>> {
    let (set, set_revision) = log_set(w, revision);
    let logs = &st.relations.logs;
    let mut out: Vec<Option<Arc<DescLog>>> = {
        let mut g = logs.lock();
        g.touch(logs.share());
        list.iter().map(|did| g.cache.get(&set, did)).collect()
    };
    let missing: Vec<String> = list
        .iter()
        .zip(&out)
        .filter(|(_, l)| l.is_none())
        .map(|(did, _)| did.clone())
        .collect();
    if missing.is_empty() {
        return Ok(out.into_iter().flatten().collect());
    }
    let mut values = w.values.clone();
    values.extend(
        missing
            .iter()
            .map(|i| rusqlite::types::Value::Text(i.clone())),
    );
    let read = |conn: &Connection, from: &str, range: &str, r: &mut Reader| {
        let sql = format!(
            "SELECT a.id, a.description_id, a.data, a.ts, s.path, a.record_key FROM {from} \
             WHERE {range}{} AND a.description_id IN ({})",
            w.sql(),
            query::placeholders(missing.len())
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query(rusqlite::params_from_iter(values.iter()))?;
        while let Some(row) = rows.next()? {
            let did = row.get_ref(1)?.as_str().unwrap_or_default();
            let data = row.get_ref(2)?.as_str().unwrap_or_default();
            let path = row.get_ref(4)?.as_str().unwrap_or_default();
            let record_key = row.get_ref(5)?.as_str().unwrap_or_default();
            r.add_row(row.get(0)?, did, data, row.get(3)?, path, record_key);
        }
        Ok::<(), rusqlite::Error>(())
    };
    let reader = || Reader {
        defs: &b.defs,
        prefixes: &b.prefixes,
        writers: vec![],
        last: 0,
        rows: 0,
    };
    let readers = match split(c, st, w, &missing)? {
        // Each section reads its ID range on its own connection (parsing
        // `data` is most of the work); one reader per connection, not per section.
        Some((ranges, workers)) => {
            let idle: Mutex<Vec<Reader>> = Mutex::new(vec![]);
            st.pool.scatter(c, ranges.len(), workers, &|conn, i| {
                let free = idle.lock().unwrap_or_else(|e| e.into_inner()).pop();
                let mut part = free.unwrap_or_else(reader);
                let (lo, hi) = ranges[i];
                let done = read(
                    conn,
                    "artifacts a NOT INDEXED CROSS JOIN source_files s ON s.id = a.source_file_id",
                    &format!("a.id BETWEEN {lo} AND {hi} AND "),
                    &mut part,
                );
                idle.lock().unwrap_or_else(|e| e.into_inner()).push(part);
                done
            })?;
            idle.into_inner().unwrap_or_else(|e| e.into_inner())
        }
        None => {
            let mut one = reader();
            read(
                c,
                "artifacts a JOIN source_files s ON s.id = a.source_file_id",
                "",
                &mut one,
            )?;
            vec![one]
        }
    };
    let mut fresh: HashMap<String, DescLog> = HashMap::new();
    let mut rows = 0;
    for r in readers {
        rows += r.rows;
        for w in r.writers {
            let (did, log) = w.finish();
            fresh.entry(did).or_default().chunks.push(log);
        }
    }
    st.relations.rows_read.fetch_add(rows, Ordering::Relaxed);
    {
        let mut g = logs.lock();
        g.touch(logs.share());
        for (did, slot) in list.iter().zip(out.iter_mut()) {
            if slot.is_none() {
                // Even without rows: the description has been read.
                let log = Arc::new(fresh.remove(did).unwrap_or_default().sized());
                g.cache.put(&set, set_revision, did, log.clone());
                *slot = Some(log);
            }
        }
        g.settle(st.revision(), logs.share());
    }
    logs.share().enforce();
    Ok(out.into_iter().flatten().collect())
}

/// Map points under the clauses `w` (without scope and time range), from the cache or
/// read.
fn places_for(
    c: &Connection,
    st: &AppState,
    b: &Builder,
    w: &query::Sql,
    revision: u64,
) -> ApiResult<Arc<DescLog>> {
    let (set, set_revision) = log_set(w, revision);
    let logs = &st.relations.logs;
    {
        let mut g = logs.lock();
        g.touch(logs.share());
        if let Some(l) = g.cache.get(&set, PLACES) {
            return Ok(l);
        }
    }
    // Locations outer (CROSS JOIN fixes the order): the planner otherwise walked every record
    // of the case and looked up its location (4 s for 3.3 million records instead of 0.2 s for
    // the 60,000 locations among them). The filters here are those without scope and time
    // range ([`base_for`]), each checked per location.
    let sql = format!(
        "SELECT g.artifact_id, g.lat, g.lon, g.t, s.path, a.ts, a.description_id FROM locations g \
         CROSS JOIN artifacts a ON a.id = g.artifact_id JOIN source_files s ON s.id = a.source_file_id WHERE {}",
        w.sql()
    );
    let mut stmt = c.prepare(&sql)?;
    let mut rows = stmt.query(rusqlite::params_from_iter(w.values.iter()))?;
    let mut places = Places::default();
    let mut did_ix: HashMap<String, u32> = HashMap::new();
    let mut dev_ix: HashMap<String, u32> = HashMap::new();
    let intern = |ix: &mut HashMap<String, u32>, list: &mut Vec<String>, s: &str| match ix.get(s) {
        Some(i) => *i,
        None => {
            list.push(s.to_string());
            ix.insert(s.to_string(), list.len() as u32 - 1);
            list.len() as u32 - 1
        }
    };
    while let Some(r) = rows.next()? {
        let dev = device_of(&b.prefixes, r.get_ref(4)?.as_str().unwrap_or_default());
        let did = r.get_ref(6)?.as_str().unwrap_or_default();
        places.rows.push(Place {
            art: r.get(0)?,
            // Without a coordinate the point does not count ([`Builder::place`]).
            lat: r.get::<_, Option<f64>>(1)?.unwrap_or(f64::NAN),
            lon: r.get::<_, Option<f64>>(2)?.unwrap_or(f64::NAN),
            t: r.get(3)?,
            ts: r.get(5)?,
            did: intern(&mut did_ix, &mut places.dids, did),
            dev: intern(&mut dev_ix, &mut places.devs, dev),
        });
    }
    places.rows.shrink_to_fit();
    st.relations
        .rows_read
        .fetch_add(places.rows.len() as u64, Ordering::Relaxed);
    let log = Arc::new(
        DescLog {
            places,
            ..DescLog::default()
        }
        .sized(),
    );
    {
        let mut g = logs.lock();
        g.touch(logs.share());
        g.cache.put(&set, set_revision, PLACES, log.clone());
        g.settle(st.revision(), logs.share());
    }
    logs.share().enforce();
    Ok(log)
}

/// Cases up to this many chat records build their relation logs in the background after opening
/// (G11); larger ones only when the Relations view is about to be opened.
pub const WARM_AT_OPEN_MAX_ROWS: i64 = 2_000_000;

/// Builds the facts of the selection `p` in the background (G11), so that the Relations view
/// opens without waiting: on hovering or focusing its entry, and after opening a case with up
/// to [`WARM_AT_OPEN_MAX_ROWS`] chat records. One warm-up at a time; a request that arrives
/// meanwhile waits for it and then finds the facts in the cache.
pub fn warm(st: &AppState, p: Params) -> bool {
    if st.relations.warming.swap(true, Ordering::SeqCst) {
        return false;
    }
    let Some(weak) = st.me.get().cloned() else {
        st.relations.warming.store(false, Ordering::SeqCst);
        return false;
    };
    let spawned = std::thread::Builder::new()
        .name("relations-warm-up".into())
        .spawn(move || {
            let Some(st) = weak.upgrade() else { return };
            if !st.stopped() {
                let built = st
                    .pool
                    .connect()
                    .map_err(|e| e.to_string())
                    .and_then(|c| base_for(&c, &st, &p).map_err(|e| e.1));
                if let Err(e) = built {
                    let _ = e;
                    flown6_log::warn!(crate::diag::codes::RELATIONS_WARMUP_FAILED);
                }
            }
            st.relations.warming.store(false, Ordering::SeqCst);
        });
    if spawned.is_err() {
        st.relations.warming.store(false, Ordering::SeqCst);
        return false;
    }
    true
}

/// Chat records of the case (the bulk of the relation logs), from the counters per description.
pub fn chat_rows(st: &AppState) -> Option<i64> {
    let counts = st.catalog.desc_counts.as_ref()?;
    Some(
        st.catalog
            .descs
            .iter()
            .filter(|d| d.chat().is_some())
            .filter_map(|d| counts.get(&d.id).map(|c| c.0))
            .sum(),
    )
}

/// After opening (G11): warm the relation logs once the first requests are through, if the case
/// has chats and at most [`WARM_AT_OPEN_MAX_ROWS`] chat records.
pub fn warm_after_open(st: &Arc<AppState>) {
    let Some(n) = chat_rows(st) else { return };
    if n == 0 || n > WARM_AT_OPEN_MAX_ROWS {
        return;
    }
    let weak = Arc::downgrade(st);
    let _ = std::thread::Builder::new()
        .name("relations-at-open".into())
        .spawn(move || {
            crate::activity::wait_quiet(std::time::Duration::from_secs(5), &|| {
                weak.upgrade().is_none_or(|st| st.stopped())
            });
            if let Some(st) = weak.upgrade()
                && !st.stopped()
            {
                warm(&st, Params::new());
            }
        });
}

/// `POST /api/relations/warm` `{query}`: warm up the facts of this selection (G11); `202`.
pub async fn warm_post(
    State(st): State<StoreRef>,
    Json(body): Json<J>,
) -> ApiResult<axum::http::StatusCode> {
    let p = params_of(&body["query"]);
    with_store(&st, move |s| s.warm_relations(p)).await?;
    Ok(axum::http::StatusCode::ACCEPTED)
}

/// Facts of the selection `p` (scope, time, tags, lists …), from the cache or freshly built.
fn base_for(c: &Connection, st: &AppState, p: &Params) -> ApiResult<Arc<Base>> {
    let defs: HashMap<String, Def> = st
        .catalog
        .descs
        .iter()
        .filter_map(|d| {
            let app = d
                .parsed
                .as_ref()
                .map(|x| x.app.package.as_str())
                .unwrap_or("");
            Def::of(d.chat(), app, d.category()).map(|x| (d.id.clone(), x))
        })
        .collect();
    let scope = query::scope_ids(p, &st.catalog);
    let mut ids: Vec<String> = defs
        .iter()
        .filter(|(id, d)| d.category != "contacts" && scope.as_ref().is_none_or(|s| s.contains(id)))
        .map(|(id, _)| id.clone())
        .collect();
    ids.sort();
    let mut contacts: Vec<String> = defs
        .iter()
        .filter(|(_, d)| d.category == "contacts")
        .map(|(id, _)| id.clone())
        .collect();
    contacts.sort();
    let mut p2 = p.clone();
    for k in ["description", "descriptions", "category", "group"] {
        p2.remove(k);
    }
    let w = query::artifact_where(&p2, &st.catalog, query::ALL);
    // Contacts tell who an identifier belongs to; they only follow the filters on provenance.
    let pc: Params = p
        .iter()
        .filter(|(k, _)| matches!(k.as_str(), "sources" | "deleted" | "dedupe"))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let wc = query::artifact_where(&pc, &st.catalog, query::ALL);
    let wl = query::artifact_where(p, &st.catalog, query::ALL);
    let noted = [&w, &wc, &wl].iter().any(|x| x.sql().contains("notes."));
    // Before reading: a change to the sidecar in the meantime invalidates the entry.
    let revision = st.revision();
    let key = format!(
        "{ids:?}\u{1}{}\u{1}{:?}\u{1}{}\u{1}{:?}\u{1}{}\u{1}{:?}\u{1}{}",
        w.sql(),
        w.values,
        wc.sql(),
        wc.values,
        wl.sql(),
        wl.values,
        if noted { revision } else { 0 }
    );
    if let Some(b) = cached(&st.relations.bases, &key) {
        return Ok(b);
    }
    // Waiting for another build (up to tens of seconds on a large case) ends with the request:
    // a blocked lock would hold this thread and its connection for nothing, and then build
    // although nobody waits for it any more.
    let _one = loop {
        match st.relations.building.try_lock() {
            Ok(g) => break g,
            Err(std::sync::TryLockError::Poisoned(e)) => break e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                if crate::api::request_cancelled() {
                    return Err(ApiError(
                        axum::http::StatusCode::SERVICE_UNAVAILABLE,
                        "Query cancelled".into(),
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    };
    if let Some(b) = cached(&st.relations.bases, &key) {
        return Ok(b);
    }
    let prefixes: Vec<String> = c
        .query_row("SELECT value FROM meta WHERE key = 'sources'", [], |r| {
            r.get::<_, String>(0)
        })
        .ok()
        .and_then(|r| serde_json::from_str::<Vec<J>>(&r).ok())
        .unwrap_or_default()
        .iter()
        .filter_map(|s| s["prefix"].as_str().map(str::to_string))
        .collect();
    let mut b = Builder::new(defs, prefixes);
    // Rows come from the logs per description ([`logs_for`]): read without scope and
    // without time range, both only apply on replay. A different scope or time range thus reads
    // nothing anew. This only holds if the time range is exactly the two clauses on `a.ts` and
    // no other clause depends on it (`fileOnce` repeats all filters): the same clauses
    // as without a time range. Otherwise the query filters as before.
    const RANGE: [&str; 2] = ["a.ts >= ?", "a.ts < ?"];
    let mut p3 = p2.clone();
    p3.remove("from");
    p3.remove("to");
    let wn = query::artifact_where(&p3, &st.catalog, query::ALL);
    let same =
        |x: Option<query::Sql>| x.is_some_and(|x| x.clauses == wn.clauses && x.values == wn.values);
    let ns = |k: &str| query::param_ms(p, k).map(|t| t.saturating_mul(1_000_000));
    let (wm, from, to) = if same(without(&w, |_, c| RANGE.contains(&c))) {
        (&wn, ns("from"), ns("to"))
    } else {
        (&w, None, None)
    };
    let logs = logs_for(c, st, &b, wm, revision, &ids)?;
    let contact_logs = logs_for(c, st, &b, &wc, revision, &contacts)?;
    for chunk in logs.iter().flat_map(|l| &l.chunks) {
        b.replay(chunk, from, to);
    }
    for chunk in contact_logs.iter().flat_map(|l| &l.chunks) {
        b.replay(chunk, None, None);
    }
    let has_locations: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'locations')",
        [],
        |r| r.get(0),
    )?;
    // Map points likewise, if their clauses are the scope, the time range and otherwise the same.
    let scoped = usize::from(scope.is_some());
    let from_log = has_locations && same(without(&wl, |i, c| i < scoped || RANGE.contains(&c)));
    if from_log {
        let places = places_for(c, st, &b, &wn, revision)?;
        let (from, to) = (ns("from"), ns("to"));
        let ranged = from.is_some() || to.is_some();
        let places = &places.places;
        // Only positions of the device link it to places (`views.map.subject: device`, G2):
        // a location someone shared in a chat or a searched place is no visit of the device.
        let device = device_map_ids(st);
        let wanted: Vec<bool> = places
            .dids
            .iter()
            .map(|d| scope.as_ref().is_none_or(|s| s.contains(d)) && device.contains(d))
            .collect();
        for x in &places.rows {
            if !wanted[x.did as usize]
                || (ranged
                    && x.ts.is_none_or(|ts| {
                        from.is_some_and(|t| ts < t) || to.is_some_and(|t| ts >= t)
                    }))
            {
                continue;
            }
            b.place(x.art, x.lat, x.lon, x.t, &places.devs[x.dev as usize]);
        }
    } else if has_locations {
        let device: Vec<String> = device_map_ids(st).into_iter().collect();
        let sql = format!(
            "SELECT g.artifact_id, g.lat, g.lon, g.t, s.path FROM locations g JOIN artifacts a ON a.id = g.artifact_id \
             JOIN source_files s ON s.id = a.source_file_id WHERE g.description_id IN ({}) AND {}",
            query::placeholders(device.len().max(1)),
            wl.sql()
        );
        let mut values: Vec<rusqlite::types::Value> = if device.is_empty() {
            vec![rusqlite::types::Value::Null]
        } else {
            device
                .into_iter()
                .map(rusqlite::types::Value::Text)
                .collect()
        };
        values.extend(wl.values.iter().cloned());
        let mut stmt = c.prepare(&sql)?;
        let mut rows = stmt.query(rusqlite::params_from_iter(values.iter()))?;
        let mut n = 0;
        while let Some(r) = rows.next()? {
            let path = r.get_ref(4)?.as_str().unwrap_or_default();
            b.add_location(r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, path);
            n += 1;
        }
        st.relations.rows_read.fetch_add(n, Ordering::Relaxed);
    }
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let mut base = b.finish();
    base.id = NEXT.fetch_add(1, Ordering::SeqCst);
    let base = Arc::new(base);
    store(&st.relations.bases, key, base.clone(), KEEP_BASES);
    Ok(base)
}

/// Descriptions whose map points are positions of the device (`views.map.subject: device`).
fn device_map_ids(st: &AppState) -> std::collections::HashSet<String> {
    st.catalog
        .ids_where(|d| d.map().is_some_and(|m| m.is_device()))
        .into_iter()
        .collect()
}

fn curation(st: &AppState) -> ApiResult<Curation> {
    // Read connection: every relations request asks, and must not wait behind a bulk tagging.
    Ok(flown6_case::notes::read_shared(&st.notes, |n| {
        n.relation_curation()
    })?)
}

/// Facts and graph for the request, both from the cache as long as neither the selection
/// nor the sidecar has changed.
fn graph_for(
    c: &Connection,
    st: &AppState,
    p: &Params,
    r: &Request,
) -> ApiResult<(Arc<Base>, Arc<Graph>)> {
    // Read before the pass: a change in the meantime raises the revision and discards the entry.
    let revision = st.revision();
    let base = base_for(c, st, p)?;
    // With the number of the pass: a graph is only valid for the facts it was built from.
    let key = format!(
        "{}\u{1}{revision}\u{1}{}\u{1}{:?}\u{1}{:?}",
        base.id, r.person_level, r.from, r.to
    );
    if let Some(g) = cached(&st.relations.graphs, &key) {
        return Ok((base, g));
    }
    let prep_key = format!("{}\u{1}{revision}", base.id);
    let prep = match cached(&st.relations.preps, &prep_key) {
        Some(p) => p,
        None => {
            let p = Arc::new(Prep::new(&base, &curation(st)?));
            store(&st.relations.preps, prep_key, p.clone(), KEEP_BASES);
            p
        }
    };
    let mut annotated: HashSet<i64> = HashSet::new();
    let mut stmt = c.prepare(ANNOTATED)?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        annotated.insert(row.get(0)?);
    }
    let g = Arc::new(Graph::assemble(
        &base,
        prep,
        r.person_level,
        r.from,
        r.to,
        &annotated,
    ));
    store(&st.relations.graphs, key, g.clone(), KEEP_GRAPHS);
    Ok((base, g))
}

/// Artifacts with a tag or comment; the same expression in the sql.js adapter.
const ANNOTATED: &str = "SELECT a.id FROM artifacts a WHERE a.record_key IN \
    (SELECT substr(target, 3) FROM notes.tag_links WHERE substr(target, 1, 2) = 'r:' \
     UNION SELECT substr(target, 3) FROM notes.notes WHERE substr(target, 1, 2) = 'r:')";

/// UI filters (`query`) as parameters, like in the URL.
pub(crate) fn params_of(v: &J) -> Params {
    let mut p = Params::new();
    if let Some(o) = v.as_object() {
        for (k, x) in o {
            match x {
                J::String(s) if !s.is_empty() => {
                    p.insert(k.clone(), s.clone());
                }
                J::Number(n) => {
                    p.insert(k.clone(), n.to_string());
                }
                _ => {}
            }
        }
    }
    p
}

/// `GET /api/relations`: focus of the selection (filters as parameters; `mode`, `level` optional).
pub async fn relations(
    State(st): State<StoreRef>,
    Query(mut p): Query<Params>,
) -> ApiResult<Json<J>> {
    let r = Request {
        mode: p.remove("mode").unwrap_or_else(|| "focus".into()),
        person_level: is_person_level(p.remove("level").as_deref()),
        ..Request::default()
    };
    with_store(&st, move |s| Ok(Json(s.relations(&p, &r)?))).await
}

/// `POST /api/relations`: excerpt by `mode` (read-only; POST because identifiers can contain any character).
pub async fn relations_post(State(st): State<StoreRef>, Json(body): Json<J>) -> ApiResult<Json<J>> {
    let p = params_of(&body["query"]);
    let r = Request::from_json(&body);
    with_store(&st, move |s| Ok(Json(s.relations(&p, &r)?))).await
}

/// `POST /api/relations/evidence`: the records behind the connection `ids[0]` ↔ `ids[1]`, paginated.
pub async fn evidence(State(st): State<StoreRef>, Json(body): Json<J>) -> ApiResult<Json<J>> {
    let p = params_of(&body["query"]);
    let r = Request::from_json(&body);
    if r.ids.len() != 2 {
        return Err(ApiError::bad("A connection needs two entities"));
    }
    with_store(&st, move |s| Ok(Json(s.relation_evidence(&p, &r)?))).await
}

/// `GET /api/relations/curation`: labels, notes, focus, merges, hidden items.
pub async fn curation_get(State(st): State<StoreRef>) -> ApiResult<Json<J>> {
    with_store(&st, |s| Ok(Json(s.relation_curation()?))).await
}

/// `POST /api/relations/curation`: one change (`op`), into the sidecar and the activity log.
/// Source data stays untouched; every change has its inverse.
pub async fn curation_post(
    State(st): State<StoreRef>,
    Actor(actor): Actor,
    Json(body): Json<J>,
) -> ApiResult<Json<J>> {
    with_store(&st, move |s| Ok(Json(s.curate_relations(&actor, &body)?))).await
}

/// Builds the facts and the graph of the relations view in the selection it opens with ("merge
/// duplicates" on, nothing else; as `baseQuery` of the viewer) in the background after opening:
/// reading every message of a large case takes seconds, which the first click on the view
/// otherwise waited for. Kept in the caches like those of a request; a request during the build
/// waits for it instead of reading again. Errors are left to the request.
pub fn warm_up(c: &Connection, st: &AppState) {
    let mut p = Params::new();
    p.insert("dedupe".into(), "1".into());
    // The view opens on the person level (no `level` sent) in focus mode; the excerpt itself
    // fills what the graph works out on first use (half a second on a large case).
    let r = Request {
        mode: "focus".into(),
        person_level: is_person_level(None),
        ..Request::default()
    };
    let _ = view_blocking(c, st, &p, &r);
}

/// Excerpt of the graph for the selection `p`.
pub(crate) fn view_blocking(
    c: &Connection,
    st: &AppState,
    p: &Params,
    r: &Request,
) -> ApiResult<J> {
    let (base, g) = graph_for(c, st, p, r)?;
    Ok(g.view(&base, r))
}

/// The records behind the connection `r.ids[0]` ↔ `r.ids[1]`, paginated.
pub(crate) fn evidence_blocking(
    c: &Connection,
    st: &AppState,
    p: &Params,
    r: &Request,
) -> ApiResult<J> {
    let (base, g) = graph_for(c, st, p, r)?;
    let limit = r.limit.unwrap_or(50).clamp(1, EVIDENCE_MAX);
    let (total, page, kinds, threads) = g.evidence(
        &base,
        &r.ids[0],
        &r.ids[1],
        r.kind.as_deref(),
        r.offset,
        limit,
    );
    let mut data: HashMap<i64, (String, J)> = HashMap::new();
    if !page.is_empty() {
        let sql = format!(
            "SELECT a.id, a.description_id, a.data FROM artifacts a WHERE a.id IN ({})",
            query::placeholders(page.len())
        );
        let mut stmt = c.prepare(&sql)?;
        let mut rows = stmt.query(rusqlite::params_from_iter(page.iter().map(|x| x.0)))?;
        while let Some(row) = rows.next()? {
            // Lossy: one damaged row must not fail the whole page.
            let json = crate::api::text_lossy(row, 2).unwrap_or_default();
            let did = crate::api::text_lossy(row, 1).unwrap_or_default();
            data.insert(
                row.get(0)?,
                (did, serde_json::from_str(&json).unwrap_or(J::Null)),
            );
        }
    }
    let rows: Vec<J> = page
        .into_iter()
        .map(|(id, ts, kind, dir, thread)| {
            let (did, d) = data.remove(&id).unwrap_or_default();
            json!({ "id": id, "ts": ts, "kind": kind, "dir": dir, "descriptionId": did, "thread": thread, "data": d })
        })
        .collect();
    Ok(
        json!({ "total": total, "offset": r.offset, "limit": limit, "rows": rows, "kinds": kinds, "threads": threads }),
    )
}

/// One change of the curation (`op` in `body`); answers the curation afterwards.
pub(crate) fn curate(n: &flown6_case::notes::Notes, actor: &str, body: &J) -> ApiResult<J> {
    use flown6_case::relations::{MAX_LABEL, MAX_NOTE, mergeable, valid_entity};
    let text = |k: &str| body[k].as_str().unwrap_or_default().to_string();
    let op = text("op");
    let bad = || ApiError::bad("Invalid entity");
    match op.as_str() {
        "entity" => {
            let id = text("id");
            if !valid_entity(&id) {
                return Err(bad());
            }
            let label = body.get("label").map(|l| l.as_str());
            let note = body.get("note").and_then(J::as_str);
            let focus = match body.get("focus") {
                None => None,
                Some(J::Null) => Some(None),
                Some(J::String(f)) if f == "pin" || f == "exclude" => Some(Some(f.as_str())),
                _ => return Err(ApiError::bad("Invalid focus")),
            };
            if label
                .flatten()
                .is_some_and(|l| l.chars().count() > MAX_LABEL)
                || note.is_some_and(|t| t.chars().count() > MAX_NOTE)
            {
                return Err(ApiError::bad("Text too long"));
            }
            n.set_relation_entity(&id, label, note, focus, actor)?;
        }
        "merge" => {
            let (member, target) = (text("member"), text("target"));
            if !mergeable(&member) || !mergeable(&target) || member == target {
                return Err(bad());
            }
            n.set_relation_merge(&member, Some(&target), actor)?;
        }
        "detach" => {
            let member = text("member");
            if !mergeable(&member) || member.starts_with("person:") {
                return Err(bad());
            }
            n.set_relation_merge(&member, None, actor)?;
        }
        "unmerge" => {
            n.clear_relation_merge(&text("member"), actor)?;
        }
        "hide" | "unhide" => {
            let (a, b) = (text("a"), text("b"));
            if !valid_entity(&a) || !valid_entity(&b) || a == b {
                return Err(bad());
            }
            n.set_relation_hidden(&a, &b, op == "hide", actor)?;
        }
        _ => return Err(ApiError::bad("Unknown change")),
    }
    Ok(json!(n.relation_curation()?))
}
