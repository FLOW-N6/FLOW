//! Verification jobs in FLOW Explore: opt-in checks that re-read what
//! the open case consists of, in the background.
//!
//! - `exhibits`: every exhibit's case file of a case folder (ADR 0033) against the SHA-256 its run
//!   recorded in `run.json` (`case.sha256`). A difference becomes a case problem (`caseHealth`).
//! - `media`: every file of the media stores (folder `case.media/` and `case.media.zip`, ADR 0036)
//!   against the SHA-256 its name says. A damaged medium is listed and no longer served as good
//!   (`/media/<sha256>` answers with a warning instead).
//! - `package`: the portable package (ADR 0032) the case was opened from against its
//!   `SHA256SUMS.txt` ([`crate::portable::verify_package`]); the recipient only has the viewer.
//!
//! `GET /api/verify` — the state of all three and which of them apply to the open case;
//! `POST /api/verify/{kind}` — start (one job per kind at a time);
//! `POST /api/verify/{kind}/cancel` — stop.
//!
//! The jobs run in their own thread at low priority (Linux: idle IO class, lower CPU priority) and
//! yield to the examiner: while requests of the viewer run, they pause. Start and result (or
//! cancellation) go into the activity log with the examiner who started them.

use crate::api::{Actor, ApiError, ApiResult, AppRef};
use crate::state::AppState;
use axum::Json;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use serde_json::{Value as J, json};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

pub fn routes() -> Router<AppRef> {
    Router::new()
        .route("/api/verify", get(status))
        .route("/api/verify/{kind}", post(start))
        .route("/api/verify/{kind}/cancel", post(cancel))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Exhibits,
    Media,
    Package,
}

impl Kind {
    pub const ALL: [Kind; 3] = [Kind::Exhibits, Kind::Media, Kind::Package];

    pub fn name(self) -> &'static str {
        match self {
            Kind::Exhibits => "exhibits",
            Kind::Media => "media",
            Kind::Package => "package",
        }
    }

    fn parse(s: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.name() == s)
    }

    /// Name in the activity log.
    fn label(self) -> &'static str {
        match self {
            Kind::Exhibits => "Verify exhibits",
            Kind::Media => "Verify media store",
            Kind::Package => "Verify package",
        }
    }
}

struct Job {
    cancel: AtomicBool,
    /// `{kind, state: running|done|failed|cancelled, author, startedAt, finishedAt, done, total,
    /// bytes, current, result, error}`
    state: Mutex<J>,
}

impl Job {
    fn get(&self) -> J {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn set(&self, f: impl FnOnce(&mut J)) {
        f(&mut self.state.lock().unwrap_or_else(|e| e.into_inner()));
    }

    fn running(&self) -> bool {
        self.get()["state"] == "running"
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }
}

/// Sidecar setting with the findings of the last "Verify exhibits": a list of
/// `{id, case, stamp, problem}`, one per exhibit that differed from its run report or was missing.
/// Without it, a reopened case showed no trace of a mismatch the examiner had found.
pub const EXHIBIT_FINDINGS: &str = "verify.exhibits";

/// Sidecar setting with the findings of the last "Verify media": a list of
/// `{sha256, file, stamp, problem}`, one per damaged copy in a media store (`file`: the media file
/// or the `case.media.zip` holding it, `stamp` of that file at the check). A finding applies again
/// after reopening as long as that file is unchanged; without it, a damaged copy was served as
/// good again after the case was closed (the check stays opt-in: hashing on every delivery costs
/// IO on every thumbnail and video seek).
pub const MEDIA_FINDINGS: &str = "verify.media";

/// Size and modification time (ns) of a file as JSON; `null` if it is missing.
fn stamp_json(p: &std::path::Path) -> J {
    std::fs::metadata(p).map_or(J::Null, |m| {
        let t = m
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        json!([m.len(), t.to_string()])
    })
}

/// Jobs and findings of the open case (part of [`AppState`]).
#[derive(Default)]
pub struct VerifyState {
    jobs: Mutex<HashMap<Kind, Arc<Job>>>,
    /// Media whose copy in the store does not match its SHA-256 (last media check).
    damaged_media: RwLock<HashSet<String>>,
    /// Exhibits whose case file differs from its run report (last exhibit check), as sentences
    /// for the case problems.
    exhibit_problems: RwLock<Vec<String>>,
}

/// Sentence for the case problems when the media check found damaged copies.
fn media_problem(n: usize) -> String {
    format!(
        "Verify media: damaged copies in the media store: {n} (their content does not match their SHA-256); they are not shown as the medium."
    )
}

impl VerifyState {
    /// Did the last media check find the copy of `sha256` damaged?
    pub fn media_damaged(&self, sha256: &str) -> bool {
        let g = self.damaged_media.read().unwrap_or_else(|e| e.into_inner());
        !g.is_empty() && g.contains(sha256)
    }

