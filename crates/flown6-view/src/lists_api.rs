//! API of list matching (ADR 0019). Lists and hits live in the sidecar; matching runs in the
//! background on its own read-only connection to the case file and needs the sidecar
//! lock only to read the entries and to write the hits.

use crate::api::{Actor, ApiError, ApiResult, AppRef, cell, text_lossy};
use crate::state::AppState;
use axum::Json;
use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use flown6_case::lists::{self, Format, Kind, ListSource, Policy};
use flown6_case::notes::Notes;
use rusqlite::{Connection, params};
use serde::Deserialize;
use serde_json::{Value as J, json};
use std::collections::HashMap;
use std::sync::atomic::Ordering;

/// Maximum size of pasted lists (text in the request).
const MAX_RAW: usize = 64 << 20;

pub fn routes() -> Router<AppRef> {
    Router::new()
        .route("/api/lists", get(list_all).post(create))
        .route("/api/lists/{id}", get(one).patch(update).delete(remove))
        .route("/api/lists/{id}/entries", post(replace_entries))
        .route("/api/lists/{id}/match", post(start_match))
        .route("/api/lists/{id}/matches", get(matches))
}

fn bad(msg: impl ToString) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, msg.to_string())
}

async fn notes<T: Send + 'static>(
    st: &AppRef,
    f: impl FnOnce(&Notes, &AppState) -> ApiResult<T> + Send + 'static,
) -> ApiResult<T> {
    let st = st.clone();
    tokio::task::spawn_blocking(move || {
        let g = st.notes.lock().unwrap_or_else(|e| e.into_inner());
        f(&g, &st)
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
}

fn lists_json(n: &Notes, st: &AppState) -> ApiResult<J> {
    let running = st
        .list_jobs
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let lists: Vec<J> = n
        .lists()?
        .into_iter()
        .map(|l| {
            let mut v = json!(l);
            if let Some(p) = running.get(&l.id) {
                v["status"] = json!("matching");
                v["progress"] = json!(p);
            }
            v
        })
        .collect();
    Ok(json!({ "lists": lists, "caseSha256": st.case_sha256() }))
}

async fn list_all(State(st): State<AppRef>) -> ApiResult<Json<J>> {
    notes(&st, |n, s| Ok(Json(lists_json(n, s)?))).await
}

async fn one(State(st): State<AppRef>, Path(id): Path<i64>) -> ApiResult<Json<J>> {
    notes(&st, move |n, _| {
        let l = n
            .list(id)?
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "List not found".into()))?;
        Ok(Json(json!(l)))
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NewListBody {
    name: String,
    kind: String,
    #[serde(default)]
    policy: Option<String>,
    #[serde(default)]
    format: Option<String>,
    /// Pasted text.
    #[serde(default)]
    raw: Option<String>,
    /// Path of a file on this machine (the server reads it; never uploaded).
    #[serde(default)]
    path: Option<String>,
}

/// A file of this machine can only be named by someone working on this machine.
fn no_path_from_afar(local: bool, path: Option<&str>) -> ApiResult<()> {
    if !local && path.is_some_and(|p| !p.trim().is_empty()) {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "A file on the server cannot be named from the browser; please paste the list".into(),
        ));
    }
    Ok(())
}

fn read_source(
    kind: Kind,
    format: Option<&str>,
    raw: Option<String>,
    path: Option<String>,
) -> ApiResult<ListSource> {
    let format = match format.filter(|f| *f != "auto") {
        Some(f) => Some(Format::parse(f).ok_or_else(|| bad(format!("Unknown format “{f}”")))?),
        None => None,
    };
    if let Some(path) = path.filter(|p| !p.trim().is_empty()) {
        let path = crate::launcher::user_path(path.trim());
        return lists::read_list_file(kind, format, &path).map_err(bad);
    }
    let raw = raw.unwrap_or_default();
    if raw.len() > MAX_RAW {
        return Err(bad(
            "The pasted text is too large; please provide it as a file",
        ));
    }
    lists::read_list_text(kind, format, &raw).map_err(bad)
}

async fn create(
    State(st): State<AppRef>,
    Actor(actor): Actor,
    crate::api::LocalPaths(local): crate::api::LocalPaths,
    Json(b): Json<NewListBody>,
) -> ApiResult<Json<J>> {
    no_path_from_afar(local, b.path.as_deref())?;
    let kind = Kind::parse(&b.kind).ok_or_else(|| bad("Unknown kind of list"))?;
    let policy = match b.policy.as_deref() {
        Some(p) => Policy::parse(p).ok_or_else(|| bad("Unknown effect"))?,
        None => Policy::Alert,
    };
    if kind == Kind::Keyword && policy != Policy::Alert {
        return Err(bad("Keyword lists always have the effect “Highlight”"));
    }
    if b.name.trim().is_empty() {
        return Err(bad("The list name is missing"));
    }
    let (name, format, raw, path) = (b.name, b.format, b.raw, b.path);
    let src = tokio::task::spawn_blocking(move || read_source(kind, format.as_deref(), raw, path))
        .await
        .map_err(|e| bad(e.to_string()))??;
    let out = notes(&st, move |n, _| {
        let l = lists::create_from_source(n, &name, kind, policy, &src, &actor).map_err(bad)?;
        let (rejected, samples) = src
            .summary
            .as_ref()
            .map(|p| (p.rejected, p.rejected_samples.clone()))
            .unwrap_or_default();
        Ok((l.id, rejected, samples))
    })
    .await?;
    st.bump();
    spawn_match(&st, out.0);
    let list = notes(&st, move |n, _| Ok(n.list(out.0)?)).await?;
    Ok(Json(
        json!({ "list": list, "rejected": out.1, "rejectedSamples": out.2 }),
    ))
}

#[derive(Deserialize)]
struct UpdateBody {
    name: String,
    #[serde(default)]
    policy: Option<String>,
}

async fn update(
    State(st): State<AppRef>,
    Actor(actor): Actor,
    Path(id): Path<i64>,
    Json(b): Json<UpdateBody>,
) -> ApiResult<Json<J>> {
    let policy = match b.policy.as_deref() {
        Some(p) => Some(Policy::parse(p).ok_or_else(|| bad("Unknown effect"))?),
        None => None,
    };
    let r = notes(&st, move |n, _| {
        n.rename_list(id, &b.name, policy)
            .map_err(|e| bad(e.to_string()))?;
        n.log(
            &actor,
            "list.update",
            Some(&format!("list:{id}")),
            Some(&format!(
                "{} · {}",
                b.name,
                b.policy.as_deref().unwrap_or("-")
            )),
        )?;
        Ok(Json(json!(n.list(id)?)))
    })
    .await;
    refresh_blocked(&st).await;
    st.bump();
    r
}

/// [`AppState::refresh_list_blocked`] locks the sidecar and reads from it: not on an
/// async worker (a running matching can hold the lock longer).
async fn refresh_blocked(st: &AppRef) {
    let s = st.clone();
    let _ = tokio::task::spawn_blocking(move || s.refresh_list_blocked()).await;
}

async fn remove(
    State(st): State<AppRef>,
    Actor(actor): Actor,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    notes(&st, move |n, _| {
        // Logs name, kind and source of the list in the same transaction.
        n.delete_list_as(id, &actor)?;
        Ok(())
    })
    .await?;
    refresh_blocked(&st).await;
    st.bump();
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct EntriesBody {
    #[serde(default)]
    raw: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    format: Option<String>,
}

async fn replace_entries(
    State(st): State<AppRef>,
    Actor(actor): Actor,
    Path(id): Path<i64>,
    crate::api::LocalPaths(local): crate::api::LocalPaths,
    Json(b): Json<EntriesBody>,
) -> ApiResult<Json<J>> {
    no_path_from_afar(local, b.path.as_deref())?;
    let info = notes(&st, move |n, _| {
        n.list(id)?
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "List not found".into()))
    })
    .await?;
    let kind = Kind::parse(&info.kind).unwrap_or(Kind::Hash);
    let src =
        tokio::task::spawn_blocking(move || read_source(kind, b.format.as_deref(), b.raw, b.path))
            .await
            .map_err(|e| bad(e.to_string()))??;
    let out = notes(&st, move |n, _| {
        n.log(
            &actor,
            "list.entries",
            Some(&format!("list:{id}")),
            src.sha256.as_deref().or(src.path.as_deref()),
        )?;
        n.set_list_source(
            id,
            src.path.as_deref(),
            src.sha256.as_deref(),
            src.size,
            src.format,
        )?;
        // Inserted while the source is read again (no list held in memory); NSRL: none.
        n.set_entries_from(id, &src)?;
        Ok(src
            .summary
            .as_ref()
            .map(|p| (p.rejected, p.rejected_samples.clone()))
            .unwrap_or_default())
    })
    .await?;
    st.bump();
    match_replaced(&st, id);
    Ok(Json(json!({ "rejected": out.0, "rejectedSamples": out.1 })))
}

