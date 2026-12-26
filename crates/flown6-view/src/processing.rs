//! Program "Processing": choose an image, run the catalog, copy media, then open the case in the
//! FLOW Explore (a program of its own, ADR 0009).
//!
//! Thin layer over the same library functions as the CLI (rule 6): a run calls
//! `flown6_engine::run` and `media_store::extract_media`, just like `flowN6 run` and
//! `flowN6 extract`. The image is never uploaded; the UI only sends a path.

use crate::api::{ApiError, ApiResult};
use crate::launcher::{HubRef, blocking, internal, platform_of};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use flown6_engine::systems::{KeyKind, detect_systems, key_file_candidates};
use serde::Deserialize;
use serde_json::{Value as J, json};
use std::collections::BTreeMap;
use std::path::{Path as FsPath, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Largest media file a run from the UI copies into the media store
/// (like the default of `flowN6 extract --max-size`).
const MAX_MEDIA_BYTES: u64 = 50 << 20;
/// At most this many log lines per run in memory; older ones are dropped.
const MAX_LOG_LINES: usize = 20_000;
/// At most this many finished runs stay in the list of this process.
const MAX_FINISHED_JOBS: usize = 200;

/// Priorities of the queue (ADR 0034), ascending.
pub const PRIORITIES: [&str; 4] = ["low", "normal", "high", "urgent"];
pub(crate) const NORMAL: u8 = 1;

fn priority_of(s: Option<&str>) -> Option<u8> {
    match s.map(str::trim).filter(|s| !s.is_empty()) {
        None => Some(NORMAL),
        Some(s) => PRIORITIES.iter().position(|p| *p == s).map(|p| p as u8),
    }
}

/// Runs of this process.
pub struct Jobs {
    map: Mutex<BTreeMap<u64, Arc<Job>>>,
    last_id: AtomicU64,
    /// Waiting Processing jobs (ADR 0034): runs beyond the limit of concurrent runs.
    waiting: Mutex<Vec<Waiting>>,
    /// At most this many Processing runs at the same time as a node in network mode
    /// (`processSlots` of `net.json`, ADR 0034); 0 = not a node, the local limit applies
    /// ([`effective_slots`]); [`NODE_AUTO`] = a node deciding by the machine.
    pub(crate) slots: AtomicU32,
    /// Local limit chosen in the settings (`processing.json`, otherwise `parallelRuns` of the
    /// defaults file): 0 = automatic ([`auto_parallel_runs`]); [`NOT_LOADED`] until first read.
    local: AtomicU32,
    /// Last automatic limit ([`auto_parallel_runs`]); 0 = not measured yet.
    auto: AtomicU32,
    /// Several exhibits into one case at once, by batch identifier.
    batches: Mutex<BTreeMap<String, Batch>>,
    /// `queue.json` was read back after the start ([`restore_queue`]). Until then nothing may
    /// write it: the first scheduling pass (applying the network mode) runs before the restore
    /// and would replace the waiting jobs of the last session with an empty list.
    #[cfg_attr(not(feature = "flow"), allow(dead_code))]
    restored: AtomicBool,
}

impl Default for Jobs {
    fn default() -> Self {
        Jobs {
            map: Default::default(),
            last_id: Default::default(),
            waiting: Default::default(),
            slots: AtomicU32::new(0),
            local: AtomicU32::new(NOT_LOADED),
            auto: AtomicU32::new(0),
            restored: AtomicBool::new(false),
            batches: Default::default(),
        }
    }
}

/// [`Jobs::local`] before the settings were read.
const NOT_LOADED: u32 = u32::MAX;

/// [`Jobs::slots`] of a node whose `processSlots` is automatic: the same limit as the automatic
/// local one ([`auto_parallel_runs`]), so a node uses a big machine the way FLOW on it would.
pub(crate) const NODE_AUTO: u32 = u32::MAX;

// ------------------------------------------------------------------ Concurrent runs
//
// Without a limit every submitted run used to start at once: a batch of 77 exhibits started 77
// runs, each with 90 % of the cores as workers and its own result buffer sized to half the free
// memory. The local limit now depends on the machine:
//
//   runs = min(cores / MIN_THREADS_PER_RUN, available memory × 90 % / PEAK_PER_RUN),
//          at least 1, at most MAX_AUTO_RUNS
//
// - Cores: a run's parallel phase (hashing, extraction, thumbnails) still profits from a few
//   workers each, while a large part of a run is single-threaded (indexes, full text, derived
//   structures: about two thirds of the time in docs/performance.md). Several runs side by side
//   therefore use the machine better than one run with all cores, down to about 4 workers each.
// - Memory: a run peaks at about 3.4 GB (docs/performance.md, schema 9, with the SQLite page cache
//   of up to 1 GiB and the parse cache); 4 GiB per run is the budget. The available memory is
//   measured while none of this process's runs is going: a run fills free memory with its result
//   buffer (`MemoryGauge`), so a measurement during runs would throttle the queue by itself.
// - At most 8 automatically: beyond that the runs mostly compete for the same drives.
//
// Threads: each run gets `default_threads() / runs active at its start` workers (at least
// MIN_THREADS_PER_RUN, never more than the storage of its image allows). A run that starts alone
// gets the whole machine; one that starts while others run gets its share, so a full queue does
// not oversubscribe the cores several times over. The case file does not depend on the thread
// count (byte-identical).

/// Fewest workers a run gets when several share the machine.
const MIN_THREADS_PER_RUN: usize = 4;
/// Memory budget of one run (measured peak about 3.4 GB, docs/performance.md).
const PEAK_PER_RUN: u64 = 4 << 30;
/// Upper bound of the automatic limit.
const MAX_AUTO_RUNS: usize = 8;
/// Upper bound of a limit set by hand.
pub(crate) const MAX_PARALLEL_RUNS: u32 = 64;

/// Automatic limit of concurrent runs for `cores` logical cores and `available` bytes of free
/// memory (unknown: decided by the cores alone, at most 2).
pub(crate) fn auto_parallel_runs(cores: usize, available: Option<u64>) -> usize {
    let by_cpu = cores / MIN_THREADS_PER_RUN;
    let by_mem = available.map_or(2, |a| (a / 10 * 9 / PEAK_PER_RUN) as usize);
    by_cpu.min(by_mem).clamp(1, MAX_AUTO_RUNS)
}

/// Workers of a run that starts while `active` runs (itself included) are going.
fn threads_per_run(all: usize, active: usize) -> usize {
    (all / active.max(1))
        .max(MIN_THREADS_PER_RUN.min(all))
        .max(1)
}

/// Value of `parallelRuns`: a number 1..=[`MAX_PARALLEL_RUNS`] or `"auto"` (= 0).
fn parse_parallel_runs(v: &J) -> Option<u32> {
    match v {
        J::String(s) if s.trim() == "auto" => Some(0),
        J::String(s) => s.trim().parse::<u32>().ok(),
        J::Number(n) => n.as_u64().and_then(|n| u32::try_from(n).ok()),
        _ => None,
    }
    .filter(|n| *n <= MAX_PARALLEL_RUNS)
}

fn processing_file(base: &crate::ViewOptions) -> Option<PathBuf> {
    crate::launcher::config_dir(base).map(|d| d.join("processing.json"))
}

fn parallel_runs_in(path: Option<PathBuf>) -> Option<u32> {
    let v: J = serde_json::from_slice(&std::fs::read(path?).ok()?).ok()?;
    parse_parallel_runs(&v["parallelRuns"])
}

/// `parallelRuns` chosen by the user (`processing.json` in the configuration folder).
pub(crate) fn user_parallel_runs(base: &crate::ViewOptions) -> Option<u32> {
    parallel_runs_in(processing_file(base))
}

/// `parallelRuns` of the organisation (`flown6-defaults.json`, ADR 0062).
fn default_parallel_runs(base: &crate::ViewOptions) -> Option<u32> {
    parallel_runs_in(crate::launcher::defaults_file(base))
}

/// The value as written to a settings file: a number, or `"auto"`.
pub(crate) fn parallel_runs_json(n: u32) -> J {
    if n == 0 { json!("auto") } else { json!(n) }
}

/// Reads the local limit from the settings again (after a change).
fn load_local_limit(h: &HubRef) -> u32 {
    let n = user_parallel_runs(&h.base)
        .or_else(|| default_parallel_runs(&h.base))
        .unwrap_or(0);
    h.jobs.local.store(n, Ordering::SeqCst);
    n
}

/// Limit of concurrent runs now; `running`: runs of the queue going at the moment.
fn effective_slots(h: &HubRef, running: usize) -> usize {
    let net = h.jobs.slots.load(Ordering::SeqCst);
    if net == NODE_AUTO {
        return auto_slots(h, running);
    }
    if net > 0 {
        return net as usize;
    }
    let mut local = h.jobs.local.load(Ordering::SeqCst);
    if local == NOT_LOADED {
        local = load_local_limit(h);
    }
    if local > 0 {
        return local as usize;
    }
    auto_slots(h, running)
}

/// Processing slots of this machine as a node, as they apply now (0 = not a node).
pub(crate) fn node_slots(h: &HubRef) -> u32 {
    match h.jobs.slots.load(Ordering::SeqCst) {
        NODE_AUTO => {
            let running = h.jobs.running_by_submitter().values().sum();
            auto_slots(h, running) as u32
        }
        n => n,
    }
}

/// [`auto_parallel_runs`] for this machine. Measured again only while none of the queue's runs
/// is going (see above: a run fills free memory by design).
fn auto_slots(h: &HubRef, running: usize) -> usize {
    let mut auto = h.jobs.auto.load(Ordering::SeqCst);
    if auto == 0 || running == 0 {
        let avail = flown6_engine::resources::memory().map(|(_, a)| a);
        auto = auto_parallel_runs(flown6_engine::resources::cores(), avail) as u32;
        h.jobs.auto.store(auto, Ordering::SeqCst);
    }
    auto as usize
}

/// A waiting job: job, start and the job without keys (for `queue.json`).
struct Waiting {
    job: Arc<Job>,
    start: Box<dyn FnOnce() + Send>,
    request: J,
    needs_keys: bool,
    /// Starts only when this job (the previous exhibit of a batch) is no longer waiting or running.
    after: Option<u64>,
}

impl Jobs {
    pub(crate) fn running(&self) -> Vec<u64> {
        self.map
            .lock()
            .map(|m| {
                m.values()
                    .filter(|j| j.status() == "running")
                    .map(|j| j.id)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Waiting and running Processing jobs of the queue, for dashboard and node status: at most
    /// `limit` waiting ones (in start order) and the last 50 started ones, plus the number of
    /// all waiting ones. Every dashboard polls every node every few seconds; a queue of thousands
    /// of jobs (each with its priority history) would otherwise travel in full each time.
    pub(crate) fn queue_json(&self, limit: usize) -> (Vec<J>, usize) {
        let waiting: Vec<Arc<Job>> = self
            .waiting
            .lock()
            .map(|w| w.iter().map(|x| x.job.clone()).collect())
            .unwrap_or_default();
        let total = waiting.len();
        let keys: Vec<QueueKey> = waiting.iter().map(|j| j.queue_key()).collect();
        let order = fair_order(&keys, &self.running_by_submitter());
        let mut out: Vec<J> = order
            .iter()
            .take(limit)
            .enumerate()
            .map(|(n, &i)| {
                let mut v = waiting[i].brief();
                v["position"] = json!(n + 1);
                v
            })
            .collect();
        if let Ok(m) = self.map.lock() {
            out.extend(
                m.values()
                    .filter(|j| j.queued && j.status() != "queued")
                    .rev()
                    .take(50)
                    .map(|j| j.brief()),
            );
        }
        (out, total)
    }

    /// Running jobs of the queue per submitter ([`submitter_key`]).
    fn running_by_submitter(&self) -> std::collections::HashMap<String, usize> {
        let mut out = std::collections::HashMap::new();
        if let Ok(m) = self.map.lock() {
            for j in m.values().filter(|j| j.queued) {
                let (running, who) =
                    j.with(|i| (i.status == "running", submitter_key(&i.submitted_by)));
                if running {
                    *out.entry(who).or_insert(0) += 1;
                }
            }
        }
        out
    }
}

/// What decides the place of a waiting job in the queue.
#[derive(Debug, Clone)]
struct QueueKey {
    priority: u8,
    queued_ms: i64,
    id: u64,
    /// [`submitter_key`].
    who: String,
}

/// Who a job belongs to, for the round robin: orchestrator and person (ADR 0034), locally the
/// person.
fn submitter_key(by: &Option<J>) -> String {
    by.as_ref().map(J::to_string).unwrap_or_default()
}

/// Start order of waiting jobs (indexes into `keys`): higher priority first; within a priority
/// the submitters take turns (round robin), so one person's batch of 77 exhibits does not block
/// everyone else at the same priority. Each submitter's own jobs keep their order (queued
/// earlier first, then submission order), so the exhibits of a batch stay in sequence. Jobs a
/// submitter already has running count as turns taken (`running`): someone with four runs going
/// waits behind someone with none. Among the same turn the job queued earlier goes first.
fn fair_order(keys: &[QueueKey], running: &std::collections::HashMap<String, usize>) -> Vec<usize> {
    let mut by_owner: Vec<usize> = (0..keys.len()).collect();
    by_owner.sort_by(|&a, &b| {
        let (x, y) = (&keys[a], &keys[b]);
        y.priority
            .cmp(&x.priority)
            .then_with(|| x.who.cmp(&y.who))
            .then(x.queued_ms.cmp(&y.queued_ms))
            .then(x.id.cmp(&y.id))
    });
    let mut turn = vec![0usize; keys.len()];
    let mut prev: Option<(u8, &str)> = None;
    let mut k = 0;
    for &i in &by_owner {
        let group = (keys[i].priority, keys[i].who.as_str());
        if prev != Some(group) {
            k = running.get(&keys[i].who).copied().unwrap_or(0);
            prev = Some(group);
        }
        turn[i] = k;
        k += 1;
    }
    let mut order: Vec<usize> = (0..keys.len()).collect();
    order.sort_by(|&a, &b| {
        let (x, y) = (&keys[a], &keys[b]);
        y.priority
            .cmp(&x.priority)
            .then(turn[a].cmp(&turn[b]))
            .then(x.queued_ms.cmp(&y.queued_ms))
            .then(x.id.cmp(&y.id))
    });
    order
}

/// Starts waiting jobs as long as slots are free ([`effective_slots`]), in [`fair_order`];
/// then writes `queue.json`.
pub(crate) fn schedule(h: &HubRef) {
    // Per job to start: its id, the run, the exhibit folder it reserved in a case (if any).
    type Start = (u64, Box<dyn FnOnce() + Send>, Option<PathBuf>);
    let mut start: Vec<Start> = vec![];
    {
        let mut w = h.jobs.waiting.lock().unwrap_or_else(|e| e.into_inner());
        let mut by_who = h.jobs.running_by_submitter();
        let mut running: usize = by_who.values().sum();
        let slots = effective_slots(h, running);
        let all_threads = flown6_engine::resources::default_threads();
        let pending = |id: u64| {
            h.jobs.map.lock().ok().and_then(|m| {
                m.get(&id)
                    .map(|j| matches!(j.status(), "running" | "queued"))
            }) == Some(true)
        };
        while !w.is_empty() && running < slots {
            let keys: Vec<QueueKey> = w.iter().map(|x| x.job.queue_key()).collect();
            let Some(best) = fair_order(&keys, &by_who)
                .into_iter()
                .find(|&i| !w[i].after.is_some_and(pending))
            else {
                break;
            };
            let x = w.remove(best);
            running += 1;
            *by_who.entry(keys[best].who.clone()).or_insert(0) += 1;
            let threads = threads_per_run(all_threads, running);
            x.job.with(|i| i.threads = threads);
            x.job.mark_started();
            let reserved = x
                .request
                .get("fall")
                .is_some_and(|f| !f.is_null())
                .then(|| x.job.with(|i| i.case.clone()));
            start.push((x.job.id, x.start, reserved));
        }
    }
    save_queue(h);
    for (id, f, reserved) in start {
        if let Err(e) = std::thread::Builder::new()
            .name(format!("flown6-run-{id}"))
            .spawn(f)
        {
            // The run never started: its reserved (still empty) exhibit folder is released,
            // as after a failed run.
            if let Some(d) = reserved.as_deref().and_then(FsPath::parent) {
                let _ = std::fs::remove_dir(d);
            }
            if let Ok(j) = job_of(h, id) {
                j.finish("failed", None, Some(e.to_string()));
            }
        }
    }
}

fn queue_file(h: &HubRef) -> Option<PathBuf> {
    // Only the program FLOW (and a node) keeps a queue across restarts.
    (h.base.app == crate::App::Flow)
        .then(|| crate::launcher::config_dir(&h.base))
        .flatten()
        .map(|d| d.join("queue.json"))
}

/// Writes the waiting jobs (without keys) to `queue.json`.
fn save_queue(h: &HubRef) {
    let Some(path) = queue_file(h) else { return };
    // Not before the jobs of the last session are back in the queue (see `Jobs::restored`).
    #[cfg(feature = "flow")]
    if !h.jobs.restored.load(Ordering::Acquire) {
        return;
    }
    let list: Vec<J> = h
        .jobs
        .waiting
        .lock()
        .map(|w| {
            w.iter()
                .map(|x| {
                    let i = x.job.inner.lock().unwrap_or_else(|e| e.into_inner());
                    json!({
                        "request": x.request,
                        "priority": PRIORITIES[i.priority as usize],
                        "submittedBy": i.submitted_by,
                        "queuedMs": i.queued_ms,
                        "needsKeys": x.needs_keys,
                        "afterPrevious": x.after.is_some(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    if list.is_empty() && !path.exists() {
        return;
    }
    let Ok(b) = serde_json::to_vec_pretty(&json!({ "format": "flown6-queue/1", "jobs": list }))
    else {
        return;
    };
    // Every scheduling pass (each finished run, each submission) ends here; with a long queue
    // on a share, rewriting an unchanged file each time is pure I/O. Skip it when the content
    // is what this process last wrote to that path.
    static LAST: std::sync::Mutex<Option<(PathBuf, Vec<u8>)>> = std::sync::Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last
        .as_ref()
        .is_some_and(|(p, prev)| *p == path && *prev == b)
        && path.exists()
    {
        return;
    }
    if crate::launcher::write_atomic(&path, &b).is_ok() {
        *last = Some((path, b));
    }
}

/// After a restart: queue the waiting jobs from `queue.json` again. Jobs that
/// needed keys remain as `interrupted` (keys are never stored).
#[cfg(feature = "flow")]
pub(crate) fn restore_queue(h: &HubRef) {
    if let Some(path) = queue_file(h) {
        requeue_from(h, &path);
    }
    // From now on every scheduling pass writes the queue again; this one writes the restored
    // jobs (and an empty list once they all started or were marked interrupted).
    h.jobs.restored.store(true, Ordering::Release);
    save_queue(h);
}

/// [`restore_queue`]: the jobs of one `queue.json`. Saving is still off meanwhile, so a crash
/// half-way does not leave a file with only the first jobs.
#[cfg(feature = "flow")]
fn requeue_from(h: &HubRef, path: &FsPath) {
    let Ok(b) = std::fs::read(path) else { return };
    let Ok(v) = serde_json::from_slice::<J>(&b) else {
        // Not readable: keep it for a look instead of overwriting it with the new queue.
        let _ = std::fs::rename(path, path.with_extension("json.unreadable"));
        return;
    };
    // Members of a batch that ran one after another: again after the previous one (same batch).
    let mut last_of_batch: BTreeMap<String, u64> = BTreeMap::new();
    for x in v["jobs"].as_array().cloned().unwrap_or_default() {
        let batch = x["request"]["fall"]["batch"].as_str().map(str::to_string);
        let prio = priority_of(x["priority"].as_str()).unwrap_or(NORMAL);
        let by = x["submittedBy"].clone();
        let queued = x["queuedMs"].as_i64();
        let image = x["request"]["image"].as_str().unwrap_or("").to_string();
        if x["needsKeys"].as_bool() == Some(true) {
            let job = h
                .jobs
                .insert(PathBuf::new(), PathBuf::from(&image), "interrupted", true);
            job.with(|i| {
                i.priority = prio;
                i.submitted_by = (!by.is_null()).then_some(by.clone());
                i.queued_ms = queued.unwrap_or(i.queued_ms);
                i.error = Some("After a restart: the job needed keys, which are not stored. Please submit it again.".into());
                i.finished_ms = Some(crate::time::now_ms());
            });
            continue;
        }
        let after = batch
            .as_ref()
            .filter(|_| x["afterPrevious"].as_bool() == Some(true))
            .and_then(|b| last_of_batch.get(b).copied());
        let submitted = submit_with(
            h,
            x["request"].clone(),
            prio,
            (!by.is_null()).then_some(by),
            queued,
            after,
        );
        if let (Ok(v), Some(b)) = (&submitted, &batch)
            && let Some(id) = v["id"].as_u64()
        {
            last_of_batch.insert(b.clone(), id);
        }
        if let Err((_, e)) = submitted {
            let job = h
                .jobs
                .insert(PathBuf::new(), PathBuf::from(&image), "interrupted", true);
            job.with(|i| {
                i.error = Some(format!(
                    "Not queued again after a restart: {}",
                    e["error"].as_str().unwrap_or("?")
                ));
                i.finished_ms = Some(crate::time::now_ms());
            });
        }
    }
}

pub fn routes(r: Router<HubRef>) -> Router<HubRef> {
    // POST only: detection opens the whole image, which must not happen on a GET (a link or an
    // `<img>` of a foreign page, prefetching).
    r.route("/api/launcher/detect", post(detect))
        .route("/api/launcher/run", post(start_run))
        .route("/api/launcher/run-batch", post(start_batch))
        .route("/api/launcher/batch/{id}", get(batch_status))
        .route("/api/launcher/batch/{id}/cancel", post(cancel_batch))
        .route("/api/launcher/queue", get(queue_list))
        .route("/api/launcher/jobs/{id}", get(job_status))
        .route("/api/launcher/jobs/{id}/cancel", post(cancel_job))
        .route("/api/launcher/jobs/{id}/priority", post(set_priority))
        .route(
            "/api/launcher/processing-settings",
            get(processing_settings).post(save_processing_settings),
        )
}

/// Limit of concurrent runs: what is set and what applies.
fn processing_settings_json(h: &HubRef) -> J {
    let avail = flown6_engine::resources::memory().map(|(_, a)| a);
    let cores = flown6_engine::resources::cores();
    let running = h.jobs.running_by_submitter().values().sum();
    json!({
        // Chosen by the user; `null`: not set (the organisation's default or automatic applies).
        "parallelRuns": user_parallel_runs(&h.base).map(parallel_runs_json),
        "default": default_parallel_runs(&h.base).map(parallel_runs_json),
        "auto": auto_parallel_runs(cores, avail),
        "effective": effective_slots(h, running),
        // Node in network mode: its `processSlots` apply instead (set under network mode).
        "network": node_slots(h),
        "max": MAX_PARALLEL_RUNS,
        "cores": cores,
        "threads": flown6_engine::resources::default_threads(),
        "memAvailable": avail,
    })
}

async fn processing_settings(State(h): State<HubRef>) -> ApiResult<Json<J>> {
    blocking(move || Ok(Json(processing_settings_json(&h)))).await
}

/// Sets the local limit of concurrent runs (`"auto"`, a number, or `null` for the default of the
/// organisation); waiting jobs start at once if the limit grew.
async fn save_processing_settings(
    State(h): State<HubRef>,
    remote: Option<axum::Extension<crate::launcher::RemoteUser>>,
    Json(v): Json<J>,
) -> ApiResult<Json<J>> {
    // A setting of this machine: not for paired orchestrators (they set nothing here).
    if remote.is_some() {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            crate::net::only_at_the_node(&h),
        ));
    }
    let value = &v["parallelRuns"];
    let n = if value.is_null() {
        None
    } else {
        Some(parse_parallel_runs(value).ok_or_else(|| {
            ApiError::bad(&format!(
                "Concurrent runs: \"auto\" or a number from 1 to {MAX_PARALLEL_RUNS}"
            ))
        })?)
    };
    blocking(move || {
        let Some(path) = processing_file(&h.base) else {
            return Err(ApiError::bad("No configuration folder"));
        };
        let mut cur: J = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .filter(J::is_object)
            .unwrap_or_else(|| json!({}));
        match n {
            Some(n) => cur["parallelRuns"] = parallel_runs_json(n),
            None => {
                if let Some(o) = cur.as_object_mut() {
                    o.remove("parallelRuns");
                }
            }
        }
        let b = serde_json::to_vec_pretty(&cur).map_err(internal)?;
        crate::launcher::write_atomic(&path, &b).map_err(internal)?;
        load_local_limit(&h);
        schedule(&h);
        Ok(Json(processing_settings_json(&h)))
    })
    .await
}

/// Waiting jobs shown in queue and node status at most ([`Jobs::queue_json`]).
pub(crate) const QUEUE_SHOWN: usize = 200;

async fn queue_list(State(h): State<HubRef>) -> ApiResult<Json<J>> {
    let (rows, waiting) = h.jobs.queue_json(QUEUE_SHOWN);
    Ok(Json(json!({
        "rows": rows,
        "waiting": waiting,
        "slots": node_slots(&h),
        "parallelRuns": effective_slots(&h, 1),
        "priorities": PRIORITIES,
    })))
}

// ------------------------------------------------------------------ Detection

#[derive(Deserialize)]
struct DetectQuery {
    image: String,
    /// Keys for encrypted volumes (they are not stored).
    #[serde(default)]
    unlock: Vec<String>,
}

pub(crate) fn parse_keys(unlock: &[String]) -> ApiResult<flown6_image::crypt::Keys> {
    let specs: Vec<&String> = unlock.iter().filter(|s| !s.trim().is_empty()).collect();
    flown6_image::crypt::Keys::parse_all(&specs).map_err(|e| ApiError::bad(&e))
}

/// Operating systems in the chosen image and keystore/keychain files next to it (like
/// `flowN6 detect`). Opens the whole image once; with large images this takes a while.
/// Encrypted volumes (ADR 0023) are listed in `encrypted`; if nothing at all is readable without
/// keys, `locked: true` comes back instead of an error, so the UI can ask for them.
async fn detect(Json(q): Json<DetectQuery>) -> ApiResult<Json<J>> {
    // The browser drops the request when the user chooses another image: this future is dropped
    // then, and the guard abandons the opening (every further read of the image fails), instead of
    // enumerating a large image nobody waits for any more.
    struct AbortOnDrop(Arc<AtomicBool>);
    impl Drop for AbortOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    let abort = Arc::new(AtomicBool::new(false));
    let _guard = AbortOnDrop(abort.clone());
    blocking(move || {
        let keys = parse_keys(&q.unlock)?;
        let path = crate::launcher::user_path(&q.image);
        if q.image.trim().is_empty() || !path.exists() {
            // `not_found`: the UI never starts a run on it (other detection errors it may).
            return Err(ApiError(
                StatusCode::NOT_FOUND,
                format!("Image not found: {}", path.display()),
            ));
        }
        let opts = flown6_image::OpenOptions {
            keys: keys.clone(),
            abort: Some(abort.clone()),
            ..Default::default()
        };
        let image = match flown6_image::open_image_opts(&path, &opts, &mut |_| {}) {
            Ok(i) => i,
            Err(
                e @ (flown6_image::ImageError::Encrypted(_)
                | flown6_image::ImageError::KeyRejected(_)),
            ) => {
                let enc = flown6_image::crypt::scan_image(&path, &keys).unwrap_or_default();
                // Without an unlockable volume (e.g. encrypted iTunes backup) no key helps:
                // continue with a note like the run (ADR 0065) instead of "locked".
                let lenient = flown6_image::OpenOptions {
                    allow_empty: true,
                    ..opts.clone()
                };
                if enc.is_empty()
                    && let Ok(i) = flown6_image::open_image_opts(&path, &lenient, &mut |_| {})
                {
                    return Ok(Json(detect_result(&path, i.as_ref())));
                }
                return Ok(Json(json!({
                    "image": path.display().to_string(),
                    "locked": true,
                    "carvable": true,
                    "message": e.to_string(),
                    "encrypted": enc,
                    "systems": [],
                    "keyFiles": [],
                    "warnings": [],
                })));
            }
            Err(e) => return Err(ApiError::bad(&format!("Image not readable: {e}"))),
        };
        Ok(Json(detect_result(&path, image.as_ref())))
    })
    .await
}

/// Response of [`detect`] for a readable image.
fn detect_result(path: &std::path::Path, image: &dyn flown6_image::ImageSource) -> J {
    let systems = detect_systems(image);
    let key_files: Vec<J> = key_file_candidates(path)
        .into_iter()
        .filter(|k| systems.iter().any(|s| s.platform == k.kind.platform()))
        .map(|k| json!({ "kind": k.kind, "path": k.path.display().to_string(), "size": k.size }))
        .collect();
    json!({
        "image": path.display().to_string(),
        "kind": image.kind(),
        "files": image.entries().len(),
        "systems": systems,
        "keyFiles": key_files,
        "warnings": image.warnings(),
        "encrypted": image.encrypted(),
        "locked": false,
        "carvable": carvable(image),
    })
}

/// Can carving find anything? Only in disk images: it searches the unallocated space of their
/// file systems. Logical extractions (file system archives such as FFS zips, folders,
/// backups, logical images) have none; disk images inside them (`a/b/x.img`) do not make the
/// extraction itself a disk image.
fn carvable(image: &dyn flown6_image::ImageSource) -> bool {
    image.volumes().iter().any(|v| !v.location.contains('/'))
}

// ------------------------------------------------------------------ Runs

pub struct Job {
    id: u64,
    pub(crate) cancel: Arc<AtomicBool>,
    /// Processing job of the queue (not: "Create portable case").
    queued: bool,
    inner: Mutex<JobInner>,
}

impl Jobs {
    #[cfg_attr(not(any(feature = "flow", test)), allow(dead_code))]
    fn insert(
        &self,
        case: PathBuf,
        image: PathBuf,
        status: &'static str,
        queued: bool,
    ) -> Arc<Job> {
        let mut map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        self.insert_locked(&mut map, case, image, status, queued)
    }

    /// Like [`Jobs::insert`], under an already held lock of the list: checking ("is something already
    /// running into this destination?") and inserting thus stay one step.
    fn insert_locked(
        &self,
        map: &mut BTreeMap<u64, Arc<Job>>,
        case: PathBuf,
        image: PathBuf,
        status: &'static str,
        queued: bool,
    ) -> Arc<Job> {
        // Otherwise a long-running node collects every run including its log forever: the oldest
        // finished ones are dropped (their status files remain, ADR 0014).
        let finished: Vec<u64> = map
            .values()
            .filter(|j| !matches!(j.status(), "running" | "queued"))
            .map(|j| j.id)
            .collect();
        if finished.len() >= MAX_FINISHED_JOBS {
            for id in &finished[..=finished.len() - MAX_FINISHED_JOBS] {
                map.remove(id);
            }
        }
        let id = self.last_id.fetch_add(1, Ordering::Relaxed) + 1;
        let now = crate::time::now_ms();
        let case_key = case_key(&case);
        let job = Arc::new(Job {
            id,
            cancel: Arc::new(AtomicBool::new(false)),
            queued,
            inner: Mutex::new(JobInner {
                case_key,
                ..JobInner::new(status, case, image, now)
            }),
        });
        map.insert(id, job.clone());
        job
    }
}

/// New job in the list of this process (also for "Create portable case", ADR 0032):
/// status and cancel go via `/api/launcher/jobs/{id}`.
#[cfg(feature = "flow")]
pub(crate) fn new_job(h: &HubRef, case: PathBuf, image: PathBuf) -> Arc<Job> {
    h.jobs.insert(case, image, "running", false)
}

struct JobInner {
    status: &'static str,
    /// Log lines; `dropped` older ones have already been discarded.
    log: Vec<String>,
    dropped: usize,
    case: PathBuf,
    /// [`case_key`] of `case`, computed once: the check "is something already running into this
    /// destination?" runs under the lock of the job list for every submission.
    case_key: PathBuf,
    image: PathBuf,
    started_ms: i64,
    finished_ms: Option<i64>,
    summary: Option<J>,
    error: Option<String>,
    /// Phase, step and progress (the same evaluation as the status file, ADR 0014).
    live: crate::runs::Live,
    /// Index into [`PRIORITIES`].
    priority: u8,
    queued_ms: i64,
    /// Who submitted the job (`orchestrator`, `user`); locally: only `user`.
    submitted_by: Option<J>,
    /// Identifier of the status file (ADR 0014), once the run has started.
    run_id: Option<String>,
    /// Changes of the priority (who, when, from, to) and the cancellation (who, when,
    /// `action: "cancel"`).
    history: Vec<J>,
    /// Who asked for the cancellation ([`submitter`]); `None`: not cancelled, or by the program.
    cancelled_by: Option<J>,
    /// Batch the job belongs to (several exhibits into one case at once).
    batch: Option<String>,
    /// Workers given to the run when it started ([`threads_per_run`]); 0 = automatic.
    threads: usize,
}

impl JobInner {
    /// A fresh job: started and queued at `now`, normal priority, empty log; no [`case_key`]
    /// (set by the job list, which checks destinations).
    fn new(status: &'static str, case: PathBuf, image: PathBuf, now: i64) -> JobInner {
        JobInner {
            status,
            log: Vec::new(),
            dropped: 0,
            case,
            case_key: PathBuf::new(),
            image,
            started_ms: now,
            finished_ms: None,
            summary: None,
            error: None,
            live: crate::runs::Live::default(),
            priority: NORMAL,
            queued_ms: now,
            submitted_by: None,
            run_id: None,
            history: vec![],
            cancelled_by: None,
            batch: None,
            threads: 0,
        }
    }
}

impl Job {
    fn status(&self) -> &'static str {
        self.inner.lock().map(|i| i.status).unwrap_or("failed")
    }

    fn with<R>(&self, f: impl FnOnce(&mut JobInner) -> R) -> R {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut g)
    }

    fn queue_key(&self) -> QueueKey {
        self.with(|i| QueueKey {
            priority: i.priority,
            queued_ms: i.queued_ms,
            id: self.id,
            who: submitter_key(&i.submitted_by),
        })
    }

    fn mark_started(&self) {
        self.with(|i| {
            if i.status == "queued" {
                i.status = "running";
                i.started_ms = crate::time::now_ms();
            }
        });
    }

    /// Short form for queue, dashboard and node status.
    fn brief(&self) -> J {
        self.with(|i| {
            json!({
                "id": self.id,
                "status": i.status,
                "image": i.image.display().to_string(),
                "case": i.case.display().to_string(),
                "priority": PRIORITIES[i.priority as usize],
                "queuedMs": i.queued_ms,
                "startedMs": (i.status != "queued").then_some(i.started_ms),
                "finishedMs": i.finished_ms,
                "submittedBy": i.submitted_by,
                "runId": i.run_id,
                "phase": i.live.phase,
                "percent": i.live.progress.percent,
                "error": i.error,
                // The latest changes only: the status of every node carries this per job.
                "history": &i.history[i.history.len().saturating_sub(20)..],
                "batch": i.batch,
            })
        })
    }

    #[cfg(feature = "flow")]
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn log(&self, line: &str) {
        if crate::isolate::relaying() {
            crate::isolate::emit(json!({"t": "log", "m": line}));
        }
        if let Ok(mut i) = self.inner.lock() {
            i.log.push(line.to_string());
            if i.log.len() > MAX_LOG_LINES {
                let n = i.log.len() - MAX_LOG_LINES;
                i.log.drain(..n);
                i.dropped += n;
            }
        }
    }

    pub(crate) fn phase(&self, phase: &str) {
        if crate::isolate::relaying() {
            crate::isolate::emit(json!({"t": "phase", "m": phase}));
        }
        if let Ok(mut i) = self.inner.lock() {
            i.live.phase(phase);
        }
    }

    /// A message of the run: into the log and into the progress.
    pub(crate) fn progress(&self, msg: &str) {
        if crate::isolate::relaying() {
            crate::isolate::emit(json!({"t": "progress", "m": msg}));
            if let Ok(mut i) = self.inner.lock() {
                i.live.observe(msg);
            }
            return;
        }
        if let Ok(mut i) = self.inner.lock() {
            i.live.observe(msg);
        }
        self.log(msg);
    }

    pub(crate) fn set_descriptions<'a>(&self, ids: impl Iterator<Item = &'a str> + Clone) {
        if crate::isolate::relaying() {
            crate::isolate::emit(
                json!({"t": "descriptions", "ids": ids.clone().collect::<Vec<_>>()}),
            );
        }
        if let Ok(mut i) = self.inner.lock() {
            i.live.set_descriptions(ids);
        }
    }

    /// What a run in the child process needs to know about the job ([`crate::isolate`]).
    pub(crate) fn worker_info(&self) -> J {
        self.with(|i| {
            json!({
                "priority": i.priority,
                "submittedBy": i.submitted_by,
                "queuedMs": i.queued_ms,
                "startedMs": i.started_ms,
            })
        })
    }

    pub(crate) fn finish(&self, status: &'static str, summary: Option<J>, error: Option<String>) {
        if crate::isolate::relaying() {
            crate::isolate::emit(
                json!({"t": "finish", "status": status, "summary": summary, "error": error}),
            );
        }
        if let Ok(mut i) = self.inner.lock() {
            i.live.phase("end");
            i.status = status;
            i.summary = summary;
            i.error = error;
            i.finished_ms = Some(crate::time::now_ms());
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RunRequest {
    image: String,
    /// Folder of the case; the case file in it is called `case.db`.
    out_dir: String,
    #[serde(default)]
    catalog: Option<String>,
    /// Platforms (`android`, `ios`, `desktop` …); empty = all.
    #[serde(default)]
    platforms: Vec<String>,
    /// Hash algorithms per file (`sha256`, `md5`, `sha1`); SHA-256 is always included.
    /// If missing, sha256 + md5 apply.
    #[serde(default)]
    hashes: Option<Vec<String>>,
    #[serde(default = "yes")]
    extract_media: bool,
    /// Largest media file for the media store in MB; if missing, 50 MB applies, `0` means
    /// no limit.
    #[serde(default)]
    max_media_mb: Option<u64>,
    /// Replace an existing case file (the sidecar with notes stays).
    #[serde(default)]
    overwrite: bool,
    /// With `overwrite`: replace it even though its run report names a different image (asked
    /// after the `different_image` answer; tags and comments are kept).
    #[serde(default)]
    replace_different_image: bool,
    /// Also hash the whole image and compare with the hashes an E01/AFF4 container stores
    /// (`flowN6 run --verify-stored-hashes`); default off.
    #[serde(default)]
    verify_stored_hashes: bool,
    /// Keystore (Android) or keychain (iOS) for extraction; ends up with SHA-256 in `run.json`.
    #[serde(default)]
    key_files: Vec<KeyFileRequest>,
    /// Keys for encrypted volumes (`password:…`, `recovery:…`, …); used only for
    /// opening and never stored or logged.
    #[serde(default)]
    pub(crate) unlock: Vec<String>,
    /// Search unallocated space for files (carving, ADR 0028); disk images only.
    #[serde(default)]
    carve: bool,
    /// During carving also deliver incomplete files (no effect without `carve`).
    #[serde(default)]
    carve_fragments: bool,
    /// Create thumbnails for documents (first page, ADR 0029); default: on.
    #[serde(default = "yes")]
    doc_previews: bool,
    /// Also load local descriptions of FLOW Identify that are still `pending` (ADR 0060);
    /// default: only `verified` and `shared` ones.
    #[serde(default)]
    local_pending: bool,
    /// Content index for the content filter (ADR 0067): `true`/`false` explicitly; missing or
    /// `null` = on from 1,000,000 records.
    #[serde(default)]
    content_index: Option<bool>,
    /// Full-text search finds German spelling variants of each other (ß/ss, ä/ae, ö/oe, ü/ue;
    /// tokenizer `flown6_fold`); default off. Into a case with several exhibits it also
    /// switches the case's setting on (its index then folds too).
    #[serde(default)]
    fts_fold: bool,
    /// As an exhibit into a case (ADR 0033); then `out_dir` does not apply, the case file ends up in
    /// `<fall>/asservate/<id>/case.db`.
    #[serde(default)]
    pub(crate) fall: Option<FallTarget>,
    /// Portable case (ADR 0032) directly from Processing: additionally or exclusively.
    #[serde(default)]
    pub(crate) portable: Option<PortableTarget>,
    /// Priority in the queue (ADR 0034): low, normal, high, urgent.
    #[serde(default)]
    #[allow(dead_code)]
    priority: Option<String>,
    /// Quick preview (ADR 0061): process these volumes or selections directly, without
    /// acquisition; `image` is then only the label.
    #[serde(default)]
    pub(crate) preview: Vec<PreviewPart>,
    /// AI enrichment after the run (ADR 0071): `true`/`false`; missing = setting "after
    /// Processing" of the AI services.
    #[serde(default)]
    #[cfg_attr(not(feature = "ai"), allow(dead_code))]
    enrich: Option<bool>,
    /// Cloud services of the enrichment (hosts) the person starting the run was shown and
    /// approved for this case (ADR 0071 addendum 2026-11-26). The computer that runs the job
    /// grants the consent only if its own services are among them: a node may be set up with
    /// another one. Without it, enrichment with a cloud service is refused for the new case.
    #[serde(default)]
    #[cfg_attr(not(feature = "ai"), allow(dead_code))]
    enrich_cloud_hosts: Vec<String>,
    /// Embeddings for search by meaning after the run (ADR 0080): `true`/`false`; missing =
    /// setting "after Processing" of the embeddings.
    #[serde(default)]
    #[cfg_attr(not(feature = "ai"), allow(dead_code))]
    embed: Option<bool>,
    /// Like `enrichCloudHosts` for the embedding service (ADR 0080 addendum 2026-12-26).
    #[serde(default)]
    #[cfg_attr(not(feature = "ai"), allow(dead_code))]
    embed_cloud_hosts: Vec<String>,
    /// Set by the node, whatever the client sent: a paired orchestrator submitted the run. It cannot
    /// give consent to a cloud service here ([`from_orchestrator`]).
    #[serde(default)]
    #[cfg_attr(not(feature = "ai"), allow(dead_code))]
    by_orchestrator: bool,
    /// Workers of the run; set by the queue when the run starts ([`threads_per_run`]), whatever
    /// the client sent. 0 = automatic (the whole machine).
    #[serde(default)]
    threads: usize,
}

/// A source of the quick preview (like a selection of the logical acquisition).
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(not(feature = "imager"), allow(dead_code))]
pub(crate) struct PreviewPart {
    pub(crate) source: String,
    #[serde(default)]
    pub(crate) mount: Option<String>,
    #[serde(default)]
    pub(crate) mode: Option<String>,
    pub(crate) paths: Vec<String>,
}

/// Portable case from Processing (ADR 0032).
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PortableTarget {
    /// `also`: after the run additionally a package in `dir`; `only`: the run writes directly into the
    /// package folder `dir` (the destination folder or case folder is inside it), then the viewer and
    /// checksums are added.
    pub(crate) mode: PortableMode,
    pub(crate) dir: String,
    /// Largest media file in the package in MB (`also`); if missing or `0`, all media.
    /// With `only` the limit of the media store applies.
    #[serde(default)]
    pub(crate) max_media_mb: Option<u64>,
    #[serde(default = "yes")]
    pub(crate) notes: bool,
    #[serde(default = "yes")]
    pub(crate) list_entries: bool,
    #[serde(default = "yes")]
    pub(crate) viewer: bool,
    #[serde(default)]
    pub(crate) webview2: bool,
    /// Media as uncompressed `case.media.zip` (ADR 0036); `false` = folder `case.media/`.
    #[serde(default = "yes")]
    pub(crate) media_zip: bool,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PortableMode {
    Also,
    Only,
}

impl PortableTarget {
    fn options(&self, catalog_root: &FsPath) -> crate::portable::PortableOptions {
        crate::portable::PortableOptions {
            max_media_bytes: self
                .max_media_mb
                .filter(|mb| *mb > 0)
                .map(|mb| mb.saturating_mul(1 << 20)),
            include_notes: self.notes,
            include_list_entries: self.list_entries,
            media_zip: self.media_zip,
            viewer: if self.viewer {
                crate::portable::ViewerSource::Auto
            } else {
                crate::portable::ViewerSource::None
            },
            webview2: self.webview2,
            catalog_root: Some(catalog_root.to_path_buf()),
            ..Default::default()
        }
    }
}

/// Checks the destination of the portable case before the run. `result` is the result of the run:
/// folder of the case file or case folder.
fn check_portable(req: &RunRequest, p: &PortableTarget, result: &FsPath) -> Result<(), String> {
    if p.dir.trim().is_empty() {
        return Err("The folder for the portable case is missing".into());
    }
    let dir = crate::launcher::user_path(&p.dir);
    let abs = |x: &FsPath| std::path::absolute(x).unwrap_or_else(|_| x.to_path_buf());
    match p.mode {
        PortableMode::Also => {
            if dir.exists()
                && (!dir.is_dir()
                    || std::fs::read_dir(&dir)
                        .map_err(|e| e.to_string())?
                        .next()
                        .is_some())
            {
                return Err(format!(
                    "The folder for the portable case is not empty: {} – please choose a new or empty folder.",
                    dir.display()
                ));
            }
            if abs(&dir).starts_with(abs(result)) || abs(result).starts_with(abs(&dir)) {
                return Err("The portable case needs a folder of its own next to the case.".into());
            }
        }
        PortableMode::Only => {
            if req.fall.as_ref().is_some_and(|t| !t.create) {
                return Err("“Portable case only” works with a new case or a single case file, not when adding to an existing case.".into());
            }
            if req.overwrite {
                return Err("“Portable case only” does not replace an existing case.".into());
            }
            if abs(result).parent() != Some(abs(&dir).as_path()) {
                return Err(format!(
                    "The case must be located directly in the package folder {}.",
                    dir.display()
                ));
            }
            if dir.is_dir() {
                let others = std::fs::read_dir(&dir)
                    .map_err(|e| e.to_string())?
                    .filter_map(Result::ok)
                    .any(|e| abs(&e.path()) != abs(result));
                if others {
                    return Err(format!(
                        "The package folder is not empty: {} – please choose a new or empty folder.",
                        dir.display()
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Case node of a new case (ADR 0034).
#[derive(Deserialize, Clone)]
pub(crate) struct CaseNodeRef {
    pub(crate) id: String,
    #[serde(default)]
    pub(crate) name: String,
}

/// What a run needs to know about the executing computer (ADR 0034); empty without network mode.
#[derive(Default, Clone, serde::Serialize, Deserialize)]
pub(crate) struct RunContext {
    /// Section `execution` for `run.json`; only in network mode.
    pub(crate) execution: Option<J>,
    /// Identifier and name of this computer as a node.
    pub(crate) self_node: Option<(String, String)>,
    /// Image as a `share:` path if it is on a share (for the case node).
    pub(crate) image_ref: Option<String>,
    /// Configuration folder (local catalog of FLOW Identify, ADR 0060).
    pub(crate) config_dir: Option<std::path::PathBuf>,
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FallTarget {
    /// Case folder.
    pub(crate) dir: String,
    /// Create a new case (name required), otherwise add to an existing one.
    #[serde(default)]
    pub(crate) create: bool,
    #[serde(default)]
    pub(crate) name: Option<String>,
    #[serde(default)]
    pub(crate) reference: Option<String>,
    /// Identifier of the exhibit; empty = next free one.
    #[serde(default)]
    pub(crate) exhibit_id: Option<String>,
    #[serde(default)]
    pub(crate) exhibit_name: Option<String>,
    /// New case in network mode: case node that keeps the case index and notes (ADR 0034).
    #[serde(default)]
    pub(crate) case_node: Option<CaseNodeRef>,
    /// Add the exhibit to the case but leave the case index alone: a batch builds it once at the
    /// end instead of after every exhibit.
    #[serde(default)]
    pub(crate) defer_index: bool,
    /// Batch the run belongs to ([`start_batch`]).
    #[serde(default)]
    pub(crate) batch: Option<String>,
    /// Add the image even though an exhibit of the case already comes from it (confirmed by
    /// the user after the `same_image` answer).
    #[serde(default)]
    pub(crate) allow_same_image: bool,
}

/// Exhibit of the case at `dir` that comes from the same image as `image`: the same file or
/// folder (canonical path), or an E01/AFF4 container whose stored hashes equal those of an
/// exhibit's image (a copy elsewhere). Returns its identifier and name.
fn exhibit_with_image(dir: &FsPath, image: &FsPath) -> Option<(String, String)> {
    let f = flown6_case::fall::Fall::open(dir).ok()?;
    let canon = image.canonicalize().unwrap_or_else(|_| image.to_path_buf());
    let mut hashes: Option<Option<J>> = None;
    for e in &f.manifest.exhibits {
        if let Some(stored) = &e.image {
            let p = flown6_case::fall::resolve_stored(&f.dir, stored);
            if p.canonicalize().unwrap_or(p) == canon {
                return Some((e.id.clone(), e.name.clone()));
            }
        }
        // Same container under another path: compare what the acquisition stored (no hashing).
        let theirs =
            flown6_case::store::run_report_of(&flown6_case::fall::resolve_stored(&f.dir, &e.case))
                .map(|r| r.json["image"]["stored_hashes"].clone())
                .filter(J::is_object);
        if let Some(theirs) = theirs {
            let ours = hashes.get_or_insert_with(|| {
                image
                    .is_file()
                    .then(|| flown6_image::stored_hashes(image))
                    .flatten()
                    .map(|h| json!({ "md5": h.md5, "sha1": h.sha1, "sha256": h.sha256 }))
            });
            if let Some(ours) = ours
                && ["md5", "sha1", "sha256"].iter().any(|k| {
                    ours[k].as_str().is_some_and(|a| {
                        theirs[k]
                            .as_str()
                            .is_some_and(|b| a.eq_ignore_ascii_case(b))
                    })
                })
            {
                return Some((e.id.clone(), e.name.clone()));
            }
        }
    }
    None
}

/// Answer `409 same_image`: the image is already exhibit `id` of the case.
fn same_image_error(image: &FsPath, id: &str, name: &str) -> (StatusCode, J) {
    (
        StatusCode::CONFLICT,
        json!({
            "error": format!(
                "The image {} is already exhibit {id} ({name}) of this case; adding it again duplicates all its records.",
                image.display()
            ),
            "code": "same_image",
            "exhibit": id,
        }),
    )
}

/// Checks the destination in the case and returns (identifier, case file). A new case is only
/// created after the run; here it is checked that it does not exist yet.
fn fall_case(t: &FallTarget) -> Result<(String, std::path::PathBuf), String> {
    let dir = crate::launcher::user_path(&t.dir);
    if t.dir.trim().is_empty() {
        return Err("Case folder missing".into());
    }
    let id = |f: Option<&flown6_case::fall::Fall>| -> Result<String, String> {
        let wanted = t
            .exhibit_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        match (wanted, f) {
            (Some(w), Some(f)) => f
                .check_new_id(w)
                .map(|_| w.to_string())
                .map_err(|e| e.to_string()),
            (Some(w), None) => flown6_case::fall::check_exhibit_id(w)
                .map(|_| w.to_string())
                .map_err(|e| e.to_string()),
            (None, Some(f)) => Ok(f.next_free_id()),
            (None, None) => Ok("A1".into()),
        }
    };
    let id = if t.create {
        if flown6_case::fall::is_fall(&dir) {
            return Err(format!("There is already a case in {}", dir.display()));
        }
        if t.name.as_deref().is_none_or(|n| n.trim().is_empty()) {
            return Err("The case name is missing".into());
        }
        id(None)?
    } else {
        let f = flown6_case::fall::Fall::open(&dir).map_err(|e| e.to_string())?;
        id(Some(&f))?
    };
    let exhibit_dir = dir.join(flown6_case::fall::EXHIBITS).join(&id);
    let case = exhibit_dir.join("case.db");
    Ok((id, case))
}

/// Releases the exhibit folder of a run into a case that did not end with the exhibit in the
/// case (cancelled, failed, crashed). Returns whether files of the run were removed.
fn release_exhibit(req: &RunRequest, case: &FsPath) -> bool {
    req.fall.is_some() && discard_unregistered_exhibit(case)
}

/// The exhibit folder of `case` (`<fall>/asservate/<id>/case.db`) is not part of the case – not in
/// `fall.json`, no reservation for the case node: remove what the run wrote there (case file,
/// `run.json`, `errors.jsonl`, media store, sidecar …) and the folder, so a cancelled or failed
/// run leaves the case as it was and the identifier free. Only the run's own file names; anything
/// else keeps the folder. If the case cannot be read, nothing is removed. Returns whether files
/// were removed.
pub(crate) fn discard_unregistered_exhibit(case: &FsPath) -> bool {
    let Some(dir) = case.parent() else {
        return false;
    };
    let Some(id) = dir.file_name().map(|n| n.to_string_lossy().into_owned()) else {
        return false;
    };
    if dir.join(flown6_case::fall::PENDING).exists()
        || dir.join(flown6_case::fall::PENDING_DONE).exists()
    {
        return false;
    }
    if let Some(fall) = dir.parent().and_then(FsPath::parent)
        && fall.join(flown6_case::fall::MANIFEST).exists()
    {
        match flown6_case::fall::Fall::open(fall) {
            Ok(f) if f.manifest.exhibits.iter().any(|e| e.id == id) => return false,
            Ok(_) => {}
            Err(_) => return false,
        }
    }
    let with = |p: &FsPath, sfx: &str| {
        let mut n = p.as_os_str().to_owned();
        n.push(sfx);
        PathBuf::from(n)
    };
    let mut files = vec![];
    for db in [
        case.to_path_buf(),
        with(case, ".partial"),
        flown6_case::store::default_notes(case),
    ] {
        for sfx in ["-wal", "-shm", "-journal"] {
            files.push(with(&db, sfx));
        }
        files.push(db);
    }
    let store = flown6_case::store::default_store(case);
    files.extend([
        with(case, ".vacuum"),
        flown6_case::store::default_run_report(case),
        flown6_engine::errors_log_path(case),
        flown6_case::vectors::default_vectors(case),
        flown6_case::media_zip::zip_path(&store),
        flown6_case::media_zip::index_path(&store),
    ]);
    let mut removed = false;
    for p in files {
        removed |= std::fs::remove_file(&p).is_ok();
    }
    // Left by a run that was killed (the operating system released the lock).
    flown6_engine::remove_stale_lock(case);
    if store.is_dir() {
        removed |= std::fs::remove_dir_all(&store).is_ok();
    }
    let _ = std::fs::remove_dir(dir);
    removed
}

/// Reserves the folder of an exhibit (ADR 0034): two computers processing into the same case
/// at the same time thus never get the same identifier.
fn reserve_exhibit(case: &FsPath, overwrite: bool) -> Result<(), String> {
    let Some(dir) = case.parent() else {
        return Ok(());
    };
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    match std::fs::create_dir(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let empty = std::fs::read_dir(dir)
                .map(|mut r| r.next().is_none())
                .unwrap_or(false);
            if empty || overwrite {
                Ok(())
            } else {
                Err(format!(
                    "The exhibit folder {} is already in use (another run?)",
                    dir.display()
                ))
            }
        }
        Err(e) => Err(e.to_string()),
    }
}

#[derive(Deserialize)]
struct KeyFileRequest {
    kind: KeyKind,
    path: String,
}

fn yes() -> bool {
    true
}

/// Who submits a job: a paired orchestrator (ADR 0034) or the local user.
pub(crate) fn submitter(h: &HubRef, remote: Option<crate::launcher::RemoteUser>) -> J {
    match remote {
        Some(r) => json!({ "orchestrator": r.orchestrator, "user": r.user }),
        None => json!({ "user": local_author(h) }),
    }
}

fn local_author(h: &HubRef) -> String {
    h.base
        .author
        .clone()
        .or_else(|| std::env::var("USER").ok())
        .or_else(|| std::env::var("USERNAME").ok())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Examiner".into())
}

/// A run request of a paired orchestrator without the approvals of cloud services it carries: only
/// a person at this computer gives consent for what this computer sends (ADR 0034 addendum
/// 2026-12-26). The run itself goes ahead; its log says where the consent can be given.
fn from_orchestrator(mut raw: J) -> J {
    if let Some(o) = raw.as_object_mut() {
        o.remove("enrichCloudHosts");
        o.remove("embedCloudHosts");
        o.insert("byOrchestrator".into(), json!(true));
    }
    raw
}

pub(crate) async fn start_run(
    State(h): State<HubRef>,
    remote: Option<axum::Extension<crate::launcher::RemoteUser>>,
    Json(raw): Json<J>,
) -> ApiResult<Response> {
    let raw = if remote.is_some() {
        from_orchestrator(raw)
    } else {
        raw
    };
    let prio = priority_of(raw["priority"].as_str())
        .ok_or_else(|| ApiError::bad("Unknown priority (low, normal, high, urgent)"))?;
    let by = submitter(&h, remote.map(|e| e.0));
    let r = blocking(move || Ok(submit(&h, raw, prio, Some(by), None))).await?;
    Ok(match r {
        Ok(v) => Json(v).into_response(),
        Err((status, v)) => (status, Json(v)).into_response(),
    })
}

fn bad(msg: impl Into<String>) -> (StatusCode, J) {
    (StatusCode::BAD_REQUEST, json!({ "error": msg.into() }))
}

/// Checks a Processing job and queues it. Without a limit for concurrent runs (default)
/// it starts immediately.
pub(crate) fn submit(
    h: &HubRef,
    raw: J,
    priority: u8,
    submitted_by: Option<J>,
    queued_ms: Option<i64>,
) -> Result<J, (StatusCode, J)> {
    submit_with(h, raw, priority, submitted_by, queued_ms, None)
}

/// [`submit`]; `after`: start only once this job is no longer waiting or running (the
/// previous exhibit of a batch).
fn submit_with(
    h: &HubRef,
    raw: J,
    priority: u8,
    submitted_by: Option<J>,
    queued_ms: Option<i64>,
    after: Option<u64>,
) -> Result<J, (StatusCode, J)> {
    let req: RunRequest =
        serde_json::from_value(raw.clone()).map_err(|e| bad(format!("Invalid job: {e}")))?;
    let image = crate::launcher::user_path(&req.image);
    if !req.preview.is_empty() {
        if !cfg!(feature = "imager") {
            return Err(bad(
                "Preview without acquisition is only available in FLOW and FLOW Acquire",
            ));
        }
        if req.preview.iter().all(|p| p.paths.is_empty()) {
            return Err(bad("Preview: nothing selected"));
        }
    } else if req.image.trim().is_empty() || !image.exists() {
        return Err(bad(format!("Image not found: {}", image.display())));
    }
    if req.fall.is_none() && req.out_dir.trim().is_empty() {
        return Err(bad("Destination folder missing"));
    }
    let keys = parse_keys(&req.unlock).map_err(|e| (e.0, json!({ "error": e.1 })))?;
    for k in &req.key_files {
        // Same mapping as later in the run (WSL: `C:\…` → `/mnt/c/…`).
        if !crate::launcher::user_path(&k.path).is_file() {
            return Err(bad(format!(
                "{} not found: {}",
                if k.kind == KeyKind::Keystore {
                    "Keystore"
                } else {
                    "Keychain"
                },
                k.path.trim()
            )));
        }
    }
    let mut exhibit_id = None;
    let case = match &req.fall {
        Some(t) => {
            let (id, case) = fall_case(t).map_err(bad)?;
            if !t.create
                && !t.allow_same_image
                && req.preview.is_empty()
                && let Some((other, name)) =
                    exhibit_with_image(&crate::launcher::user_path(&t.dir), &image)
            {
                return Err(same_image_error(&image, &other, &name));
            }
            exhibit_id = Some(id);
            case
        }
        None => crate::launcher::user_path(&req.out_dir).join("case.db"),
    };
    // Destination in a folder image: case file and run files would become part of the evidence and
    // be evaluated in the next run (like `flowN6 run`).
    if req.preview.is_empty() && inside_dir_image(&image, &case) {
        return Err(bad(format!(
            "The destination folder is inside the image folder {}. Please choose a folder outside it.",
            image.display()
        )));
    }
    if let Some(p) = &req.portable {
        let result = match &req.fall {
            Some(t) => crate::launcher::user_path(&t.dir),
            None => crate::launcher::user_path(&req.out_dir),
        };
        check_portable(&req, p, &result).map_err(bad)?;
    }
    let Some(root) = h.catalog_root(req.catalog.as_deref()) else {
        return Err(bad(
            "No catalog found – please choose the catalog directory.",
        ));
    };
    if !flown6_catalog::pack::is_catalog(&root) {
        return Err(bad(format!(
            "Not a catalog (folder descriptions/ is missing): {}",
            root.display()
        )));
    }
    // Replacing a case made from another image: its tags and comments would then hang on the
    // records of this image. Asked first (the engine refuses it unasked as well). Outside the lock
    // of all runs: it reads the old run report.
    if req.overwrite
        && !req.replace_different_image
        && req.preview.is_empty()
        && let Some(old) = flown6_engine::image_identity_differs(
            &case,
            &flown6_engine::runner::ImageIdentity::of_path(&image),
        )
    {
        return Err((
            StatusCode::CONFLICT,
            json!({
                "error": format!(
                    "The case in the destination folder was made from a different image ({old}); its tags and comments would then refer to the records of {}.",
                    image.display()
                ),
                "code": "different_image",
                "previous": old,
            }),
        ));
    }
    // Check and insert under the same lock: two simultaneous starts into the same
    // destination folder must not both get through. The comparison uses keys computed outside
    // the lock: canonicalising every waiting job's destination per submission (on a network
    // share, for a batch of dozens of exhibits) would hold the lock of all runs for seconds.
    let key = case_key(&case);
    let job = {
        let mut jobs = h.jobs.map.lock().unwrap_or_else(|e| e.into_inner());
        if jobs.values().any(|j| {
            matches!(j.status(), "running" | "queued")
                && j.inner.lock().is_ok_and(|i| i.case_key == key)
        }) {
            return Err(bad(
                "A run into this destination folder is already in progress.",
            ));
        }
        if case.exists() && !req.overwrite {
            return Err((
                StatusCode::CONFLICT,
                json!({
                    "error": format!("The destination folder already contains a case ({}).", case.display()),
                    "code": "exists",
                }),
            ));
        }
        if req.fall.is_some() {
            reserve_exhibit(&case, req.overwrite).map_err(bad)?;
        }
        h.jobs
            .insert_locked(&mut jobs, case.clone(), image.clone(), "queued", true)
    };
    let batch = req.fall.as_ref().and_then(|t| t.batch.clone());
    job.with(|i| {
        i.priority = priority;
        i.submitted_by = submitted_by;
        if let Some(q) = queued_ms {
            i.queued_ms = q;
        }
        i.batch = batch.clone();
    });
    let id = job.id;
    let case_text = case.display().to_string();
    // Status file for FLOW (ADR 0014); without a configuration folder there is none. For a case
    // (ADR 0033) the result is the case folder: "Last created" opens the whole case.
    let output = match &req.fall {
        Some(t) => crate::launcher::user_path(&t.dir).display().to_string(),
        None => case_text.clone(),
    };
    let author = local_author(h);
    let ctx = h.run_context_with(&image, Some(&root));
    let needs_keys = !req.unlock.iter().all(|s| s.trim().is_empty());
    // For the child process (ADR 0065) including keys; only in memory and via the pipe.
    let worker_request = raw.clone();
    let mut request = raw;
    if let Some(o) = request.as_object_mut() {
        o.remove("unlock");
    }
    // The reserved identifier belongs in `queue.json`: after a restart the job takes the same
    // (empty) exhibit folder again instead of the next free one and leaves no empty one behind.
    if let Some(id) = exhibit_id
        && let Some(f) = request.get_mut("fall").and_then(J::as_object_mut)
    {
        f.insert("exhibitId".into(), json!(id));
    }
    let hub = h.clone();
    let run = job.clone();
    let start = Box::new(move || {
        // The share of the machine the queue gave this run when it started it.
        let threads = run.with(|i| i.threads);
        let req = RunRequest { threads, ..req };
        let mut worker_request = worker_request;
        if let Some(o) = worker_request.as_object_mut() {
            o.insert("threads".into(), json!(threads));
        }
        let tracker = crate::runs::Tracker::start(
            crate::launcher::config_dir(&hub.base).as_deref(),
            "processing",
            &image.display().to_string(),
            Some(&output),
        );
        run.with(|i| i.run_id = tracker.id());
        // In the supervised child process (ADR 0065): a crash caused by broken data only hits the
        // run, which then restarts without the guilty artifact – never the UI.
        match crate::isolate::available() {
            Some(exe) => crate::isolate::run(
                &exe,
                &crate::isolate::Order {
                    request: &worker_request,
                    root: &root,
                    image: &image,
                    case: &case,
                    author: &author,
                    ctx: &ctx,
                },
                &run,
                &tracker,
                &req,
            ),
            None => run_job(
                &run, &req, &keys, &root, &image, &case, &tracker, &author, &ctx,
            ),
        }
        // New case with this computer as case node (ADR 0034): managed here from now on.
        #[cfg(feature = "flow")]
        if let Some(t) = &req.fall {
            crate::net::casenode::register_if_mine(&hub, &crate::launcher::user_path(&t.dir));
        }
        schedule(&hub);
        // Last exhibit of a batch: now the case index, once for all.
        if let Some(b) = &batch {
            finish_batch(&hub, b);
        }
    });
    h.jobs
        .waiting
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(Waiting {
            job: job.clone(),
            start,
            request,
            needs_keys,
            after,
        });
    schedule(h);
    Ok(json!({ "id": id, "case": case_text, "status": job.status() }))
}

/// Comparable form of a destination case file: its folder canonicalised (the file itself need not
/// exist yet).
fn case_key(p: &FsPath) -> PathBuf {
    p.parent()
        .and_then(|d| d.canonicalize().ok())
        .map(|d| d.join(p.file_name().unwrap_or_default()))
        .unwrap_or_else(|| p.to_path_buf())
}

/// Source of the quick preview from the chosen volumes (ADR 0061).
#[cfg(feature = "imager")]
fn preview_source(
    parts: &[PreviewPart],
    keys: &flown6_image::crypt::Keys,
) -> Result<Box<dyn flown6_image::ImageSource>, String> {
    use flown6_acquire::browse::Mode;
    let parts: Vec<flown6_acquire::logical::Part> = parts
        .iter()
        .map(|p| flown6_acquire::logical::Part {
            source: crate::launcher::user_path(p.source.trim()),
            mount: p
                .mount
                .as_deref()
                .filter(|m| !m.trim().is_empty())
                .map(crate::launcher::user_path),
            paths: p
                .paths
                .iter()
                .map(|x| x.trim_matches('/').to_string())
                .collect(),
            mode: p.mode.as_deref().and_then(Mode::parse),
        })
        .collect();
    let src = flown6_acquire::preview::PreviewSource::new(&parts, &mut |part| {
        crate::imager::open_browser(
            &part.source.display().to_string(),
            part.mount
                .as_ref()
                .map(|m| m.display().to_string())
                .as_deref(),
            part.mode,
            keys,
            false,
        )
        .map_err(std::io::Error::other)
    })
    .map_err(|e| format!("Preview not readable: {e}"))?;
    Ok(Box::new(src))
}

#[cfg(not(feature = "imager"))]
fn preview_source(
    _parts: &[PreviewPart],
    _keys: &flown6_image::crypt::Keys,
) -> Result<Box<dyn flown6_image::ImageSource>, String> {
    Err("Preview without acquisition is only available in FLOW and FLOW Acquire".into())
}

/// Child process (ADR 0065): executes the job from `msg`. `start_cancel` receives the
/// cancel flag of the run. Exit code 0 even if the run fails (`finish` reports that).
pub(crate) fn run_worker(msg: J, start_cancel: impl FnOnce(Arc<AtomicBool>)) -> i32 {
    let fail = |e: String| {
        crate::isolate::emit(json!({"t": "finish", "status": "failed", "error": e}));
        1
    };
    let req: RunRequest = match serde_json::from_value(msg["request"].clone()) {
        Ok(r) => r,
        Err(e) => return fail(format!("Invalid job: {e}")),
    };
    let keys = match parse_keys(&req.unlock) {
        Ok(k) => k,
        Err(e) => return fail(e.1),
    };
    let ctx: RunContext = serde_json::from_value(msg["ctx"].clone()).unwrap_or_default();
    let path = |k: &str| PathBuf::from(msg[k].as_str().unwrap_or_default());
    let (root, image, case) = (path("root"), path("image"), path("case"));
    let author = msg["author"].as_str().unwrap_or_default().to_string();
    let info = &msg["job"];
    let mut inner = JobInner::new("running", case.clone(), image.clone(), 0);
    inner.started_ms = info["startedMs"].as_i64().unwrap_or_default();
    inner.queued_ms = info["queuedMs"].as_i64().unwrap_or_default();
    // Index into PRIORITIES: an out-of-range value from the pipe must not panic later.
    inner.priority = info["priority"]
        .as_u64()
        .and_then(|p| u8::try_from(p).ok())
        .filter(|p| usize::from(*p) < PRIORITIES.len())
        .unwrap_or(NORMAL);
    inner.submitted_by = (!info["submittedBy"].is_null()).then(|| info["submittedBy"].clone());
    inner.threads = req.threads;
    let job = Job {
        id: 0,
        cancel: Arc::new(AtomicBool::new(false)),
        queued: false,
        inner: Mutex::new(inner),
    };
    start_cancel(job.cancel.clone());
    // The parent process keeps the status file and heartbeat.
    let tracker = crate::runs::Tracker::start(None, "processing", "", None);
    run_job(
        &job, &req, &keys, &root, &image, &case, &tracker, &author, &ctx,
    );
    0
}

/// Without a child process (supervision not possible): as before in the own process.
pub(crate) fn run_in_process(
    order: &crate::isolate::Order<'_>,
    job: &Job,
    tracker: &crate::runs::Tracker,
    req: &RunRequest,
) {
    match parse_keys(&req.unlock) {
        Ok(keys) => run_job(
            job,
            req,
            &keys,
            order.root,
            order.image,
            order.case,
            tracker,
            order.author,
            order.ctx,
        ),
        Err(crate::api::ApiError(_, e)) => {
            tracker.finish("failed", None, None, Some(e.clone()));
            job.finish("failed", None, Some(e));
        }
    }
}

/// After repeated crashes: release the reservation in the case again.
pub(crate) fn release_after_crash(req: &RunRequest, case: &FsPath) {
    release_exhibit(req, case);
}

#[allow(clippy::too_many_arguments)]
fn run_job(
    job: &Job,
    req: &RunRequest,
    keys: &flown6_image::crypt::Keys,
    root: &FsPath,
    image_path: &FsPath,
    case: &FsPath,
    tracker: &crate::runs::Tracker,
    author: &str,
    ctx: &RunContext,
) {
    let mut artifacts = None;
    // Stays open after the run for the portable case (media above the limit, carving).
    let mut kept: Option<Box<dyn flown6_image::ImageSource>> = None;
    let result = (|| -> Result<J, String> {
        tracker.phase("catalog");
        job.phase("catalog");
        job.log(&format!("Loading catalog: {}", root.display()));
        let mut catalog = flown6_catalog::Catalog::load(root).map_err(|e| e.to_string())?;
        // Local descriptions of FLOW Identify (ADR 0060); official ones win. Verified and
        // shared ones; pending ones only when the run asks for them; a file that changed
        // since it was registered is refused.
        let mut local_report = J::Null;
        if let Some(local) = ctx
            .config_dir
            .as_deref()
            .and_then(|c| flown6_catalog::local::LocalCatalog::load(c).ok())
            .filter(|l| !l.entries.is_empty())
        {
            let held: Vec<J> = local
                .entries
                .iter()
                .filter(|e| !flown6_catalog::local::status::loadable(&e.status, req.local_pending))
                .map(|e| json!({ "id": e.id, "status": e.status }))
                .collect();
            if !held.is_empty() {
                job.log(&format!(
                    "Local descriptions not loaded because of their status: {}",
                    held.iter()
                        .map(|h| format!(
                            "{} ({})",
                            h["id"].as_str().unwrap_or(""),
                            h["status"].as_str().unwrap_or("")
                        ))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            let m =
                flown6_catalog::local::with_local(&mut catalog, &local.active(req.local_pending));
            if !m.added.is_empty() {
                job.log(&format!("Local descriptions: {}", m.added.join(", ")));
                // Network mode (ADR 0034): they apply only on the computer that has them; a node
                // does not pass them on and does not receive any (ADR 0060).
                if ctx.execution.is_some() {
                    job.log(
                        "Network mode: local descriptions apply on this computer only; \
                         those of other computers are missing in this run.",
                    );
                }
            }
            for (id, why) in &m.refused {
                job.log(&format!("Warning: local description {id} refused: {why}"));
            }
            for id in &m.unchecked {
                job.log(&format!(
                    "Warning: local description {id} has no registered SHA-256; not checked"
                ));
            }
            for (r, e) in m.errors {
                job.log(&format!("Local description skipped ({}): {e}", r.display()));
            }
            local_report = json!({
                "added": m.added,
                "pendingIncluded": req.local_pending,
                "notLoaded": held,
                "refused": m.refused.iter().map(|(id, why)| json!({ "id": id, "reason": why })).collect::<Vec<_>>(),
                "unchecked": m.unchecked,
            });
        }
        // Own importers (ADR 0089): `importer/` next to the program and in the configuration
        // folder; never from the evidence. A file that cannot be loaded is logged and left out.
        let importers = flown6_catalog::importers::add(
            &mut catalog,
            &flown6_catalog::importers::dirs(ctx.config_dir.as_deref()),
        );
        if !importers.added.is_empty() {
            let list = importers
                .added
                .iter()
                .map(|(id, _)| id.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            job.log(&format!("Own importers: {list}"));
        }
        for (f, e) in &importers.errors {
            let file = f.display();
            job.log(&format!("Warning: own importer {file} not loaded: {e}"));
        }
        for (id, f) in &importers.duplicates {
            let file = f.display();
            job.log(&format!(
                "Warning: own importer {file} skipped, id {id} already loaded"
            ));
        }
        if !req.platforms.is_empty() {
            catalog.descriptions.retain(|d| {
                // Own importers run on every platform choice.
                d.desc
                    .app
                    .package
                    .starts_with(flown6_catalog::importers::PACKAGE_PREFIX)
                    || req.platforms.iter().any(|p| p == platform_of(&d.desc.id))
            });
        }
        if catalog.descriptions.is_empty() {
            return Err("No description files selected.".into());
        }
        tracker.set_descriptions(catalog.descriptions.iter().map(|d| d.desc.id.as_str()));
        job.set_descriptions(catalog.descriptions.iter().map(|d| d.desc.id.as_str()));
        // Before the image is opened (carving, a large mail store take minutes): another run
        // into the same case file (CLI, a second FLOW) makes this one fail at once.
        let _target = flown6_engine::lock_target(case).map_err(|e| e.to_string())?;
        tracker.phase("image");
        job.phase("image");
        job.log(&format!("Opening image: {}", image_path.display()));
        // The queue's share for this run, but never more than the image's storage allows
        // (an explicit thread count would bypass that limit in the engine).
        let threads = {
            let storage_limited = flown6_engine::resources::workers_for(0, Some(image_path)).0;
            if req.threads > 0 {
                job.log(&format!(
                    "Share of the machine for this run: {} of {} workers",
                    storage_limited.min(req.threads),
                    flown6_engine::resources::default_threads()
                ));
                storage_limited.min(req.threads)
            } else {
                storage_limited
            }
        };
        let open = flown6_image::OpenOptions {
            keys: keys.clone(),
            carve: req.carve.then(|| flown6_image::CarveOptions {
                fragments: req.carve_fragments,
                threads,
                ..Default::default()
            }),
            cancel: Some(job.cancel.clone()),
            volumes_file: true,
            allow_empty: true,
            ..Default::default()
        };
        if req.carve {
            tracker.phase("carve");
            job.phase("carve");
        }
        // Carving reports area and percent (ADR 0028): into the status file and UI.
        let image = if req.preview.is_empty() {
            flown6_image::open_image_opts(image_path, &open, &mut |m| {
                tracker.observe(m);
                job.progress(m);
            })
            .map_err(|e| format!("Image not readable: {e}"))?
        } else {
            job.log("Preview: the source is read directly, not acquired.");
            preview_source(&req.preview, keys)?
        };
        let image = kept.insert(image);
        if req.carve && image.carving().is_none() {
            job.log(&format!(
                "Note: carving not applicable to {} – only disk images have unallocated space (not logical extractions such as zip, tar, folders or backups).",
                image.kind()
            ));
        }
        let hash_algos = match &req.hashes {
            Some(list) => flown6_image::HashAlgos::parse(&list.join(","))?,
            None => flown6_image::HashAlgos::default(),
        };
        let opts = flown6_engine::RunOptions {
            hash_algos,
            // Canonical, like `flowN6 run` (PROC-11).
            image_label: flown6_case::store::canonical_path(image_path)
                .display()
                .to_string(),
            write_report: true,
            cancel: Some(job.cancel.clone()),
            skip_doc_previews: !req.doc_previews,
            content_index: run_content_index(req.fall.is_some(), req.content_index),
            fts_fold: req.fts_fold,
            // Checked when the run was submitted; it may have waited in the queue since, and a
            // case file written meanwhile (CLI, another program) is never replaced unasked.
            keep_existing: !req.overwrite,
            allow_different_image: req.replace_different_image,
            verify_stored_hashes: req.verify_stored_hashes,
            author: Some(author.to_string()),
            threads: if req.threads > 0 { threads } else { 0 },
            key_files: req
                .key_files
                .iter()
                .map(|k| (k.kind, crate::launcher::user_path(&k.path)))
                .collect(),
            ..Default::default()
        };
        let report = flown6_engine::run(&catalog, image.as_ref(), case, &opts, &mut |m| {
            tracker.observe(m);
            job.progress(m);
        })
        .map_err(|e| e.to_string())?;
        artifacts = Some(report.totals.artifacts);
        let mut summary = run_summary(&report);
        if !local_report.is_null() {
            summary["localDescriptions"] = local_report;
        }
        // "Portable case only": the media belong in the case.
        let only_portable = req
            .portable
            .as_ref()
            .is_some_and(|p| p.mode == PortableMode::Only);
        if (req.extract_media || only_portable) && !job.cancel.load(Ordering::Relaxed) {
            tracker.phase("media");
            job.phase("media");
            job.log("Copying media into the media store …");
            let store = flown6_case::store::default_store(case);
            let max = match req.max_media_mb {
                None => MAX_MEDIA_BYTES,
                Some(0) => u64::MAX,
                Some(mb) => mb.saturating_mul(1 << 20),
            };
            let s = flown6_engine::media_store::extract_media_with(
                case,
                image.as_ref(),
                &store,
                &flown6_engine::media_store::ExtractOptions {
                    max_size: max,
                    catalog_root: Some(root),
                    cancel: Some(&job.cancel),
                    ..Default::default()
                },
                // Progress (`Media: i of n checked`) gives the percent of the phase.
                &mut |m| {
                    tracker.observe(m);
                    job.progress(m);
                },
            )?;
            job.log(&format!(
                "Media store: {} copied, {} already present, {} too large, {} missing",
                s.copied, s.already_present, s.skipped_too_large, s.missing
            ));
            summary["media"] = serde_json::to_value(&s).unwrap_or(J::Null);
        }
        // AI enrichment (ADR 0071): transcripts and translations into the sidecar, before the
        // case step takes the sidecar into the case.
        #[cfg(feature = "ai")]
        if !job.cancel.load(Ordering::Relaxed)
            && let Some(s) = enrich_settings(req, ctx)
        {
            tracker.phase("enrich");
            job.phase("enrich");
            summary["enrich"] = enrich_step(job, case, image.as_ref(), &s, ctx, author, req);
        }
        // Embeddings (ADR 0080): a derived file next to the case, after everything that
        // adds text to it. A case with several exhibits gets its own after its index.
        #[cfg(feature = "ai")]
        if !job.cancel.load(Ordering::Relaxed)
            && let Some(s) = embed_settings(req, ctx)
        {
            tracker.phase("embed");
            job.phase("embed");
            summary["embed"] = embed_step(job, case, &s, author, req);
        }
        // As an exhibit into the case (ADR 0033): add it, update the case index.
        if let Some(t) = &req.fall {
            // Cancelled before: the exhibit is not part of the case, so the run must not
            // report `done`.
            if job.cancel.load(Ordering::Relaxed) {
                return Err("Cancelled before the exhibit was added to the case".into());
            }
            fall_step(
                job,
                req,
                t,
                image_path,
                case,
                tracker,
                author,
                ctx,
                &mut summary,
            )?;
        }
        Ok(summary)
    })();
    // First complete run.json, then the portable case: it copies or hashes run.json.
    if result.is_ok()
        && let Some(exec) = &ctx.execution
    {
        let mut exec = exec.clone();
        job.with(|i| {
            exec["priority"] = json!(PRIORITIES[i.priority as usize]);
            exec["submittedBy"] = i.submitted_by.clone().unwrap_or(J::Null);
            exec["queuedMs"] = json!(i.queued_ms);
            exec["startedMs"] = json!(i.started_ms);
        });
        exec["finishedMs"] = json!(crate::time::now_ms());
        if let Err(e) = add_execution(case, exec) {
            job.log(&format!(
                "Note: run.json without the execution section ({e})"
            ));
        }
    }
    // State and message of a requested package that was not completed (`None` = done).
    let mut unfinished: Option<(&'static str, String)> = None;
    let result = match (result, &req.portable) {
        (Ok(mut summary), Some(p)) => {
            if job.cancel.load(Ordering::Relaxed) {
                // Cancelled in a step before: the package was asked for, so its absence is said.
                let (state, msg) = portable_failure(p.mode, true, None);
                job.log(&msg);
                summary["portable"] = json!({ "error": msg });
                unfinished = Some((state, msg));
            } else {
                tracker.phase("portable");
                job.phase("portable");
                unfinished = portable_step(job, req, p, root, case, kept.as_deref(), &mut summary);
            }
            Ok(summary)
        }
        (r, _) => r,
    };
    drop(kept);
    match result {
        // "Portable case only" without the package: not `done`. The files stay in place, and with
        // them the summary.
        Ok(summary) if unfinished.as_ref().is_some_and(|u| u.0 == "cancelled") => {
            job.finish("cancelled", Some(summary), None);
            tracker.cancelled_by(job.with(|i| i.cancelled_by.clone()));
            tracker.finish("cancelled", artifacts, None, None);
        }
        Ok(mut summary) if unfinished.as_ref().is_some_and(|u| u.0 == "failed") => {
            let msg = unfinished.map(|u| u.1);
            // Said once, as the error of the run.
            if let Some(o) = summary.as_object_mut() {
                o.remove("portable");
            }
            tracker.finish("failed", artifacts, None, msg.clone());
            job.finish("failed", Some(summary), msg);
        }
        Ok(summary) => {
            job.log("Done.");
            job.finish("done", Some(summary), None);
            tracker.finish("done", artifacts, None, None);
        }
        Err(_) if job.cancel.load(Ordering::Relaxed) => {
            // `artifacts` is set once the engine has written the case file.
            job.log(if release_exhibit(req, case) {
                "Cancelled; the exhibit was not added to the case and its files were removed."
            } else if artifacts.is_some() {
                "Cancelled; the case file was written, the remaining steps were skipped."
            } else {
                "Cancelled; no new case file was written (an existing one stays unchanged)."
            });
            job.finish("cancelled", None, None);
            tracker.cancelled_by(job.with(|i| i.cancelled_by.clone()));
            tracker.finish("cancelled", None, None, None);
        }
        Err(e) => {
            job.log(&format!("Error: {e}"));
            if release_exhibit(req, case) {
                job.log("The exhibit was not added to the case; its files were removed.");
            }
            tracker.finish("failed", artifacts, None, Some(e.clone()));
            job.finish("failed", None, Some(e));
        }
    }
}

/// Adds the new case file as an exhibit to the case (ADR 0033) and updates the case index, unless
/// another computer is the case node (then only a reservation is written) or a batch builds the
/// index once at the end. Fills `summary["fall"]`.
#[allow(clippy::too_many_arguments)]
fn fall_step(
    job: &Job,
    req: &RunRequest,
    t: &FallTarget,
    image_path: &FsPath,
    case: &FsPath,
    tracker: &crate::runs::Tracker,
    author: &str,
    ctx: &RunContext,
    summary: &mut J,
) -> Result<(), String> {
    tracker.phase("fall");
    job.phase("fall");
    let dir = crate::launcher::user_path(&t.dir);
    let mut f = if t.create && !flown6_case::fall::is_fall(&dir) {
        job.log(&format!("Creating case: {}", dir.display()));
        let mut f = flown6_case::fall::Fall::create(
            &dir,
            t.name.as_deref().unwrap_or(""),
            t.reference.as_deref(),
        )
        .map_err(|e| e.to_string())?;
        if let Some(cn) = &t.case_node {
            f.set_case_node(Some(flown6_case::fall::CaseNode::new(&cn.id, &cn.name)))
                .map_err(|e| e.to_string())?;
            job.log(&format!("Case node of the case: {}", cn.name));
        }
        f
    } else {
        flown6_case::fall::Fall::open(&dir).map_err(|e| e.to_string())?
    };
    let id = case
        .parent()
        .and_then(|d| d.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| f.next_id());
    let name = t
        .exhibit_name
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            image_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| id.clone())
        });
    // If the case has another case node (ADR 0034), only that node writes `fall.json`,
    // case index and notes: here a reservation stays next to the case file.
    if let Some(cn) = f
        .manifest
        .case_node
        .clone()
        .filter(|cn| ctx.self_node.as_ref().map(|s| s.0.as_str()) != Some(cn.id.as_str()))
    {
        let image_ref = ctx
            .image_ref
            .clone()
            .unwrap_or_else(|| image_path.display().to_string());
        flown6_case::fall::write_pending(
            case,
            &flown6_case::fall::PendingExhibit::new(&id, &name, &image_ref, author),
        )
        .map_err(|e| e.to_string())?;
        job.log(&format!(
            "Exhibit {id} ({name}) is pending; the case node {} will add it to the case.",
            cn.name
        ));
        summary["fall"] = json!({
            "dir": dir.display().to_string(),
            "name": f.manifest.name,
            "exhibit": id,
            "exhibits": f.manifest.exhibits.len(),
            "pending": true,
            "caseNode": cn.name,
        });
        return Ok(());
    }
    // Folding asked for: the case index of the case folds as well (otherwise the search in the
    // case would not, although the exhibit's case file does). Never switched off from here.
    if req.fts_fold && !f.fts_fold_wanted() {
        f.set_fts_fold(true).map_err(|e| e.to_string())?;
        job.log("Full-text search with German spelling variants switched on for the case; its index is rebuilt with it.");
    }
    job.log(&format!("Adding exhibit {id} ({name}) to the case …"));
    f.add_exhibit(&id, &name, case, Some(image_path), author)
        .map_err(|e| e.to_string())?;
    if t.defer_index {
        job.log("The case index is built once after the last exhibit of the batch.");
        // The embeddings of the case follow the index, outside this run: the consent given with the
        // batch is recorded for the case now.
        #[cfg(feature = "ai")]
        if let Some(s) = embed_settings(req, ctx)
            && let Err(e) = approve_embed(&f.notes_path(), &s, author, req, &mut |m| job.log(m))
        {
            job.log(&format!("Embeddings of the case: {e}"));
        }
        summary["fall"] = json!({
            "dir": dir.display().to_string(),
            "name": f.manifest.name,
            "exhibit": id,
            "exhibits": f.manifest.exhibits.len(),
            "indexDeferred": true,
        });
        return Ok(());
    }
    let r = f
        .build_index(&mut |m| {
            tracker.observe(m);
            job.log(m);
        })
        .map_err(|e| e.to_string())?;
    for w in &r.warnings {
        job.log(&format!("Note: {w}"));
    }
    job.log(&format!(
        "Case index: {} records in {} exhibit(s), {:.1} s",
        r.artifacts,
        f.manifest.exhibits.len(),
        r.seconds
    ));
    summary["fall"] = json!({
        "dir": dir.display().to_string(),
        "name": f.manifest.name,
        "exhibit": id,
        "exhibits": f.manifest.exhibits.len(),
    });
    // The records of the case carry their own keys: the case gets its own vector
    // file, filled from what the exhibits already have.
    #[cfg(feature = "ai")]
    if !job.cancel.load(Ordering::Relaxed)
        && let Some(s) = embed_settings(req, ctx)
    {
        tracker.phase("embed");
        job.phase("embed");
        job.log("Embeddings for the case with all its exhibits …");
        summary["fall"]["embed"] = embed_path(
            &dir,
            &s,
            author,
            Some(req),
            &job.cancel,
            &mut |m| job.progress(m),
            &mut |m| job.log(m),
        );
    }
    Ok(())
}

/// AI settings if this run enriches the case (ADR 0071).
#[cfg(feature = "ai")]
fn enrich_settings(req: &RunRequest, ctx: &RunContext) -> Option<flown6_ai::settings::AiSettings> {
    let s = flown6_ai::settings::AiSettings::read(ctx.config_dir.as_deref());
    let want = req.enrich.unwrap_or(s.after_processing);
    (want && s.active()).then_some(s)
}

/// AI settings if this run creates embeddings (ADR 0080).
#[cfg(feature = "ai")]
fn embed_settings(req: &RunRequest, ctx: &RunContext) -> Option<flown6_ai::settings::AiSettings> {
    let s = flown6_ai::settings::AiSettings::read(ctx.config_dir.as_deref());
    let want = req.embed.unwrap_or(s.embeddings.after_processing);
    (want && s.embeddings_active()).then_some(s)
}

/// Embeddings of the new case. Errors do not fail the run: the case is complete without them
/// and `flowN6 embed` continues where this stopped.
#[cfg(feature = "ai")]
fn embed_step(
    job: &Job,
    case: &FsPath,
    s: &flown6_ai::settings::AiSettings,
    author: &str,
    req: &RunRequest,
) -> J {
    job.log("Embeddings for search by meaning …");
    embed_path(
        case,
        s,
        author,
        Some(req),
        &job.cancel,
        &mut |m| job.progress(m),
        &mut |m| job.log(m),
    )
}

/// Embeddings of a case file or of a case folder with several exhibits (there: for its index,
/// taking over what the exhibits already have). `req`: the run with the cloud services approved
/// when it was started.
#[cfg(feature = "ai")]
fn embed_path(
    path: &FsPath,
    s: &flown6_ai::settings::AiSettings,
    author: &str,
    req: Option<&RunRequest>,
    cancel: &std::sync::atomic::AtomicBool,
    step: &mut dyn FnMut(&str),
    log: &mut dyn FnMut(&str),
) -> J {
    let failed = |e: String, log: &mut dyn FnMut(&str)| {
        log(&format!(
            "Embeddings failed: {e}. The case is complete; `flowN6 embed` creates them later."
        ));
        json!({ "status": "failed", "error": e })
    };
    let t = match flown6_ai::embed::target(path) {
        Ok(t) => t,
        Err(e) => return failed(e.to_string(), log),
    };
    if let Some(req) = req
        && let Err(e) = approve_embed(&t.sidecar, s, author, req, log)
    {
        return failed(e, log);
    }
    let opts = flown6_ai::embed::Options {
        case: &t.case,
        vectors: &t.vectors,
        sidecar: Some(&t.sidecar),
        settings: s,
        author,
        only: None,
        redo: false,
        limit: None,
        reuse: &t.reuse,
    };
    let mut last = std::time::Instant::now();
    let mut progress = |p: &flown6_ai::enrich::Progress| {
        if last.elapsed() >= std::time::Duration::from_secs(2) || p.done == p.total {
            last = std::time::Instant::now();
            if p.phase == "embed-images" {
                step(&format!("Embeddings of images: {} / {}", p.done, p.total));
            } else {
                step(&format!("Embeddings of texts: {} / {}", p.done, p.total));
            }
        }
    };
    let r = flown6_ai::embed::run(&opts, &mut progress, log, cancel);
    match r {
        Ok(sum) => {
            log(&format!(
                "Embeddings: {} texts, {} images, {} taken over, {} failed",
                sum.texts_new, sum.images_new, sum.reused, sum.errors
            ));
            if let Some(n) = &sum.images_note {
                log(&format!("Images left out: {n}"));
            }
            serde_json::to_value(&sum).unwrap_or(J::Null)
        }
        Err(e) => failed(e.to_string(), log),
    }
}

/// Do the hosts approved when the run was started cover all that this computer would send to?
/// `needed`: cloud services the case has not approved yet.
#[cfg(feature = "ai")]
fn check_approved_hosts(
    needed: &[String],
    approved: &[String],
    by_orchestrator: bool,
) -> Result<(), String> {
    if needed
        .iter()
        .all(|h| approved.iter().any(|a| a.trim().eq_ignore_ascii_case(h)))
    {
        return Ok(());
    }
    let host = needed.join(", ");
    Err(if by_orchestrator {
        format!(
            "Not started, nothing was sent: this case has not approved the service {host} of the computer “{}”. An orchestrator cannot approve it; a person at that computer can, in FLOW Explore with this case open.",
            crate::runs::host_name()
        )
    } else if approved.is_empty() {
        format!(
            "Not started, nothing was sent: sending the content of this case to {host} has not been approved for this case. It can be approved in FLOW Explore."
        )
    } else {
        format!(
            "Not started, nothing was sent: this computer uses the service {host}, but sending to {} was approved. The case is complete; it can be started in FLOW Explore.",
            approved.join(", ")
        )
    })
}

/// Records the consent for the embedding service given when the run was started, for the hosts the
/// person saw (as [`enrich_step`]). An error: the case has no consent for this computer's service.
#[cfg(feature = "ai")]
fn approve_embed(
    sidecar: &FsPath,
    s: &flown6_ai::settings::AiSettings,
    author: &str,
    req: &RunRequest,
    log: &mut dyn FnMut(&str),
) -> Result<(), String> {
    let needed = flown6_ai::embed::case_missing_consent(sidecar, s).map_err(|e| e.to_string())?;
    check_approved_hosts(&needed, &req.embed_cloud_hosts, req.by_orchestrator)?;
    let granted = flown6_ai::embed::grant_case_consent(sidecar, s, author)
        .map_err(|e| format!("Consent for this case not recorded: {e}"))?;
    if !granted.is_empty() {
        log(&format!(
            "Consent for this case recorded: content may go to {}",
            granted.join(", ")
        ));
    }
    Ok(())
}

/// Enrichment of the new case: media from the store, otherwise from the open image. Errors do not
/// fail the run (the case is complete without enrichment); they are logged and summarised.
#[cfg(feature = "ai")]
fn enrich_step(
    job: &Job,
    case: &FsPath,
    image: &dyn flown6_image::ImageSource,
    s: &flown6_ai::settings::AiSettings,
    ctx: &RunContext,
    author: &str,
    req: &RunRequest,
) -> J {
    const MAX: u64 = 1 << 30;
    job.log("AI enrichment: transcription and translation …");
    let store = flown6_case::store::MediaStore::for_case(case);
    let conn = flown6_case::open_read_only(case).ok();
    let reader = |sha: &str, _path: Option<&str>| -> Option<Vec<u8>> {
        if let Some(d) = store.locate(sha).and_then(|l| l.read(MAX)) {
            return Some(d);
        }
        let loc = crate::hooks::media_location(conn.as_ref()?, sha)?;
        crate::hooks::media_from_image(Some(image), &loc, sha, MAX)
    };
    let sidecar = flown6_case::store::default_notes(case);
    // Consent of this case for cloud services, given when the run was started – for the hosts the
    // person saw, not for whatever this computer is set up with.
    if let Err(e) = flown6_ai::enrich::case_missing_consent(&sidecar, s)
        .map_err(|e| e.to_string())
        .and_then(|needed| {
            check_approved_hosts(&needed, &req.enrich_cloud_hosts, req.by_orchestrator)
        })
    {
        job.log(&format!("AI enrichment: {e}"));
        return json!({ "status": "failed", "error": e });
    }
    if !req.enrich_cloud_hosts.is_empty() {
        match flown6_ai::enrich::grant_case_consent(&sidecar, s, author) {
            Ok(h) if !h.is_empty() => job.log(&format!(
                "Consent for this case recorded: content may go to {}",
                h.join(", ")
            )),
            Ok(_) => {}
            Err(e) => job.log(&format!("Consent for this case not recorded: {e}")),
        }
    }
    let opts = flown6_ai::enrich::Options {
        case,
        sidecar: &sidecar,
        settings: s,
        config_dir: ctx.config_dir.as_deref(),
        author,
        media: &reader,
        redo_failed: false,
        only: None,
    };
    let mut last = std::time::Instant::now();
    let mut progress = |p: &flown6_ai::enrich::Progress| {
        if last.elapsed() >= std::time::Duration::from_secs(2) || p.done == p.total {
            last = std::time::Instant::now();
            let what = if p.phase == "transcribe" {
                "Transcription"
            } else {
                "Translation"
            };
            if p.total > 0 {
                job.progress(&format!("{what}: {} / {}", p.done, p.total));
            } else {
                job.progress(&format!("{what}: {}", p.done));
            }
        }
    };
    let mut log = |l: &str| job.log(l);
    match flown6_ai::enrich::run(&opts, &mut progress, &mut log, &job.cancel) {
        Ok(sum) => serde_json::to_value(&sum).unwrap_or(J::Null),
        Err(flown6_ai::AiError::Cancelled) => {
            job.log("AI enrichment cancelled; what is done stays in the sidecar.");
            json!({ "status": "cancelled" })
        }
        Err(e) => {
            job.log(&format!(
                "AI enrichment failed: {e}. The case is complete; enrichment can be repeated in the viewer."
            ));
            json!({ "status": "failed", "error": e.to_string() })
        }
    }
}

/// State of the run and message when the requested package was not completed. `e`: the error;
/// `None` = cancelled before this step began.
fn portable_failure(
    mode: PortableMode,
    cancelled: bool,
    e: Option<&str>,
) -> (&'static str, String) {
    let e = e.unwrap_or("");
    match (mode, cancelled) {
        (PortableMode::Only, true) => ("cancelled", "Finishing the portable case was cancelled: the case is in the package folder, FLOW Explore and checksums are missing.".to_string()),
        (PortableMode::Only, false) => ("failed", format!("Finishing the portable case failed: {e}. The case is in the package folder, FLOW Explore and checksums are missing.")),
        (PortableMode::Also, true) if e.is_empty() => ("done", "Portable case not created: the run was cancelled before that. The case itself is complete.".to_string()),
        (PortableMode::Also, true) => ("done", "Portable case cancelled; its folder has been emptied again. The case itself is complete.".to_string()),
        (PortableMode::Also, false) => ("done", format!("Portable case not created: {e}. The case itself is complete.")),
    }
}

/// Portable case after the run (ADR 0032), result in `summary["portable"]`. `also`: errors and
/// cancellation only affect the package, the case stays; `only`: they decide the state of the run
/// (returned with the message), the files stay in place.
#[allow(clippy::too_many_arguments)]
fn portable_step(
    job: &Job,
    req: &RunRequest,
    p: &PortableTarget,
    root: &FsPath,
    case: &FsPath,
    image: Option<&dyn flown6_image::ImageSource>,
    summary: &mut J,
) -> Option<(&'static str, String)> {
    let dir = crate::launcher::user_path(&p.dir);
    let opts = p.options(root);
    let fall_dir = req
        .fall
        .as_ref()
        .map(|t| crate::launcher::user_path(&t.dir));
    if summary["fall"]["pending"].as_bool() == Some(true) {
        let msg = "No portable case: the exhibit is only pending so far; “Hand over …” works as soon as the case node has added it.";
        job.log(msg);
        summary["portable"] = json!({ "error": msg });
        return None;
    }
    let r = match p.mode {
        PortableMode::Only => {
            job.log(&format!("Portable case in {} …", dir.display()));
            let target = fall_dir.as_deref().unwrap_or(case);
            crate::portable::finalize_in_place(target, &dir, &opts, Some(&job.cancel), &mut |m| {
                job.log(m)
            })
        }
        PortableMode::Also => {
            job.log(&format!("Creating the portable case: {} …", dir.display()));
            match &fall_dir {
                Some(fd) => {
                    // The new exhibit with the image of the run, the others with the image from
                    // fall.json, provided it can be opened without keys.
                    let id = case
                        .parent()
                        .and_then(|d| d.file_name())
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let mut others = vec![];
                    if let Ok(f) = flown6_case::fall::Fall::open(fd) {
                        for e in f.manifest.exhibits.iter().filter(|e| e.id != id) {
                            let Some(ip) = f.image_path(e).filter(|ip| ip.exists()) else {
                                continue;
                            };
                            match flown6_image::open_image(&ip) {
                                Ok(i) => others.push((e.id.clone(), i)),
                                Err(err) => job.log(&format!(
                                    "Note: exhibit {}: image not opened ({err}); media from the case folder only.",
                                    e.id
                                )),
                            }
                        }
                    }
                    let mut images: crate::portable::Images = others
                        .iter()
                        .map(|(k, v)| (k.clone(), v.as_ref()))
                        .collect();
                    if let Some(i) = image {
                        images.insert(id, i);
                    }
                    crate::portable::export_portable_fall(
                        fd,
                        &dir,
                        &images,
                        &opts,
                        Some(&job.cancel),
                        &mut |m| job.log(m),
                    )
                }
                None => crate::portable::export_portable(
                    case,
                    &dir,
                    image,
                    &opts,
                    Some(&job.cancel),
                    &mut |m| job.log(m),
                ),
            }
        }
    };
    match r {
        Ok(r) => {
            for w in &r.warnings {
                job.log(&format!("Warning: {w}"));
            }
            job.log(&format!(
                "Portable case: {} files, {} bytes → {}",
                r.files,
                r.bytes,
                dir.display()
            ));
            summary["portable"] = serde_json::to_value(&r).unwrap_or(J::Null);
            None
        }
        Err(e) => {
            let cancelled = job.cancel.load(Ordering::Relaxed);
            let (state, msg) = portable_failure(p.mode, cancelled, Some(&e.to_string()));
            job.log(&msg);
            summary["portable"] = json!({ "error": msg });
            Some((state, msg))
        }
    }
}

/// Content index of the case file a run writes (ADR 0067 addendum 2026-11-27, PROC-07). Into a
/// case (ADR 0033) the case index builds its own content index from the records of all exhibits
/// after the run, chunked and resumable, so the exhibit's case file leaves it out (the run is done
/// sooner); only an explicit "on" is kept. A single case file keeps the setting (automatic: from
/// 1,000,000 records, built in the run, cancellable within about a second).
fn run_content_index(into_case: bool, requested: Option<bool>) -> Option<bool> {
    if into_case {
        requested.filter(|on| *on).or(Some(false))
    } else {
        requested
    }
}

/// Records the executing node in `run.json` (ADR 0034). The case file stays unchanged.
fn add_execution(case: &FsPath, exec: J) -> Result<(), String> {
    let path = flown6_case::store::default_run_report(case);
    let b = std::fs::read(&path).map_err(|e| e.to_string())?;
    let mut v: J = serde_json::from_slice(&b).map_err(|e| e.to_string())?;
    v["execution"] = exec;
    let b = serde_json::to_vec_pretty(&v).map_err(|e| e.to_string())?;
    crate::launcher::write_atomic(&path, &b).map_err(|e| e.to_string())
}

/// Short form of `run.json` for the UI.
fn run_summary(report: &flown6_engine::RunReport) -> J {
    let v = serde_json::to_value(report).unwrap_or(J::Null);
    let mut hits: Vec<J> = v["results"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|r| r["rows"].as_u64().unwrap_or(0) > 0 || r["errors"].as_u64().unwrap_or(0) > 0)
                .map(|r| json!({ "id": r["id"], "rows": r["rows"], "errors": r["errors"], "status": r["status"] }))
                .collect()
        })
        .unwrap_or_default();
    hits.sort_by_key(|r| std::cmp::Reverse(r["rows"].as_u64().unwrap_or(0)));
    let uncovered: Vec<J> = report
        .results
        .iter()
        .flat_map(|r| {
            r.files.iter().filter_map(move |f| {
                let u = f.uncovered.as_ref()?;
                Some(json!({ "id": r.id, "path": f.path, "reason": u.reason }))
            })
        })
        .collect();
    let mut untouched: Vec<J> = v["untouched"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|g| json!({ "platform": g["platform"], "package": g["package"], "files": g["files"], "bytes": g["bytes"] }))
                .collect()
        })
        .unwrap_or_default();
    untouched.sort_by_key(|g| std::cmp::Reverse(g["files"].as_u64().unwrap_or(0)));
    let untouched_total = untouched.len();
    untouched.truncate(15);
    json!({
        "totals": v["totals"],
        "case": v["case"],
        "image": v["image"],
        // Check of the hashes stored in E01/AFF4 (only when asked for).
        "storedHashesCheck": v["image"]["stored_hashes_check"],
        "engineBuild": v["engine_build"],
        "hits": hits,
        "uncovered": uncovered,
        "untouched": untouched,
        "untouchedTotal": untouched_total,
        "carving": carving_summary(&v["image"]["carving"]),
        "problems": problems_summary(report),
    })
}

/// Errors of the run in compact form (ADR 0065): totals per kind and the five largest groups; everything
/// else is in `errors.jsonl`.
fn problems_summary(report: &flown6_engine::RunReport) -> J {
    let s = flown6_engine::problems(report).summary();
    let mut groups = s.groups.clone();
    groups.sort_by_key(|g| std::cmp::Reverse(g.count));
    groups.truncate(5);
    json!({ "total": s.total, "byKind": s.by_kind, "top": groups })
}

/// Carving figures from `run.json` › `image.carving` (ADR 0028); `null` if the run ran without carving.
/// `byType`: finds per extension, most frequent first; `skipped`: file systems not searched.
fn carving_summary(c: &J) -> J {
    if !c.is_object() {
        return J::Null;
    }
    let mut by_type: Vec<(String, u64)> = c["by_type"]
        .as_object()
        .map(|m| {
            m.iter()
                .map(|(k, v)| (k.clone(), v.as_u64().unwrap_or(0)))
                .collect()
        })
        .unwrap_or_default();
    by_type.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    json!({
        "files": c["files"].as_u64().unwrap_or(0),
        "fragmentFiles": c["fragment_files"].as_u64().unwrap_or(0),
        "fragments": c["fragments"].as_bool().unwrap_or(false),
        "scannedBytes": c["scanned_bytes"].as_u64().unwrap_or(0),
        "byType": by_type.iter().map(|(k, n)| json!({ "type": k, "count": n })).collect::<Vec<_>>(),
        "skipped": c["skipped"].as_array().cloned().unwrap_or_default(),
        // Headers of virtual disks in unallocated space (ADR 0038).
        "diskHeaders": c["disk_headers"].as_array().map(|a| a.iter().map(|d| json!({
            "format": d["format"],
            "location": d["location"],
            "offset": d["offset"],
            "diskSize": d["disk_size"],
            "complete": d["complete"].as_bool().unwrap_or(false),
            "uuid": d["uuid"],
        })).collect::<Vec<_>>()).unwrap_or_default(),
    })
}

#[derive(Deserialize)]
struct Since {
    #[serde(default)]
    since: usize,
}

fn job_of(h: &HubRef, id: u64) -> ApiResult<Arc<Job>> {
    h.jobs
        .map
        .lock()
        .map_err(|_| internal("Internal lock error"))?
        .get(&id)
        .cloned()
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Unknown run".into()))
}

async fn job_status(
    State(h): State<HubRef>,
    Path(id): Path<u64>,
    Query(q): Query<Since>,
) -> ApiResult<Json<J>> {
    let job = job_of(&h, id)?;
    let i = job
        .inner
        .lock()
        .map_err(|_| internal("Internal lock error"))?;
    let total = i.dropped + i.log.len();
    let from = q.since.max(i.dropped).min(total) - i.dropped;
    Ok(Json(json!({
        "id": id,
        "status": i.status,
        "case": i.case.display().to_string(),
        "image": i.image.display().to_string(),
        "startedMs": i.started_ms,
        "finishedMs": i.finished_ms,
        "log": &i.log[from..],
        "next": total,
        "phase": i.live.phase,
        "step": i.live.step,
        "percent": i.live.progress.percent,
        "summary": i.summary,
        "error": i.error,
        "priority": PRIORITIES[i.priority as usize],
        "queuedMs": i.queued_ms,
        "submittedBy": i.submitted_by,
        "runId": i.run_id,
        "batch": i.batch,
    })))
}

async fn cancel_job(
    State(h): State<HubRef>,
    Path(id): Path<u64>,
    remote: Option<axum::Extension<crate::launcher::RemoteUser>>,
) -> ApiResult<StatusCode> {
    let by = submitter(&h, remote.map(|e| e.0));
    // Removing the reserved folder and rewriting `queue.json` touch the disk (possibly a share).
    blocking(move || {
        let job = job_of(&h, id)?;
        let batch = job.with(|i| i.batch.clone());
        let r = cancel_one(&h, &job, &by);
        // A batch whose last running exhibit was removed from the queue: its index is due now.
        if let Some(b) = batch {
            let h = h.clone();
            std::thread::spawn(move || finish_batch(&h, &b));
        }
        r
    })
    .await
}

/// Cancels a job: a waiting one drops out of the queue, a running one is asked to stop.
fn cancel_one(h: &HubRef, job: &Arc<Job>, by: &J) -> ApiResult<StatusCode> {
    let r = cancel_quietly(h, job, Some(by));
    if r.as_ref().is_ok_and(|removed| *removed) {
        save_queue(h);
    }
    r.map(|_| StatusCode::NO_CONTENT)
}

/// [`cancel_one`] without writing `queue.json`; `Ok(true)`: the job was removed from the queue
/// (the caller saves it, once for many jobs).
/// `by`: who asked ([`submitter`]), recorded in the job's history, its log and the status file
/// (ADR 0034: every change is recorded with orchestrator and user); `None`: the program itself.
fn cancel_quietly(h: &HubRef, job: &Arc<Job>, by: Option<&J>) -> ApiResult<bool> {
    let id = job.id;
    let who = by.map(who_label);
    if let Some(by) = by {
        job.with(|i| {
            if i.cancelled_by.is_none() && matches!(i.status, "queued" | "running") {
                i.history.push(json!({
                    "ms": crate::time::now_ms(),
                    "by": by,
                    "action": "cancel",
                }));
                i.cancelled_by = Some(by.clone());
            }
        });
    }
    // If the job is still waiting, it simply drops out of the queue.
    let removed = {
        let mut w = h.jobs.waiting.lock().unwrap_or_else(|e| e.into_inner());
        w.iter().position(|x| x.job.id == id).map(|p| w.remove(p))
    };
    if let Some(x) = removed {
        // Reserved exhibit folder (only if it is empty). Without a case the folder is the
        // destination folder chosen by the user: it stays, even if empty.
        if !x.request["fall"].is_null()
            && let Some(d) = job.with(|i| i.case.parent().map(FsPath::to_path_buf))
        {
            let _ = std::fs::remove_dir(d);
        }
        job.log(&match &who {
            Some(w) => format!("Removed from the queue by {w}."),
            None => "Removed from the queue.".into(),
        });
        job.finish("cancelled", None, None);
        // A status file as for a run, so the cancelled job shows among the recently finished
        // ones (with who cancelled it) instead of vanishing without a trace.
        if by.is_some() {
            let (image, case) = job.with(|i| (i.image.clone(), i.case.clone()));
            let config = crate::launcher::config_dir(&h.base);
            let tracker = crate::runs::Tracker::start(
                config.as_deref(),
                "processing",
                &image.display().to_string(),
                (!case.as_os_str().is_empty())
                    .then(|| case.display().to_string())
                    .as_deref(),
            );
            tracker.cancelled_by(by.cloned());
            tracker.finish("cancelled", None, None, None);
        }
        return Ok(true);
    }
    job.cancel.store(true, Ordering::Relaxed);
    job.log(&match &who {
        Some(w) => format!("Cancellation requested by {w} …"),
        None => "Cancellation requested …".into(),
    });
    Ok(false)
}

/// `user` or `user@orchestrator` of a [`submitter`] value, for log lines.
fn who_label(by: &J) -> String {
    let user = by["user"].as_str().unwrap_or("?");
    match by["orchestrator"].as_str() {
        Some(o) if !o.is_empty() => format!("{user}@{o}"),
        _ => user.to_string(),
    }
}

#[derive(Deserialize)]
struct PriorityRequest {
    priority: String,
}

/// Change the priority of a waiting job (ADR 0034: every paired orchestrator may do that);
/// who did it is recorded in the job.
async fn set_priority(
    State(h): State<HubRef>,
    Path(id): Path<u64>,
    remote: Option<axum::Extension<crate::launcher::RemoteUser>>,
    Json(req): Json<PriorityRequest>,
) -> ApiResult<Json<J>> {
    let p = priority_of(Some(&req.priority))
        .ok_or_else(|| ApiError::bad("Unknown priority (low, normal, high, urgent)"))?;
    let job = job_of(&h, id)?;
    if job.status() != "queued" {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "Only waiting jobs can be reprioritised".into(),
        ));
    }
    let by = submitter(&h, remote.map(|e| e.0));
    job.with(|i| {
        if i.priority != p {
            i.history.push(json!({
                "ms": crate::time::now_ms(),
                "by": by,
                "from": PRIORITIES[i.priority as usize],
                "to": PRIORITIES[p as usize],
            }));
            i.priority = p;
        }
    });
    job.log(&format!("Priority: {}", PRIORITIES[p as usize]));
    let brief = job.brief();
    blocking(move || {
        save_queue(&h);
        Ok(Json(brief))
    })
    .await
}

/// Is `out` (need not exist yet) inside an image that is a folder?
fn inside_dir_image(image: &FsPath, out: &FsPath) -> bool {
    if !image.is_dir() {
        return false;
    }
    let Ok(image) = std::fs::canonicalize(image) else {
        return false;
    };
    let abs = std::path::absolute(out).unwrap_or_else(|_| out.to_path_buf());
    let mut dir = abs.parent();
    while let Some(d) = dir {
        if let Ok(c) = std::fs::canonicalize(d) {
            return c.starts_with(&image);
        }
        dir = d.parent();
    }
    false
}

// ------------------------------------------------------------------ Batch: several exhibits at once

/// Several exhibits into one case at once: the case is created (or opened) first, all exhibit
/// identifiers are reserved, the runs go one after another (by default) and the case index is
/// built once after the last one instead of after every exhibit.
struct Batch {
    fall: PathBuf,
    name: String,
    members: Vec<BatchMember>,
    /// All members are submitted: only then may the last one to finish build the index.
    sealed: bool,
    index: BatchIndex,
    created_ms: i64,
}

struct BatchMember {
    job: u64,
    exhibit: String,
    name: String,
}

struct BatchIndex {
    /// `waiting`, `running`, `done`, `failed` or `caseNode` (another computer keeps the index).
    state: &'static str,
    step: String,
    error: Option<String>,
    report: Option<J>,
    started_ms: Option<i64>,
    finished_ms: Option<i64>,
}

/// At most this many batches stay in the list of this process (the oldest finished ones go).
const MAX_BATCHES: usize = 50;

/// One exhibit of a batch: image and what belongs to it alone (keys, platforms, identifier).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BatchExhibit {
    image: String,
    #[serde(default)]
    exhibit_id: Option<String>,
    #[serde(default)]
    exhibit_name: Option<String>,
    #[serde(default)]
    unlock: Vec<String>,
    #[serde(default)]
    key_files: Vec<KeyFileRequest>,
    /// Platforms of this exhibit; missing = those of the batch.
    #[serde(default)]
    platforms: Option<Vec<String>>,
}

async fn start_batch(
    State(h): State<HubRef>,
    remote: Option<axum::Extension<crate::launcher::RemoteUser>>,
    Json(raw): Json<J>,
) -> ApiResult<Response> {
    let raw = if remote.is_some() {
        from_orchestrator(raw)
    } else {
        raw
    };
    let prio = priority_of(raw["priority"].as_str())
        .ok_or_else(|| ApiError::bad("Unknown priority (low, normal, high, urgent)"))?;
    let by = submitter(&h, remote.map(|e| e.0));
    let r = blocking(move || Ok(submit_batch(&h, raw, prio, by))).await?;
    Ok(match r {
        Ok(v) => Json(v).into_response(),
        Err((status, v)) => (status, Json(v)).into_response(),
    })
}

fn batch_id() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    format!(
        "b{:x}-{:x}-{}",
        crate::time::now_ms(),
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    )
}

/// Removes the empty case a batch has just created when none of its runs could be queued: only the
/// files [`flown6_case::fall::Fall::create`] writes, and only while no exhibit folder is left (a
/// run that already started keeps the case). `new_dir`: the folder itself was created with it.
fn discard_new_case(dir: &FsPath, new_dir: bool) {
    use flown6_case::fall::{EXHIBITS, Fall, LOCK, MANIFEST, NOTES};
    if !Fall::open(dir).is_ok_and(|f| f.manifest.exhibits.is_empty()) {
        return;
    }
    let exhibits = dir.join(EXHIBITS);
    if exhibits.exists() && std::fs::remove_dir(&exhibits).is_err() {
        return;
    }
    for sfx in ["", "-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(dir.join(format!("{NOTES}{sfx}")));
    }
    for f in [MANIFEST, LOCK] {
        let _ = std::fs::remove_file(dir.join(f));
    }
    if new_dir {
        let _ = std::fs::remove_dir(dir);
    }
}

/// Checks a batch, creates or opens the case, reserves the exhibits and queues one run per
/// exhibit. Everything that a single run would refuse is checked for all exhibits before
/// anything is created.
fn submit_batch(h: &HubRef, raw: J, priority: u8, by: J) -> Result<J, (StatusCode, J)> {
    let exhibits: Vec<BatchExhibit> = serde_json::from_value(raw["exhibits"].clone())
        .map_err(|e| bad(format!("Invalid batch: {e}")))?;
    if exhibits.is_empty() {
        return Err(bad("No exhibits in the batch"));
    }
    let target: FallTarget = serde_json::from_value(raw["fall"].clone())
        .map_err(|e| bad(format!("Invalid case: {e}")))?;
    if target.dir.trim().is_empty() {
        return Err(bad("Case folder missing"));
    }
    if !raw["portable"].is_null() {
        return Err(bad(
            "With several exhibits the portable case is created afterwards (“Hand over …” in the case list).",
        ));
    }
    if !raw["preview"].as_array().is_none_or(Vec::is_empty) {
        return Err(bad("A preview cannot be part of a batch"));
    }
    let sequential = raw["sequential"].as_bool().unwrap_or(true);
    let dir = crate::launcher::user_path(&target.dir);
    let allow_same_image = target.allow_same_image;

    // Every exhibit as a single run would check it, before anything is created.
    let mut seen: Vec<PathBuf> = vec![];
    for (n, e) in exhibits.iter().enumerate() {
        let nr = n + 1;
        let image = crate::launcher::user_path(&e.image);
        if e.image.trim().is_empty() || !image.exists() {
            return Err(bad(format!(
                "Exhibit {nr}: image not found: {}",
                image.display()
            )));
        }
        let canon = image.canonicalize().unwrap_or_else(|_| image.clone());
        if seen.contains(&canon) {
            return Err(bad(format!(
                "Exhibit {nr}: the image {} is in the batch twice",
                image.display()
            )));
        }
        seen.push(canon);
        if !target.create
            && !allow_same_image
            && let Some((other, name)) = exhibit_with_image(&dir, &image)
        {
            let (status, mut v) = same_image_error(&image, &other, &name);
            v["error"] = json!(format!(
                "Exhibit {nr}: {}",
                v["error"].as_str().unwrap_or("")
            ));
            return Err((status, v));
        }
        if inside_dir_image(&image, &dir.join(flown6_case::fall::EXHIBITS)) {
            return Err(bad(format!(
                "Exhibit {nr}: the case folder is inside the image folder {}. Please choose a folder outside it.",
                image.display()
            )));
        }
        parse_keys(&e.unlock)
            .map_err(|x| (x.0, json!({ "error": format!("Exhibit {nr}: {}", x.1) })))?;
        for k in &e.key_files {
            if !crate::launcher::user_path(&k.path).is_file() {
                return Err(bad(format!(
                    "Exhibit {nr}: {} not found: {}",
                    if k.kind == KeyKind::Keystore {
                        "Keystore"
                    } else {
                        "Keychain"
                    },
                    k.path.trim()
                )));
            }
        }
        if let Some(id) = e
            .exhibit_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            flown6_case::fall::check_exhibit_id(id)
                .map_err(|x| bad(format!("Exhibit {nr}: {x}")))?;
        }
    }

    // Errors every run of the batch would have: found before the case is created.
    for (n, e) in exhibits.iter().enumerate() {
        let id = |x: &BatchExhibit| x.exhibit_id.as_deref().map(str::trim).map(str::to_string);
        if let Some(own) = id(e).filter(|s| !s.is_empty())
            && exhibits[..n]
                .iter()
                .any(|x| id(x).is_some_and(|o| o.eq_ignore_ascii_case(&own)))
        {
            return Err(bad(format!("The identifier “{own}” is given twice")));
        }
    }
    match h.catalog_root(raw["catalog"].as_str()) {
        None => {
            return Err(bad(
                "No catalog found – please choose the catalog directory.",
            ));
        }
        Some(root) if !flown6_catalog::pack::is_catalog(&root) => {
            return Err(bad(format!(
                "Not a catalog (folder descriptions/ is missing): {}",
                root.display()
            )));
        }
        Some(_) => {}
    }

    // The case: created now (the runs add to it), or the existing one.
    let new_dir = !dir.exists();
    let mut fall = if target.create {
        if flown6_case::fall::is_fall(&dir) {
            return Err(bad(format!("There is already a case in {}", dir.display())));
        }
        let name = target.name.as_deref().map(str::trim).unwrap_or("");
        if name.is_empty() {
            return Err(bad("The case name is missing"));
        }
        let mut f = flown6_case::fall::Fall::create(&dir, name, target.reference.as_deref())
            .map_err(|e| bad(e.to_string()))?;
        if let Some(cn) = &target.case_node {
            f.set_case_node(Some(flown6_case::fall::CaseNode::new(&cn.id, &cn.name)))
                .map_err(|e| {
                    discard_new_case(&dir, new_dir);
                    bad(e.to_string())
                })?;
        }
        f
    } else {
        flown6_case::fall::Fall::open(&dir).map_err(|e| bad(e.to_string()))?
    };
    let wanted: Vec<Option<String>> = exhibits.iter().map(|e| e.exhibit_id.clone()).collect();
    let ids = fall.reserve_exhibits(&wanted).map_err(|e| {
        if target.create {
            discard_new_case(&dir, new_dir);
        }
        bad(e.to_string())
    })?;

    let id = batch_id();
    {
        let mut b = h.jobs.batches.lock().unwrap_or_else(|e| e.into_inner());
        // Keep the list short: the oldest finished batches go.
        while b.len() >= MAX_BATCHES {
            let Some(old) = b
                .iter()
                .filter(|(_, x)| matches!(x.index.state, "done" | "failed" | "caseNode"))
                .min_by_key(|(_, x)| x.created_ms)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            b.remove(&old);
        }
        b.insert(
            id.clone(),
            Batch {
                fall: dir.clone(),
                name: fall.manifest.name.clone(),
                members: vec![],
                sealed: false,
                index: BatchIndex {
                    state: "waiting",
                    step: String::new(),
                    error: None,
                    report: None,
                    started_ms: None,
                    finished_ms: None,
                },
                created_ms: crate::time::now_ms(),
            },
        );
    }

    let mut previous: Option<u64> = None;
    let mut jobs: Vec<J> = vec![];
    for (n, (e, exhibit)) in exhibits.iter().zip(&ids).enumerate() {
        let name = batch_exhibit_name(e, exhibit);
        let mut r = raw.clone();
        if let Some(o) = r.as_object_mut() {
            for k in ["exhibits", "sequential", "portable", "preview", "overwrite"] {
                o.remove(k);
            }
            o.insert("image".into(), json!(e.image));
            o.insert("outDir".into(), json!(""));
            o.insert("unlock".into(), json!(e.unlock));
            o.insert(
                "keyFiles".into(),
                json!(
                    e.key_files
                        .iter()
                        .map(|k| json!({ "kind": k.kind, "path": k.path }))
                        .collect::<Vec<_>>()
                ),
            );
            if let Some(p) = &e.platforms {
                o.insert("platforms".into(), json!(p));
            }
            o.insert(
                "fall".into(),
                json!({
                    "dir": target.dir,
                    "create": false,
                    "exhibitId": exhibit,
                    "exhibitName": name,
                    "deferIndex": true,
                    "batch": id,
                    // Checked for the whole batch above.
                    "allowSameImage": true,
                }),
            );
        }
        let after = if sequential { previous } else { None };
        match submit_with(h, r, priority, Some(by.clone()), None, after) {
            Ok(v) => {
                let job = v["id"].as_u64().unwrap_or_default();
                previous = Some(job);
                if let Ok(mut b) = h.jobs.batches.lock()
                    && let Some(x) = b.get_mut(&id)
                {
                    x.members.push(BatchMember {
                        job,
                        exhibit: exhibit.clone(),
                        name: name.clone(),
                    });
                }
                jobs.push(json!({ "id": job, "exhibitId": exhibit, "exhibitName": name, "image": e.image }));
            }
            Err((status, v)) => {
                // Nothing half: the runs already queued are cancelled, the folders released.
                let members: Vec<u64> = h
                    .jobs
                    .batches
                    .lock()
                    .ok()
                    .and_then(|mut b| b.remove(&id))
                    .map(|x| x.members.iter().map(|m| m.job).collect())
                    .unwrap_or_default();
                for m in members {
                    if let Ok(j) = job_of(h, m) {
                        let _ = cancel_quietly(h, &j, None);
                    }
                }
                save_queue(h);
                for later in &ids[n..] {
                    let _ = std::fs::remove_dir(fall.exhibit_dir(later));
                }
                // The case this call created goes too: otherwise the corrected batch is refused
                // with "There is already a case".
                if target.create {
                    discard_new_case(&dir, new_dir);
                }
                let msg = v["error"].as_str().unwrap_or("?").to_string();
                return Err((
                    status,
                    json!({ "error": format!("Exhibit {exhibit}: {msg}"), "code": v["code"] }),
                ));
            }
        }
    }
    if let Ok(mut b) = h.jobs.batches.lock()
        && let Some(x) = b.get_mut(&id)
    {
        x.sealed = true;
    }
    #[cfg(feature = "flow")]
    crate::net::casenode::register_if_mine(h, &dir);
    // All runs may already be over (e.g. images that cannot be read).
    {
        let h = h.clone();
        let id = id.clone();
        std::thread::spawn(move || finish_batch(&h, &id));
    }
    Ok(json!({
        "batch": id,
        "fall": dir.display().to_string(),
        "name": fall.manifest.name,
        "jobs": jobs,
    }))
}

/// Name of a batch exhibit as the run will use it: the given name, else the image's file name.
fn batch_exhibit_name(e: &BatchExhibit, exhibit: &str) -> String {
    e.exhibit_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            crate::launcher::user_path(&e.image)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| exhibit.to_string())
        })
}

/// After a member of a batch ended: if it was the last one, build the case index once. Runs in
/// the thread of the run that ended last.
fn finish_batch(h: &HubRef, id: &str) {
    let dir = {
        let mut b = h.jobs.batches.lock().unwrap_or_else(|e| e.into_inner());
        let Some(batch) = b.get_mut(id) else { return };
        if !batch.sealed || batch.index.state != "waiting" {
            return;
        }
        let busy = batch
            .members
            .iter()
            .any(|m| job_of(h, m.job).is_ok_and(|j| matches!(j.status(), "running" | "queued")));
        if busy {
            return;
        }
        batch.index.state = "running";
        batch.index.started_ms = Some(crate::time::now_ms());
        batch.fall.clone()
    };
    let set = |f: &mut dyn FnMut(&mut BatchIndex)| {
        if let Ok(mut b) = h.jobs.batches.lock()
            && let Some(x) = b.get_mut(id)
        {
            f(&mut x.index);
        }
    };
    let result = (|| -> Result<(&'static str, J), String> {
        let f = flown6_case::fall::Fall::open(&dir).map_err(|e| e.to_string())?;
        // Another computer keeps this case (ADR 0034): it takes in the exhibits and builds the index.
        if let Some(cn) = &f.manifest.case_node {
            let me = h.run_context(&dir).self_node.map(|s| s.0);
            if me.as_deref() != Some(cn.id.as_str()) {
                return Ok(("caseNode", json!({ "caseNode": cn.name })));
            }
        }
        let r = f
            .build_index(&mut |m| set(&mut |x| x.step = m.to_string()))
            .map_err(|e| e.to_string())?;
        #[allow(unused_mut)]
        let mut report = serde_json::to_value(&r).unwrap_or(J::Null);
        // Embeddings for the case (ADR 0080) when its exhibits got some in this batch or the
        // settings ask for them after every run.
        #[cfg(feature = "ai")]
        {
            let ctx = h.run_context(&dir);
            let s = flown6_ai::settings::AiSettings::read(ctx.config_dir.as_deref());
            let exhibits_have = flown6_ai::embed::target(&dir).is_ok_and(|t| !t.reuse.is_empty());
            if s.embeddings_active() && (s.embeddings.after_processing || exhibits_have) {
                let never = std::sync::atomic::AtomicBool::new(false);
                report["embed"] = embed_path(
                    &dir,
                    &s,
                    &local_author(h),
                    // Approved when the runs of the batch added their exhibits to the case.
                    None,
                    &never,
                    &mut |m| set(&mut |x| x.step = m.to_string()),
                    &mut |_| {},
                );
            }
        }
        Ok(("done", report))
    })();
    set(&mut |x| {
        match &result {
            Ok((state, report)) => {
                x.state = state;
                x.report = Some(report.clone());
            }
            Err(e) => {
                x.state = "failed";
                x.error = Some(e.clone());
            }
        }
        x.step.clear();
        x.finished_ms = Some(crate::time::now_ms());
    });
}

/// State of a batch: its runs (short form with exhibit) and the case index.
async fn batch_status(State(h): State<HubRef>, Path(id): Path<String>) -> ApiResult<Json<J>> {
    let b = h
        .jobs
        .batches
        .lock()
        .map_err(|_| internal("Internal lock error"))?;
    let batch = b
        .get(&id)
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Unknown batch".into()))?;
    let members: Vec<J> = batch
        .members
        .iter()
        .map(|m| {
            let mut v = job_of(&h, m.job)
                .map(|j| {
                    let mut v = j.brief();
                    j.with(|i| {
                        v["step"] = json!(i.live.step);
                        v["artifacts"] = i
                            .summary
                            .as_ref()
                            .map(|s| s["totals"]["artifacts"].clone())
                            .unwrap_or(J::Null);
                        v["lastLog"] = json!(i.log.last());
                        // Notices of the image access: the exhibit was not read completely.
                        if let Some(s) = &i.summary {
                            v["imageWarnings"] = s["image"]["warnings"].clone();
                            v["imageFiles"] = s["image"]["files"].clone();
                        }
                    });
                    v
                })
                .unwrap_or_else(|_| json!({ "id": m.job, "status": "interrupted" }));
            v["exhibitId"] = json!(m.exhibit);
            v["exhibitName"] = json!(m.name);
            v
        })
        .collect();
    let running = members
        .iter()
        .any(|m| matches!(m["status"].as_str(), Some("running" | "queued")));
    let x = &batch.index;
    let done = !running && batch.sealed && !matches!(x.state, "waiting" | "running");
    Ok(Json(json!({
        "id": id,
        "fall": batch.fall.display().to_string(),
        "name": batch.name,
        "jobs": members,
        "index": {
            "state": x.state,
            "step": x.step,
            "error": x.error,
            "report": x.report,
            "startedMs": x.started_ms,
            "finishedMs": x.finished_ms,
        },
        "done": done,
    })))
}

/// Cancels every run of a batch that has not ended yet; the exhibits already processed stay in
/// the case and the case index is built for them.
async fn cancel_batch(
    State(h): State<HubRef>,
    Path(id): Path<String>,
    remote: Option<axum::Extension<crate::launcher::RemoteUser>>,
) -> ApiResult<StatusCode> {
    let by = submitter(&h, remote.map(|e| e.0));
    let members: Vec<u64> = h
        .jobs
        .batches
        .lock()
        .map_err(|_| internal("Internal lock error"))?
        .get(&id)
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Unknown batch".into()))?
        .members
        .iter()
        .map(|m| m.job)
        .collect();
    blocking(move || {
        // The waiting ones first: otherwise one of them would start as soon as the running one
        // stops. `queue.json` is written once for the whole batch, not once per exhibit.
        let jobs: Vec<Arc<Job>> = members.iter().filter_map(|m| job_of(&h, *m).ok()).collect();
        let mut removed = false;
        for j in jobs.iter().filter(|j| j.status() == "queued") {
            removed |= cancel_quietly(&h, j, Some(&by)).unwrap_or(false);
        }
        for j in jobs.iter().filter(|j| j.status() == "running") {
            let _ = cancel_quietly(&h, j, Some(&by));
        }
        if removed {
            save_queue(&h);
        }
        let hub = h.clone();
        std::thread::spawn(move || finish_batch(&hub, &id));
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Into a case the exhibit's case file gets no content index unless asked for; a single case
    /// file keeps the setting.
    #[test]
    fn content_index_of_runs_into_a_case() {
        assert_eq!(run_content_index(true, None), Some(false));
        assert_eq!(run_content_index(true, Some(false)), Some(false));
        assert_eq!(run_content_index(true, Some(true)), Some(true));
        assert_eq!(run_content_index(false, None), None);
        assert_eq!(run_content_index(false, Some(true)), Some(true));
    }

    /// Consent counts for the hosts the person was shown; a node with another service sends nothing.
    #[cfg(feature = "ai")]
    #[test]
    fn enrichment_consent_covers_only_the_approved_hosts() {
        let l = |x: &[&str]| x.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(check_approved_hosts(&l(&["api.a.com"]), &l(&["API.a.com"]), false).is_ok());
        assert!(check_approved_hosts(&[], &l(&["api.a.com"]), false).is_ok());
        assert!(check_approved_hosts(&[], &[], true).is_ok());
        let e = check_approved_hosts(&l(&["api.a.com", "api.b.com"]), &l(&["api.a.com"]), false)
            .expect_err("b was not approved");
        assert!(
            e.contains("api.b.com") && e.contains("nothing was sent"),
            "{e}"
        );
        // An orchestrator's approval does not get here; the message says where it can be given.
        let raw = from_orchestrator(json!({
            "image": "x", "enrichCloudHosts": ["api.a.com"], "embedCloudHosts": ["api.a.com"],
            "byOrchestrator": false,
        }));
        assert_eq!(raw, json!({ "image": "x", "byOrchestrator": true }));
        let e = check_approved_hosts(&l(&["api.a.com"]), &[], true).expect_err("not approved");
        assert!(e.contains("person at that computer"), "{e}");
    }

    /// "Portable case only" without a package is never `done`; next to a case it is reported.
    #[test]
    fn a_missing_package_decides_the_state_of_the_run() {
        use PortableMode::{Also, Only};
        assert_eq!(portable_failure(Only, true, None).0, "cancelled");
        assert_eq!(portable_failure(Only, true, Some("x")).0, "cancelled");
        let (state, msg) = portable_failure(Only, false, Some("disk full"));
        assert_eq!(state, "failed");
        assert!(msg.contains("disk full"));
        let (state, before) = portable_failure(Also, true, None);
        assert_eq!(state, "done");
        assert_ne!(before, portable_failure(Also, true, Some("x")).1);
    }

    /// A case a refused batch created is removed again – but nothing else.
    #[test]
    fn refused_batch_leaves_no_empty_case() {
        use flown6_case::fall::{EXHIBITS, Fall, MANIFEST};
        let d = tempfile::tempdir().expect("test");
        let dir = d.path().join("Fall");
        let mut f = Fall::create(&dir, "Fall", None).expect("test");
        f.reserve_exhibits(&[None]).expect("test");
        drop(f);
        // A reserved folder (a run may be using it) keeps the case.
        discard_new_case(&dir, true);
        assert!(dir.join(MANIFEST).is_file());
        std::fs::remove_dir(dir.join(EXHIBITS).join("A1")).expect("test");
        discard_new_case(&dir, true);
        assert!(!dir.exists());
        // A folder that was there before stays, with its files.
        std::fs::create_dir_all(&dir).expect("test");
        std::fs::write(dir.join("mine.txt"), b"x").expect("test");
        Fall::create(&dir, "Fall", None).expect("test");
        discard_new_case(&dir, false);
        let left: Vec<_> = std::fs::read_dir(&dir)
            .expect("test")
            .filter_map(|e| e.ok().map(|e| e.file_name()))
            .collect();
        assert_eq!(left, ["mine.txt"]);
    }

    /// A cancelled or failed run into a case leaves no orphan exhibit folder (it would block
    /// "New case" and break "Add to case"); a registered exhibit is never touched.
    #[test]
    fn unregistered_exhibit_is_discarded_completely() {
        let d = tempfile::tempdir().expect("test");
        let fall = d.path().join("Fall");
        let a1 = fall.join(flown6_case::fall::EXHIBITS).join("A1");
        std::fs::create_dir_all(a1.join("case.media/ab")).expect("test");
        let case = a1.join("case.db");
        for f in [
            "case.db",
            "case.db-wal",
            "run.json",
            "errors.jsonl",
            "case.media.zip",
        ] {
            std::fs::write(a1.join(f), b"x").expect("test");
        }
        std::fs::write(a1.join("case.media/ab/abcd"), b"m").expect("test");
        // The new case was not created yet (cancelled before the exhibit step).
        assert!(discard_unregistered_exhibit(&case));
        assert!(!a1.exists());

        // An unknown file keeps the folder (only the run's own names are removed).
        std::fs::create_dir_all(&a1).expect("test");
        std::fs::write(&case, b"x").expect("test");
        std::fs::write(a1.join("notes.txt"), b"mine").expect("test");
        assert!(discard_unregistered_exhibit(&case));
        assert!(!case.exists());
        assert!(a1.join("notes.txt").is_file());
        std::fs::remove_file(a1.join("notes.txt")).expect("test");

        // Reserved for the case node of the case: stays.
        std::fs::write(&case, b"x").expect("test");
        std::fs::write(a1.join(flown6_case::fall::PENDING), b"{}").expect("test");
        assert!(!discard_unregistered_exhibit(&case));
        assert!(case.is_file());
        std::fs::remove_file(a1.join(flown6_case::fall::PENDING)).expect("test");

        // An existing case whose fall.json cannot be read: nothing is removed.
        std::fs::write(fall.join(flown6_case::fall::MANIFEST), b"{broken").expect("test");
        assert!(!discard_unregistered_exhibit(&case));
        assert!(case.is_file());
    }

    fn key(priority: u8, queued_ms: i64, id: u64, who: &str) -> QueueKey {
        QueueKey {
            priority,
            queued_ms,
            id,
            who: who.into(),
        }
    }

    /// Queue (ADR 0034): higher priority first; with equal priority the one queued earlier.
    #[test]
    fn queue_order_prefers_priority_then_age() {
        let keys = [
            key(NORMAL, 10, 1, "a"),
            key(3, 30, 2, "a"),
            key(NORMAL, 5, 3, "a"),
            key(0, 1, 4, "a"),
        ];
        let order = fair_order(&keys, &Default::default());
        let ids: Vec<u64> = order.iter().map(|&i| keys[i].id).collect();
        assert_eq!(ids, vec![2, 3, 1, 4]);
        assert_eq!(priority_of(None), Some(NORMAL));
        assert_eq!(priority_of(Some("urgent")), Some(3));
        assert_eq!(priority_of(Some("sofort")), None);
    }

    /// Two submitters at the same priority take turns; each one's batch keeps its order, and a
    /// higher priority still goes first.
    #[test]
    fn queue_takes_turns_between_submitters() {
        // A submits a batch of five at t=0..4, B two jobs later (t=10, 11), C one urgent job.
        let mut keys: Vec<QueueKey> = (0..5).map(|n| key(NORMAL, n, n as u64 + 1, "A")).collect();
        keys.push(key(NORMAL, 10, 6, "B"));
        keys.push(key(NORMAL, 11, 7, "B"));
        keys.push(key(3, 20, 8, "C"));
        let ids = |running: &std::collections::HashMap<String, usize>| -> Vec<u64> {
            fair_order(&keys, running)
                .iter()
                .map(|&i| keys[i].id)
                .collect()
        };
        assert_eq!(ids(&Default::default()), vec![8, 1, 6, 2, 7, 3, 4, 5]);
        // A already has two runs going: B's jobs come first.
        let running = [("A".to_string(), 2)].into_iter().collect();
        assert_eq!(ids(&running), vec![8, 6, 7, 1, 2, 3, 4, 5]);
    }

    /// A node with automatic slots uses the automatic limit of the machine, not the local
    /// choice; a node with a number uses that number; without network mode the local choice
    /// applies.
    #[test]
    fn node_slots_follow_the_machine_when_automatic() {
        let tmp = tempfile::tempdir().expect("tmp");
        std::fs::write(
            tmp.path().join("processing.json"),
            br#"{ "parallelRuns": 3 }"#,
        )
        .expect("write");
        let h = crate::launcher::Hub::new(crate::ViewOptions {
            app: crate::App::Viewer,
            config_dir: Some(tmp.path().to_path_buf()),
            no_open: true,
            ..Default::default()
        })
        .expect("hub");
        assert_eq!(effective_slots(&h, 0), 3, "local choice");
        assert_eq!(node_slots(&h), 0, "not a node");
        h.jobs.slots.store(5, Ordering::SeqCst);
        assert_eq!(effective_slots(&h, 0), 5);
        assert_eq!(node_slots(&h), 5);
        h.jobs.slots.store(NODE_AUTO, Ordering::SeqCst);
        let n = effective_slots(&h, 0);
        assert_eq!(n, h.jobs.auto.load(Ordering::SeqCst) as usize);
        assert!((1..=MAX_AUTO_RUNS).contains(&n), "{n}");
        // While runs are going, the measurement taken before them stays (no re-measuring).
        h.jobs.auto.store(7, Ordering::SeqCst);
        assert_eq!(effective_slots(&h, 2), 7);
    }

    /// The automatic limit follows cores and memory; threads are shared, but not below the minimum.
    #[test]
    fn parallel_runs_follow_the_machine() {
        const G: u64 = 1 << 30;
        assert_eq!(auto_parallel_runs(1, Some(64 * G)), 1);
        assert_eq!(auto_parallel_runs(4, Some(64 * G)), 1);
        assert_eq!(auto_parallel_runs(8, Some(16 * G)), 2);
        assert_eq!(auto_parallel_runs(32, Some(46 * G)), 8);
        assert_eq!(auto_parallel_runs(32, Some(10 * G)), 2);
        assert_eq!(auto_parallel_runs(32, Some(2 * G)), 1);
        assert_eq!(auto_parallel_runs(128, Some(512 * G)), MAX_AUTO_RUNS);
        assert_eq!(auto_parallel_runs(32, None), 2);
        assert_eq!(threads_per_run(28, 1), 28);
        assert_eq!(threads_per_run(28, 2), 14);
        assert_eq!(threads_per_run(28, 8), 4);
        assert_eq!(threads_per_run(2, 4), 2);
        assert_eq!(parse_parallel_runs(&json!("auto")), Some(0));
        assert_eq!(parse_parallel_runs(&json!(3)), Some(3));
        assert_eq!(parse_parallel_runs(&json!("4")), Some(4));
        assert_eq!(parse_parallel_runs(&json!(65)), None);
        assert_eq!(parse_parallel_runs(&json!(-1)), None);
    }

    #[test]
    fn carving_summary_is_short_and_sorted() {
        // Without carving (field missing or null): nothing.
        assert_eq!(carving_summary(&J::Null), J::Null);
        assert_eq!(carving_summary(&json!({})["carving"]), J::Null);
        let c = json!({
            "fragments": true,
            "scanned_bytes": 4096,
            "files": 5,
            "fragment_files": 2,
            "by_type": { "jpg": 3, "pdf": 3, "png": 1 },
            "skipped": ["p3 (UDF)"],
        });
        assert_eq!(
            carving_summary(&c),
            json!({
                "files": 5,
                "fragmentFiles": 2,
                "fragments": true,
                "scannedBytes": 4096,
                "byType": [
                    { "type": "jpg", "count": 3 },
                    { "type": "pdf", "count": 3 },
                    { "type": "png", "count": 1 },
                ],
                "skipped": ["p3 (UDF)"],
                "diskHeaders": [],
            })
        );
        // Headers of virtual disks (ADR 0038).
        let c = json!({ "disk_headers": [{ "format": "vdi", "location": "p1 (NTFS)", "offset": 4096,
            "disk_size": 1638400, "file_size": 2098176, "complete": false, "uuid": "22e12260-0b83-4b74-ac12-67a56199bd0e" }] });
        assert_eq!(
            carving_summary(&c)["diskHeaders"],
            json!([{ "format": "vdi", "location": "p1 (NTFS)", "offset": 4096, "diskSize": 1638400,
                "complete": false, "uuid": "22e12260-0b83-4b74-ac12-67a56199bd0e" }])
        );
        // `skipped` is missing in `run.json` if everything was searched.
        let c = json!({ "fragments": false, "scanned_bytes": 0, "files": 0, "fragment_files": 0, "by_type": {} });
        assert_eq!(carving_summary(&c)["skipped"], json!([]));
    }

    /// The engine report carries the figures under `image.carving`; the short form takes them over.
    #[test]
    fn run_summary_takes_the_carving_numbers_from_the_report() {
        let v = json!({ "image": { "carving": { "fragments": false, "scanned_bytes": 512, "files": 1, "fragment_files": 0, "by_type": { "png": 1 } } } });
        let s = carving_summary(&v["image"]["carving"]);
        assert_eq!(
            (s["files"].as_u64(), s["scannedBytes"].as_u64()),
            (Some(1), Some(512))
        );
    }
}