    /// Findings of the last exhibit check kept in the sidecar ([`EXHIBIT_FINDINGS`]): each one
    /// applies again as long as its exhibit is still in the case with the same case file, and that
    /// file is unchanged since the check (same size and modification time, or still missing).
    pub fn restore_exhibits(&self, notes: &flown6_case::notes::Notes, dir: &std::path::Path) {
        let Some(saved) = notes
            .setting(EXHIBIT_FINDINGS)
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str::<Vec<J>>(&s).ok())
        else {
            return;
        };
        let Ok(f) = flown6_case::fall::Fall::open(dir) else {
            return;
        };
        let problems: Vec<String> = saved
            .iter()
            .filter(|x| {
                let Some(e) = x["id"].as_str().and_then(|id| f.exhibit(id)) else {
                    return false;
                };
                e.case.as_str() == x["case"].as_str().unwrap_or_default()
                    && stamp_json(&f.case_path(e)) == x["stamp"]
            })
            .filter_map(|x| x["problem"].as_str().map(str::to_string))
            .collect();
        *self
            .exhibit_problems
            .write()
            .unwrap_or_else(|e| e.into_inner()) = problems;
    }

    /// Findings of the last media check kept in the sidecar ([`MEDIA_FINDINGS`]): a damaged copy
    /// counts again as long as the file holding it is unchanged since the check.
    pub fn restore_media(&self, notes: &flown6_case::notes::Notes) {
        let Some(saved) = notes
            .setting(MEDIA_FINDINGS)
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str::<Vec<J>>(&s).ok())
        else {
            return;
        };
        // Each holding file is looked at once (a ZIP holds many media).
        let mut stamps: HashMap<String, J> = HashMap::new();
        let damaged: HashSet<String> = saved
            .iter()
            .filter(|x| {
                let Some(file) = x["file"].as_str() else {
                    return false;
                };
                let now = stamps
                    .entry(file.to_string())
                    .or_insert_with(|| stamp_json(std::path::Path::new(file)));
                !now.is_null() && *now == x["stamp"]
            })
            .filter_map(|x| x["sha256"].as_str().map(str::to_string))
            .collect();
        *self
            .damaged_media
            .write()
            .unwrap_or_else(|e| e.into_inner()) = damaged;
    }

    /// Case problems found by the last exhibit and media checks.
    pub fn problems(&self) -> Vec<String> {
        let mut v = self
            .exhibit_problems
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let n = self
            .damaged_media
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .len();
        if n > 0 {
            v.push(media_problem(n));
        }
        v
    }

    fn job(&self, k: Kind) -> Option<Arc<Job>> {
        self.jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&k)
            .cloned()
    }

    /// Stops every running job (case closed).
    pub fn cancel_all(&self) {
        for j in self.jobs.lock().unwrap_or_else(|e| e.into_inner()).values() {
            j.cancel.store(true, Ordering::SeqCst);
        }
    }
}

/// Root of the portable package (ADR 0032) the case lies in: the nearest folder above it with a
/// `SHA256SUMS.txt` that lists a file of the opened case.
pub fn package_root(st: &AppState) -> Option<PathBuf> {
    let opened = st.opened_path();
    let start = if opened.is_dir() {
        opened.clone()
    } else {
        opened.parent()?.to_path_buf()
    };
    for dir in start.ancestors().take(4) {
        let manifest = dir.join(crate::portable::MANIFEST_FILE);
        let Ok(text) = std::fs::read_to_string(&manifest) else {
            continue;
        };
        let lists_case = text.lines().any(|l| {
            l.split_once("  ")
                .is_some_and(|(_, rel)| dir.join(rel).starts_with(&opened))
        });
        if lists_case {
            return Some(dir.to_path_buf());
        }
    }
    None
}

