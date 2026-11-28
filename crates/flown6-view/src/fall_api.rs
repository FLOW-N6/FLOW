//! FLOW: case with several exhibits (ADR 0033) – create it, add and remove exhibits.
//!
//! The exhibits' case files are never written. Only `fall.json`, the case index (derived) and the
//! case's sidecar are written.

use crate::api::{ApiError, ApiResult};
use crate::launcher::{HubRef, blocking, user_path};
use axum::Json;
use axum::extract::{Path as UrlPath, State};
use axum::routing::{get, post};
use flown6_case::fall::{Fall, IndexPlan};
use serde::{Deserialize, Serialize};
use serde_json::{Value as J, json};
use std::path::Path;
use std::sync::Mutex;
use std::time::Instant;

pub fn routes(r: axum::Router<HubRef>) -> axum::Router<HubRef> {
    r.route("/api/launcher/fall/create", post(create))
        .route("/api/launcher/fall/add", post(add))
        .route("/api/launcher/fall/remove", post(remove))
        .route("/api/launcher/fall/index", post(index))
        .route("/api/launcher/fall/content-index", post(content_index))
        .route("/api/launcher/fall/fts-fold", post(fts_fold))
        .route("/api/launcher/fall/jobs", get(list_jobs))
        .route("/api/launcher/fall/jobs/{id}", get(job))
        .route("/api/launcher/fall/jobs/{id}/cancel", post(cancel_job))
}

/// A case with a case node on another machine (ADR 0034) is changed only by that node: its
/// `fall.json`, index and notes are written there alone. `409` otherwise.
pub(crate) fn maintained_here(h: &HubRef, f: &Fall) -> ApiResult<()> {
    let Some(cn) = &f.manifest.case_node else {
        return Ok(());
    };
    if h.net.self_id().as_deref() == Some(cn.id.as_str()) {
        return Ok(());
    }
    Err(ApiError(
        axum::http::StatusCode::CONFLICT,
        format!(
            "The case “{}” is maintained by the case node “{}”: only that computer changes its exhibits, index and settings.",
            f.manifest.name, cn.name
        ),
    ))
}

pub(crate) fn author(h: &HubRef) -> String {
    h.base
        .author
        .clone()
        .or_else(|| std::env::var("USER").ok())
        .or_else(|| std::env::var("USERNAME").ok())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Examiner".into())
}

fn bad(e: impl std::fmt::Display) -> ApiError {
    ApiError::bad(&e.to_string())
}

/// Case in the FLOW list: exhibits with key figures, index state.
pub fn fall_json(cache: &crate::flow::CaseCache, dir: &Path) -> Option<J> {
    let f = Fall::open(dir).ok()?;
    // Checking every exhibit costs seconds on slow drives: reuse the last result for a short
    // while as long as `fall.json` and the index are unchanged. Adding, removing and the index
    // update all write one of the two. The content index state is always current.
    let stamps = (
        crate::flow::CaseCache::stamp_of(&f.dir.join(flown6_case::fall::MANIFEST)),
        crate::flow::CaseCache::stamp_of(&f.current_index()),
    );
    if let Some(mut v) = cache.fall(&f.dir, stamps) {
        v["contentIndex"] = content_index_json(&f);
        v["indexJob"] = json!(fall_job_of(&f.dir));
        v["share"] = json!(crate::net::share_path(&f.dir));
        return Some(v);
    }
    let rows = crate::flow::par_map(&f.manifest.exhibits, |e| {
        let case = f.case_path(e);
        let facts = cache.facts(&case);
        let n = facts.as_ref().and_then(|x| x.artifacts);
        let row = json!({
            "id": e.id,
            "name": e.name,
            "case": case.display().to_string(),
            "image": f.image_path(e).map(|p| p.display().to_string()),
            "exists": facts.is_some(),
            "artifacts": n,
        });
        (row, n.unwrap_or(0))
    });
    let artifacts: u64 = rows.iter().map(|(_, n)| n).sum();
    let exhibits: Vec<J> = rows.into_iter().map(|(row, _)| row).collect();
    let index = match f.index_plan() {
        IndexPlan::Fresh => json!({ "state": "fresh" }),
        IndexPlan::Append(n) => {
            json!({ "state": "append", "pending": f.manifest.exhibits.len().saturating_sub(n) })
        }
        IndexPlan::Rebuild(why) => json!({ "state": "rebuild", "reason": why }),
    };
    let v = json!({
        "id": f.manifest.id,
        "name": f.manifest.name,
        "reference": f.manifest.reference,
        "exhibits": exhibits,
        "artifacts": artifacts,
        "index": index,
        "nextId": f.next_id(),
        // Network mode (ADR 0034).
        "caseNode": f.manifest.case_node,
        "pending": f.pending().iter().map(|(_, p)| json!({ "id": p.id, "name": p.name, "error": p.error })).collect::<Vec<_>>(),
        "share": crate::net::share_path(&f.dir),
        "contentIndex": content_index_json(&f),
        // Full-text search with German spelling variants (`fall.json` `ftsFold`).
        "ftsFold": f.fts_fold_wanted(),
    });
    cache.set_fall(&f.dir, stamps, &v);
    let mut v = v;
    // Index update from the case list ([`FallJob`]); always current, like the content index.
    v["indexJob"] = json!(fall_job_of(&f.dir));
    Some(v)
}