async fn start_match(State(st): State<AppRef>, Path(id): Path<i64>) -> ApiResult<StatusCode> {
    spawn_match(&st, id);
    Ok(StatusCode::ACCEPTED)
}

/// Lists (sidecar, ID) whose entries were replaced while a match was running: it is followed by
/// another one. Changed only under the lock of [`AppState::list_jobs`].
static AGAIN: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashSet<(std::path::PathBuf, i64)>>,
> = std::sync::LazyLock::new(Default::default);

fn again() -> std::sync::MutexGuard<'static, std::collections::HashSet<(std::path::PathBuf, i64)>> {
    AGAIN.lock().unwrap_or_else(|e| e.into_inner())
}

/// Matches a list whose entries were just replaced; a match already running may have read the
/// old ones, so a new one follows it.
fn match_replaced(st: &AppRef, id: i64) {
    start_job(st, id, true);
}

/// Starts matching a list in the background (one per list at a time).
pub fn spawn_match(st: &AppRef, id: i64) {
    start_job(st, id, false);
}

fn start_job(st: &AppRef, id: i64, replaced: bool) {
    let key = (st.notes_state.path.clone(), id);
    {
        let mut jobs = st.list_jobs.lock().unwrap_or_else(|e| e.into_inner());
        if jobs.contains_key(&id) {
            if replaced {
                again().insert(key);
            }
            return;
        }
        jobs.insert(id, 0);
        again().remove(&key);
    }
    let jobs = st.clone();
    let st = st.clone();
    let spawned = std::thread::Builder::new()
        .name(format!("list-match-{id}"))
        .spawn(move || {
            let run = || -> flown6_case::Result<()> {
                let case = st
                    .pool
                    .connect()
                    .map_err(|e| flown6_case::CaseError::Other(e.to_string()))?;
                let with_notes = |f: &mut dyn FnMut(&Notes) -> flown6_case::Result<()>| {
                    let g = st.notes.lock().unwrap_or_else(|e| e.into_inner());
                    f(&g)
                };
                let progress = |n: u64| {
                    st.list_jobs
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(id, n);
                    st.stopped()
                };
                let sha = st.case_sha256();
                lists::run_match(&case, &with_notes, id, sha.as_deref(), &progress)?;
                Ok(())
            };
            let result = crate::api::caught(run).and_then(|r| r.map_err(|e| e.to_string()));
            if let Err(e) = result {
                {
                    let _ = &e;
                    flown6_log::warn!(crate::diag::codes::LIST_MATCH_FAILED);
                }
            }
            let rerun = {
                let mut jobs = st.list_jobs.lock().unwrap_or_else(|e| e.into_inner());
                jobs.remove(&id);
                again().remove(&key)
            };
            st.refresh_list_blocked();
            st.bump();
            if rerun && !st.stopped() {
                spawn_match(&st, id);
            }
        });
    if let Err(e) = spawned {
        // Not started: otherwise the list would show "matching" for good and never match again.
        {
            let _ = &e;
            flown6_log::warn!(crate::diag::codes::LIST_MATCH_FAILED);
        }
        jobs.list_jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
    }
}