fn available(st: &AppState) -> J {
    json!({
        "exhibits": st.fall.is_some(),
        "media": st.media_stores.iter().any(|s| s.available()),
        "package": package_root(st).map(|p| p.display().to_string()),
    })
}

async fn status(State(st): State<AppRef>) -> ApiResult<Json<J>> {
    let jobs: serde_json::Map<String, J> = Kind::ALL
        .into_iter()
        .map(|k| {
            (
                k.name().to_string(),
                st.verify.job(k).map(|j| j.get()).unwrap_or(J::Null),
            )
        })
        .collect();
    let st2 = st.clone();
    let available = tokio::task::spawn_blocking(move || available(&st2))
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "jobs": jobs, "available": available })))
}

async fn cancel(State(st): State<AppRef>, Path(kind): Path<String>) -> ApiResult<StatusCode> {
    let k = Kind::parse(&kind).ok_or_else(|| ApiError::bad("Unknown check"))?;
    if let Some(j) = st.verify.job(k) {
        j.cancel.store(true, Ordering::SeqCst);
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn start(
    State(st): State<AppRef>,
    Actor(author): Actor,
    Path(kind): Path<String>,
) -> ApiResult<Json<J>> {
    let k = Kind::parse(&kind).ok_or_else(|| ApiError::bad("Unknown check"))?;
    let st2 = st.clone();
    let avail = tokio::task::spawn_blocking(move || available(&st2))
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let ok = match k {
        Kind::Exhibits => avail["exhibits"] == true,
        Kind::Media => avail["media"] == true,
        Kind::Package => avail["package"].is_string(),
    };
    if !ok {
        return Err(ApiError(
            StatusCode::CONFLICT,
            match k {
                Kind::Exhibits => "Only a case with several exhibits has exhibits to verify",
                Kind::Media => "The case has no media store",
                Kind::Package => "The case was not opened from a portable package",
            }
            .into(),
        ));
    }
    let job = Arc::new(Job {
        cancel: AtomicBool::new(false),
        state: Mutex::new(json!({
            "kind": k.name(),
            "state": "running",
            "author": author,
            "startedAt": crate::time::now_ms(),
            "finishedAt": null,
            "done": 0,
            "total": 0,
            "bytes": 0,
            "current": null,
            "result": null,
            "error": null,
        })),
    });
    {
        let mut jobs = st.verify.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if jobs.get(&k).is_some_and(|j| j.running()) {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "This check is already running".into(),
            ));
        }
        jobs.insert(k, job.clone());
    }
    log(&st, &author, "verify.start", k.label());
    let weak = Arc::downgrade(&st);
    let j2 = job.clone();
    let spawned = std::thread::Builder::new()
        .name(format!("verify-{}", k.name()))
        .spawn(move || {
            background_priority();
            let Some(st) = weak.upgrade() else { return };
            let r = crate::api::caught(|| match k {
                Kind::Exhibits => run_exhibits(&st, &j2),
                Kind::Media => run_media(&st, &j2),
                Kind::Package => run_package(&st, &j2),
            })
            .and_then(|r| r);
            let (state, detail) = match r {
                Ok(_) if gone(&st, &j2) => ("cancelled", format!("{}: cancelled", k.label())),
                Ok(summary) => ("done", format!("{}: {summary}", k.label())),
                Err(_) if gone(&st, &j2) => ("cancelled", format!("{}: cancelled", k.label())),
                Err(e) => {
                    j2.set(|s| s["error"] = json!(e));
                    ("failed", format!("{}: failed ({e})", k.label()))
                }
            };
            let action = if state == "cancelled" {
                "verify.cancel"
            } else {
                "verify.result"
            };
            // Logged before the job reports its end: whoever sees the finished job finds the entry.
            log(&st, &author, action, &detail);
            j2.set(|s| {
                s["state"] = json!(state);
                s["finishedAt"] = json!(crate::time::now_ms());
                s["current"] = J::Null;
            });
            // The findings show in the case problems and in media answers, which no cached query
            // holds: their ETags are enough.
            st.bump_annotations();
        });
    if let Err(e) = spawned {
        job.set(|s| {
            s["state"] = json!("failed");
            s["error"] = json!(e.to_string());
        });
    }
    Ok(Json(job.get()))
}

