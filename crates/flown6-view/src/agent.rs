//! Agent search (ADR 0045): a language model answers questions about the case. The loop of
//! model call and tools runs in [`crate::agent_run`]; the tools use the same functions as the
//! views. Here live:
//!
//! - the settings (`agent.json` in the configuration folder; keys in the key store shared with
//!   FLOW Identify, ADR 0077, never in a response),
//! - the approval per case for cloud endpoints (sidecar),
//! - the passage to the model ([`chat`], the viewer's only network connection, via
//!   `flown6_net::llm`; only the search loop on the server calls it, there is no route that lets a
//!   page call the model with messages of its own),
//! - a read-only SQL query for the tool `sql_query`,
//! - the conversations in the sidecar.
//!
//! The icon is always there (ADR 0077). As long as no model is set up, a search
//! (`POST /api/agent/runs`) is refused with `403` without opening a connection.
//!
//! Conversations are written only by the server's search loop ([`crate::agent_run`]): there is
//! no route that stores a body sent by a page (ADR 0045, addendum 2026-11-27), so a stored
//! question, its steps and the answer labelled "attested" all come from a run on this server.

use crate::api::{Actor, ApiError, ApiResult, AppRef, cell, with_conn};
use crate::model_access::{self, KeyStore};
use crate::query::{self, Params};
use axum::Json;
use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use flown6_net::llm::Endpoint;
use serde::{Deserialize, Serialize};
use serde_json::{Value as J, json};
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

/// Environment variable for the key, if none is typed or saved.
pub const KEY_ENV: &str = "FLOWN6_AGENT_API_KEY";
/// Time budget of a model call (local models are slow).
const COMPLETE_TIMEOUT: Duration = Duration::from_secs(600);
/// Time budget of a call of "Test model" (a local model may have to be loaded first).
const TEST_TIMEOUT: Duration = Duration::from_secs(180);
/// Time budget of an SQL query of the agent.
const SQL_BUDGET: Duration = Duration::from_secs(20);
const SQL_MAX_ROWS: usize = 50;
const SQL_MAX_CELL: usize = 1000;
const SQL_MAX_LEN: usize = 8000;
/// Largest string or blob a query of the agent may build (`zeroblob`, `group_concat`, `printf`
/// with a huge width): without it one query can allocate about 1 GB per value within the time
/// budget – in server mode anyone allowed to ask the agent could exhaust the memory.
const SQL_MAX_VALUE: i32 = 16 * 1024 * 1024;
/// Size of a stored conversation (JSON).
pub(crate) const MAX_BODY: usize = 1_500_000;

pub fn routes() -> Router<AppRef> {
    Router::new()
        .route("/api/agent/config", get(get_config).post(set_config))
        .route("/api/agent/forget-key", post(forget_key))
        .route("/api/agent/reset", post(reset))
        .route("/api/agent/test", post(test_model))
        .route("/api/agent/consent", post(set_consent))
        .route("/api/agent/models", get(models))
        .route("/api/agent/sql", post(sql))
        .route("/api/agent/records", get(records))
        .route("/api/agent/thread", get(thread))
        .route("/api/agent/conversations", get(conversations))
        .route(
            "/api/agent/conversations/{id}",
            get(conversation).delete(delete_conversation),
        )
        .route(
            "/api/agent/conversations/{id}/share",
            post(share_conversation),
        )
        .merge(crate::agent_run::routes())
}

// ------------------------------------------------------------------ Settings

/// `agent.json` in the configuration folder. Keys are not in it: they live in the key store shared
/// with FLOW Identify ([`crate::model_access`], ADR 0077).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// `anthropic`, `openai` or `local` (own server). Empty: not set up, no connection is opened.
    pub provider: String,
    /// Base URL of the own server (`…/v1`).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub base_url: String,
    /// Model name per provider.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub models: BTreeMap<String, String>,
    /// Maximum number of tool rounds per question.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_steps: Option<u32>,
    /// Before ADR 0077: one model for the one endpoint in `base_url`. Read only.
    #[serde(skip_serializing_if = "String::is_empty")]
    model: String,
    /// Before ADR 0077: the key in this file. Moved into the key store on the first read.
    #[serde(skip_serializing_if = "Option::is_none")]
    api_key: Option<String>,
}

const SETTINGS_FILE: &str = "agent.json";

impl Settings {
    /// Settings of an older version (endpoint, model, key in the file) in today's form.
    fn upgraded(mut self) -> Settings {
        if self.provider.is_empty() && !self.base_url.is_empty() {
            let host = model_access::url_authority(&self.base_url).unwrap_or_default();
            self.provider = match host.as_str() {
                "api.anthropic.com" => "anthropic",
                "api.openai.com" => "openai",
                _ => "local",
            }
            .to_string();
            if self.provider != "local" {
                self.base_url.clear();
            }
        }
        if !self.model.is_empty() && !self.provider.is_empty() {
            let m = std::mem::take(&mut self.model);
            self.models.entry(self.provider.clone()).or_insert(m);
        }
        self
    }

    /// The model asked: the named one, for the cloud providers otherwise their default.
    pub fn model(&self) -> String {
        self.models
            .get(&self.provider)
            .filter(|m| !m.is_empty())
            .cloned()
            .or_else(|| model_access::default_model(&self.provider).map(str::to_string))
            .unwrap_or_default()
    }

    /// Set up: a provider is chosen and it is clear which model to ask. Only then a connection is
    /// ever opened.
    pub fn configured(&self) -> bool {
        model_access::is_provider(&self.provider) && !self.model().is_empty()
    }

    /// Address of the own server the key belongs to (`None`: provider with a fixed address).
    fn key_url(&self) -> Option<String> {
        model_access::effective_base_url(&self.provider, Some(&self.base_url))
    }

    /// OpenAI-compatible base URL that is called.
    fn endpoint_url(&self) -> Option<String> {
        model_access::cloud_base_url(&self.provider)
            .map(str::to_string)
            .or_else(|| self.key_url())
    }

    fn endpoint(&self) -> Option<Endpoint> {
        Endpoint::parse(&self.endpoint_url()?).ok()
    }
}

fn read_settings(dir: Option<&std::path::Path>) -> Settings {
    dir.and_then(|d| std::fs::read(d.join(SETTINGS_FILE)).ok())
        .and_then(|b| serde_json::from_slice::<Settings>(&b).ok())
        .unwrap_or_default()
        .upgraded()
}

fn write_settings(dir: &std::path::Path, s: &Settings) -> ApiResult<()> {
    let bytes = serde_json::to_vec_pretty(s).map_err(internal)?;
    model_access::write_private(&dir.join(SETTINGS_FILE), &bytes).map_err(internal)
}

/// The settings and the key store; a key an older version left in `agent.json` moves over.
fn load(st: &AppRef) -> (Settings, KeyStore) {
    let dir = st.config_dir.as_deref();
    let store = KeyStore::for_dir(dir);
    let mut s = read_settings(dir);
    if let Some(k) = s.api_key.clone().filter(|k| !k.is_empty())
        && model_access::is_provider(&s.provider)
        && store.adopt(&s.provider, s.key_url().as_deref(), &k)
    {
        s.api_key = None;
        if let Some(d) = dir {
            let _ = write_settings(d, &s);
        }
    }
    (s, store)
}

