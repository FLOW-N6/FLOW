//! Running system (ADR 0063): acquire volatile data and memory as a background job,
//! like image creation. Thin layer over `flown6_acquire::volatile`, like `flowN6 live`.
//!
//! - `POST /api/launcher/live/volatile` `{outDir}` → `{id}`
//! - `POST /api/launcher/live/memory` `{target, format?}` → `{id}` (`format`: `lime`/`raw`)
//! - `GET /api/launcher/live` → `{rows}`: the jobs of this process, newest first (a reloaded page
//!   finds its running acquisition again)
//! - `GET /api/launcher/live/{id}?since=N` → state, phase, progress, log from line N, report
//! - `POST /api/launcher/live/{id}/cancel`

use crate::api::{ApiError, ApiResult};
use crate::launcher::{HubRef, internal, user_path};
use axum::extract::{Path, Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use flown6_acquire::Event;
use flown6_acquire::volatile::{MemFormat, acquire_memory, collect_volatile};
use serde::Deserialize;
use serde_json::{Value as J, json};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

const MAX_LOG_LINES: usize = 5_000;
/// At most this many finished jobs stay in the list of this process.
const MAX_FINISHED_JOBS: usize = 50;

#[derive(Default)]
struct Jobs {
    map: Mutex<BTreeMap<u64, Arc<Job>>>,
    last_id: AtomicU64,
}

/// Jobs of this process (own list, independent of the image jobs).
fn jobs() -> &'static Jobs {
    static JOBS: OnceLock<Jobs> = OnceLock::new();
    JOBS.get_or_init(Jobs::default)
}

struct Job {
    cancel: AtomicBool,
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    /// `volatile` or `memory`.
    kind: &'static str,
    status: &'static str,
    phase: String,
    label: String,
    progress: Option<J>,
    log: Vec<String>,
    dropped: usize,
    report: Option<J>,
    error: Option<String>,
    target: String,
    started_ms: i64,
    finished_ms: Option<i64>,
    run_id: Option<String>,
}

/// Is an acquisition running? (confirmation on close, [`crate::launcher::Hub::busy`])
pub(crate) fn any_running() -> bool {
    jobs()
        .map
        .lock()
        .is_ok_and(|m| m.values().any(|j| j.with(|i| i.status == "running")))
}