fn log(st: &AppState, author: &str, action: &str, detail: &str) {
    let n = st.notes.lock().unwrap_or_else(|e| e.into_inner());
    if let Err(e) = n.log(author, action, None, Some(detail)) {
        flown6_log::report_any!(e);
        flown6_log::error!(
            crate::diag::codes::ACTIVITY_LOG_FAILED,
            action = flown6_log::tech("verify")
        );
    }
    drop(n);
    st.bump_annotations();
}

/// Lowers the priority of the calling thread: the checks read everything, the examiner's
/// requests go first. Linux: idle IO class and CPU priority 10; elsewhere only the pauses of
/// [`yield_to_user`].
fn background_priority() {
    #[cfg(target_os = "linux")]
    // SAFETY: plain system calls on the calling thread (`who` = 0), no pointers.
    unsafe {
        const IOPRIO_WHO_PROCESS: libc::c_long = 1;
        const IOPRIO_CLASS_IDLE: libc::c_long = 3;
        libc::syscall(
            libc::SYS_ioprio_set,
            IOPRIO_WHO_PROCESS,
            0 as libc::c_long,
            IOPRIO_CLASS_IDLE << 13,
        );
        libc::setpriority(libc::PRIO_PROCESS, 0, 10);
    }
}

/// Pauses while the examiner waits for the viewer (requests running or just finished).
fn yield_to_user(job: &Job) {
    crate::activity::wait_quiet(Duration::from_millis(300), &|| job.cancelled());
}

/// Stop: cancelled, or the case was closed (the job holds the last reference to it).
fn gone(st: &Arc<AppState>, job: &Job) -> bool {
    job.cancelled() || st.stopped() || Arc::strong_count(st) <= 1
}

fn stop_fn<'a>(st: &'a Arc<AppState>, job: &'a Job) -> impl Fn() -> bool + Sync + 'a {
    move || {
        if !crate::activity::quiet_for(Duration::from_millis(300)) {
            yield_to_user(job);
        }
        gone(st, job)
    }
}

// ------------------------------------------------------------------ Exhibits