/// Content index builds running in the background (ADR 0067), by case folder.
#[derive(Clone, Default)]
struct Build {
    running: bool,
    progress: String,
    error: Option<String>,
}

fn builds() -> &'static std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, Build>> {
    static B: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, Build>>,
    > = std::sync::OnceLock::new();
    B.get_or_init(Default::default)
}

fn build_state(dir: &Path) -> Option<Build> {
    builds()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(dir)
        .cloned()
}

fn set_build(dir: &Path, b: Build) {
    builds()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(dir.to_path_buf(), b);
}

/// State of the content index: `off`, `building` (with progress), `ready`, `missing` (switched on,
/// not complete and not being built, e.g. after a cancellation) or `error`. `on` is the effective
/// setting; `auto`: not set explicitly (on from 1,000,000 records).
fn content_index_json(f: &Fall) -> J {
    let b = build_state(&f.dir);
    // `immutable=1` while nobody writes the index: no file locks (seconds on slow drives).
    let index = f.current_index();
    // Not while new exhibits are appended in place: the index has no consistent state then.
    let conn = (!f.appending())
        .then(|| crate::flow::open_ro(&index, crate::flow::immutable_safe(&index)).ok())
        .flatten();
    let records = conn
        .as_ref()
        .and_then(|c| flown6_case::derived::record_count(c).ok())
        .unwrap_or(0);
    let on = f.content_index_wanted(records);
    let failed = b.as_ref().is_some_and(|b| b.error.is_some());
    let state = match &b {
        Some(b) if b.running => "building",
        _ if !on => "off",
        _ => {
            let ready = conn
                .as_ref()
                .is_some_and(flown6_case::derived::content_index_complete);
            if ready {
                "ready"
            } else if failed {
                "error"
            } else {
                "missing"
            }
        }
    };
    // An error of an earlier pass only counts while the index is still wanted and incomplete:
    // switched off or complete by now (another build, a rebuild of the case index), it is
    // forgotten instead of being shown until the next build.
    if failed && matches!(state, "off" | "ready") {
        let mut m = builds().lock().unwrap_or_else(|e| e.into_inner());
        if m.get(&f.dir)
            .is_some_and(|b| !b.running && b.error.is_some())
        {
            m.remove(&f.dir);
        }
    }
    json!({
        "on": on,
        "auto": f.manifest.content_index.is_none(),
        "state": state,
        "progress": b.as_ref().filter(|b| b.running).map(|b| b.progress.clone()),
        "error": b.and_then(|b| b.error).filter(|_| state == "error"),
    })
}

