//! AI enrichment in the viewer (ADR 0071): transcripts and translations for display and the
//! enrichment of an already processed case (single case or case with several exhibits).
//!
//! - `GET /api/enrich/status`: counters from the sidecar, running job, settings summary.
//! - `POST /api/enrich/lookup`: transcripts of media (by SHA-256) and translations of record
//!   fields (by record key) for the rows on screen.
//! - `POST /api/enrich/run`, `POST /api/enrich/cancel`, `POST /api/enrich/clear`: run (needs the
//!   AI settings of FLOW; off by default), stop, discard results.
//! - `POST /api/enrich/consent` `{on}`: consent of this case for the enrichment's cloud services
//!   (ADR 0071 addendum 2026-11-26; like agent search, ADR 0045), in the activity log.
//!
//! Results live in the sidecar (`flown6_case::enrich`); the case file stays unchanged. They are
//! enriched values (canonical-data-layer §4.7) and come with `enriched` and their provenance.

use crate::api::{Actor, ApiError, ApiResult, AppRef, with_conn};
use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use serde::Deserialize;
use serde_json::{Value as J, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

pub fn routes() -> Router<AppRef> {
    Router::new()
        .route("/api/enrich/status", get(status))
        .route("/api/enrich/lookup", post(lookup))
        .route("/api/enrich/run", post(run))
        .route("/api/enrich/cancel", post(cancel))
        .route("/api/enrich/clear", post(clear))
        .route("/api/enrich/consent", post(consent))
}

/// A running or finished enrichment of one case in this process.
#[derive(Default)]
pub struct Job {
    pub cancel: AtomicBool,
    pub state: Mutex<J>,
}

/// Jobs by case path (one at a time per case).
fn jobs() -> &'static Mutex<HashMap<PathBuf, Arc<Job>>> {
    static J: OnceLock<Mutex<HashMap<PathBuf, Arc<Job>>>> = OnceLock::new();
    J.get_or_init(Default::default)
}

fn job_of(st: &AppRef) -> Option<Arc<Job>> {
    jobs().lock().ok().and_then(|m| m.get(&st.db_path).cloned())
}

fn target(st: &AppRef) -> String {
    #[cfg(feature = "ai")]
    {
        flown6_ai::settings::AiSettings::read(st.config_dir.as_deref())
            .translation
            .target
    }
    #[cfg(not(feature = "ai"))]
    {
        let _ = st;
        "de".into()
    }
}

fn settings_summary(st: &AppRef) -> J {
    #[cfg(feature = "ai")]
    {
        let s = flown6_ai::settings::AiSettings::read(st.config_dir.as_deref());
        json!({
            "available": true,
            "enabled": s.enabled,
            "active": s.active(),
            "transcription": s.transcription.provider,
            "translation": s.translation.provider,
            "target": s.translation.target,
            "missingConsent": s.enrich_missing_consent(),
            "cloudHosts": s.enrich_cloud_hosts(),
            "caseMissingConsent": case_missing_consent(st, &s),
            "persistent": st.config_dir.is_some(),
        })
    }
    #[cfg(not(feature = "ai"))]
    {
        let _ = st;
        json!({ "available": false })
    }
}

/// Cloud hosts of the enrichment this case has not approved (ADR 0071 addendum 2026-11-26).
#[cfg(feature = "ai")]
fn case_missing_consent(st: &AppRef, s: &flown6_ai::settings::AiSettings) -> Vec<String> {
    let hosts = s.enrich_cloud_hosts();
    if hosts.is_empty() {
        return hosts;
    }
    // A read connection: the status is polled and must not wait behind somebody's writes.
    flown6_case::notes::read_shared(&st.notes, |n| {
        hosts
            .into_iter()
            .filter(|h| !matches!(n.ai_consent(h), Ok(Some(_))))
            .collect()
    })
}

/// [`settings_summary`] reads files and the sidecar: not on an async worker.
async fn settings_blocking(st: &AppRef) -> ApiResult<J> {
    let st = st.clone();
    crate::launcher::blocking(move || Ok(settings_summary(&st))).await
}

#[derive(Deserialize)]
struct Consent {
    on: bool,
}

/// Grants or revokes the consent of this case for every cloud service of the enrichment.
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
        crate::launcher::blocking(move || {
            let s = flown6_ai::settings::AiSettings::read(st2.config_dir.as_deref());
            let n = st2.notes.lock().unwrap_or_else(|e| e.into_inner());
            for h in s.enrich_cloud_hosts() {
                n.set_ai_consent(&h, b.on, &actor).map_err(ApiError::from)?;
            }
            Ok(())
        })
        .await?;
        st.bump_annotations();
        Ok(Json(settings_blocking(&st).await?))
    }
    #[cfg(not(feature = "ai"))]
    {
        let _ = (actor, b.on);
        Err(ApiError(
            StatusCode::NOT_IMPLEMENTED,
            "This program has no AI enrichment".into(),
        ))
    }
}