fn run_exhibits(st: &Arc<AppState>, job: &Job) -> Result<String, String> {
    let fall = st.fall.as_ref().ok_or("no case folder")?;
    let f = flown6_case::fall::Fall::open(&fall.dir).map_err(|e| e.to_string())?;
    let exhibits = f.manifest.exhibits.clone();
    job.set(|s| s["total"] = json!(exhibits.len()));
    let mut items = vec![];
    let mut problems: Vec<String> = vec![];
    // The same findings with what they apply to, kept in the sidecar ([`EXHIBIT_FINDINGS`]).
    let mut saved: Vec<J> = vec![];
    let (mut ok, mut differ, mut unchecked, mut unreadable) = (0usize, vec![], 0usize, 0usize);
    for (i, e) in exhibits.iter().enumerate() {
        let found = |problems: &mut Vec<String>, saved: &mut Vec<J>, p: String| {
            saved.push(json!({ "id": e.id, "case": e.case, "stamp": stamp_json(&f.case_path(e)), "problem": p }));
            problems.push(p);
        };
        if gone(st, job) {
            return Ok(String::new());
        }
        let case = f.case_path(e);
        job.set(|s| s["current"] = json!(e.id));
        // A legacy folder-wide `run.json` counts only if it records this very hash (checked
        // below): otherwise it is the report of another case file of the same name.
        let recorded = flown6_case::store::run_report_sha256_with_origin(&case);
        let legacy = recorded.as_ref().is_some_and(|r| r.1);
        let expected = recorded.map(|r| r.0);
        let mut item = json!({
            "id": e.id,
            "name": e.name,
            "case": case.display().to_string(),
            "expected": expected,
            "actual": null,
            "status": "",
        });
        if !case.is_file() {
            item["status"] = json!("missing");
            found(
                &mut problems,
                &mut saved,
                format!(
                    "Exhibit {id}: the case file {path} is missing.",
                    id = e.id,
                    path = case.display()
                ),
            );
            differ.push(e.id.clone());
        } else if let Some(expected) = &expected {
            let stop = stop_fn(st, job);
            match flown6_case::file_sha256_until(&case, &stop) {
                Ok(None) => return Ok(String::new()),
                Ok(Some(sha)) => {
                    let same = sha.eq_ignore_ascii_case(expected);
                    item["actual"] = json!(sha);
                    item["status"] = json!(if same { "ok" } else { "mismatch" });
                    if !same && legacy {
                        item["status"] = json!("noRunReport");
                        item["expected"] = serde_json::Value::Null;
                        unchecked += 1;
                    } else if same {
                        ok += 1;
                    } else {
                        differ.push(e.id.clone());
                        found(
                            &mut problems,
                            &mut saved,
                            format!(
                                "Exhibit {id}: the case file does not match its run report: SHA-256 {sha} instead of {expected} (run.json). It was changed or damaged after processing.",
                                id = e.id
                            ),
                        );
                    }
                    let size = std::fs::metadata(&case).map(|m| m.len()).unwrap_or(0);
                    job.set(|s| {
                        s["bytes"] = json!(s["bytes"].as_u64().unwrap_or(0) + size);
                    });
                }
                Err(err) => {
                    item["status"] = json!("error");
                    item["error"] = json!(err.to_string());
                    unchecked += 1;
                    unreadable += 1;
                }
            }
        } else {
            // Without a run report naming this file there is nothing to compare with.
            item["status"] = json!("noRunReport");
            unchecked += 1;
        }
        items.push(item);
        job.set(|s| {
            s["done"] = json!(i + 1);
            s["result"] = json!({ "items": items });
        });
    }
    *st.verify
        .exhibit_problems
        .write()
        .unwrap_or_else(|e| e.into_inner()) = problems;
    {
        let n = st.notes.lock().unwrap_or_else(|e| e.into_inner());
        let text = serde_json::to_string(&saved).unwrap_or_else(|_| "[]".into());
        if let Err(e) = n.set_setting(EXHIBIT_FINDINGS, &text) {
            flown6_log::report_any!(e);
            flown6_log::warn!(
                crate::diag::codes::VERIFY_FINDINGS_NOT_KEPT,
                what = flown6_log::tech("exhibits")
            );
        }
    }
    // An exhibit that could not be read is no confirmation.
    let all_ok = differ.is_empty() && unreadable == 0;
    job.set(|s| {
        s["result"] = json!({
            "items": items,
            "ok": all_ok,
            "matching": ok,
            "differing": differ,
            "unchecked": unchecked,
        })
    });
    let mut parts = vec![format!(
        "{n} exhibits, {ok} match their run report",
        n = exhibits.len()
    )];
    if !differ.is_empty() {
        parts.push(format!(
            "{n} differ or are missing ({ids})",
            n = differ.len(),
            ids = differ.join(", ")
        ));
    }
    if unchecked > 0 {
        parts.push(format!("{unchecked} without run report or not readable"));
    }
    Ok(parts.join("; "))
}

// ------------------------------------------------------------------ Media store

/// At most this many damaged items are listed in the result (all are marked).
const LIST_MAX: usize = 1000;