/// Builds or removes the content index in the background as `fall.json` says; a later switch
/// cancels the running pass between two chunks and starts the next.
fn start_content_index(dir: std::path::PathBuf) {
    {
        let mut m = builds().lock().unwrap_or_else(|e| e.into_inner());
        if m.get(&dir).is_some_and(|b| b.running) {
            return;
        }
        m.insert(
            dir.clone(),
            Build {
                running: true,
                ..Build::default()
            },
        );
    }
    let d = dir.clone();
    let spawned = std::thread::Builder::new()
        .name("content-index".into())
        .spawn(move || {
            let wanted = |dir: &Path| Fall::open(dir).map(|f| f.manifest.content_index);
            let mut error = None;
            loop {
                let f = match Fall::open(&dir) {
                    Ok(f) => f,
                    Err(e) => {
                        error = Some(e.to_string());
                        break;
                    }
                };
                let on = f.manifest.content_index;
                let d = dir.clone();
                let r = f.complete_index_with(
                    &mut |m| {
                        set_build(
                            &d,
                            Build {
                                running: true,
                                progress: m.to_string(),
                                error: None,
                            },
                        )
                    },
                    &|| wanted(&dir).is_ok_and(|w| w != on),
                );
                if let Err(e) = r {
                    error = Some(e.to_string());
                    break;
                }
                if wanted(&dir).is_ok_and(|w| w == on) {
                    break;
                }
            }
            set_build(
                &dir,
                Build {
                    running: false,
                    progress: String::new(),
                    error,
                },
            );
        });
    // Not started: otherwise the build would stay "running" and block every later start.
    if let Err(e) = spawned {
        set_build(
            &d,
            Build {
                running: false,
                progress: String::new(),
                error: Some(format!("Background build could not be started: {e}")),
            },
        );
    }
}

#[derive(Deserialize)]
struct ContentIndexRequest {
    fall: String,
    /// `null`: automatic (on from 1,000,000 records).
    on: Option<bool>,
}

/// Switches the content index on, off or to automatic (ADR 0067); building runs in the
/// background, the state comes with the case list (`contentIndex`).
async fn content_index(
    State(h): State<HubRef>,
    Json(req): Json<ContentIndexRequest>,
) -> ApiResult<Json<J>> {
    blocking(move || {
        let mut f = Fall::open(&user_path(&req.fall)).map_err(bad)?;
        maintained_here(&h, &f)?;
        f.set_content_index(req.on).map_err(bad)?;
        start_content_index(f.dir.clone());
        Ok(Json(json!({ "contentIndex": content_index_json(&f) })))
    })
    .await
}

#[derive(Deserialize)]
struct FtsFoldRequest {
    fall: String,
    on: bool,
}