async fn status(State(st): State<AppRef>) -> ApiResult<Json<J>> {
    let s2 = st.clone();
    let counts = with_conn(&st, move |c| {
        flown6_case::enrich::status(c, "notes").map_err(ApiError::from)
    })
    .await?;
    let job = job_of(&s2).map(|j| j.state.lock().map(|s| s.clone()).unwrap_or(J::Null));
    Ok(Json(json!({
        "counts": counts,
        "job": job,
        "settings": settings_blocking(&s2).await?,
        "readOnly": !s2.notes_state.persistent,
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Lookup {
    #[serde(default)]
    media: Vec<String>,
    #[serde(default)]
    records: Vec<String>,
    /// Target language; default from the settings.
    #[serde(default)]
    target: Option<String>,
}

async fn lookup(State(st): State<AppRef>, Json(b): Json<Lookup>) -> ApiResult<Json<J>> {
    if b.media.len() > 2000 || b.records.len() > 2000 {
        return Err(ApiError::bad("Too many keys"));
    }
    let valid_hex = |s: &String| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit());
    let media: Vec<String> = b.media.into_iter().filter(valid_hex).collect();
    let records: Vec<String> = b
        .records
        .into_iter()
        .filter(|k| k.len() <= 64 && !k.is_empty())
        .collect();
    let target = b
        .target
        .filter(|t| (2..=3).contains(&t.len()) && t.bytes().all(|c| c.is_ascii_lowercase()))
        .unwrap_or_else(|| target(&st));
    let r = with_conn(&st, move |c| {
        let transcripts = flown6_case::enrich::transcripts_for(c, "notes", &media, Some(&target))
            .map_err(ApiError::from)?;
        let translations =
            flown6_case::enrich::translations_for_records(c, "notes", &records, &target)
                .map_err(ApiError::from)?;
        Ok(json!({ "target": target, "transcripts": transcripts, "translations": translations }))
    })
    .await?;
    Ok(Json(r))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct RunReq {
    /// `transcribe` or `translate`; missing = both (as set).
    #[serde(default)]
    only: Option<String>,
    #[serde(default)]
    redo_failed: bool,
}

async fn run(
    State(st): State<AppRef>,
    Actor(actor): Actor,
    body: Option<Json<RunReq>>,
) -> ApiResult<(StatusCode, Json<J>)> {
    let req = body.map(|b| b.0).unwrap_or_default();
    if !st.notes_state.persistent {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "The sidecar is not writable; results could not be kept".into(),
        ));
    }
    // Reads the settings and the consent of the case.
    crate::launcher::blocking(move || start(st, actor, req.only, req.redo_failed)).await
}

#[cfg(not(feature = "ai"))]
fn start(
    _st: AppRef,
    _actor: String,
    _only: Option<String>,
    _redo: bool,
) -> ApiResult<(StatusCode, Json<J>)> {
    Err(ApiError(
        StatusCode::NOT_IMPLEMENTED,
        "This program has no AI enrichment".into(),
    ))
}

#[cfg(feature = "ai")]
fn start(
    st: AppRef,
    actor: String,
    only: Option<String>,
    redo: bool,
) -> ApiResult<(StatusCode, Json<J>)> {
    let s = flown6_ai::settings::AiSettings::read(st.config_dir.as_deref());
    if !s.active() {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "AI enrichment is switched off (FLOW › Settings › AI services)".into(),
        ));
    }
    let missing = s.enrich_missing_consent();
    if !missing.is_empty() {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            format!(
                "Sending case data to {} has not been approved (FLOW › Settings › AI services)",
                missing.join(", ")
            ),
        ));
    }
    let missing = case_missing_consent(&st, &s);
    if !missing.is_empty() {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            format!(
                "Sending the content of this case to {} has not been approved for this case",
                missing.join(", ")
            ),
        ));
    }
    if only
        .as_deref()
        .is_some_and(|o| o != "transcribe" && o != "translate")
    {
        return Err(ApiError::bad("Invalid selection"));
    }
    let job = {
        let mut m = jobs().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(j) = m.get(&st.db_path)
            && j.state
                .lock()
                .map(|s| s["status"] == "running")
                .unwrap_or(false)
        {
            return Ok((StatusCode::ACCEPTED, Json(json!({ "running": true }))));
        }
        let j = Arc::new(Job::default());
        *j.state.lock().unwrap_or_else(|e| e.into_inner()) =
            json!({ "status": "running", "startedMs": crate::time::now_ms(), "log": [] });
        m.insert(st.db_path.clone(), j.clone());
        j
    };
    let st2 = st.clone();
    let started = job.clone();
    let spawned = std::thread::Builder::new()
        .name("ai-enrich".into())
        .spawn(move || {
            let st = st2;
            let set = |f: &dyn Fn(&mut J)| {
                if let Ok(mut s) = job.state.lock() {
                    f(&mut s);
                }
            };
            let c = match st.pool.connect() {
                Ok(c) => c,
                Err(e) => {
                    set(&|s| {
                        s["status"] = json!("failed");
                        s["error"] = json!(e.to_string());
                    });
                    return;
                }
            };
            let reader = |sha: &str, _p: Option<&str>| -> Option<Vec<u8>> {
                crate::similarity_api::media_bytes(&st, &c, sha)
            };
            let opts = flown6_ai::enrich::Options {
                case: &st.db_path,
                sidecar: &st.notes_state.path,
                settings: &s,
                config_dir: st.config_dir.as_deref(),
                author: &actor,
                media: &reader,
                redo_failed: redo,
                only: only.as_deref(),
            };
            let mut progress = |p: &flown6_ai::enrich::Progress| {
                set(&|s| s["progress"] = serde_json::to_value(p).unwrap_or(J::Null));
            };
            let mut log = |line: &str| {
                set(&|s| {
                    if let Some(a) = s["log"].as_array_mut() {
                        a.push(json!(line));
                        if a.len() > 200 {
                            a.remove(0);
                        }
                    }
                });
            };
            let r = crate::api::caught(|| {
                flown6_ai::enrich::run(&opts, &mut progress, &mut log, &job.cancel)
            });
            if flown6_case::enrich::any(&c, "notes") {
                st.catalog.enriched.store(true, Ordering::SeqCst);
            }
            st.bump();
            set(&|s| {
                s["finishedMs"] = json!(crate::time::now_ms());
                match &r {
                    Ok(Ok(sum)) => {
                        s["status"] = json!("done");
                        s["summary"] = serde_json::to_value(sum).unwrap_or(J::Null);
                    }
                    Ok(Err(flown6_ai::AiError::Cancelled)) => s["status"] = json!("cancelled"),
                    Ok(Err(e)) => {
                        s["status"] = json!("failed");
                        s["error"] = json!(e.to_string());
                    }
                    Err(e) => {
                        s["status"] = json!("failed");
                        s["error"] = json!(e);
                    }
                }
            });
        });
    if let Err(e) = spawned {
        // Otherwise the job would stay "running" and block every later run and "clear".
        if let Ok(mut s) = started.state.lock() {
            s["status"] = json!("failed");
            s["error"] = json!(e.to_string());
        }
        return Err(ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()));
    }
    Ok((StatusCode::ACCEPTED, Json(json!({ "running": true }))))
}

