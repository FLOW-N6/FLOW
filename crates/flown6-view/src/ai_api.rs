//! AI services in FLOW (ADR 0071): settings, models and the service for other machines.
//!
//! - `GET/POST /api/ai/config`: settings (`ai.json`; keys never in a response), what this build
//!   can do, paired AI nodes.
//! - `POST /api/ai/consent`: consent for a cloud service.
//! - `POST /api/ai/test`: connection test (sends no case data) or load test of a local model.
//! - `/api/ai/models…`: catalog, download with progress, cancel, delete, import/export as package.
//! - `/api/ai/service/v1/…`: the local engine for other FLOW machines (role "AI" in network mode,
//!   reached over mutual TLS; [`flown6_ai::service`]).

use crate::api::{ApiError, ApiResult};
use crate::launcher::{HubRef, blocking};
use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::{get, post};
use flown6_ai::settings::AiSettings;
use serde::Deserialize;
use serde_json::{Value as J, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

pub fn routes(r: Router<HubRef>) -> Router<HubRef> {
    settings_routes(r)
        .route("/api/ai/service/v1/models", get(service_models))
        .route(
            "/api/ai/service/v1/audio/transcriptions",
            // Recordings of up to several hundred MB (default limit of axum: 2 MB).
            post(service_transcribe).layer(axum::extract::DefaultBodyLimit::max(1 << 30)),
        )
        .route("/api/ai/service/v1/translate", post(service_translate))
}

/// The settings and models only, without the service for other machines: FLOW Explore offers
/// them too, so that "By meaning" without an embedding service can open the AI settings (G14).
pub fn settings_routes(r: Router<HubRef>) -> Router<HubRef> {
    r.route("/api/ai/config", get(get_config).post(set_config))
        .route("/api/ai/consent", post(set_consent))
        .route("/api/ai/test", post(test))
        .route("/api/ai/models", get(models))
        .route("/api/ai/models/download", post(download))
        .route("/api/ai/models/cancel", post(cancel_download))
        .route("/api/ai/models/delete", post(delete_model))
        .route("/api/ai/models/import", post(import_model))
        .route("/api/ai/models/export", post(export_model))
}

fn config_dir(h: &HubRef) -> Option<PathBuf> {
    crate::launcher::config_dir(&h.base)
}

fn author(h: &HubRef) -> String {
    h.base
        .author
        .clone()
        .or_else(|| std::env::var("USER").ok())
        .or_else(|| std::env::var("USERNAME").ok())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Examiner".into())
}

fn settings(h: &HubRef) -> AiSettings {
    AiSettings::read(config_dir(h).as_deref())
}

fn internal(e: impl ToString) -> ApiError {
    ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

fn ai_error(e: flown6_ai::AiError) -> ApiError {
    match e {
        flown6_ai::AiError::Input(m) => ApiError(StatusCode::BAD_REQUEST, m),
        flown6_ai::AiError::Model(m) => ApiError(StatusCode::CONFLICT, m),
        flown6_ai::AiError::Audio(m) => ApiError(StatusCode::UNPROCESSABLE_ENTITY, m),
        e @ (flown6_ai::AiError::Service(_) | flown6_ai::AiError::Net(_)) => {
            ApiError(StatusCode::BAD_GATEWAY, e.to_string())
        }
        e => internal(e),
    }
}

/// Is there probably a graphics card (for the recommendation; the build decides whether it is
/// used)?
fn gpu_hint() -> J {
    let nvidia = std::path::Path::new("/proc/driver/nvidia/version").exists()
        || std::process::Command::new("nvidia-smi")
            .arg("-L")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .is_some_and(|o| !o.stdout.is_empty());
    json!({ "nvidia": nvidia })
}

fn describe(h: &HubRef, s: &AiSettings) -> J {
    let dir = config_dir(h);
    let models_dir = s.models_dir(dir.as_deref());
    // Paired machines with the role "AI" (network mode).
    let nodes: Vec<J> = h
        .net
        .config()
        .nodes
        .iter()
        .filter(|n| n.roles.contains(&flown6_net::Role::Ai))
        .map(|n| json!({ "id": n.id, "name": n.name, "addr": n.addr }))
        .collect();
    let net = h.net.config();
    json!({
        "settings": s.public(),
        "persistent": dir.is_some(),
        // No settings saved yet: the dialog proposes the UI language as translation target.
        "firstSetup": !AiSettings::exists(dir.as_deref()),
        // Where the keys of the services go (ADR 0077): "os" (key store of the system), "file"
        // (unencrypted) or "none".
        "keyStore": crate::model_access::KeyStore::for_dir(dir.as_deref()).kind().as_str(),
        "platform": std::env::consts::OS,
        "modelsDir": models_dir.map(|p| p.display().to_string()),
        "capabilities": flown6_ai::service::capabilities(),
        "gpu": gpu_hint(),
        "nodes": nodes,
        "cloudHosts": s.cloud_hosts(),
        // Cloud hosts of transcription/translation: each case must approve them (ADR 0071).
        "enrichCloudHosts": s.enrich_cloud_hosts(),
        "embedCloudHosts": s.embeddings_cloud_hosts(),
        "missingConsent": s.missing_consent(),
        "netEnabled": net.enabled,
        "serving": net.enabled && net.serve && net.has_role(flown6_net::Role::Ai) && s.serve.enabled,
        "roleAi": net.has_role(flown6_net::Role::Ai),
        "busy": flown6_ai::service::busy(),
    })
}

async fn get_config(State(h): State<HubRef>) -> ApiResult<Json<J>> {
    blocking(move || {
        // Keys of older versions leave ai.json on the first look at the settings.
        if let Some(d) = config_dir(&h) {
            AiSettings::migrate_keys(&d);
        }
        let s = settings(&h);
        Ok(Json(describe(&h, &s)))
    })
    .await
}

async fn set_config(State(h): State<HubRef>, Json(b): Json<J>) -> ApiResult<Json<J>> {
    if !b.is_object() || b.to_string().len() > 64_000 {
        return Err(ApiError::bad("Invalid setting"));
    }
    blocking(move || {
        let dir = config_dir(&h).ok_or_else(|| ApiError::bad("No configuration folder"))?;
        let mut s = AiSettings::read(Some(&dir));
        let before = (
            s.transcription.local_model.clone(),
            s.translation.local_model.clone(),
            s.device.clone(),
            s.models_dir.clone(),
        );
        // Consent goes only via `/api/ai/consent`.
        let mut b = b;
        if let Some(o) = b.as_object_mut() {
            o.remove("cloudConsent");
        }
        s.merge_from_ui(&b).map_err(|e| ApiError::bad(&e))?;
        s.write(&dir).map_err(internal)?;
        #[cfg(feature = "ai-local")]
        if before
            != (
                s.transcription.local_model.clone(),
                s.translation.local_model.clone(),
                s.device.clone(),
                s.models_dir.clone(),
            )
        {
            flown6_ai::local::unload_all();
        }
        #[cfg(not(feature = "ai-local"))]
        let _ = before;
        Ok(Json(describe(&h, &s)))
    })
    .await
}

#[derive(Deserialize)]
struct Consent {
    host: String,
    on: bool,
}

async fn set_consent(State(h): State<HubRef>, Json(b): Json<Consent>) -> ApiResult<Json<J>> {
    blocking(move || {
        let dir = config_dir(&h).ok_or_else(|| ApiError::bad("No configuration folder"))?;
        let mut s = AiSettings::read(Some(&dir));
        if b.on && !s.cloud_hosts().contains(&b.host) {
            return Err(ApiError::bad("This service is not configured"));
        }
        s.set_consent(&b.host, b.on, &author(&h));
        s.write(&dir).map_err(internal)?;
        Ok(Json(describe(&h, &s)))
    })
    .await
}

#[derive(Deserialize)]
struct Test {
    /// `transcription` or `translation`.
    task: String,
}

/// Connection test: lists the models of the service (no case data) or loads the local model.
async fn test(State(h): State<HubRef>, Json(b): Json<Test>) -> ApiResult<Json<J>> {
    blocking(move || {
        let s = settings(&h);
        let dir = config_dir(&h);
        use flown6_ai::settings::{Provider, TranslateApi};
        let (provider, ep, node, local, libre) = match b.task.as_str() {
            "transcription" => (
                s.transcription.provider,
                &s.transcription.endpoint,
                &s.transcription.node,
                &s.transcription.local_model,
                false,
            ),
            "translation" => (
                s.translation.provider,
                &s.translation.endpoint,
                &s.translation.node,
                &s.translation.local_model,
                s.translation.api == TranslateApi::Libretranslate,
            ),
            _ => return Err(ApiError::bad("Invalid task")),
        };
        let r = match provider {
            Provider::Off => return Err(ApiError::bad("This task is switched off")),
            Provider::Endpoint => {
                let t = flown6_ai::remote::Transport::endpoint(&ep.base_url, ep.api_key.clone())
                    .map_err(ai_error)?;
                flown6_ai::remote::test(&t, libre).map_err(ai_error)?
            }
            Provider::Node => {
                let d = dir.as_deref().ok_or_else(|| ApiError::bad("No configuration folder"))?;
                let t = flown6_ai::remote::Transport::node(d, node).map_err(ai_error)?;
                flown6_ai::remote::test(&t, false).map_err(ai_error)?
            }
            Provider::Local => {
                #[cfg(feature = "ai-local")]
                {
                    let models = s
                        .models_dir(dir.as_deref())
                        .ok_or_else(|| ApiError::bad("No models folder"))?;
                    let started = std::time::Instant::now();
                    if b.task == "transcription" {
                        flown6_ai::local::LocalTranscriber::new(&models, local, &s.device)
                            .map_err(ai_error)?;
                    } else {
                        flown6_ai::local::LocalTranslator::new(&models, local, &s.device)
                            .map_err(ai_error)?;
                    }
                    json!({ "ok": true, "models": [local], "loadedMs": started.elapsed().as_millis() as u64 })
                }
                #[cfg(not(feature = "ai-local"))]
                {
                    let _ = local;
                    return Err(ApiError::bad("This build has no local engine"));
                }
            }
        };
        Ok(Json(r))
    })
    .await
}

// ------------------------------------------------------------------ Models

#[derive(Default)]
struct Download {
    cancel: AtomicBool,
    state: Mutex<J>,
}

fn downloads() -> &'static Mutex<HashMap<String, Arc<Download>>> {
    static D: OnceLock<Mutex<HashMap<String, Arc<Download>>>> = OnceLock::new();
    D.get_or_init(Default::default)
}

fn models_dir(h: &HubRef) -> ApiResult<PathBuf> {
    let s = settings(h);
    s.models_dir(config_dir(h).as_deref())
        .ok_or_else(|| ApiError::bad("No models folder"))
}

async fn models(State(h): State<HubRef>) -> ApiResult<Json<J>> {
    blocking(move || {
        let dir = models_dir(&h).ok();
        let jobs: serde_json::Map<String, J> = downloads()
            .lock()
            .map(|m| {
                m.iter()
                    .map(|(k, v)| {
                        (
                            k.clone(),
                            v.state.lock().map(|s| s.clone()).unwrap_or(J::Null),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(Json(json!({
            "models": flown6_ai::models::catalog_json(dir.as_deref()),
            "downloads": jobs,
            "modelsDir": dir.map(|d| d.display().to_string()),
            "source": settings(&h).model_source,
        })))
    })
    .await
}

#[derive(Deserialize)]
struct ModelReq {
    id: String,
}

async fn download(State(h): State<HubRef>, Json(b): Json<ModelReq>) -> ApiResult<StatusCode> {
    if flown6_ai::catalog::get(&b.id).is_none() {
        return Err(ApiError::bad("Unknown model"));
    }
    let dir = models_dir(&h)?;
    let source = settings(&h).model_source;
    let d = {
        let mut m = downloads().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(x) = m.get(&b.id)
            && x.state
                .lock()
                .map(|s| s["status"] == "running")
                .unwrap_or(false)
        {
            return Ok(StatusCode::ACCEPTED);
        }
        let d = Arc::new(Download::default());
        *d.state.lock().unwrap_or_else(|e| e.into_inner()) =
            json!({ "status": "running", "done": 0, "total": 0 });
        m.insert(b.id.clone(), d.clone());
        d
    };
    let id = b.id.clone();
    let user = author(&h);
    let state = d.clone();
    std::thread::Builder::new()
        .name("ai-model-download".into())
        .spawn(move || {
            let mut progress = |p: &flown6_ai::models::Progress| {
                if let Ok(mut s) = d.state.lock() {
                    s["done"] = json!(p.done);
                    s["total"] = json!(p.total);
                    s["file"] = json!(p.file);
                }
            };
            let r = flown6_ai::models::download(&dir, &id, &source, &mut progress, &d.cancel);
            if let Ok(mut s) = d.state.lock() {
                match r {
                    Ok(m) => {
                        s["status"] = json!("done");
                        s["modelSha256"] = json!(m.model_sha256());
                        flown6_log::info!(crate::diag::codes::AI_MODEL_INSTALLED);
                        flown6_log::say(&format!(
                            "AI model {id} installed by {user} ({})",
                            m.model_sha256()
                        ));
                    }
                    Err(flown6_ai::AiError::Cancelled) => s["status"] = json!("cancelled"),
                    Err(e) => {
                        s["status"] = json!("failed");
                        s["error"] = json!(e.to_string());
                    }
                }
            }
        })
        .map_err(|e| {
            // Otherwise the entry stays "running" and blocks every further attempt.
            if let Ok(mut s) = state.state.lock() {
                s["status"] = json!("failed");
                s["error"] = json!(e.to_string());
            }
            internal(e)
        })?;
    Ok(StatusCode::ACCEPTED)
}

async fn cancel_download(Json(b): Json<ModelReq>) -> ApiResult<StatusCode> {
    if let Some(d) = downloads().lock().ok().and_then(|m| m.get(&b.id).cloned()) {
        d.cancel.store(true, Ordering::SeqCst);
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_model(State(h): State<HubRef>, Json(b): Json<ModelReq>) -> ApiResult<StatusCode> {
    blocking(move || {
        let dir = models_dir(&h)?;
        #[cfg(feature = "ai-local")]
        flown6_ai::local::unload_all();
        flown6_ai::models::delete(&dir, &b.id).map_err(ai_error)?;
        if let Ok(mut m) = downloads().lock() {
            m.remove(&b.id);
        }
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

#[derive(Deserialize)]
struct ImportReq {
    path: String,
}

async fn import_model(State(h): State<HubRef>, Json(b): Json<ImportReq>) -> ApiResult<Json<J>> {
    blocking(move || {
        let dir = models_dir(&h)?;
        let src = crate::launcher::user_path(&b.path);
        let m = flown6_ai::models::import(&dir, &src).map_err(ai_error)?;
        Ok(Json(json!({ "id": m.id, "modelSha256": m.model_sha256() })))
    })
    .await
}

#[derive(Deserialize)]
struct ExportReq {
    id: String,
    /// Folder or file; a folder gets `<id>.flowmodel`.
    path: String,
}

async fn export_model(State(h): State<HubRef>, Json(b): Json<ExportReq>) -> ApiResult<Json<J>> {
    blocking(move || {
        let dir = models_dir(&h)?;
        let mut dest = crate::launcher::user_path(&b.path);
        if dest.is_dir() {
            dest = dest.join(format!("{}.{}", b.id, flown6_ai::models::PACKAGE_EXT));
        }
        let size = flown6_ai::models::export(&dir, &b.id, &dest).map_err(ai_error)?;
        Ok(Json(
            json!({ "path": dest.display().to_string(), "size": size }),
        ))
    })
    .await
}

// ------------------------------------------------------------------ Service for other machines

/// The service answers only if this machine offers it (setting "offer to other machines").
fn serving(h: &HubRef) -> ApiResult<AiSettings> {
    let s = settings(h);
    if !s.serve.enabled {
        return Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "This machine does not offer its AI services".into(),
        ));
    }
    Ok(s)
}

/// Longest wait for a free slot before answering "busy".
const SLOT_WAIT: std::time::Duration = std::time::Duration::from_secs(1800);

async fn service_models(State(h): State<HubRef>) -> ApiResult<Json<J>> {
    blocking(move || {
        let s = serving(&h)?;
        Ok(Json(flown6_ai::service::models(
            &s,
            config_dir(&h).as_deref(),
        )))
    })
    .await
}

async fn service_transcribe(
    State(h): State<HubRef>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Json<J>> {
    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    blocking(move || {
        let s = serving(&h)?;
        let _slot = flown6_ai::service::acquire(s.serve.parallel, SLOT_WAIT)
            .ok_or_else(|| ApiError(StatusCode::SERVICE_UNAVAILABLE, "AI service busy".into()))?;
        flown6_ai::service::transcribe(&s, config_dir(&h).as_deref(), &ct, &body)
            .map(Json)
            .map_err(ai_error)
    })
    .await
}

async fn service_translate(State(h): State<HubRef>, Json(b): Json<J>) -> ApiResult<Json<J>> {
    blocking(move || {
        let s = serving(&h)?;
        let _slot = flown6_ai::service::acquire(s.serve.parallel, SLOT_WAIT)
            .ok_or_else(|| ApiError(StatusCode::SERVICE_UNAVAILABLE, "AI service busy".into()))?;
        flown6_ai::service::translate(&s, config_dir(&h).as_deref(), &b)
            .map(Json)
            .map_err(ai_error)
    })
    .await
}