/// Switches folding of German spellings in the full-text index on or off (`fall.json`
/// `ftsFold`) and starts the index update in the background, which rebuilds the index with it
/// ([`FallJob`]; the case stays usable with the previous index meanwhile).
async fn fts_fold(State(h): State<HubRef>, Json(req): Json<FtsFoldRequest>) -> ApiResult<Json<J>> {
    blocking(move || {
        let mut f = Fall::open(&user_path(&req.fall)).map_err(bad)?;
        maintained_here(&h, &f)?;
        f.set_fts_fold(req.on).map_err(bad)?;
        let job = f
            .current_index()
            .is_file()
            .then(|| start_fall_job(&f, "index"));
        Ok(Json(json!({ "ftsFold": f.fts_fold_wanted(), "job": job })))
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateRequest {
    dir: String,
    name: String,
    #[serde(default)]
    reference: Option<String>,
}

async fn create(State(h): State<HubRef>, Json(req): Json<CreateRequest>) -> ApiResult<Json<J>> {
    blocking(move || {
        if req.dir.trim().is_empty() {
            return Err(ApiError::bad("Case folder missing"));
        }
        let dir = user_path(&req.dir);
        flown6_case::fall::check_new_case_dir(&dir).map_err(bad)?;
        let f = Fall::create(&dir, &req.name, req.reference.as_deref()).map_err(bad)?;
        let path = f.dir.canonicalize().unwrap_or(f.dir.clone());
        let _ = crate::launcher::push_recent(&h.base, path.display().to_string(), None);
        Ok(Json(
            json!({ "path": path.display().to_string(), "fall": f.manifest }),
        ))
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddRequest {
    fall: String,
    case: String,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    image: Option<String>,
}

/// Adds a finished case file at once (checks and errors in the answer) and updates the case
/// index in the background ([`FallJob`] in the answer as `job`; large cases: up to an hour).
async fn add(State(h): State<HubRef>, Json(req): Json<AddRequest>) -> ApiResult<Json<J>> {
    let author = author(&h);
    blocking(move || {
        let mut f = Fall::open(&user_path(&req.fall)).map_err(bad)?;
        maintained_here(&h, &f)?;
        let mut case = user_path(&req.case);
        if case.is_dir() {
            case = case.join("case.db");
        }
        let image = req
            .image
            .filter(|s| !s.trim().is_empty())
            .map(|s| user_path(&s))
            .or_else(|| image_of_run(&case));
        // Without a name: the case folder (`…/<name>/case.db`) or the file name says more than
        // repeating the identifier ("A6 (A6)"). Without an identifier the next free one is chosen
        // under the lock of `fall.json`.
        let name = req
            .name
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| default_exhibit_name(&case));
        let e = f
            .add_exhibit_as(
                req.id.as_deref().map(str::trim),
                &name,
                &case,
                image.as_deref(),
                &author,
            )
            .map_err(bad)?;
        let job = start_fall_job(&f, "add");
        Ok(Json(json!({ "exhibit": e, "job": job })))
    })
    .await
}

/// Name of an exhibit added without one: the folder of a `case.db`, otherwise the file name
/// without extension; empty (the identifier is used) if there is neither.
pub(crate) fn default_exhibit_name(case: &Path) -> String {
    let stem = case
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    if stem.eq_ignore_ascii_case("case")
        && let Some(dir) = case.parent().and_then(|p| p.file_name())
    {
        return dir.to_string_lossy().into_owned();
    }
    stem
}

/// Image from the run report of the case file (`run.json` or `<name>.run.json`, only one that
/// names this case file), if it is still there.
pub(crate) fn image_of_run(case: &Path) -> Option<std::path::PathBuf> {
    let image = crate::launcher::run_image(case)?;
    let p = user_path(&image);
    p.exists().then_some(p)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoveRequest {
    fall: String,
    id: String,
}

/// Removes an exhibit at once and rebuilds the case index in the background (`job`).
async fn remove(State(h): State<HubRef>, Json(req): Json<RemoveRequest>) -> ApiResult<Json<J>> {
    let author = author(&h);
    blocking(move || {
        let mut f = Fall::open(&user_path(&req.fall)).map_err(bad)?;
        maintained_here(&h, &f)?;
        let e = f.remove_exhibit(&req.id, &author).map_err(bad)?;
        let job = start_fall_job(&f, "remove");
        Ok(Json(json!({ "exhibit": e, "job": job })))
    })
    .await
}

#[derive(Deserialize)]
struct IndexRequest {
    fall: String,
}

/// Brings the case index up to date in the background (`job`).
async fn index(State(h): State<HubRef>, Json(req): Json<IndexRequest>) -> ApiResult<Json<J>> {
    blocking(move || {
        let f = Fall::open(&user_path(&req.fall)).map_err(bad)?;
        maintained_here(&h, &f)?;
        Ok(Json(json!({ "job": start_fall_job(&f, "index") })))
    })
    .await
}

/// Index updates of this process: running ones and those finished within the last hour.
async fn list_jobs() -> Json<J> {
    let now = crate::time::now_ms();
    let rows: Vec<FallJob> = fall_jobs()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|j| j.finished_ms.is_none_or(|t| now - t < 3_600_000))
        .cloned()
        .map(snapshot)
        .collect();
    Json(json!({ "rows": rows }))
}

/// Cancels a running index update. A cancelled rebuild leaves the previous index as it was (the
/// case list then offers to update it again); a cancelled in-place append leaves the index to be
/// rebuilt.
async fn cancel_job(UrlPath(id): UrlPath<u64>) -> ApiResult<Json<FallJob>> {
    let found = with_job(id, |j| {
        let running = j.state == "running";
        if running {
            j.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            j.again = false;
        }
        running
    });
    match found {
        None => Err(crate::api::ApiError(
            axum::http::StatusCode::NOT_FOUND,
            "Unknown job".into(),
        )),
        Some(false) => Err(crate::api::ApiError(
            axum::http::StatusCode::CONFLICT,
            "The index update is no longer running".into(),
        )),
        Some(true) => Ok(Json(fall_job(id).ok_or_else(|| {
            crate::api::ApiError(axum::http::StatusCode::NOT_FOUND, "Unknown job".into())
        })?)),
    }
}

async fn job(UrlPath(id): UrlPath<u64>) -> ApiResult<Json<FallJob>> {
    fall_job(id).map(Json).ok_or_else(|| {
        crate::api::ApiError(axum::http::StatusCode::NOT_FOUND, "Unknown job".into())
    })
}

// ------------------------------------------------------------------ Index updates in the background

/// Update of a case index started from FLOW's case list (an exhibit added or removed, "update
/// the index"). It used to run inside the HTTP request, up to half an hour for a large case:
/// the request timed out in the browser, nothing showed progress, and a proxy or a closed tab
/// lost the result. Now the request returns at once with this job; FLOW polls it
/// (`GET /api/launcher/fall/jobs/{id}`) and shows step, time and errors. The same fields as the
/// background build of FLOW Explore (`IndexBuild` in `index_build.rs`), so the UI renders both
/// alike.
///
/// Concurrency stays with the lock files of the case (ADR 0075): the build waits for
/// `fall.index.lock` like any other writer and works on `fall.json` as it is on disk. Within this
/// process one job per case folder: a second change while one runs is folded into it (the job
/// runs once more afterwards) instead of starting another thread that would only wait.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FallJob {
    pub id: u64,
    /// Case folder.
    pub case: String,
    pub name: String,
    /// What started it: `add`, `remove` or `index`.
    pub op: &'static str,
    /// `append`, `rebuild`, `create` or `fresh` (nothing to do), as planned at the start.
    pub mode: &'static str,
    pub reason: String,
    /// `running`, `ready`, `failed` or `cancelled`.
    pub state: &'static str,
    pub step: String,
    pub error: Option<String>,
    /// Always `false` (field of `IndexBuild`: no previous index is shown meanwhile).
    pub stale: bool,
    pub seconds: f64,
    pub warnings: Vec<String>,
    /// Report of the build ([`flown6_case::fall::IndexReport`]) once it is ready.
    pub report: Option<serde_json::Value>,
    /// Finished at (milliseconds since 1970).
    pub finished_ms: Option<i64>,
    #[serde(skip)]
    started: Option<Instant>,
    /// Another change arrived while running: build once more.
    #[serde(skip)]
    again: bool,
    /// Set by `POST /api/launcher/fall/jobs/{id}/cancel`.
    #[serde(skip)]
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// Finished jobs kept for the UI to fetch their result.
const FALL_JOBS_KEPT: usize = 50;

fn fall_jobs() -> &'static Mutex<Vec<FallJob>> {
    static JOBS: std::sync::OnceLock<Mutex<Vec<FallJob>>> = std::sync::OnceLock::new();
    JOBS.get_or_init(Default::default)
}

fn with_job<R>(id: u64, f: impl FnOnce(&mut FallJob) -> R) -> Option<R> {
    fall_jobs()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter_mut()
        .find(|j| j.id == id)
        .map(f)
}

fn snapshot(mut j: FallJob) -> FallJob {
    if j.state == "running"
        && let Some(s) = j.started
    {
        j.seconds = s.elapsed().as_secs_f64();
    }
    j
}

/// A job by its identifier.
pub fn fall_job(id: u64) -> Option<FallJob> {
    with_job(id, |j| j.clone()).map(snapshot)
}

/// The latest job of a case folder (running, or finished within the last hour).
pub fn fall_job_of(dir: &std::path::Path) -> Option<FallJob> {
    let key = dir.display().to_string();
    let now = crate::time::now_ms();
    fall_jobs()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .rev()
        .find(|j| j.case == key)
        .filter(|j| j.finished_ms.is_none_or(|t| now - t < 3_600_000))
        .cloned()
        .map(snapshot)
}

/// Is an update from the case list running (closing the program would interrupt it)?
pub fn fall_jobs_running() -> bool {
    fall_jobs()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|j| j.state == "running")
}

/// Brings the index of the case `fall` up to date in the background ([`FallJob`]) and returns
/// the job; joins a job of the same case that is already running.
pub fn start_fall_job(fall: &Fall, op: &'static str) -> FallJob {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let key = fall.dir.display().to_string();
    let (mode, reason) = match fall.index_plan() {
        IndexPlan::Fresh => ("fresh", String::new()),
        IndexPlan::Append(n) => (
            "append",
            format!(
                "{} new exhibit(s)",
                fall.manifest.exhibits.len().saturating_sub(n)
            ),
        ),
        IndexPlan::Rebuild(why) if !fall.current_index().is_file() => ("create", why),
        IndexPlan::Rebuild(why) => ("rebuild", why),
    };
    let job = {
        let mut g = fall_jobs().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(j) = g.iter_mut().find(|j| j.case == key && j.state == "running") {
            j.again = true;
            return snapshot(j.clone());
        }
        let finished = g.iter().filter(|j| j.state != "running").count();
        if finished >= FALL_JOBS_KEPT {
            let mut excess = finished + 1 - FALL_JOBS_KEPT;
            g.retain(|j| {
                let old = j.state != "running" && excess > 0;
                if old {
                    excess -= 1;
                }
                !old
            });
        }
        let j = FallJob {
            id: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            case: key,
            name: fall.manifest.name.clone(),
            op,
            mode,
            reason,
            state: "running",
            step: String::new(),
            error: None,
            stale: false,
            seconds: 0.0,
            warnings: vec![],
            report: None,
            finished_ms: None,
            started: Some(Instant::now()),
            again: false,
            cancel: Default::default(),
        };
        g.push(j.clone());
        j
    };
    let id = job.id;
    let cancel = job.cancel.clone();
    let dir = fall.dir.clone();
    let spawned = std::thread::Builder::new()
        .name("flown6-fall-index".into())
        .spawn(move || {
            let result = loop {
                let opts = flown6_case::fall::BuildOptions {
                    cancel: Some(cancel.clone()),
                    ..Default::default()
                };
                let r = Fall::open(&dir).and_then(|f| {
                    f.build_index_opts(
                        &mut |s| {
                            with_job(id, |j| j.step = s.to_string());
                        },
                        &opts,
                    )
                });
                // A change that arrived meanwhile: once more (the build reads `fall.json` anew).
                let again = with_job(id, |j| std::mem::take(&mut j.again)).unwrap_or(false);
                if r.is_err() || !again {
                    break r;
                }
            };
            with_job(id, |j| {
                match result {
                    Ok(r) => {
                        j.state = "ready";
                        j.warnings = r.warnings.clone();
                        j.report = serde_json::to_value(&r).ok();
                    }
                    Err(flown6_case::CaseError::Cancelled) => j.state = "cancelled",
                    Err(e) => {
                        j.state = "failed";
                        j.error = Some(e.to_string());
                    }
                }
                j.seconds = j.started.map_or(0.0, |s| s.elapsed().as_secs_f64());
                j.finished_ms = Some(crate::time::now_ms());
                j.step.clear();
            });
        });
    if let Err(e) = spawned {
        with_job(id, |j| {
            j.state = "failed";
            j.error = Some(format!("Background build could not be started: {e}"));
            j.finished_ms = Some(crate::time::now_ms());
        });
    }
    fall_job(id).unwrap_or(job)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn exhibit_name_from_the_case_folder() {
        assert_eq!(
            default_exhibit_name(Path::new("/x/Phone 1/case.db")),
            "Phone 1"
        );
        assert_eq!(default_exhibit_name(Path::new("/x/laptop.db")), "laptop");
        assert_eq!(default_exhibit_name(Path::new("case.db")), "case");
    }

    /// The error of an earlier content index pass is not shown once the index is switched off.
    #[test]
    fn stale_content_index_error_is_forgotten_when_off() {
        let tmp = tempfile::tempdir().unwrap();
        let mut f = Fall::create(&tmp.path().join("F"), "F", None).unwrap();
        set_build(
            &f.dir,
            Build {
                running: false,
                progress: String::new(),
                error: Some("disk full".into()),
            },
        );
        f.set_content_index(Some(true)).unwrap();
        let j = content_index_json(&f);
        assert_eq!(j["state"], "error", "{j}");
        assert_eq!(j["error"], "disk full");
        f.set_content_index(Some(false)).unwrap();
        let j = content_index_json(&f);
        assert_eq!(j["state"], "off", "{j}");
        assert!(j["error"].is_null(), "{j}");
        assert!(build_state(&f.dir).is_none(), "forgotten");
    }
}