async fn cancel(State(st): State<AppRef>) -> ApiResult<StatusCode> {
    if let Some(j) = job_of(&st) {
        j.cancel.store(true, Ordering::SeqCst);
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Clear {
    what: String,
}

async fn clear(
    State(st): State<AppRef>,
    Actor(actor): Actor,
    Json(b): Json<Clear>,
) -> ApiResult<Json<J>> {
    if !matches!(
        b.what.as_str(),
        "transcripts" | "translations" | "failed" | "all"
    ) {
        return Err(ApiError::bad("Invalid selection"));
    }
    if job_of(&st).is_some_and(|j| {
        j.state
            .lock()
            .map(|s| s["status"] == "running")
            .unwrap_or(false)
    }) {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "An enrichment is running".into(),
        ));
    }
    let st2 = st.clone();
    let n = crate::launcher::blocking(move || {
        let s = flown6_case::enrich::EnrichStore::open(&st2.notes_state.path)
            .map_err(ApiError::from)?;
        let n = s.clear(&b.what).map_err(ApiError::from)?;
        let notes = st2.notes.lock().unwrap_or_else(|e| e.into_inner());
        notes
            .log(&actor, "ai.clear", None, Some(&format!("{}: {n}", b.what)))
            .map_err(ApiError::from)?;
        Ok(n)
    })
    .await?;
    let still = with_conn(&st, |c| Ok(flown6_case::enrich::any(c, "notes"))).await?;
    st.catalog.enriched.store(still, Ordering::SeqCst);
    st.bump();
    Ok(Json(json!({ "removed": n })))
}
