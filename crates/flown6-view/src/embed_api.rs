//! Search by meaning in the viewer (ADR 0080): the embeddings in `case.vectors`.
//!
//! - `GET /api/embed/status`: are there embeddings, of which model, how many.
//! - `GET /api/embed/search?q=…[&kind=text|image][&limit=…]`: the records closest in meaning
//!   to a text. The text goes to the embedding service of the AI settings (the same one the
//!   vectors were made with); nothing else leaves the machine.
//! - `GET /api/embed/similar?key=<record_key>[&kind=…][&cross=1][&limit=…]`: records similar
//!   to one record, from the stored vectors alone (no service needed). Without `kind` only
//!   vectors of the same kind as the record's are compared (an image with images); `cross=1`
//!   compares with all kinds.
//!
//! - `POST /api/embed/run` `{redo?}`: creates or completes the embeddings of the open case in
//!   the background (the same run as `flowN6 embed`); `status` reports how far it is.
//!   `POST /api/embed/cancel` stops it; what is there stays and the next run continues.
//! - `POST /api/embed/consent` `{on}`: consent of this case for a cloud embedding service
//!   (ADR 0080 addendum 2026-12-26). Without it neither `run` nor `search` sends anything.
//!
//! The file is derived; it is also created by Processing or `flowN6 embed`.

use crate::api::{Actor, ApiError, ApiResult, AppRef, with_conn};
use axum::Json;
use axum::Router;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use flown6_case::vectors::{Hit, Kind, SearchOptions, VectorStore, default_vectors};
use serde_json::{Value as J, json};
use std::collections::{HashMap, HashSet};

pub fn routes() -> Router<AppRef> {
    Router::new()
        .route("/api/embed/status", get(status))
        .route("/api/embed/search", get(search))
        .route("/api/embed/similar", get(similar))
        .route("/api/embed/run", post(run))
        .route("/api/embed/cancel", post(cancel))
        .route("/api/embed/consent", post(consent))
}

// ------------------------------------------------------------------ Creating them from here

/// The run that creates the embeddings of one case in this process.
struct Job {
    cancel: std::sync::atomic::AtomicBool,
    /// `{state: running|done|failed|cancelled, phase, done, total, summary?, error?}`
    state: std::sync::Mutex<J>,
}

impl Job {
    #[cfg(feature = "ai")]
    fn set(&self, f: impl FnOnce(&mut J)) {
        f(&mut self.state.lock().unwrap_or_else(|e| e.into_inner()));
    }

    fn get(&self) -> J {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    #[cfg(feature = "ai")]
    fn running(&self) -> bool {
        self.get()["state"] == "running"
    }
}

type Jobs = std::sync::Mutex<HashMap<std::path::PathBuf, std::sync::Arc<Job>>>;
static JOBS: std::sync::LazyLock<Jobs> = std::sync::LazyLock::new(Default::default);

fn job_of(st: &AppRef) -> Option<std::sync::Arc<Job>> {
    JOBS.lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&st.case_path)
        .cloned()
}

#[derive(serde::Deserialize, Default)]
struct RunBody {
    /// Throw away what is there (made with another model) and compute everything again.
    #[serde(default)]
    redo: bool,
}