/// The key to send and where it comes from: typed in this run, saved, or from the environment
/// (`FLOWN6_AGENT_API_KEY`, otherwise the provider's variable as in FLOW Identify).
fn key_of(s: &Settings, store: &KeyStore) -> (Option<String>, Option<&'static str>) {
    let url = s.key_url();
    if let Some(k) = model_access::session_key(&s.provider, url.as_deref()) {
        return (Some(k), Some("session"));
    }
    if let Some(k) = store
        .get(&s.provider, url.as_deref())
        .or_else(|| s.api_key.clone().filter(|k| !k.is_empty()))
    {
        return (Some(k), Some("saved"));
    }
    let env = |v: &str| std::env::var(v).ok().filter(|k| !k.trim().is_empty());
    match env(KEY_ENV).or_else(|| model_access::key_var(&s.provider).and_then(env)) {
        Some(k) => (Some(k), Some("env")),
        None => (None, None),
    }
}

/// What FLOW Identify remembers (`identify.json`): offered as a start while nothing is set up here.
fn suggestion(dir: Option<&std::path::Path>) -> Settings {
    let v: J = dir
        .and_then(|d| std::fs::read(d.join("identify.json")).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(J::Null);
    let provider = v["provider"].as_str().unwrap_or_default();
    if !model_access::is_provider(provider) {
        return Settings::default();
    }
    Settings {
        provider: provider.to_string(),
        base_url: v["baseUrl"].as_str().unwrap_or_default().to_string(),
        models: serde_json::from_value(v["models"].clone()).unwrap_or_default(),
        ..Settings::default()
    }
}

/// State for the UI: never a key.
fn describe(st: &AppRef, s: &Settings, store: &KeyStore) -> ApiResult<J> {
    let configured = s.configured();
    // Nothing chosen yet: show what FLOW Identify uses, as a proposal only.
    let shown = if s.provider.is_empty() {
        let mut p = suggestion(st.config_dir.as_deref());
        p.max_steps = s.max_steps;
        p
    } else {
        s.clone()
    };
    let ep = configured.then(|| s.endpoint()).flatten();
    let host = ep.as_ref().map(Endpoint::authority);
    let consent = match &host {
        Some(h) => flown6_case::notes::read_shared(&st.notes, |n| n.agent_consent(h))?,
        None => None,
    };
    let (key, source) = if configured {
        key_of(s, store)
    } else {
        (None, None)
    };
    let saved = store.saved();
    Ok(json!({
        "available": true,
        "configured": configured,
        "provider": shown.provider,
        "baseUrl": shown.base_url,
        "models": shown.models,
        "model": if configured { s.model() } else { String::new() },
        "defaults": {
            "anthropic": model_access::default_model("anthropic"),
            "openai": model_access::default_model("openai"),
        },
        "keySet": key.is_some(),
        "keySource": source,
        "savedKeys": saved.keys().map(|k| (k.clone(), true)).collect::<BTreeMap<_, _>>(),
        "keyUrls": saved,
        // Where a saved key goes: "os" (key store of the system), "file" (unencrypted) or "none".
        "keyStore": store.kind().as_str(),
        "platform": std::env::consts::OS,
        "env": {
            "anthropic": model_access::env_set("ANTHROPIC_API_KEY") || model_access::env_set(KEY_ENV),
            "openai": model_access::env_set("OPENAI_API_KEY") || model_access::env_set(KEY_ENV),
            "local": model_access::env_set("FLOWN6_API_KEY") || model_access::env_set(KEY_ENV),
            // Only the host: the URL itself may carry credentials.
            "localHost": std::env::var("FLOWN6_BASE_URL").ok().as_deref().and_then(model_access::url_authority),
        },
        "maxSteps": s.max_steps.unwrap_or(12),
        "host": host,
        "local": ep.as_ref().map(Endpoint::is_local),
        "consent": consent,
        "persistent": st.config_dir.is_some(),
    }))
}

async fn get_config(State(st): State<AppRef>) -> ApiResult<Json<J>> {
    blocking(st, |st| {
        let (s, store) = load(&st);
        describe(&st, &s, &store).map(Json)
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetConfig {
    provider: Option<String>,
    /// Own server only.
    base_url: Option<String>,
    /// Model of the provider; empty = the provider's default.
    model: Option<String>,
    /// A typed key: used for this run, saved only with `save_key`.
    api_key: Option<String>,
    #[serde(default)]
    save_key: bool,
    max_steps: Option<u32>,
}

fn opt(s: &Option<String>) -> Option<&str> {
    s.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

fn check_form(
    provider: Option<&str>,
    base_url: Option<&str>,
    model: Option<&str>,
    key: Option<&str>,
) -> ApiResult<()> {
    if provider.is_some_and(|p| !model_access::is_provider(p)) {
        return Err(ApiError::bad(
            "The provider must be anthropic, openai or local",
        ));
    }
    if let Some(u) = base_url {
        Endpoint::parse(u).map_err(|e| ApiError::bad(&e.to_string()))?;
    }
    if model.is_some_and(|m| m.len() > 200) || key.is_some_and(|k| k.len() > 4096) {
        return Err(ApiError::bad("Invalid setting"));
    }
    Ok(())
}

async fn set_config(State(st): State<AppRef>, Json(b): Json<SetConfig>) -> ApiResult<Json<J>> {
    check_form(
        opt(&b.provider),
        opt(&b.base_url),
        opt(&b.model),
        opt(&b.api_key),
    )?;
    if b.max_steps.is_some_and(|n| !(1..=50).contains(&n)) {
        return Err(ApiError::bad("Invalid setting"));
    }
    let r = blocking(st.clone(), move |st| {
        let Some(dir) = st.config_dir.clone() else {
            return Err(ApiError::bad("No configuration folder"));
        };
        let (mut s, store) = load(&st);
        if let Some(p) = opt(&b.provider) {
            s.provider = p.to_string();
        }
        if let Some(u) = &b.base_url {
            s.base_url = u.trim().to_string();
        }
        if let Some(m) = &b.model {
            match m.trim() {
                "" => s.models.remove(&s.provider),
                m => s.models.insert(s.provider.clone(), m.to_string()),
            };
        }
        if let Some(n) = b.max_steps {
            s.max_steps = Some(n);
        }
        if s.provider == "local" && s.model().is_empty() {
            return Err(ApiError::bad("No model configured"));
        }
        let url = s.key_url();
        if let Some(k) = opt(&b.api_key) {
            model_access::set_session_key(&s.provider, url.as_deref(), k);
        }
        // "Save key": the typed one, or the one typed earlier in this run.
        if b.save_key
            && let Some(k) = model_access::session_key(&s.provider, url.as_deref())
        {
            store
                .set(&s.provider, url.as_deref(), &k)
                .map_err(|e| ApiError::bad(&format!("The key could not be saved: {e}")))?;
            // From now on it comes from the store.
            model_access::forget_session_key(&s.provider, url.as_deref());
            s.api_key = None;
        }
        write_settings(&dir, &s)?;
        describe(&st, &s, &store).map(Json)
    })
    .await;
    st.bump();
    r
}

#[derive(Deserialize)]
struct ForgetKey {
    provider: String,
}

/// "Forget key": removes the saved key of a provider (and the one typed in this run).
async fn forget_key(State(st): State<AppRef>, Json(b): Json<ForgetKey>) -> ApiResult<Json<J>> {
    // Only the key of a language model provider: the keys of the AI services (transcription,
    // translation, embeddings) are forgotten in their own settings.
    if !model_access::is_provider(&b.provider) {
        return Err(ApiError::bad("Unknown provider"));
    }
    let r = blocking(st.clone(), move |st| {
        let (mut s, store) = load(&st);
        store.forget(&b.provider).map_err(|e| ApiError::bad(&e))?;
        if s.provider == b.provider {
            model_access::forget_session_key(&b.provider, s.key_url().as_deref());
        }
        if s.provider == b.provider
            && s.api_key.take().is_some()
            && let Some(d) = &st.config_dir
        {
            write_settings(d, &s)?;
        }
        describe(&st, &s, &store).map(Json)
    })
    .await;
    st.bump();
    r
}

/// "Remove setup": back to the state in which no connection is ever opened. Saved keys stay (FLOW
/// Identify uses them too); they go with "Forget key".
async fn reset(State(st): State<AppRef>) -> ApiResult<Json<J>> {
    let r = blocking(st.clone(), |st| {
        let (old, store) = load(&st);
        let s = Settings {
            max_steps: old.max_steps,
            ..Settings::default()
        };
        if let Some(d) = &st.config_dir {
            write_settings(d, &s)?;
        }
        describe(&st, &s, &store).map(Json)
    })
    .await;
    st.bump();
    r
}

#[derive(Deserialize)]
struct SetConsent {
    on: bool,
}

/// Approval for the configured cloud endpoint in this case.
async fn set_consent(
    State(st): State<AppRef>,
    Actor(actor): Actor,
    Json(b): Json<SetConsent>,
) -> ApiResult<Json<J>> {
    let r = blocking(st.clone(), move |st| {
        let (s, store) = load(&st);
        let ep = s
            .configured()
            .then(|| s.endpoint())
            .flatten()
            .ok_or_else(|| ApiError::bad("No endpoint configured"))?;
        {
            let n = st.notes.lock().unwrap_or_else(|e| e.into_inner());
            n.set_agent_consent(&ep.authority(), b.on, &actor)?;
        }
        describe(&st, &s, &store).map(Json)
    })
    .await;
    st.bump();
    r
}

// ------------------------------------------------------------------ Modell

/// Endpoint, key and model, if agent search is set up and (for the cloud) approved.
pub(crate) fn ready(
    st: &AppRef,
    need_consent: bool,
) -> ApiResult<(Endpoint, Option<String>, Settings)> {
    let (s, store) = load(st);
    if !s.configured() {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "Agent search is not set up".into(),
        ));
    }
    let url = s.endpoint_url().unwrap_or_default();
    let ep = Endpoint::parse(&url).map_err(|e| ApiError::bad(&e.to_string()))?;
    if need_consent && !ep.is_local() {
        // Every step of every search asks this: a read connection, not the case's writer.
        let consent =
            flown6_case::notes::read_shared(&st.notes, |n| n.agent_consent(&ep.authority()))?;
        if consent.is_none() {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "Sending case data to the cloud endpoint has not been approved for this case"
                    .into(),
            ));
        }
    }
    let (key, _) = key_of(&s, &store);
    Ok((ep, key, s))
}

/// Error message of the provider (`{"error": {"message": …}}` or `{"error": "…"}`).
fn provider_message(v: &J) -> String {
    let msg = v["error"]["message"]
        .as_str()
        .or_else(|| v["error"].as_str())
        .or_else(|| v["message"].as_str())
        .or_else(|| v["detail"].as_str())
        .unwrap_or("");
    msg.chars().take(600).collect()
}

fn provider_error(status: u16, v: &J) -> ApiError {
    ApiError(
        StatusCode::BAD_GATEWAY,
        format!(
            "The language model responded with {status}: {}",
            provider_message(v)
        ),
    )
}

fn net_error(e: flown6_net::NetError) -> ApiError {
    ApiError(
        StatusCode::BAD_GATEWAY,
        format!("Language model not reachable: {e}"),
    )
}

fn model_ids(v: &J) -> Vec<String> {
    let mut ids: Vec<String> = v["data"]
        .as_array()
        .or_else(|| v["models"].as_array())
        .map(|a| {
            a.iter()
                .filter_map(|m| m["id"].as_str().or_else(|| m["name"].as_str()))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    ids.sort();
    ids.dedup();
    ids
}

/// Models of the endpoint (`GET /models`). Sends no case data, hence without approval; but
/// only when set up.
async fn models(State(st): State<AppRef>) -> ApiResult<Json<J>> {
    let (ep, key, _) = blocking(st, |st| ready(&st, false)).await?;
    let (status, v) = flown6_net::llm::request(
        &ep,
        http::Method::GET,
        "models",
        key.as_deref(),
        None,
        Duration::from_secs(20),
    )
    .await
    .map_err(net_error)?;
    if !(200..300).contains(&status) {
        return Err(provider_error(status, &v));
    }
    Ok(Json(json!({ "models": model_ids(&v) })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TestRequest {
    provider: String,
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    api_key: Option<String>,
}

/// "Test model" with the values of the form, before anything is saved: the same call as a question
/// (`/chat/completions` with a tool), but without any case data – hence without approval. Saves
/// nothing. Always answers 200 with `ok` and, if not ok, the reason (which never contains the key).
/// An own server without a model name is only asked for its models.
async fn test_model(State(st): State<AppRef>, Json(b): Json<TestRequest>) -> ApiResult<Json<J>> {
    check_form(
        Some(b.provider.as_str()),
        opt(&b.base_url),
        opt(&b.model),
        opt(&b.api_key),
    )?;
    let form = Settings {
        provider: b.provider.clone(),
        base_url: opt(&b.base_url).unwrap_or_default().to_string(),
        models: opt(&b.model)
            .map(|m| (b.provider.clone(), m.to_string()))
            .into_iter()
            .collect(),
        ..Settings::default()
    };
    let typed = opt(&b.api_key).map(str::to_string);
    let (ep, key) = {
        let form = form.clone();
        blocking(st, move |st| {
            let url = form.endpoint_url().unwrap_or_default();
            let ep = Endpoint::parse(&url).map_err(|e| ApiError::bad(&e.to_string()))?;
            let key = typed.or_else(|| {
                let (k, source) = key_of(&form, &KeyStore::for_dir(st.config_dir.as_deref()));
                // A key from the environment has no address of its own: for the own server it
                // goes only to the address configured here or in `FLOWN6_BASE_URL`, not to any
                // address a test names.
                let saved = read_settings(st.config_dir.as_deref());
                let env_allowed = form.provider != "local"
                    || form.key_url() == model_access::effective_base_url("local", None)
                    || (saved.provider == "local" && form.key_url() == saved.key_url());
                k.filter(|_| source != Some("env") || env_allowed)
            });
            Ok((ep, key))
        })
        .await?
    };
    let fail = |e: String| Ok(Json(json!({ "ok": false, "error": e })));
    let model = form.model();
    // Best effort: the names the server offers (not every provider lists them this way).
    let listed = match flown6_net::llm::request(
        &ep,
        http::Method::GET,
        "models",
        key.as_deref(),
        None,
        Duration::from_secs(20),
    )
    .await
    {
        Ok((s, v)) if (200..300).contains(&s) => Ok(model_ids(&v)),
        Ok((s, v)) => Err(format!(
            "The language model responded with {s}: {}",
            provider_message(&v)
        )),
        // Not reachable at all (no connection, TLS, timeout): the chat request goes to the
        // same server and would only wait as long again, twice.
        Err(e) => return fail(format!("Language model not reachable: {e}")),
    };
    if model.is_empty() {
        return match listed {
            Ok(models) => Ok(Json(json!({ "ok": true, "models": models }))),
            Err(e) => fail(e),
        };
    }
    let models = listed.unwrap_or_default();
    let ask = |with_tool: bool| {
        let mut req = json!({
            "model": model,
            "messages": [
                {"role": "system", "content": "This is a connection test. Follow the instruction exactly."},
                {"role": "user", "content": "Call the tool `ping` with the text \"ok\"."},
            ],
            "temperature": 0.1,
            "stream": false,
        });
        if with_tool {
            req["tools"] = json!([{
                "type": "function",
                "function": {
                    "name": "ping",
                    "description": "Connection test: call it once with the text \"ok\".",
                    "parameters": {
                        "type": "object",
                        "properties": {"text": {"type": "string"}},
                        "required": ["text"],
                    },
                },
            }]);
        }
        let (ep, key) = (ep.clone(), key.clone());
        async move {
            let r = flown6_net::llm::request(
                &ep,
                http::Method::POST,
                "chat/completions",
                key.as_deref(),
                Some(&req),
                TEST_TIMEOUT,
            )
            .await;
            match r {
                Ok((s, v)) if (200..300).contains(&s) && !v["choices"][0].is_null() => Ok(v),
                Ok((s, v)) => Err(format!(
                    "The language model responded with {s}: {}",
                    provider_message(&v)
                )),
                Err(e) => Err(format!("Language model not reachable: {e}")),
            }
        }
    };
    let started = std::time::Instant::now();
    let (tools, tools_error) = match ask(true).await {
        Ok(v) => (
            v["choices"][0]["message"]["tool_calls"]
                .as_array()
                .is_some_and(|a| !a.is_empty()),
            None,
        ),
        // Some servers refuse a request with tools outright: does the model answer at all?
        Err(first) => match ask(false).await {
            Ok(_) => (false, Some(first)),
            Err(_) => return fail(first),
        },
    };
    Ok(Json(json!({
        "ok": true,
        "ms": started.elapsed().as_millis() as u64,
        "tools": tools,
        "toolsError": tools_error,
        "model": model,
        "models": models,
    })))
}

/// Who a model call is made for: recorded in its attestation.
#[derive(Clone, Copy)]
pub(crate) struct Caller<'a> {
    pub conversation: Option<&'a str>,
    pub actor: &'a str,
}

fn sha256_hex(b: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    flown6_catalog::hex(&Sha256::digest(b))
}

/// Asks the model once: the step of a search that runs on the server
/// ([`crate::agent_run`]). Every successful call is attested in the sidecar
/// (`agent_attestations`): time (UTC), the model the endpoint reports, the endpoint host, and the
/// SHA-256 of the request and response bodies as sent and received, plus the hash of the answer
/// text. The response carries the same values as `attestation`.
pub(crate) async fn chat(
    st: &AppRef,
    messages: Vec<J>,
    tools: Option<J>,
    who: Caller<'_>,
) -> ApiResult<J> {
    let (ep, key, s) = blocking(st.clone(), |st| ready(&st, true)).await?;
    let mut req = json!({
        "model": s.model(),
        "messages": messages,
        "temperature": 0.1,
        "stream": false,
    });
    if let Some(t) = tools.filter(|t| t.as_array().is_some_and(|a| !a.is_empty())) {
        req["tools"] = t;
    }
    let x = flown6_net::llm::exchange(
        &ep,
        http::Method::POST,
        "chat/completions",
        key.as_deref(),
        &req,
        COMPLETE_TIMEOUT,
    )
    .await
    .map_err(net_error)?;
    let (status, v) = (x.status, &x.value);
    if !(200..300).contains(&status) {
        return Err(provider_error(status, v));
    }
    let choice = &v["choices"][0];
    if choice.is_null() {
        return Err(provider_error(status, v));
    }
    let content =
        crate::agent_run::without_thinking(choice["message"]["content"].as_str().unwrap_or(""));
    let att = flown6_case::agent::AgentAttestation {
        conversation: who.conversation.map(str::to_string),
        at: crate::time::now_ms(),
        model: v["model"].as_str().map(str::to_string),
        host: ep.authority(),
        request_sha256: sha256_hex(&x.sent),
        response_sha256: sha256_hex(&x.received),
        content_sha256: (!content.is_empty()).then(|| sha256_hex(content.as_bytes())),
        author: who.actor.to_string(),
    };
    // A sidecar that cannot be written (read-only medium) does not stop the search; the answer
    // then has no record and is labelled unattested when stored.
    let recorded = {
        let (st2, a2) = (st.clone(), att.clone());
        blocking(st.clone(), move |_| {
            let n = st2.notes.lock().unwrap_or_else(|e| e.into_inner());
            n.record_agent_attestation(&a2).map_err(ApiError::from)
        })
        .await
        .is_ok()
    };
    let mut attestation = attestation_json(&att);
    attestation["recorded"] = J::Bool(recorded);
    Ok(json!({
        "message": choice["message"],
        "finishReason": choice["finish_reason"],
        "usage": v["usage"],
        "model": v["model"],
        "attestation": attestation,
    }))
}

/// An attestation as the API and the stored turn show it.
pub(crate) fn attestation_json(a: &flown6_case::agent::AgentAttestation) -> J {
    json!({
        "at": a.at,
        "atUtc": crate::time::iso_from_ms(a.at),
        "model": a.model,
        "host": a.host,
        "requestSha256": a.request_sha256,
        "responseSha256": a.response_sha256,
        "contentSha256": a.content_sha256,
    })
}

/// Labels the turns of a conversation body (`{turns: [...]}`) before it is stored: a turn with
/// an answer is `attested` when the server recorded a model call in this conversation whose
/// answer text has exactly this hash; then `attestation` holds that record. Otherwise
/// `attested: false` (the answer did not come from a model call this server made, or was
/// edited). Nothing is rejected; the label is set by the server, never taken from the body.
pub(crate) fn label_attested(
    n: &flown6_case::notes::Notes,
    conversation: &str,
    body: &mut J,
) -> ApiResult<()> {
    let Some(turns) = body.get_mut("turns").and_then(J::as_array_mut) else {
        return Ok(());
    };
    for t in turns {
        let Some(obj) = t.as_object_mut() else {
            continue;
        };
        obj.remove("attested");
        obj.remove("attestation");
        let Some(answer) = obj
            .get("answer")
            .and_then(J::as_str)
            .filter(|a| !a.is_empty())
        else {
            continue;
        };
        let found = n.agent_attestation_for(conversation, &sha256_hex(answer.as_bytes()))?;
        obj.insert("attested".into(), J::Bool(found.is_some()));
        if let Some(a) = found {
            obj.insert("attestation".into(), attestation_json(&a));
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ Tools

/// Parameters of a tool request that do not belong to the search scope: page, sort, the
/// search text of the data view (ADR 0045: "without its search text") and the tools' arguments.
const NOT_SCOPE: [&str; 7] = [
    "q",
    "sort",
    "offset",
    "limit",
    "includeTotal",
    "keys",
    "key",
];

/// Search scope "Apply current filters": the data view's filters as a WHERE clause on
/// `artifacts a` (like `/api/artifacts`). `None`: nothing restricts (whole case). "Merge
/// duplicates" and "each file once" alone are display defaults and not a search scope;
/// together with a filter they apply too, so the tools see the same as the search.
pub(crate) fn scope_where(p: &Params, cat: &crate::catalog::CaseCatalog) -> Option<query::Sql> {
    let mut q: Params = p
        .iter()
        .filter(|(k, _)| !NOT_SCOPE.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let w = query::artifact_where(&q, cat, query::ALL);
    q.remove("dedupe");
    q.remove("fileOnce");
    let core = query::artifact_where(&q, cat, query::ALL);
    (!core.clauses.is_empty()).then_some(w)
}

/// `FROM` for the clause from [`scope_where`]: with `source_files s` only if it needs it.
pub(crate) fn scope_from(w: &query::Sql) -> &'static str {
    if query::refs(&w.sql(), "s") {
        crate::api::FROM
    } else {
        "artifacts a"
    }
}

/// Tables that `sql_query` may read with a search scope, and their restriction (`{S}` = table
/// of the IDs in the search scope). Each is covered by a TEMP view of the same name.
const SCOPED_TABLES: [(&str, &str); 6] = [
    ("artifacts", "id IN (SELECT id FROM {S})"),
    ("artifact_media", "artifact_id IN (SELECT id FROM {S})"),
    ("thread_messages", "artifact_id IN (SELECT id FROM {S})"),
    (
        "threads",
        "id IN (SELECT thread_id FROM main.thread_messages WHERE artifact_id IN (SELECT id FROM {S}))",
    ),
    (
        "media",
        "sha256 IN (SELECT media_sha256 FROM main.artifact_media WHERE artifact_id IN (SELECT id FROM {S}))",
    ),
    (
        "source_files",
        "id IN (SELECT source_file_id FROM main.artifacts WHERE id IN (SELECT id FROM {S}))",
    ),
];
/// Readable without restriction: the catalog (no case data) and the JSON table functions.
const OPEN_TABLES: [&str; 3] = ["descriptions", "json_each", "json_tree"];

const SCOPE_HINT: &str = "Search scope active (data view filters): sql_query reads only artifacts, \
artifact_media, media, source_files, threads and thread_messages (restricted to the search scope, \
without schema prefix) as well as descriptions. Not readable are artifacts_fts (full text: use \
search_records), main.*, notes.* and all other tables";

/// Unguessable name part of the inner views (128 bits from the random keys of
/// `RandomState`).
fn nonce() -> String {
    use std::hash::{BuildHasher, Hasher};
    let part = || {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(0x464c_4f57);
        h.finish()
    };
    format!("{:016x}{:016x}", part(), part())
}

/// Restricts an own connection to the search scope `w`:
///
/// 1. The IDs in the search scope go into a TEMP table (the same clause as `/api/artifacts`).
/// 2. For each table from [`SCOPED_TABLES`] a TEMP view of the same name covers the table; it
///    reads via an inner view with an unguessable name.
/// 3. An authorizer (SQLite uses it to check every statement on preparation, regardless of alias,
///    subquery, CTE or schema prefix) allows reading only: from the covering views, from
///    [`OPEN_TABLES`] and from the inside of the own views. Everything else (`main.artifacts`,
///    `artifacts_fts` including shadow tables, `notes.*`, derived tables, `sqlite_master`,
///    PRAGMA functions) is rejected.
///
/// Limit: the row count of the whole tables from [`SCOPED_TABLES`] stays countable
/// (`SELECT count(*) FROM main.artifacts`), see the authorizer; contents do not.
///
/// Why the inner view: SQLite names to the authorizer as the origin of an access the name of the
/// innermost FROM entry, and that is also the name of a CTE. `WITH artifacts AS (SELECT …
/// FROM main.artifacts)` would otherwise look like the own view `artifacts`.
fn restrict(conn: &mut rusqlite::Connection, w: &query::Sql) -> ApiResult<()> {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    let names = SCOPED_TABLES
        .iter()
        .map(|(n, _)| format!("'{n}'"))
        .collect::<Vec<_>>()
        .join(",");
    // Case files before schema 4 already have TEMP views of these names (`open_read_only`).
    let taken: i64 = conn.query_row(
        &format!("SELECT count(*) FROM sqlite_temp_master WHERE name IN ({names})"),
        [],
        |r| r.get(0),
    )?;
    if taken > 0 {
        return Err(ApiError::bad(
            "Search scope active: for this older case file sql_query is only available without filters; use search_records",
        ));
    }
    let present: Vec<String> = {
        let mut stmt = conn.prepare(&format!(
            "SELECT name FROM main.sqlite_master WHERE type = 'table' AND name IN ({names})"
        ))?;
        stmt.query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?
    };
    // All names in the case file and in the sidecar, lower-case (for the authorizer).
    let mut existing: std::collections::HashSet<String> = [
        "sqlite_master",
        "sqlite_schema",
        "sqlite_temp_master",
        "sqlite_temp_schema",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    {
        let mut stmt = conn.prepare(
            "SELECT lower(name) FROM main.sqlite_master UNION SELECT lower(name) FROM notes.sqlite_master",
        )?;
        for name in stmt.query_map([], |r| r.get::<_, String>(0))? {
            existing.insert(name?);
        }
    }
    let nonce = nonce();
    let ids = format!("fa_{nonce}_ids");
    let inner = |table: &str| format!("fa_{nonce}_{table}");
    // Only the TEMP database is written: case file and sidecar are opened READ_ONLY.
    conn.execute_batch("PRAGMA query_only = OFF")?;
    let made = (|| -> rusqlite::Result<()> {
        conn.execute_batch(&format!(
            "CREATE TEMP TABLE \"{ids}\" (id INTEGER PRIMARY KEY)"
        ))?;
        // Before the views: the clause names tables without schema and means the real ones.
        conn.execute(
            &format!(
                "INSERT INTO temp.\"{ids}\" SELECT a.id FROM {} WHERE {}",
                scope_from(w),
                w.sql()
            ),
            rusqlite::params_from_iter(w.values.iter()),
        )?;
        for (table, cond) in SCOPED_TABLES {
            if !present.iter().any(|p| p == table) {
                continue;
            }
            let cond = cond.replace("{S}", &format!("temp.\"{ids}\""));
            let inner = inner(table);
            conn.execute_batch(&format!(
                "CREATE TEMP VIEW \"{inner}\" AS SELECT * FROM main.\"{table}\" WHERE {cond}; \
                 CREATE TEMP VIEW \"{table}\" AS SELECT * FROM temp.\"{inner}\";"
            ))?;
        }
        Ok(())
    })();
    conn.execute_batch("PRAGMA query_only = ON")?;
    made?;
    let inner_names: std::collections::HashSet<String> = present
        .iter()
        .map(|t| inner(t))
        .chain(std::iter::once(ids))
        .collect();
    conn.authorizer(Some(move |ctx: AuthContext<'_>| match ctx.action {
        AuthAction::Select | AuthAction::Recursive | AuthAction::Function { .. } => {
            Authorization::Allow
        }
        AuthAction::Read {
            table_name,
            column_name,
        } => {
            let shadow = |t: &str| present.iter().any(|p| p == t);
            let ok = ctx.accessor.is_some_and(|a| inner_names.contains(a))
                || inner_names.contains(table_name)
                || match ctx.database_name {
                    Some("temp") => shadow(table_name),
                    // Without column: if SQLite resolves the own views into the query, it reports
                    // their tables without origin as soon as no column is needed there
                    // (`count(*)`, join only via the row ID). That cannot be distinguished from
                    // `SELECT count(*) FROM main.artifacts`. This makes readable
                    // only the row count of the whole table, no content: every column, including the
                    // row ID, needs the approval above.
                    Some("main") => {
                        OPEN_TABLES.contains(&table_name)
                            || (column_name.is_empty() && shadow(table_name))
                    }
                    Some(_) => false,
                    // FROM entry from which no column is read (`count(*)`): SQLite names
                    // only the name as it appears in the query, without schema, and that also for
                    // CTEs. An own view covers the table of the same name; every other
                    // name that exists in the case file or in the sidecar is blocked (otherwise
                    // the row count of e.g. `artifacts_fts` would be readable).
                    None => {
                        let t = table_name.to_ascii_lowercase();
                        column_name.is_empty()
                            && (shadow(&t)
                                || OPEN_TABLES.contains(&t.as_str())
                                || !existing.contains(&t))
                    }
                };
            if ok {
                Authorization::Allow
            } else {
                Authorization::Deny
            }
        }
        _ => Authorization::Deny,
    }))?;
    Ok(())
}

fn sql_error(e: rusqlite::Error, scoped: bool) -> ApiError {
    let denied = matches!(
        &e,
        rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::AuthorizationForStatementDenied
    );
    if scoped && denied {
        ApiError::bad(&format!("{SCOPE_HINT}. SQLite: {e}"))
    } else {
        ApiError::bad(&format!("SQL: {e}"))
    }
}

/// Keeps what is personal out of `sql_query` for a person at the browser access: the
/// conversations with the agent (ADR 0079: the author's own unless shared). The routes for
/// conversations check this; without this authorizer `SELECT body FROM notes.agent_conversations`
/// would read everybody's. Everything else stays readable as at the machine itself.
fn hide_personal(conn: &mut rusqlite::Connection) -> ApiResult<()> {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    conn.authorizer(Some(|ctx: AuthContext<'_>| match ctx.action {
        // `database_name` is `None` for a FROM entry without a column read (`count(*)`).
        AuthAction::Read { table_name, .. }
            if table_name.eq_ignore_ascii_case("agent_conversations")
                && matches!(ctx.database_name, None | Some("notes")) =>
        {
            Authorization::Deny
        }
        _ => Authorization::Allow,
    }))?;
    Ok(())
}

/// The restricted connection of one search run ([`restrict`]): the scope of a run is fixed, so
/// its ID table is built at the first `sql_query` and reused by the next ones (on millions of
/// records building it takes seconds). Dropped with the run.
#[derive(Default)]
pub(crate) struct ScopedSql(std::sync::Mutex<Option<rusqlite::Connection>>);

/// `sql_query` on an own connection that is discarded afterwards (or kept in `keep` for the next
/// query of the same run): restricted to the search scope ([`restrict`]) or, without one, only
/// without the personal tables ([`hide_personal`]). If the future is dropped (time budget), the
/// query is cancelled.
async fn own_sql(
    st: &AppRef,
    scope: Option<query::Sql>,
    text: String,
    keep: Option<std::sync::Arc<ScopedSql>>,
) -> ApiResult<Json<J>> {
    // Every own query opens a connection outside the pool (with its own page cache), and
    // `/api/agent/sql` is open to everyone who may view a case: without a bound, parallel
    // requests of many people or searches would open connections without limit. Waiting here
    // counts against the request's time budget like waiting for a pooled connection.
    static OWN_CONNECTIONS: std::sync::LazyLock<tokio::sync::Semaphore> =
        std::sync::LazyLock::new(|| tokio::sync::Semaphore::new(crate::pool::default_size()));
    let _permit = OWN_CONNECTIONS.acquire().await.map_err(internal)?;
    let st = st.clone();
    let cancel = std::sync::Arc::new(crate::pool::Cancel::default());
    let guard = crate::pool::CancelOnDrop(Some(cancel.clone()));
    let r = tokio::task::spawn_blocking(move || {
        let scoped = scope.is_some();
        // Kept only for a scope: without one the connection is cheap to open.
        let keep = keep.filter(|_| scoped);
        let kept = keep
            .as_ref()
            .and_then(|k| k.0.lock().unwrap_or_else(|e| e.into_inner()).take());
        let (mut conn, ready) = match kept {
            Some(c) => (c, true),
            None => (st.pool.connect().map_err(internal)?, false),
        };
        let r = {
            let Some(_armed) = cancel.arm(&conn) else {
                return Err(ApiError(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Query cancelled".into(),
                ));
            };
            if !ready {
                match &scope {
                    Some(w) => restrict(&mut conn, w)?,
                    None => hide_personal(&mut conn)?,
                }
            }
            run_sql(&conn, &text, scoped)
        };
        if let Some(k) = keep {
            let mut slot = k.0.lock().unwrap_or_else(|e| e.into_inner());
            if slot.is_none() {
                *slot = Some(conn);
            }
        }
        let mut v = r?;
        if scoped {
            v["scoped"] = J::Bool(true);
        }
        Ok(Json(v))
    })
    .await
    .map_err(internal)?;
    guard.done();
    r
}

#[derive(Deserialize)]
struct SqlBody {
    sql: String,
}

/// A read-only query on the case file (connection READ_ONLY + query_only; additionally
/// the statement itself must be read-only). At most 50 rows, cells truncated. With data view
/// filters in the query (search scope) the query sees only records in the search scope
/// ([`restrict`]). For a person at the browser access never the conversations of others
/// ([`hide_personal`]).
async fn sql(
    State(st): State<AppRef>,
    personal: Option<axum::Extension<crate::api::Personal>>,
    Query(p): Query<Params>,
    Json(b): Json<SqlBody>,
) -> ApiResult<Json<J>> {
    agent_sql(&st, &p, &b.sql, personal.is_some(), None).await
}

/// [`sql`] for the route and for the tool of a search that runs on the server.
pub(crate) async fn agent_sql(
    st: &AppRef,
    p: &Params,
    sql: &str,
    personal: bool,
    keep: Option<&std::sync::Arc<ScopedSql>>,
) -> ApiResult<Json<J>> {
    let text = sql.trim().trim_end_matches(';').trim().to_string();
    if text.is_empty() || text.len() > SQL_MAX_LEN {
        return Err(ApiError::bad("Empty or overlong query"));
    }
    // Only queries: SQLite treats PRAGMA as reading, but it can change the state of the
    // connection in the pool.
    let first = text
        .split(|c: char| !c.is_ascii_alphabetic())
        .find(|w| !w.is_empty())
        .unwrap_or("")
        .to_ascii_uppercase();
    if !matches!(first.as_str(), "SELECT" | "WITH" | "VALUES") {
        return Err(ApiError::bad("Only read-only queries (SELECT) are allowed"));
    }
    let scope = scope_where(p, &st.catalog);
    let fut = async {
        match scope {
            Some(w) => own_sql(st, Some(w), text, keep.cloned()).await,
            None if personal => own_sql(st, None, text, None).await,
            None => with_conn(st, move |c| run_sql(c, &text, false).map(Json)).await,
        }
    };
    tokio::time::timeout(SQL_BUDGET, fut).await.map_err(|_| {
        ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "Query time limit exceeded".into(),
        )
    })?
}

fn run_sql(c: &rusqlite::Connection, text: &str, scoped: bool) -> ApiResult<J> {
    use rusqlite::limits::Limit;
    // The pooled connection serves the views too: the limit only holds for this query.
    struct Restore<'a>(&'a rusqlite::Connection, i32);
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            let _ = self.0.set_limit(Limit::SQLITE_LIMIT_LENGTH, self.1);
        }
    }
    let before = c.set_limit(Limit::SQLITE_LIMIT_LENGTH, SQL_MAX_VALUE)?;
    let _restore = Restore(c, before);
    let mut stmt = c.prepare(text).map_err(|e| sql_error(e, scoped))?;
    if !stmt.readonly() {
        return Err(ApiError::bad("Only read-only queries (SELECT) are allowed"));
    }
    let cols: Vec<String> = stmt.column_names().map(str::to_string).collect();
    let mut rows = stmt.query([]).map_err(|e| sql_error(e, scoped))?;
    let mut out = Vec::new();
    let mut more = false;
    while let Some(r) = rows.next().map_err(|e| sql_error(e, scoped))? {
        if out.len() == SQL_MAX_ROWS {
            more = true;
            break;
        }
        let row: Vec<J> = (0..cols.len())
            .map(|i| match cell(r, i) {
                J::String(s) if s.chars().count() > SQL_MAX_CELL => J::String(format!(
                    "{} …",
                    s.chars().take(SQL_MAX_CELL).collect::<String>()
                )),
                v => v,
            })
            .collect();
        out.push(row);
    }
    Ok(json!({ "columns": cols, "rows": out, "more": more }))
}

/// Messages of a conversation for `read_thread` (`key=<description>|<thread>`, `offset`,
/// `limit`), newest first. With data view filters in the query only the messages in the
/// search scope; without, the same response as `/api/thread/messages`.
pub(crate) async fn thread(
    State(st): State<AppRef>,
    Query(p): Query<Params>,
) -> ApiResult<Json<J>> {
    let key = p
        .get("key")
        .filter(|k| k.contains('|'))
        .cloned()
        .ok_or_else(|| ApiError::bad("key: <description>|<thread>"))?;
    let scoped = scope_where(&p, &st.catalog).is_some();
    let s2 = st.clone();
    with_conn(&st, move |c| {
        if !scoped {
            let (d, t) = key.split_once('|').unwrap_or((&key, ""));
            return Ok(Json(crate::api::thread_messages_json(c, &s2, d, t, &p)?));
        }
        let mut q: Params = p
            .iter()
            .filter(|(k, _)| !NOT_SCOPE.contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for k in ["offset", "limit"] {
            if let Some(v) = p.get(k) {
                q.insert(k.into(), v.clone());
            }
        }
        q.insert("thread".into(), key);
        q.insert("sort".into(), "ts.desc".into());
        let mut page = crate::api::artifacts_page(c, &s2, &q, 300)?;
        let rows = page["rows"].take();
        page["messages"] = rows;
        if let Some(o) = page.as_object_mut() {
            o.remove("rows");
        }
        Ok(Json(page))
    })
    .await
}

/// `search_threads` under a search scope: only conversations with a message in the scope, and
/// their messages, attachments, participants and last activity counted over those messages only.
/// (The conversation list of the view filters conversations by their own annotations and ignores
/// record filters such as "deleted", so it cannot serve a scope.) `p`: the scope, already narrowed
/// by the tool; `q`: full text over the messages, as in the view.
pub(crate) async fn scoped_threads(
    st: &AppRef,
    p: Params,
    q: Option<String>,
    limit: usize,
) -> ApiResult<J> {
    use rusqlite::types::Value;
    let s2 = st.clone();
    with_conn(st, move |c| {
        let cat = &s2.catalog;
        let base: Params = p
            .iter()
            .filter(|(k, _)| !NOT_SCOPE.contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let w = query::artifact_where(&base, cat, query::ALL);
        let wq = q.map(|q| {
            let mut b = base.clone();
            b.insert("q".into(), q);
            query::artifact_where(&b, cat, query::ALL)
        });
        // (description, thread, messages, last time in ns, messages with media)
        let mut rows: Vec<(String, String, i64, Option<i64>, i64)> = Vec::new();
        let mut collect = |sql: &str, values: &[Value], d: Option<&str>| -> ApiResult<()> {
            let mut stmt = c.prepare(sql)?;
            let mut r = stmt.query(rusqlite::params_from_iter(values.iter()))?;
            while let Some(row) = r.next()? {
                let (desc, thread, n, last, att) = match d {
                    Some(d) => (
                        d.to_string(),
                        row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                        row.get(1)?,
                        row.get(2)?,
                        row.get::<_, Option<i64>>(3)?.unwrap_or(0),
                    ),
                    None => (
                        row.get(0)?,
                        row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                        row.get(2)?,
                        row.get(3)?,
                        row.get::<_, Option<i64>>(4)?.unwrap_or(0),
                    ),
                };
                rows.push((desc, thread, n, last, att));
            }
            Ok(())
        };
        if cat.derived {
            let mut sql = format!(
                "SELECT th.description_id, th.thread, count(*), max(a.ts), sum({}) FROM {} \
                 JOIN thread_messages tm ON tm.artifact_id = a.id JOIN threads th ON th.id = tm.thread_id \
                 WHERE {}",
                query::HAS_MEDIA,
                scope_from(&w),
                w.sql()
            );
            let mut values = w.values.clone();
            if let Some(wq) = &wq {
                sql.push_str(&format!(
                    " AND th.id IN (SELECT tq.thread_id FROM thread_messages tq WHERE tq.artifact_id IN \
                     (SELECT a.id FROM {} WHERE {}))",
                    scope_from(wq),
                    wq.sql()
                ));
                values.extend(wq.values.iter().cloned());
            }
            sql.push_str(" GROUP BY th.id");
            collect(&sql, &values, None)?;
        } else {
            // Without the derived tables: grouped by the thread field of each chat description.
            let descs = query::scope_ids(&base, cat).unwrap_or_else(|| cat.ids_where(|_| true));
            let expr = "coalesce(CAST(json_extract(a.data, ?) AS TEXT), '')";
            for d in descs {
                let Some(chat) = cat.get(&d).and_then(|e| e.chat()) else {
                    continue;
                };
                let path = Value::Text(crate::catalog::jpath(&chat.thread));
                let mut sql = format!(
                    "SELECT {expr}, count(*), max(a.ts), sum({}) FROM {} WHERE a.description_id = ? AND {}",
                    query::HAS_MEDIA,
                    scope_from(&w),
                    w.sql()
                );
                let mut values = vec![path.clone(), Value::Text(d.clone())];
                values.extend(w.values.iter().cloned());
                if let Some(wq) = &wq {
                    sql.push_str(&format!(
                        " AND {expr} IN (SELECT {expr} FROM {} WHERE a.description_id = ? AND {})",
                        scope_from(wq),
                        wq.sql()
                    ));
                    values.extend([path.clone(), path, Value::Text(d.clone())]);
                    values.extend(wq.values.iter().cloned());
                }
                sql.push_str(" GROUP BY 1");
                collect(&sql, &values, Some(&d))?;
            }
        }
        let searching = wq.is_some();
        rows.sort_by(|a, b| {
            let by_count = b.2.cmp(&a.2).then(b.3.cmp(&a.3));
            if searching { b.3.cmp(&a.3).then(by_count) } else { by_count }
                .then_with(|| (&a.0, &a.1).cmp(&(&b.0, &b.1)))
        });
        let total = rows.len();
        rows.truncate(limit);
        let mut out = Vec::with_capacity(rows.len());
        for (d, thread, n, last, att) in rows {
            let mut names: Vec<String> = Vec::new();
            if let Some(chat) = cat.get(&d).and_then(|e| e.chat()) {
                let mut tp = base.clone();
                tp.insert("thread".into(), format!("{d}|{thread}"));
                let wt = query::artifact_where(&tp, cat, query::ALL);
                for f in [Some(&chat.sender), chat.recipient.as_ref()]
                    .into_iter()
                    .flatten()
                {
                    let path = Value::Text(crate::catalog::jpath(f));
                    let sql = format!(
                        "SELECT DISTINCT CAST(json_extract(a.data, ?) AS TEXT) FROM {} WHERE {} \
                         AND json_extract(a.data, ?) IS NOT NULL LIMIT 21",
                        scope_from(&wt),
                        wt.sql()
                    );
                    let mut values = vec![path.clone()];
                    values.extend(wt.values.iter().cloned());
                    values.push(path);
                    let mut stmt = c.prepare(&sql)?;
                    let found = stmt.query_map(rusqlite::params_from_iter(values.iter()), |r| {
                        r.get::<_, Option<String>>(0)
                    })?;
                    for name in found {
                        if let Some(name) = name?.filter(|n| !n.is_empty()) {
                            names.push(name);
                        }
                    }
                }
            }
            names.sort();
            names.dedup();
            names.truncate(20);
            out.push(json!({
                "key": format!("{d}|{thread}"),
                "descriptionId": d,
                "thread": thread,
                "participants": names.join(", "),
                "messageCount": n,
                "attachmentCount": att,
                "lastActivity": last.map(|t| t / 1_000_000),
            }));
        }
        Ok(json!({ "total": total, "rows": out }))
    })
    .await
}

/// Artifact IDs for stable keys (`keys=k1,k2`): answers cite records via the
/// `record_key` (ADR 0012), they are opened via the ID.
pub(crate) async fn records(
    State(st): State<AppRef>,
    Query(p): Query<Params>,
) -> ApiResult<Json<J>> {
    let keys: Vec<String> = p
        .get("keys")
        .map(|s| {
            s.split(',')
                .map(str::trim)
                .filter(|k| flown6_case::notes::record_key_of(&format!("r:{k}")).is_some())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if keys.len() > 500 {
        return Err(ApiError::bad("Too many keys"));
    }
    if keys.is_empty() {
        return Ok(Json(json!({ "records": [] })));
    }
    // With a search scope (data view filters in the query) only records in it: `get_record`
    // loads the record via the ID from here.
    let scope = scope_where(&p, &st.catalog);
    with_conn(&st, move |c| {
        let marks = vec!["?"; keys.len()].join(",");
        let mut values: Vec<rusqlite::types::Value> = keys
            .into_iter()
            .map(rusqlite::types::Value::Text)
            .collect();
        let sql = match &scope {
            None => format!(
                "SELECT record_key, MIN(id) FROM artifacts WHERE record_key IN ({marks}) GROUP BY record_key"
            ),
            Some(w) => {
                values.extend(w.values.iter().cloned());
                format!(
                    "SELECT a.record_key, MIN(a.id) FROM {} WHERE a.record_key IN ({marks}) AND {} GROUP BY a.record_key",
                    scope_from(w),
                    w.sql()
                )
            }
        };
        let mut stmt = c.prepare(&sql)?;
        let rows: Vec<J> = stmt
            .query_map(rusqlite::params_from_iter(values.iter()), |r| {
                Ok(json!({ "recordKey": r.get::<_, String>(0)?, "id": r.get::<_, i64>(1)? }))
            })?
            .collect::<Result<_, _>>()?;
        Ok(Json(json!({ "records": rows })))
    })
    .await
}

// ------------------------------------------------------------------ Conversations

/// For a person at the browser access: is this conversation theirs to read / to change?
fn readable(personal: bool, c: &flown6_case::agent::AgentConversation, actor: &str) -> bool {
    !personal || c.shared || c.author == actor
}

pub(crate) fn own(personal: bool, c: &flown6_case::agent::AgentConversation, actor: &str) -> bool {
    !personal || c.author == actor
}

pub(crate) fn not_found() -> ApiError {
    ApiError(StatusCode::NOT_FOUND, "Not found".into())
}

async fn conversations(
    State(st): State<AppRef>,
    Actor(actor): Actor,
    personal: Option<axum::Extension<crate::api::Personal>>,
    Query(p): Query<HashMap<String, String>>,
) -> ApiResult<Json<J>> {
    let personal = personal.is_some();
    let q = p.get("q").cloned().unwrap_or_default();
    if q.chars().count() > 200 {
        return Err(ApiError::bad("Search text too long"));
    }
    blocking(st, move |st| {
        let reader = personal.then_some(actor.as_str());
        let list =
            flown6_case::notes::read_shared(&st.notes, |n| n.agent_conversations_for(&q, reader))?;
        Ok(Json(json!({ "conversations": list })))
    })
    .await
}

pub(crate) fn check_id(id: &str) -> ApiResult<()> {
    if flown6_case::agent::valid_conversation_id(id) {
        Ok(())
    } else {
        Err(ApiError::bad("Invalid identifier"))
    }
}

async fn conversation(
    State(st): State<AppRef>,
    Actor(actor): Actor,
    personal: Option<axum::Extension<crate::api::Personal>>,
    Path(id): Path<String>,
) -> ApiResult<Json<J>> {
    check_id(&id)?;
    let personal = personal.is_some();
    blocking(st, move |st| {
        // A conversation of someone else answers like one that does not exist.
        let (c, body) = flown6_case::notes::read_shared(&st.notes, |n| n.agent_conversation(&id))?
            .filter(|(c, _)| readable(personal, c, &actor))
            .ok_or_else(not_found)?;
        let body: J = serde_json::from_str(&body).unwrap_or(J::Null);
        // A search that still runs on the server: the page follows it instead of the stored turn.
        let run = crate::agent_run::running(&st, &id);
        Ok(Json(json!({ "conversation": c, "body": body, "run": run })))
    })
    .await
}

async fn delete_conversation(
    State(st): State<AppRef>,
    Actor(actor): Actor,
    personal: Option<axum::Extension<crate::api::Personal>>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    check_id(&id)?;
    let personal = personal.is_some();
    let r = blocking(st.clone(), move |st| {
        let n = st.notes.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((c, _)) = n.agent_conversation(&id)?
            && !own(personal, &c, &actor)
        {
            return Err(not_found());
        }
        if n.delete_agent_conversation(&id, &actor)? {
            Ok(StatusCode::NO_CONTENT)
        } else {
            Err(ApiError(StatusCode::NOT_FOUND, "Not found".into()))
        }
    })
    .await;
    // No `bump`: conversations are in no cached answer, and a bump would discard the
    // cached counts of everyone on the case for every turn of every conversation.
    r
}

#[derive(Deserialize)]
struct ShareConversation {
    shared: bool,
}

/// The author lets the others who may open the case read a conversation, or takes it back.
async fn share_conversation(
    State(st): State<AppRef>,
    Actor(actor): Actor,
    personal: Option<axum::Extension<crate::api::Personal>>,
    Path(id): Path<String>,
    Json(b): Json<ShareConversation>,
) -> ApiResult<StatusCode> {
    check_id(&id)?;
    let personal = personal.is_some();
    let r = blocking(st.clone(), move |st| {
        let n = st.notes.lock().unwrap_or_else(|e| e.into_inner());
        match n.agent_conversation(&id)? {
            Some((c, _)) if own(personal, &c, &actor) => {
                n.share_agent_conversation(&id, b.shared, &actor)?;
                Ok(StatusCode::NO_CONTENT)
            }
            _ => Err(not_found()),
        }
    })
    .await;
    // No `bump`: conversations are in no cached answer, and a bump would discard the
    // cached counts of everyone on the case for every turn of every conversation.
    r
}

// ------------------------------------------------------------------ Hilfen

pub(crate) fn internal(e: impl ToString) -> ApiError {
    ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

pub(crate) async fn blocking<T: Send + 'static>(
    st: AppRef,
    f: impl FnOnce(AppRef) -> ApiResult<T> + Send + 'static,
) -> ApiResult<T> {
    tokio::task::spawn_blocking(move || f(st))
        .await
        .map_err(internal)?
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// The label comes from the server's records only: an answer is attested in the conversation
    /// whose model call produced exactly this text, never elsewhere, never after a change, and a
    /// label in the body is ignored.
    #[test]
    fn answers_are_attested_only_in_their_own_conversation() {
        let d = tempfile::tempdir().unwrap();
        let n = flown6_case::notes::Notes::open_unbound(&d.path().join("case.notes.db")).unwrap();
        n.record_agent_attestation(&flown6_case::agent::AgentAttestation {
            conversation: Some("c_att".into()),
            at: 1,
            model: Some("m".into()),
            host: "127.0.0.1:1".into(),
            request_sha256: "a".into(),
            response_sha256: "b".into(),
            content_sha256: Some(sha256_hex(b"Attested answer.")),
            author: "x".into(),
        })
        .unwrap();
        let label = |conversation: &str, answer: &str| {
            let mut body = json!({"turns": [{"answer": answer, "attested": true}]});
            label_attested(&n, conversation, &mut body).unwrap();
            body["turns"][0].clone()
        };
        let t = label("c_att", "Attested answer.");
        assert_eq!(t["attested"], true);
        assert_eq!(t["attestation"]["host"], "127.0.0.1:1");
        assert_eq!(label("c_att", "Edited answer.")["attested"], false);
        let other = label("c_other", "Attested answer.");
        assert_eq!(other["attested"], false);
        assert!(other.get("attestation").is_none());
    }
}