fn run_media(st: &Arc<AppState>, job: &Job) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    // What to check: (sha256 from the name, location, label of the store).
    let mut work: Vec<(String, flown6_case::store::MediaLoc)> = vec![];
    let mut odd: Vec<String> = vec![];
    let mut seen: HashSet<String> = HashSet::new();
    // Folders and entries of the store that could not be read: their media stay unchecked.
    let mut unreadable: Vec<String> = vec![];
    for store in &st.media_stores {
        if store.has_dir() {
            let top = std::fs::read_dir(store.base())
                .map_err(|e| unreadable.push(format!("{}: {e}", store.base().display())));
            for sub in top.into_iter().flatten() {
                if gone(st, job) {
                    return Ok(String::new());
                }
                let sub = match sub {
                    Ok(s) => s.path(),
                    Err(e) => {
                        unreadable.push(format!("{}: {e}", store.base().display()));
                        continue;
                    }
                };
                let files = match std::fs::read_dir(&sub) {
                    Ok(f) => f,
                    // A file next to the folders of the store.
                    Err(_) if sub.is_file() => {
                        if odd.len() < LIST_MAX {
                            odd.push(sub.display().to_string());
                        }
                        continue;
                    }
                    Err(e) => {
                        unreadable.push(format!("{}: {e}", sub.display()));
                        continue;
                    }
                };
                for f in files {
                    let f = match f {
                        Ok(f) => f,
                        Err(e) => {
                            unreadable.push(format!("{}: {e}", sub.display()));
                            continue;
                        }
                    };
                    let name = f.file_name().to_string_lossy().into_owned();
                    let path = f.path();
                    match flown6_case::store::media_path(store.base(), &name) {
                        Some(p) if p == path => {
                            let len = f.metadata().map(|m| m.len()).unwrap_or(0);
                            seen.insert(name.clone());
                            work.push((
                                name,
                                flown6_case::store::MediaLoc {
                                    file: path,
                                    offset: 0,
                                    len,
                                },
                            ));
                        }
                        _ => {
                            if odd.len() < LIST_MAX {
                                odd.push(path.display().to_string());
                            }
                        }
                    }
                }
            }
        }
        if store.has_zip() {
            let zip = store.zip();
            let names = zip.list()?;
            for sha in names {
                if let Some((offset, len)) = zip.locate(&sha) {
                    seen.insert(sha.clone());
                    work.push((
                        sha,
                        flown6_case::store::MediaLoc {
                            file: zip.path().to_path_buf(),
                            offset,
                            len,
                        },
                    ));
                } else {
                    unreadable.push(format!("{}: {sha}", zip.path().display()));
                }
            }
        }
    }
    let total_bytes: u64 = work.iter().map(|(_, l)| l.len).sum();
    job.set(|s| {
        s["total"] = json!(work.len());
        s["totalBytes"] = json!(total_bytes);
    });
    let mut damaged: Vec<J> = vec![];
    let mut damaged_set: HashSet<String> = HashSet::new();
    // Every damaged copy with the file holding it, for the sidecar ([`MEDIA_FINDINGS`]).
    let mut saved: Vec<J> = vec![];
    let mut file_stamps: HashMap<PathBuf, J> = HashMap::new();
    let mut bytes = 0u64;
    let mut buf = vec![0u8; 1 << 20];
    let mut last = std::time::Instant::now();
    for (i, (sha, loc)) in work.iter().enumerate() {
        if gone(st, job) {
            return Ok(String::new());
        }
        if !crate::activity::quiet_for(Duration::from_millis(300)) {
            yield_to_user(job);
        }
        let result = (|| -> std::io::Result<Option<String>> {
            let mut r = loc.open()?;
            let mut h = Sha256::new();
            let mut n = 0u64;
            loop {
                if job.cancelled() {
                    return Ok(None);
                }
                let k = r.read(&mut buf)?;
                if k == 0 {
                    break;
                }
                h.update(&buf[..k]);
                n += k as u64;
            }
            if n != loc.len {
                return Ok(Some(String::new()));
            }
            Ok(Some(flown6_catalog::hex(&h.finalize())))
        })();
        let problem = match result {
            Ok(None) => return Ok(String::new()),
            Ok(Some(got)) if got == *sha => None,
            Ok(Some(got)) if got.is_empty() => Some("truncated".to_string()),
            Ok(Some(got)) => Some(format!("SHA-256 {got}")),
            Err(e) => Some(format!("not readable: {e}")),
        };
        if let Some(p) = problem {
            let stamp = file_stamps
                .entry(loc.file.clone())
                .or_insert_with(|| stamp_json(&loc.file))
                .clone();
            saved.push(json!({
                "sha256": sha,
                "file": loc.file.display().to_string(),
                "stamp": stamp,
                "problem": p,
            }));
            damaged_set.insert(sha.clone());
            if damaged.len() < LIST_MAX {
                damaged.push(json!({
                    "sha256": sha,
                    "file": loc.file.display().to_string(),
                    "inZip": loc.in_zip(),
                    "problem": p,
                }));
            }
        }
        bytes += loc.len;
        if last.elapsed() >= Duration::from_millis(250) || i + 1 == work.len() {
            last = std::time::Instant::now();
            let d = damaged_set.len();
            job.set(|s| {
                s["done"] = json!(i + 1);
                s["bytes"] = json!(bytes);
                s["current"] = json!(sha);
                s["damagedCount"] = json!(d);
            });
        }
    }
    // Media the case file knows that no store holds: often on purpose (not extracted, left out
    // of a package), so only counted.
    let mut not_in_store = 0i64;
    let mut sample: Vec<String> = vec![];
    if let Ok(c) = st.pool.connect() {
        let r = (|| -> rusqlite::Result<()> {
            let mut q = c.prepare("SELECT sha256 FROM media")?;
            let mut rows = q.query([])?;
            while let Some(r) = rows.next()? {
                let sha: String = r.get(0)?;
                if !seen.contains(&sha) {
                    not_in_store += 1;
                    if sample.len() < 50 {
                        sample.push(sha);
                    }
                }
            }
            Ok(())
        })();
        if let Err(e) = r {
            flown6_log::report_any!(e);
            flown6_log::warn!(crate::diag::codes::VERIFY_MEDIA_STORE_FAILED);
        }
    }
    let n_damaged = damaged_set.len();
    let n_unreadable = unreadable.len();
    // What this check did not reach keeps its earlier finding.
    if n_unreadable > 0 {
        let earlier = {
            let n = st.notes.lock().unwrap_or_else(|e| e.into_inner());
            n.setting(MEDIA_FINDINGS).ok().flatten()
        };
        for x in earlier
            .and_then(|s| serde_json::from_str::<Vec<J>>(&s).ok())
            .unwrap_or_default()
        {
            if let Some(sha) = x["sha256"].as_str()
                && !seen.contains(sha)
            {
                damaged_set.insert(sha.to_string());
                saved.push(x);
            }
        }
    }
    unreadable.truncate(LIST_MAX);
    *st.verify
        .damaged_media
        .write()
        .unwrap_or_else(|e| e.into_inner()) = damaged_set;
    // Kept in the sidecar, so that the damage still shows after reopening (an empty list clears
    // the findings of an earlier check).
    {
        let n = st.notes.lock().unwrap_or_else(|e| e.into_inner());
        let text = serde_json::to_string(&saved).unwrap_or_else(|_| "[]".into());
        if let Err(e) = n.set_setting(MEDIA_FINDINGS, &text) {
            flown6_log::report_any!(e);
            flown6_log::warn!(
                crate::diag::codes::VERIFY_FINDINGS_NOT_KEPT,
                what = flown6_log::tech("media")
            );
        }
    }
    job.set(|s| {
        s["result"] = json!({
            "ok": n_damaged == 0 && n_unreadable == 0,
            "checked": work.len(),
            "bytes": bytes,
            "damaged": damaged,
            "damagedCount": n_damaged,
            "unexpected": odd,
            "unreadable": unreadable,
            "unreadableCount": n_unreadable,
            "notInStore": not_in_store,
            "notInStoreSample": sample,
        })
    });
    let n = work.len();
    Ok(if n_unreadable > 0 {
        format!(
            "{n} media checked, {n_damaged} damaged, {not_in_store} of the case not in the media store; {n_unreadable} folders or files of the media store could not be read"
        )
    } else {
        format!(
            "{n} media checked, {n_damaged} damaged, {not_in_store} of the case not in the media store"
        )
    })
}