async fn run(
    State(st): State<AppRef>,
    Actor(actor): Actor,
    body: Option<Json<RunBody>>,
) -> ApiResult<Json<J>> {
    let redo = body.is_some_and(|b| b.redo);
    #[cfg(not(feature = "ai"))]
    {
        let _ = (st, actor, redo);
        Err(ApiError::bad("This build has no AI services"))
    }
    #[cfg(feature = "ai")]
    {
        use std::sync::Arc;
        use std::sync::atomic::Ordering;
        let settings = flown6_ai::settings::AiSettings::read(st.config_dir.as_deref());
        if !settings.embeddings_active() {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "No embedding service is set up (AI settings)".into(),
            ));
        }
        {
            let (st, settings) = (st.clone(), settings.clone());
            blocking(move || {
                let missing = settings.embeddings_missing_consent();
                if !missing.is_empty() {
                    return Err(ApiError(
                        StatusCode::FORBIDDEN,
                        format!(
                            "Sending case data to {} has not been approved (FLOW › Settings › AI services)",
                            missing.join(", ")
                        ),
                    ));
                }
                let missing = case_missing_consent(&st, &settings);
                if missing.is_empty() {
                    return Ok(());
                }
                Err(ApiError(
                    StatusCode::FORBIDDEN,
                    format!(
                        "Sending the content of this case to {} has not been approved for this case",
                        missing.join(", ")
                    ),
                ))
            })
            .await?;
        }
        let job = Arc::new(Job {
            cancel: Default::default(),
            state: std::sync::Mutex::new(
                json!({ "state": "running", "phase": "", "done": 0, "total": 0 }),
            ),
        });
        {
            let mut jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
            if jobs.get(&st.case_path).is_some_and(|j| j.running()) {
                return Err(ApiError(
                    StatusCode::CONFLICT,
                    "Embeddings are already being created for this case".into(),
                ));
            }
            jobs.insert(st.case_path.clone(), job.clone());
        }
        // What is open: the case file, or the folder of a case with several exhibits.
        let path = match &st.fall {
            Some(f) => f.dir.clone(),
            None => st.case_path.clone(),
        };
        // The sidecar the viewer has open (`--notes`): it holds the consent and the activity log.
        let own_sidecar = st
            .notes_state
            .persistent
            .then(|| st.notes_state.path.clone());
        let j2 = job.clone();
        // An own thread: the run brings its own runtime for the requests to the service.
        let spawned = std::thread::Builder::new()
            .name("embed".into())
            .spawn(move || {
                let result = crate::api::caught(|| {
                    flown6_ai::embed::target(&path).and_then(|t| {
                        let opts = flown6_ai::embed::Options {
                            case: &t.case,
                            vectors: &t.vectors,
                            sidecar: Some(own_sidecar.as_deref().unwrap_or(&t.sidecar)),
                            settings: &settings,
                            author: &actor,
                            only: None,
                            redo,
                            limit: None,
                            reuse: &t.reuse,
                        };
                        let mut progress = |p: &flown6_ai::enrich::Progress| {
                            j2.set(|s| {
                                s["phase"] = json!(p.phase);
                                s["done"] = json!(p.done);
                                s["total"] = json!(p.total);
                            });
                        };
                        flown6_ai::embed::run(&opts, &mut progress, &mut |_| {}, &j2.cancel)
                    })
                })
                .and_then(|r| r.map_err(|e| e.to_string()));
                j2.set(|s| match result {
                    Ok(sum) => {
                        s["state"] = json!(if sum.cancelled { "cancelled" } else { "done" });
                        s["summary"] = serde_json::to_value(&sum).unwrap_or(J::Null);
                    }
                    Err(e) => {
                        s["state"] = json!(if j2.cancel.load(Ordering::Relaxed) {
                            "cancelled"
                        } else {
                            "failed"
                        });
                        s["error"] = json!(e);
                    }
                });
            });
        if let Err(e) = spawned {
            // Otherwise the job would stay "running" and refuse every later run.
            job.set(|s| {
                s["state"] = json!("failed");
                s["error"] = json!(e.to_string());
            });
            return Err(ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Could not start the run: {e}"),
            ));
        }
        Ok(Json(job.get()))
    }
}

async fn cancel(State(st): State<AppRef>) -> ApiResult<StatusCode> {
    if let Some(j) = job_of(&st) {
        j.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    Ok(StatusCode::NO_CONTENT)
}

const MAX_HITS: usize = 200;

pub(crate) fn store(st: &AppRef) -> ApiResult<Option<VectorStore>> {
    Ok(VectorStore::open_read(&vectors_path(st))?)
}

/// The vector file of what is open: next to the case file, or next to the index of a case
/// folder with several exhibits.
pub(crate) fn vectors_path(st: &AppRef) -> std::path::PathBuf {
    match &st.fall {
        Some(f) => default_vectors(&f.dir.join(flown6_case::fall::INDEX)),
        None => default_vectors(&st.case_path),
    }
}

fn none() -> ApiError {
    ApiError(
        StatusCode::NOT_FOUND,
        "This case has no embeddings yet".into(),
    )
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> ApiResult<T> + Send + 'static,
) -> ApiResult<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
}