/// Running acquisitions with a status file: cancellation from the dashboard (ADR 0034).
#[cfg(feature = "flow")]
pub(crate) fn run_controls() -> Vec<J> {
    jobs()
        .map
        .lock()
        .map(|m| {
            m.iter()
                .filter_map(|(id, j)| {
                    j.with(|i| {
                        (i.status == "running" && i.run_id.is_some())
                            .then(|| json!({ "runId": i.run_id, "kind": "live", "id": id }))
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

impl Job {
    fn with<R>(&self, f: impl FnOnce(&mut Inner) -> R) -> R {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut g)
    }

    fn log(&self, line: String) {
        self.with(|i| {
            i.log.push(line);
            if i.log.len() > MAX_LOG_LINES {
                let n = i.log.len() - MAX_LOG_LINES;
                i.log.drain(..n);
                i.dropped += n;
            }
        });
    }

    fn event(&self, e: &Event, tracker: &crate::runs::Tracker) {
        match e {
            Event::Phase { phase, label } => {
                self.with(|i| {
                    i.phase = phase.clone();
                    i.label = label.clone();
                });
                tracker.phase(phase);
                self.log(format!("== {label}"));
            }
            Event::Log { message } => self.log(message.clone()),
            Event::Progress {
                phase, done, total, ..
            } => {
                let pct = (*total > 0).then(|| *done as f64 * 100.0 / *total as f64);
                tracker.progress(phase, pct, None);
                if let Ok(v) = serde_json::to_value(e) {
                    self.with(|i| i.progress = Some(v));
                }
            }
        }
    }
}

pub fn routes(r: Router<HubRef>) -> Router<HubRef> {
    r.route("/api/launcher/live", get(list))
        .route("/api/launcher/live/volatile", post(start_volatile))
        .route("/api/launcher/live/memory", post(start_memory))
        .route("/api/launcher/live/{id}", get(status))
        .route("/api/launcher/live/{id}/cancel", post(cancel))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VolatileRequest {
    out_dir: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MemoryRequest {
    target: String,
    #[serde(default)]
    format: Option<String>,
}

/// The actual work; returns the report as JSON.
type Work = Box<
    dyn FnOnce(
            &mut dyn FnMut(Event),
            &AtomicBool,
        ) -> Result<(J, &'static str, Option<String>), String>
        + Send,
>;

fn spawn(h: &HubRef, kind: &'static str, target: String, work: Work) -> ApiResult<Json<J>> {
    let mut map = jobs().map.lock().unwrap_or_else(|e| e.into_inner());
    // Only one running job per destination.
    if map
        .values()
        .any(|j| j.with(|i| i.status == "running" && i.target == target))
    {
        return Err(ApiError::bad(
            "An acquisition to this destination is already running.",
        ));
    }
    // Finished jobs with their logs do not pile up in a long-running process (node).
    let finished: Vec<u64> = map
        .iter()
        .filter(|(_, j)| j.with(|i| i.status != "running"))
        .map(|(id, _)| *id)
        .collect();
    if finished.len() >= MAX_FINISHED_JOBS {
        for id in &finished[..=finished.len() - MAX_FINISHED_JOBS] {
            map.remove(id);
        }
    }
    let id = jobs().last_id.fetch_add(1, Ordering::Relaxed) + 1;
    let job = Arc::new(Job {
        cancel: AtomicBool::new(false),
        inner: Mutex::new(Inner {
            kind,
            status: "running",
            phase: "start".into(),
            label: "Starting".into(),
            target: target.clone(),
            started_ms: crate::time::now_ms(),
            ..Inner::default()
        }),
    });
    map.insert(id, job.clone());
    drop(map);
    let tracker = crate::runs::Tracker::start(
        crate::launcher::config_dir(&h.base).as_deref(),
        if kind == "memory" {
            "live-memory"
        } else {
            "live-volatile"
        },
        "Running system",
        Some(&target),
    );
    job.with(|i| i.run_id = tracker.id());
    let started = job.clone();
    // Shared with the thread: if it cannot start, the run log entry is closed here as failed
    // with the reason.
    let tracker = Arc::new(tracker);
    let run = tracker.clone();
    let spawned = std::thread::Builder::new()
        .name(format!("flown6-live-{id}"))
        .spawn(move || {
            let tracker = run;
            let res = work(&mut |e| job.event(&e, &tracker), &job.cancel);
            match res {
                Ok((report, state, error)) => {
                    tracker.finish(
                        state,
                        None,
                        Some(if state == "done" { 0 } else { 1 }),
                        error.clone(),
                    );
                    if let Some(e) = &error {
                        job.log(format!("Error: {e}"));
                    }
                    job.with(|i| {
                        i.status = state;
                        i.error = error;
                        i.report = Some(report);
                        i.finished_ms = Some(crate::time::now_ms());
                    });
                }
                Err(e) => {
                    let cancelled = job.cancel.load(Ordering::Relaxed);
                    let state = if cancelled { "cancelled" } else { "failed" };
                    tracker.finish(state, None, Some(1), Some(e.clone()));
                    job.log(format!("Error: {e}"));
                    job.with(|i| {
                        i.status = state;
                        i.error = Some(e);
                        i.finished_ms = Some(crate::time::now_ms());
                    });
                }
            }
        });
    if let Err(e) = spawned {
        tracker.finish("failed", None, Some(1), Some(e.to_string()));
        // Otherwise the job would stay "running" and block its destination for good.
        started.with(|i| {
            i.status = "failed";
            i.error = Some(e.to_string());
            i.finished_ms = Some(crate::time::now_ms());
        });
        return Err(internal(e));
    }
    Ok(Json(json!({ "id": id })))
}

async fn start_volatile(
    State(h): State<HubRef>,
    Json(req): Json<VolatileRequest>,
) -> ApiResult<Json<J>> {
    let out = req.out_dir.trim().to_string();
    if out.is_empty() {
        return Err(ApiError::bad("Destination folder missing"));
    }
    let dir = user_path(&out);
    // Off the async runtime: the destination may be an unreachable network share.
    let exists = {
        let dir = dir.clone();
        crate::launcher::blocking(move || Ok(dir.exists())).await?
    };
    if exists {
        return Err(ApiError::bad(
            "The destination folder already exists; volatile data always goes into a new folder.",
        ));
    }
    spawn(
        &h,
        "volatile",
        out,
        Box::new(move |on, cancel| {
            let r = collect_volatile(&dir, on, cancel).map_err(|e| e.to_string())?;
            let state: &'static str = match r.state.as_str() {
                "done" => "done",
                "cancelled" => "cancelled",
                _ => "failed",
            };
            let error = r.error.clone();
            Ok((serde_json::to_value(&r).unwrap_or(J::Null), state, error))
        }),
    )
}

async fn start_memory(
    State(h): State<HubRef>,
    Json(req): Json<MemoryRequest>,
) -> ApiResult<Json<J>> {
    let target = req.target.trim().to_string();
    if target.is_empty() {
        return Err(ApiError::bad("Destination missing"));
    }
    let format = match req
        .format
        .as_deref()
        .map(str::trim)
        .filter(|f| !f.is_empty())
    {
        Some(f) => MemFormat::parse(f).ok_or_else(|| ApiError::bad("Format: lime or raw"))?,
        None => MemFormat::platform_default(),
    };
    let path = user_path(&target);
    spawn(
        &h,
        "memory",
        target,
        Box::new(move |on, cancel| {
            let r = acquire_memory(&path, format, on, cancel).map_err(|e| e.to_string())?;
            Ok((serde_json::to_value(&r).unwrap_or(J::Null), "done", None))
        }),
    )
}

#[derive(Deserialize)]
struct SinceQuery {
    #[serde(default)]
    since: usize,
}

fn find(id: u64) -> ApiResult<Arc<Job>> {
    jobs()
        .map
        .lock()
        .ok()
        .and_then(|m| m.get(&id).cloned())
        .ok_or_else(|| {
            ApiError(
                axum::http::StatusCode::NOT_FOUND,
                "Acquisition not found".into(),
            )
        })
}

async fn list() -> Json<J> {
    let map = jobs().map.lock().unwrap_or_else(|e| e.into_inner());
    let rows: Vec<J> = map
        .iter()
        .rev()
        .map(|(id, j)| {
            j.with(|i| {
                json!({
                    "id": id,
                    "kind": i.kind,
                    "status": i.status,
                    "target": i.target,
                    "startedMs": i.started_ms,
                    "finishedMs": i.finished_ms,
                    "runId": i.run_id,
                })
            })
        })
        .collect();
    Json(json!({ "rows": rows }))
}

async fn status(Path(id): Path<u64>, Query(q): Query<SinceQuery>) -> ApiResult<Json<J>> {
    let job = find(id)?;
    Ok(Json(job.with(|i| {
        let start = q.since.saturating_sub(i.dropped).min(i.log.len());
        json!({
            "id": id,
            "kind": i.kind,
            "status": i.status,
            "phase": i.phase,
            "label": i.label,
            "progress": i.progress,
            "log": i.log[start..],
            "next": i.dropped + i.log.len(),
            "report": i.report,
            "error": i.error,
            "target": i.target,
            "startedMs": i.started_ms,
            "finishedMs": i.finished_ms,
            "runId": i.run_id,
        })
    })))
}

async fn cancel(Path(id): Path<u64>) -> ApiResult<axum::http::StatusCode> {
    find(id)?.cancel.store(true, Ordering::Relaxed);
    Ok(axum::http::StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page that was reloaded finds the job again, and only running ones can be cancelled from
    /// the dashboard.
    #[tokio::test]
    async fn jobs_are_listed_and_running_ones_controllable() {
        let add = |id: u64, status: &'static str| {
            let job = Job {
                cancel: AtomicBool::new(false),
                inner: Mutex::new(Inner {
                    kind: "memory",
                    status,
                    run_id: Some(format!("run-{id}")),
                    ..Inner::default()
                }),
            };
            jobs().map.lock().expect("test").insert(id, Arc::new(job));
        };
        add(900_001, "done");
        add(900_002, "running");
        let v = list().await.0;
        let ids: Vec<u64> = v["rows"]
            .as_array()
            .expect("rows")
            .iter()
            .filter_map(|r| r["id"].as_u64())
            .collect();
        assert_eq!(ids, [900_002, 900_001]);
        assert_eq!(v["rows"][0]["kind"], "memory");
        #[cfg(feature = "flow")]
        assert_eq!(
            run_controls(),
            [json!({ "runId": "run-900002", "kind": "live", "id": 900_002 })]
        );
    }
}