#[derive(Deserialize)]
struct MatchesQuery {
    #[serde(default)]
    limit: Option<usize>,
}

/// Values with hits and up to five sample records per value.
async fn matches(
    State(st): State<AppRef>,
    Path(id): Path<i64>,
    Query(q): Query<MatchesQuery>,
) -> ApiResult<Json<J>> {
    let limit = q.limit.unwrap_or(200).clamp(1, 2000);
    let (info, (values, truncated)) = notes(&st, move |n, _| {
        let l = n
            .list(id)?
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "List not found".into()))?;
        Ok((l, n.value_matches(id, limit)?))
    })
    .await?;
    let s2 = st.clone();
    let mut out: Vec<J> = values.into_iter().map(|v| json!(v)).collect();
    let out = crate::api::with_conn(&st, move |c| {
        let mut stmt = c.prepare(
            "SELECT a.id, a.description_id, a.ts / 1000000, a.source_ref, s.path FROM artifacts a \
             JOIN source_files s ON s.id = a.source_file_id \
             WHERE a.record_key IN (SELECT lh.record_key FROM notes.list_hits lh WHERE lh.list_id = ?1 AND lh.value = ?2) \
             ORDER BY a.ts IS NULL, a.ts DESC, a.id LIMIT 5",
        )?;
        for (i, v) in out.iter_mut().enumerate() {
            if i >= 100 {
                break;
            }
            let value = v["value"].as_str().unwrap_or_default().to_string();
            let samples: Vec<J> = stmt
                .query_map(params![id, value], |r| {
                    // Lossy: one damaged row must not fail the whole list.
                    let sref = text_lossy(r, 3).unwrap_or_default();
                    let did = text_lossy(r, 1).unwrap_or_default();
                    Ok(json!({
                        "id": cell(r, 0),
                        "descriptionId": did,
                        "title": s2.catalog.get(&did).map(|d| d.title().to_string()),
                        "ts": cell(r, 2),
                        "path": cell(r, 4),
                        "deleted": flown6_case::is_deleted(&sref),
                    }))
                })?
                .collect::<rusqlite::Result<_>>()?;
            v["samples"] = json!(samples);
        }
        Ok(out)
    })
    .await?;
    Ok(Json(json!({
        "list": info,
        "matches": out,
        "truncated": truncated,
    })))
}