/// Cloud hosts of the embedding service this case has not approved.
#[cfg(feature = "ai")]
fn case_missing_consent(st: &AppRef, s: &flown6_ai::settings::AiSettings) -> Vec<String> {
    let mut hosts = s.embeddings_cloud_hosts();
    if !hosts.is_empty() {
        // A read connection: the status is polled and must not wait behind somebody's writes.
        flown6_case::notes::read_shared(&st.notes, |n| {
            hosts.retain(|h| !matches!(n.embed_consent(h), Ok(Some(_))));
        });
    }
    hosts
}

/// Service for embeddings as the UI needs it: set up or not, and what is not approved yet.
fn service(st: &AppRef) -> J {
    #[cfg(feature = "ai")]
    {
        let s = flown6_ai::settings::AiSettings::read(st.config_dir.as_deref());
        if !s.embeddings_active() {
            return json!({ "configured": false });
        }
        json!({
            "configured": true,
            "cloudHosts": s.embeddings_cloud_hosts(),
            "missingConsent": s.embeddings_missing_consent(),
            "caseMissingConsent": case_missing_consent(st, &s),
        })
    }
    #[cfg(not(feature = "ai"))]
    {
        let _ = st;
        json!({ "configured": false })
    }
}

/// `status` with the fields of [`service`].
fn with_service(st: &AppRef, mut status: J) -> J {
    if let (Some(o), J::Object(s)) = (status.as_object_mut(), service(st)) {
        o.extend(s);
    }
    status
}

#[derive(serde::Deserialize)]
struct Consent {
    on: bool,
}

/// Grants or revokes the consent of this case for the cloud embedding service set up now.
async fn consent(
    State(st): State<AppRef>,
    Actor(actor): Actor,
    Json(b): Json<Consent>,
) -> ApiResult<Json<J>> {
    if !st.notes_state.persistent {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "The sidecar is not writable; the consent could not be kept".into(),
        ));
    }
    #[cfg(feature = "ai")]
    {
        let st2 = st.clone();
        let v = blocking(move || {
            let s = flown6_ai::settings::AiSettings::read(st2.config_dir.as_deref());
            {
                let n = st2.notes.lock().unwrap_or_else(|e| e.into_inner());
                for h in s.embeddings_cloud_hosts() {
                    n.set_embed_consent(&h, b.on, &actor)
                        .map_err(ApiError::from)?;
                }
            }
            Ok(service(&st2))
        })
        .await?;
        st.bump_annotations();
        Ok(Json(v))
    }
    #[cfg(not(feature = "ai"))]
    {
        let _ = (actor, b.on);
        Err(ApiError::bad("This build has no AI services"))
    }
}

async fn status(State(st): State<AppRef>) -> ApiResult<Json<J>> {
    blocking(move || {
        let job = job_of(&st).map(|j| j.get());
        let Some(s) = store(&st)? else {
            return Ok(Json(with_service(
                &st,
                json!({ "available": false, "job": job }),
            )));
        };
        let model = s.model()?;
        // Searching with a text needs the service; "similar to this record" does not.
        let status = json!({
            "available": model.is_some(),
            "model": model,
            "counts": counts(&st, &s)?,
            // A run started from here (`/api/embed/run`), running or ended.
            "job": job,
        });
        Ok(Json(with_service(&st, status)))
    })
    .await
}

/// Counts of the vector file, kept while the file does not change. Counting the records
/// (`count(DISTINCT record_key)` over all references) reads the whole file: millions of rows,
/// and the UI asks for the status repeatedly (polling during a run, every open panel, every
/// user).
fn counts(st: &AppRef, s: &VectorStore) -> ApiResult<J> {
    type Seen = (u64, Option<std::time::SystemTime>);
    type Kept = HashMap<std::path::PathBuf, (Seen, J)>;
    static KEPT: std::sync::LazyLock<std::sync::Mutex<Kept>> =
        std::sync::LazyLock::new(Default::default);
    let path = vectors_path(st);
    let seen = |p: &std::path::Path| -> Option<Seen> {
        // A write goes to the WAL first: its size and time change with it.
        let mut wal = p.as_os_str().to_owned();
        wal.push("-wal");
        let wal = std::fs::metadata(wal).ok();
        let m = std::fs::metadata(p).ok()?;
        Some((
            m.len() + wal.as_ref().map_or(0, |w| w.len()),
            wal.and_then(|w| w.modified().ok()).max(m.modified().ok()),
        ))
    };
    let kept = || KEPT.lock().unwrap_or_else(|e| e.into_inner());
    let before = seen(&path);
    if let Some(b) = &before
        && let Some((k, v)) = kept().get(&path)
        && k == b
    {
        return Ok(v.clone());
    }
    let v = serde_json::to_value(s.counts()?).unwrap_or(J::Null);
    // Only if the file did not change while counting (a run writing at the same time).
    if let Some(b) = before
        && seen(&path) == Some(b)
    {
        let mut g = kept();
        if g.len() >= 64 {
            g.clear();
        }
        g.insert(path, (b, v.clone()));
    }
    Ok(v)
}