// ------------------------------------------------------------------ Package

fn run_package(st: &Arc<AppState>, job: &Job) -> Result<String, String> {
    let root = package_root(st).ok_or("not a portable package")?;
    job.set(|s| s["current"] = json!(root.display().to_string()));
    // `verify_package` checks a flag; a watcher thread sets it when the job is cancelled.
    let flag = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    std::thread::scope(|scope| {
        let (f2, d2) = (flag.clone(), done.clone());
        scope.spawn(move || {
            while !d2.load(Ordering::SeqCst) {
                if gone(st, job) {
                    f2.store(true, Ordering::SeqCst);
                    return;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        });
        // Caught here: the watcher must end in any case, the scope waits for it.
        let r = crate::api::caught(|| crate::portable::verify_package(&root, Some(&flag)));
        done.store(true, Ordering::SeqCst);
        let c = r?.map_err(|e| e.to_string())?;
        let summary = format!(
            "{n} files, {changed} changed, {missing} missing, {invalid} invalid lines, {notes} sidecars changed by annotations, {extra} files not part of the handover",
            n = c.files,
            changed = c.mismatched.len(),
            missing = c.missing.len(),
            invalid = c.invalid_lines.len(),
            notes = c.notes_changed.len(),
            extra = c.unlisted.len()
        );
        job.set(|s| {
            s["done"] = json!(c.files);
            s["total"] = json!(c.files);
            s["bytes"] = json!(c.bytes);
            s["result"] = serde_json::to_value(&c).unwrap_or(J::Null);
            s["result"]["root"] = json!(root.display().to_string());
        });
        Ok(summary)
    })
}