/// Hits of a record for the detail view, via the attached sidecar.
pub fn record_hits_json(c: &Connection, record_key: &str) -> ApiResult<J> {
    if record_key.is_empty() {
        return Ok(json!([]));
    }
    let mut st = c.prepare(
        "SELECT lh.list_id, l.name, l.kind, l.policy, lh.value, lh.category, \
           (SELECT max(f.label) FROM notes.list_file_hits f WHERE f.list_id = lh.list_id AND f.value = lh.value), lh.distance \
         FROM notes.list_hits lh JOIN notes.lists l ON l.id = lh.list_id \
         WHERE lh.record_key = ?1 ORDER BY l.policy, l.name, lh.value LIMIT 200",
    )?;
    let rows: Vec<J> = st
        .query_map([record_key], |r| {
            Ok(json!({
                "listId": cell(r, 0), "name": cell(r, 1), "kind": cell(r, 2), "policy": cell(r, 3),
                "value": cell(r, 4), "category": cell(r, 5), "label": cell(r, 6), "distance": cell(r, 7),
            }))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(J::Array(rows))
}

/// Running matchings: list → entries read.
pub type Jobs = std::sync::Mutex<HashMap<i64, u64>>;

impl AppState {
    /// Reloads the files that a list with the effect "Block" hits.
    pub fn refresh_list_blocked(&self) {
        let set = {
            let g = self.notes.lock().unwrap_or_else(|e| e.into_inner());
            g.blocked_files().unwrap_or_default()
        };
        *self.list_blocked.write().unwrap_or_else(|e| e.into_inner()) = set;
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }
}