/// Searches over the vector file at the same time. A search compares the query with every
/// stored vector (a pass over the whole file), on [`crate::budget::Limits::vector_threads`]
/// threads; this many searches run at once ([`crate::budget::Limits::vector_searches`], threads
/// × searches ≈ cores), further ones wait in order. Without a limit many users searching at
/// once would each read the file in full at the same time.
fn search_slots() -> &'static tokio::sync::Semaphore {
    static S: std::sync::LazyLock<tokio::sync::Semaphore> = std::sync::LazyLock::new(|| {
        tokio::sync::Semaphore::new(crate::budget::limits().vector_searches)
    });
    &S
}

/// Ends a search when the request is dropped (the client left, a new search replaced it).
struct StopOnDrop(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Runs a vector search with a place from [`search_slots`]. `f` gets the search options:
/// threads, and the stop flag set when the request is dropped.
async fn searching<T: Send + 'static>(
    f: impl FnOnce(SearchOptions<'_>) -> ApiResult<T> + Send + 'static,
) -> ApiResult<T> {
    let _slot = search_slots()
        .acquire()
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let _guard = StopOnDrop(stop.clone());
    let threads = crate::budget::limits().vector_threads;
    blocking(move || {
        f(SearchOptions {
            threads,
            stop: Some(&stop),
        })
    })
    .await
}

fn kind_of(p: &HashMap<String, String>) -> ApiResult<Option<Kind>> {
    match p.get("kind").map(String::as_str) {
        None | Some("") => Ok(None),
        Some(k) => Kind::parse(k)
            .map(Some)
            .ok_or_else(|| ApiError::bad("kind: text or image")),
    }
}

fn limit_of(p: &HashMap<String, String>) -> usize {
    p.get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(30)
        .clamp(1, MAX_HITS)
}

/// Turns vector hits into records of the case, best first; every record once.
async fn rows(
    st: &AppRef,
    hits: Vec<(Hit, Vec<String>)>,
    limit: usize,
    exclude: Option<String>,
) -> ApiResult<Vec<J>> {
    let s2 = st.clone();
    with_conn(st, move |c| {
        let mut stmt = c.prepare_cached(
            "SELECT id, description_id, ts, data, source_file_id FROM artifacts WHERE record_key = ?1 ORDER BY id LIMIT 1",
        )?;
        let mut seen: HashSet<String> = HashSet::new();
        if let Some(ex) = exclude {
            seen.insert(ex);
        }
        let mut out = Vec::new();
        'hits: for (h, records) in hits {
            for rk in records {
                if out.len() >= limit {
                    break 'hits;
                }
                if !seen.insert(rk.clone()) {
                    continue;
                }
                let row = stmt
                    .query_row([&rk], |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, Option<i64>>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, Option<i64>>(4)?,
                        ))
                    })
                    .ok();
                // A vector whose record is gone (case processed again without it) is skipped.
                let Some((id, description_id, ts, data, source_file)) = row else {
                    continue;
                };
                let data: J = serde_json::from_str(&data).unwrap_or(J::Null);
                let desc = s2.catalog.get(&description_id);
                out.push(json!({
                    "score": (f64::from(h.score) * 1000.0).round() / 1000.0,
                    "kind": h.kind.as_str(),
                    "recordKey": rk,
                    "id": id,
                    "descriptionId": description_id,
                    "ts": ts.map(|t| t / 1_000_000),
                    "sourceFileId": source_file,
                    "summary": crate::catalog::summary(desc, &data),
                    "mediaSha256": (h.kind == Kind::Image).then(|| h.key.clone()),
                }));
            }
        }
        crate::api::fill_local_times(c, &s2, &mut out)?;
        Ok(out)
    })
    .await
}

/// Requests to the embedding service for search texts at the same time. They wait on the network,
/// so they take no place of [`search_slots`]: a service that hangs holds up searches with a text,
/// not "similar to this record".
#[cfg(feature = "ai")]
static QUERY_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);

pub(crate) async fn search(
    State(st): State<AppRef>,
    Query(p): Query<HashMap<String, String>>,
) -> ApiResult<Json<J>> {
    let q = p.get("q").map(|s| s.trim().to_string()).unwrap_or_default();
    if q.is_empty() || q.chars().count() > 2000 {
        return Err(ApiError::bad("Search text is missing or too long"));
    }
    let (kind, limit) = (kind_of(&p)?, limit_of(&p));
    #[cfg(not(feature = "ai"))]
    {
        let _ = (st, q, kind, limit);
        Err(ApiError::bad("This build has no AI services"))
    }
    #[cfg(feature = "ai")]
    {
        let s2 = st.clone();
        let slot = QUERY_SLOTS
            .acquire()
            .await
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let qv = blocking(move || {
            let s = store(&s2)?.ok_or_else(none)?;
            let model = s.model()?.ok_or_else(none)?;
            let settings = flown6_ai::settings::AiSettings::read(s2.config_dir.as_deref());
            let approved = |h: &str| {
                flown6_case::notes::read_shared(&s2.notes, |n| {
                    matches!(n.embed_consent(h), Ok(Some(_)))
                })
            };
            flown6_ai::embed::query_vector(&settings, &approved, &model, &q).map_err(|e| match e {
                flown6_ai::AiError::Input(m) => ApiError(StatusCode::CONFLICT, m),
                e => ApiError(StatusCode::BAD_GATEWAY, e.to_string()),
            })
        })
        .await?;
        drop(slot);
        let s2 = st.clone();
        let hits = searching(move |opts| {
            let s = store(&s2)?.ok_or_else(none)?;
            let hits = s.search_with(&qv, kind, limit, &[], opts)?;
            hits.into_iter()
                .map(|h| {
                    let records = s.records_of(h.vector_id, 5)?;
                    Ok((h, records))
                })
                .collect::<ApiResult<Vec<_>>>()
        })
        .await?;
        Ok(Json(json!({ "hits": rows(&st, hits, limit, None).await? })))
    }
}

async fn similar(
    State(st): State<AppRef>,
    Query(p): Query<HashMap<String, String>>,
) -> ApiResult<Json<J>> {
    let key = p.get("key").cloned().unwrap_or_default();
    if key.is_empty() || key.len() > 200 {
        return Err(ApiError::bad("key is missing"));
    }
    let (kind, limit) = (kind_of(&p)?, limit_of(&p));
    let cross = matches!(p.get("cross").map(String::as_str), Some("1" | "true"));
    let s2 = st.clone();
    let key2 = key.clone();
    let hits = searching(move |opts| {
        let s = store(&s2)?.ok_or_else(none)?;
        let own = s.vectors_of(&key2)?;
        // The image of a record says more about "similar" than its text; `vectors_of` puts
        // the text first, so take the image where both exist and nothing was asked for.
        let from = match kind {
            Some(k) => own.iter().find(|(_, x, _)| *x == k),
            None => own
                .iter()
                .find(|(_, x, _)| *x == Kind::Image)
                .or(own.first()),
        };
        let Some((_, from_kind, vec)) = from else {
            return Ok(Vec::new());
        };
        // Vectors of different kinds (text and image models) are not comparable by default:
        // only the kind of the query vector unless all kinds are asked for explicitly.
        let kind = match kind {
            Some(k) => Some(k),
            None if cross => None,
            None => Some(*from_kind),
        };
        // Do not skip the record's own vector: other records can share the exact same text or
        // image (deduplicated into one vector). Only the queried record itself is excluded below.
        let hits = s.search_with(vec, kind, limit + 1, &[], opts)?;
        hits.into_iter()
            .map(|h| {
                let records = s.records_of(h.vector_id, 6)?;
                Ok((h, records))
            })
            .collect::<ApiResult<Vec<_>>>()
    })
    .await?;
    let list = rows(&st, hits, limit, Some(key)).await?;
    Ok(Json(json!({ "hits": list })))
}
