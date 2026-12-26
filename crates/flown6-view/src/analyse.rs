//! FLOW Identify: the guided mode (`flowN6 contribute`) in the UI (ADR 0007).
//!
//! The program itself stays free of network code (rule 2, ADR 0006): it starts the CLI `flowN6`
//! next to it as a child process with `contribute --ui json --net <level>` and passes output, questions and
//! answers through as JSON lines. The agent (Node + bundle) is in turn started by the CLI. The API key
//! goes from the form only into the child process's environment – never into logs or events. It is
//! saved only if the user asks for it, in the key store shared with the agent search
//! ([`crate::model_access`], ADR 0077).
//!
//! The network level is not a choice: it follows from where the model is. A model on this computer
//! (loopback address) runs with `--net local`, anything else with `--net model`, which permits exactly
//! the model's host.

use crate::api::{ApiError, ApiResult};
use crate::cli_session::{self, cli_path, exe_name};
use crate::launcher::{HubRef, arg_path};
use crate::model_access::{
    self, KeyStore, effective_base_url, env_set, is_loopback_url, url_authority,
};
use axum::extract::{Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value as J, json};
use std::collections::BTreeMap;
use std::path::{Path as FsPath, PathBuf};
use std::process::Command;

pub fn routes(r: Router<HubRef>) -> Router<HubRef> {
    r.route("/api/launcher/analyse/check", get(check))
        .route("/api/launcher/analyse", post(start))
        .route("/api/launcher/analyse/share", post(share))
        .route("/api/launcher/analyse/forget-key", post(forget_key))
        .route("/api/launcher/analyse/test", post(test_model))
        .route("/api/launcher/analyse/case", get(case_info))
        .route(
            "/api/launcher/analyse/{id}",
            get(cli_session::session_status),
        )
        .route(
            "/api/launcher/analyse/{id}/answer",
            post(cli_session::answer),
        )
        .route(
            "/api/launcher/analyse/{id}/cancel",
            post(cli_session::cancel),
        )
}

// ------------------------------------------------------------------ Environment

/// Agent directory: `FLOWN6_AGENT_DIR`, otherwise `agent/` next to the program (portable app; in a
/// macOS app bundle in `Contents/Resources/`), otherwise `agent/` next to the catalog (repo).
fn agent_dir(catalog: Option<&FsPath>) -> Option<PathBuf> {
    std::env::var_os("FLOWN6_AGENT_DIR")
        .map(PathBuf::from)
        .into_iter()
        .chain(
            crate::launcher::program_dirs()
                .into_iter()
                .map(|d| d.join("agent")),
        )
        .chain(catalog.and_then(FsPath::parent).map(|p| p.join("agent")))
        .find(|d| d.join("runner").is_dir())
}

fn in_path(name: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
}

/// Does the agent run here? Bundled with its own Node, bundled with Node in the PATH, or as
/// TypeScript from the repo (Node in the PATH, `npm ci` done).
fn agent_problem(dir: &FsPath) -> Option<String> {
    let bundle = dir.join("runner").join("run-step.mjs").is_file();
    if bundle && dir.join(exe_name("node")).is_file() {
        return None;
    }
    if !in_path(&exe_name("node")) {
        return Some(format!(
            "Node.js not found (neither {} nor in the PATH)",
            dir.join(exe_name("node")).display()
        ));
    }
    if !bundle && !dir.join("node_modules").is_dir() {
        return Some(format!(
            "Agent not installed: run `npm ci` in {}",
            dir.display()
        ));
    }
    None
}

// ------------------------------------------------------------------ saved model configuration

/// What the form remembers between starts (`identify.json` in the configuration folder): provider,
/// base URL and model names. Keys live in the shared key store ([`KeyStore`]); `keys` only reads
/// what older versions wrote here, and [`Saved::migrate`] moves it over.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Saved {
    provider: String,
    /// Base URL of the own server (provider `local`).
    base_url: String,
    /// Model name per provider.
    models: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    keys: BTreeMap<String, String>,
}

const SAVED_FILE: &str = "identify.json";

fn read_saved(dir: Option<&FsPath>) -> Saved {
    dir.and_then(|d| std::fs::read(d.join(SAVED_FILE)).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn write_saved(dir: &FsPath, s: &Saved) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(s).map_err(std::io::Error::other)?;
    model_access::write_private(&dir.join(SAVED_FILE), &bytes)
}

/// The saved configuration, with keys of older versions moved into the key store.
fn load_saved(dir: Option<&FsPath>, store: &KeyStore) -> Saved {
    let mut saved = read_saved(dir);
    if saved.migrate(store)
        && let Some(d) = dir
    {
        let _ = write_saved(d, &saved);
    }
    saved
}

impl Saved {
    /// Moves keys an older version left in `identify.json` into the key store. `true` if the file
    /// has to be written again. A key the store does not take stays where it is.
    fn migrate(&mut self, store: &KeyStore) -> bool {
        let before = self.keys.len();
        let base_url = self.base_url.clone();
        self.keys.retain(|p, k| {
            let url = (p == "local").then_some(base_url.as_str());
            !store.adopt(p, url, k)
        });
        self.keys.len() != before
    }

    /// A key an older version left in `identify.json` (the store did not take it). It has no
    /// address of its own: the one of the own server (`local`) belongs to the saved base URL and
    /// is never sent to another address.
    fn legacy_key(&self, provider: &str, base_url: Option<&str>) -> Option<String> {
        if provider == "local" && base_url.map(str::trim) != Some(self.base_url.trim()) {
            return None;
        }
        self.keys.get(provider).cloned()
    }

    /// Takes over the values of a start and returns the key to use: the typed one, otherwise the
    /// saved one. A saved key of the own server belongs to its address – it is never sent to
    /// another one. `Err`: the key was to be saved and the store refused.
    fn take(
        &mut self,
        store: &KeyStore,
        provider: &str,
        base_url: Option<&str>,
        model: Option<&str>,
        typed: Option<&str>,
        save_key: bool,
    ) -> Result<Option<String>, String> {
        // Looked up before the new address replaces the saved one.
        let legacy = self.legacy_key(provider, base_url);
        if let Some(u) = base_url {
            self.base_url = u.to_string();
        }
        self.provider = provider.to_string();
        match model {
            Some(m) => self.models.insert(provider.to_string(), m.to_string()),
            None => self.models.remove(provider),
        };
        match typed {
            Some(k) => {
                if save_key {
                    store.set(provider, base_url, k)?;
                    self.keys.remove(provider);
                }
                Ok(Some(k.to_string()))
            }
            // Not yet moved over (the store did not take it).
            None => Ok(store.get(provider, base_url).or(legacy)),
        }
    }

    /// For the UI: everything but the keys themselves. `keyUrls`: the address a saved key of the
    /// own server belongs to.
    fn describe(&self, store: &KeyStore) -> J {
        let mut urls = store.saved();
        for p in self.keys.keys() {
            urls.entry(p.clone()).or_insert_with(|| {
                if p == "local" {
                    self.base_url.clone()
                } else {
                    String::new()
                }
            });
        }
        json!({
            "provider": self.provider,
            "baseUrl": self.base_url,
            "models": self.models,
            "keys": urls.keys().map(|k| (k.clone(), true)).collect::<BTreeMap<_, _>>(),
            "keyUrls": urls,
        })
    }
}

async fn check(State(h): State<HubRef>) -> ApiResult<Json<J>> {
    let catalog = h.catalog_root(None);
    let cli = cli_path();
    let agent = agent_dir(catalog.as_deref());
    let reason = match (&cli, &agent) {
        (None, _) => Some(format!(
            "Command-line tool `{}` not found next to the program",
            exe_name("flowN6")
        )),
        (_, None) => {
            Some("Agent not found (folder agent/ next to the program or the catalog)".to_string())
        }
        (_, Some(dir)) => agent_problem(dir),
    }
    .or_else(|| catalog.is_none().then(|| "No catalog found".to_string()));
    let dir = crate::launcher::config_dir(&h.base);
    // The key store may ask the system (D-Bus, keychain): not on a worker of the runtime.
    let (store, saved) = {
        let dir = dir.clone();
        crate::launcher::blocking(move || {
            let store = KeyStore::for_dir(dir.as_deref());
            let saved = load_saved(dir.as_deref(), &store).describe(&store);
            Ok((store, saved))
        })
        .await?
    };
    Ok(Json(json!({
        "available": reason.is_none(),
        "reason": reason,
        "cli": cli.map(|p| p.display().to_string()),
        "agentDir": agent.map(|p| p.display().to_string()),
        "env": {
            "anthropic": env_set("ANTHROPIC_API_KEY"),
            "openai": env_set("OPENAI_API_KEY"),
            "local": env_set("FLOWN6_BASE_URL"),
            // Only the host: the URL itself may carry credentials.
            "localHost": std::env::var("FLOWN6_BASE_URL").ok().as_deref().and_then(url_authority),
        },
        "saved": saved,
        // Where a saved key goes: "os" (key store of the system), "file" (unencrypted) or "none".
        "keyStore": store.kind().as_str(),
        "platform": std::env::consts::OS,
        "defaults": {
            "anthropic": model_access::default_model("anthropic"),
            "openai": model_access::default_model("openai"),
        },
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartRequest {
    #[serde(default)]
    image: String,
    /// Existing case (ADR 0060): folder, fall.json or case file; then without image.
    #[serde(default)]
    case: Option<String>,
    #[serde(default)]
    exhibit: Option<String>,
    /// New analysis round for round N (after a deviation).
    #[serde(default)]
    previous: Option<u32>,
    #[serde(default)]
    package: Option<String>,
    #[serde(default)]
    catalog: Option<String>,
    #[serde(default)]
    truth: Option<String>,
    #[serde(default)]
    staging: Option<String>,
    provider: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    base_url: Option<String>,
    /// Keep the typed key for later starts (ignored in portable mode).
    #[serde(default)]
    save_key: bool,
}

fn opt(s: &Option<String>) -> Option<&str> {
    s.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

async fn start(State(h): State<HubRef>, Json(req): Json<StartRequest>) -> ApiResult<Json<J>> {
    let case = opt(&req.case).map(crate::launcher::user_path);
    let image = crate::launcher::user_path(&req.image);
    // Off the async runtime: both may lie on an unreachable network share.
    let (case_there, image_there) = {
        let (case, image) = (case.clone(), image.clone());
        crate::launcher::blocking(move || Ok((case.is_some_and(|c| c.exists()), image.exists())))
            .await?
    };
    match &case {
        Some(c) if !case_there => {
            return Err(ApiError::bad(&format!("Case not found: {}", c.display())));
        }
        Some(_) if !req.image.trim().is_empty() && !image_there => {
            return Err(ApiError::bad(&format!(
                "Image not found: {}",
                image.display()
            )));
        }
        Some(_) => {}
        None if req.image.trim().is_empty() || !image_there => {
            return Err(ApiError::bad(&format!(
                "Image not found: {}",
                image.display()
            )));
        }
        None => {}
    }
    let Some(catalog) = h.catalog_root(opt(&req.catalog)) else {
        return Err(ApiError::bad(
            "No catalog found – please choose the catalog directory.",
        ));
    };
    let cli = cli_path().ok_or_else(|| ApiError::bad("Command-line tool `flowN6` not found"))?;
    let agent = agent_dir(Some(&catalog)).ok_or_else(|| ApiError::bad("Agent not found"))?;
    if let Some(p) = agent_problem(&agent) {
        return Err(ApiError::bad(&p));
    }
    let key_var = key_var(&req.provider)?;

    let base_url = effective_base_url(&req.provider, req.base_url.as_deref());
    let net = net_level(base_url.as_deref());
    // Remember the configuration; a write error only costs the convenience. A key that was to be
    // saved and could not be is an error: the user would be asked again without knowing why.
    let dir = crate::launcher::config_dir(&h.base);
    let key = {
        let (dir, base_url) = (dir.clone(), base_url.clone());
        let (provider, model, typed, save_key) = (
            req.provider.clone(),
            opt(&req.model).map(str::to_string),
            opt(&req.api_key).map(str::to_string),
            req.save_key,
        );
        crate::launcher::blocking(move || {
            let store = KeyStore::for_dir(dir.as_deref());
            let mut saved = load_saved(dir.as_deref(), &store);
            let before = saved.clone();
            let key = saved
                .take(
                    &store,
                    &provider,
                    base_url.as_deref(),
                    model.as_deref(),
                    typed.as_deref(),
                    save_key && store.kind() != model_access::Kind::None,
                )
                .map_err(|e| ApiError::bad(&format!("The key could not be saved: {e}")))?;
            if saved != before
                && let Some(d) = &dir
            {
                let _ = write_saved(d, &saved);
            }
            Ok(key)
        })
        .await?
    };

    let mut cmd = Command::new(&cli);
    cmd.arg("contribute").args(["--ui", "json", "--net", net]);
    match &case {
        Some(c) => {
            cmd.arg("--case").arg(arg_path(c));
            // Only if the image is no longer where the case records it (see `case_info`).
            if !req.image.trim().is_empty() {
                cmd.arg("--image").arg(arg_path(&image));
            }
            // Free text as `--name=<value>`: never readable as a separate option.
            if let Some(e) = opt(&req.exhibit) {
                cmd.arg(format!("--exhibit={e}"));
            }
            if let Some(n) = req.previous {
                cmd.arg("--previous").arg(n.to_string());
            }
            if let Some(p) = opt(&req.package) {
                cmd.arg(format!("--package={p}"));
            }
            if let Some(d) = &dir {
                cmd.arg("--config-dir").arg(arg_path(d));
            }
        }
        None => {
            cmd.arg("--image").arg(arg_path(&image));
        }
    }
    cmd.arg("--catalog")
        .arg(arg_path(&catalog))
        .arg("--agent-dir")
        .arg(arg_path(&agent));
    // Map paths like the image (WSL) and never pass them readable as an option.
    if let Some(t) = opt(&req.truth) {
        cmd.arg("--truth")
            .arg(arg_path(&crate::launcher::user_path(t)));
    }
    let staging = opt(&req.staging).map(crate::launcher::user_path);
    if let Some(s) = &staging {
        cmd.arg("--staging").arg(arg_path(s));
    }
    model_env(
        &mut cmd,
        &req.provider,
        base_url.as_deref(),
        opt(&req.model),
        key.as_deref().map(|k| (key_var, k)),
    );
    let label = case.as_ref().unwrap_or(&image).display().to_string();
    // The status file names the staging folder as the CLI gets it (WSL: `C:\…` → `/mnt/c/…`).
    let staging = staging.map(|s| s.display().to_string());
    cli_session::spawn(
        dir.as_deref(),
        cmd,
        &cli,
        &label,
        staging.as_deref(),
        "agent",
    )
}

/// Environment variable that carries the provider's key.
fn key_var(provider: &str) -> ApiResult<&'static str> {
    model_access::key_var(provider)
        .ok_or_else(|| ApiError::bad("The provider must be anthropic, openai or local"))
}

/// The network level follows from the address: this computer → `local`, anything else → `model`.
fn net_level(base_url: Option<&str>) -> &'static str {
    match base_url {
        Some(u) if is_loopback_url(u) => "local",
        _ => "model",
    }
}

/// Model only via the child process's environment (rule 9); remove foreign settings, so that
/// e.g. a set FLOWN6_BASE_URL does not redirect a cloud provider.
fn model_env(
    cmd: &mut Command,
    provider: &str,
    base_url: Option<&str>,
    model: Option<&str>,
    key: Option<(&str, &str)>,
) {
    cmd.env("FLOWN6_PROVIDER", provider);
    match base_url {
        Some(u) => cmd.env("FLOWN6_BASE_URL", u),
        None => cmd.env_remove("FLOWN6_BASE_URL"),
    };
    match model {
        Some(m) => cmd.env("FLOWN6_MODEL", m),
        None => cmd.env_remove("FLOWN6_MODEL"),
    };
    if let Some((var, k)) = key {
        cmd.env(var, k);
    } else if provider == "local"
        && base_url.and_then(url_authority) != env_base_url().as_deref().and_then(url_authority)
    {
        // A key in this program's environment belongs to the server named there: never send it
        // to another address typed in the form.
        cmd.env_remove("FLOWN6_API_KEY");
    }
}

/// Address of the own server from the environment, the default without one.
fn env_base_url() -> Option<String> {
    effective_base_url("local", None)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TestRequest {
    provider: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    base_url: Option<String>,
}

/// "Test model": `flowN6 model-check --json` with the values of the form – the same way to the
/// model as a search, without an image. Saves nothing; a saved key is used like at a start.
/// Always answers 200 with `ok` and, if not ok, the CLI's message (which never contains the key).
async fn test_model(State(h): State<HubRef>, Json(req): Json<TestRequest>) -> ApiResult<Json<J>> {
    let var = key_var(&req.provider)?;
    let cli = cli_path().ok_or_else(|| ApiError::bad("Command-line tool `flowN6` not found"))?;
    let base_url = effective_base_url(&req.provider, req.base_url.as_deref());
    let dir = crate::launcher::config_dir(&h.base);
    // A test changes nothing in the saved configuration: the typed key, otherwise the saved one.
    let key = match opt(&req.api_key) {
        Some(k) => Some(k.to_string()),
        None => {
            let (provider, base_url) = (req.provider.clone(), base_url.clone());
            crate::launcher::blocking(move || {
                let store = KeyStore::for_dir(dir.as_deref());
                let saved = load_saved(dir.as_deref(), &store);
                Ok(store
                    .get(&provider, base_url.as_deref())
                    .or_else(|| saved.legacy_key(&provider, base_url.as_deref())))
            })
            .await?
        }
    };
    let mut cmd = Command::new(&cli);
    cmd.args([
        "model-check",
        "--json",
        "--net",
        net_level(base_url.as_deref()),
    ]);
    model_env(
        &mut cmd,
        &req.provider,
        base_url.as_deref(),
        opt(&req.model),
        key.as_deref().map(|k| (var, k)),
    );
    cmd.stdin(std::process::Stdio::null());
    crate::launcher::no_console_window(&mut cmd);
    crate::launcher::blocking(move || {
        let out = cmd
            .output()
            .map_err(|e| ApiError::bad(&format!("{} could not be started: {e}", cli.display())))?;
        let text = |b: &[u8]| String::from_utf8_lossy(b).trim().to_string();
        if !out.status.success() {
            // The CLI ends with `flowN6: <message>` on stderr.
            let err = text(&out.stderr);
            let msg = err
                .lines()
                .find_map(|l| l.strip_prefix("flowN6: "))
                .unwrap_or(&err);
            return Ok(Json(json!({ "ok": false, "error": msg })));
        }
        let v: J = serde_json::from_str(&text(&out.stdout)).unwrap_or(J::Null);
        Ok(Json(json!({
            "ok": true,
            "label": v["label"],
            "ms": v["ms"],
            "tools": v["tools"].as_bool().unwrap_or(false),
            "toolsError": v["tools_error"],
            "context": v["context"],
            "contextMin": v["context_min"],
        })))
    })
    .await
}

#[derive(Deserialize)]
struct CaseQuery {
    path: String,
}

/// What a search in an existing case would read: the exhibits of the case with the image each one
/// records and whether it is still there. A case passed on without its image (portable case) or
/// whose image was moved needs the image given in addition; the form asks for it then.
async fn case_info(Query(q): Query<CaseQuery>) -> ApiResult<Json<J>> {
    use flown6_case::fall;
    let path = crate::launcher::user_path(&q.path);
    crate::launcher::blocking(move || {
        let exhibit = |id: &str, name: &str, image: Option<PathBuf>| {
            json!({
                "id": id,
                "name": name,
                "image": image.as_ref().map(|i| i.display().to_string()),
                "imageExists": image.as_ref().is_some_and(|i| i.exists()),
            })
        };
        // A single case file that was already turned into a case counts as that case.
        let as_fall = if fall::is_fall(&path) {
            Some(path.clone())
        } else if path.is_file() && fall::is_fall(&fall::wrap_dir(&path)) {
            Some(fall::wrap_dir(&path))
        } else {
            None
        };
        if let Some(f) = as_fall {
            let f = fall::Fall::open(&f).map_err(|e| ApiError::bad(&e.to_string()))?;
            let exhibits: Vec<J> = f
                .manifest
                .exhibits
                .iter()
                .filter(|e| e.supplement.is_none())
                .map(|e| exhibit(&e.id, &e.name, f.image_path(e)))
                .collect();
            return Ok(Json(json!({ "exhibits": exhibits })));
        }
        if !path.is_file() {
            return Err(ApiError::bad(&format!(
                "Case not found: {}",
                path.display()
            )));
        }
        // Single case file: the image is named in the run report next to it.
        let image = crate::launcher::run_image(&path).map(PathBuf::from);
        let name = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        Ok(Json(json!({ "exhibits": [exhibit("A1", &name, image)] })))
    })
    .await
}

#[derive(Deserialize)]
struct ForgetKey {
    provider: String,
}

/// "Forget key": removes the saved key of a provider.
async fn forget_key(
    State(h): State<HubRef>,
    Json(req): Json<ForgetKey>,
) -> ApiResult<axum::http::StatusCode> {
    // Only the key of a language model provider, never that of an AI service in the same store.
    if !model_access::is_provider(&req.provider) {
        return Err(ApiError::bad("Unknown provider"));
    }
    let dir = crate::launcher::config_dir(&h.base);
    crate::launcher::blocking(move || {
        let store = KeyStore::for_dir(dir.as_deref());
        store.forget(&req.provider).map_err(|e| ApiError::bad(&e))?;
        let mut saved = read_saved(dir.as_deref());
        if saved.keys.remove(&req.provider).is_some()
            && let Some(d) = &dir
        {
            write_saved(d, &saved).map_err(|e| ApiError::bad(&e.to_string()))?;
        }
        Ok(axum::http::StatusCode::NO_CONTENT)
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShareRequest {
    /// Case folder.
    fall: String,
    round: u32,
    /// As issue/draft instead of a pull request (not verified).
    #[serde(default)]
    issue: bool,
}

/// "Share on GitHub" after verification (ADR 0060): `flowN6 pr --ui json` for the round. The
/// literal `yes` is typed by the user in the dialog (rule 5).
async fn share(State(h): State<HubRef>, Json(req): Json<ShareRequest>) -> ApiResult<Json<J>> {
    let fall = crate::launcher::user_path(&req.fall);
    let staging = fall.join("contrib").join(req.round.to_string());
    if !staging.join("round.json").is_file() {
        return Err(ApiError::bad(&format!(
            "Round {} not found in {}",
            req.round,
            fall.display()
        )));
    }
    let cli = cli_path().ok_or_else(|| ApiError::bad("Command-line tool `flowN6` not found"))?;
    let mut cmd = Command::new(&cli);
    cmd.arg("pr")
        .args(["--ui", "json", "--staging"])
        .arg(arg_path(&staging));
    if req.issue {
        cmd.arg("--issue");
    }
    if let Some(c) = h.catalog_root(None) {
        cmd.arg("--catalog").arg(arg_path(&c));
    }
    let label = staging.display().to_string();
    cli_session::spawn(
        crate::launcher::config_dir(&h.base).as_deref(),
        cmd,
        &cli,
        &label,
        Some(&label),
        "share",
    )
}

#[cfg(feature = "flow")]
pub(crate) fn run_controls() -> Vec<J> {
    cli_session::run_controls()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn network_level_follows_the_address() {
        for (url, here) in [
            ("http://localhost:11434/v1", true),
            ("http://LocalHost/v1", true),
            ("http://127.0.0.1:1234/v1", true),
            ("http://127.8.9.1", true),
            ("http://[::1]:8080/v1", true),
            ("http://user:pw@localhost:11434/v1", true),
            ("http://192.168.1.20:11434/v1", false),
            ("http://ollama.lan:11434/v1", false),
            ("https://api.example.com/v1", false),
            ("http://localhost.example.com/v1", false),
            ("http://localhost@example.com/v1", false),
            ("http://[fe80::1]:8080", false),
            ("", false),
        ] {
            assert_eq!(is_loopback_url(url), here, "{url}");
        }
        assert_eq!(
            url_authority("http://user:pw@Host:1/v1").as_deref(),
            Some("host:1")
        );
    }

    #[test]
    fn saved_key_stays_with_its_address() {
        let dir = tempfile::tempdir().unwrap();
        let store = KeyStore::with_kind(model_access::Kind::File, Some(dir.path()));
        let mut s = Saved::default();
        let take = |s: &mut Saved,
                    p: &str,
                    u: Option<&str>,
                    m: Option<&str>,
                    k: Option<&str>,
                    save: bool| { s.take(&store, p, u, m, k, save).unwrap() };
        // Not ticked: used once, not kept.
        assert_eq!(
            take(&mut s, "anthropic", None, None, Some("k1"), false).as_deref(),
            Some("k1")
        );
        assert_eq!(
            take(&mut s, "anthropic", None, Some("m"), None, false),
            None
        );
        assert_eq!(s.models["anthropic"], "m");
        // Ticked: kept for the next start, per provider.
        take(&mut s, "anthropic", None, None, Some("k2"), true);
        assert_eq!(
            take(&mut s, "anthropic", None, None, None, false).as_deref(),
            Some("k2")
        );
        assert_eq!(take(&mut s, "openai", None, None, None, false), None);
        // Own server: the key is not sent to another address.
        take(
            &mut s,
            "local",
            Some("http://a:1/v1"),
            Some("q"),
            Some("lk"),
            true,
        );
        assert_eq!(
            take(
                &mut s,
                "local",
                Some("http://a:1/v1"),
                Some("q"),
                None,
                false
            )
            .as_deref(),
            Some("lk")
        );
        assert_eq!(
            take(
                &mut s,
                "local",
                Some("http://b:1/v1"),
                Some("q"),
                None,
                false
            ),
            None
        );
        // The keys are in the key store, not in identify.json; the UI never gets one.
        assert!(s.keys.is_empty());
        let d = s.describe(&store).to_string();
        assert!(!d.contains("k2") && d.contains("\"anthropic\":true"), "{d}");
        assert!(d.contains("\"local\":\"http://a:1/v1\""), "{d}");
        write_saved(dir.path(), &s).unwrap();
        assert_eq!(read_saved(Some(dir.path())), s);
        let file = std::fs::read_to_string(dir.path().join(SAVED_FILE)).unwrap();
        assert!(!file.contains("k2") && !file.contains("lk"), "{file}");
        // Without a store a key that was to be saved is an error, not a silent loss.
        let none = KeyStore::with_kind(model_access::Kind::None, Some(dir.path()));
        assert!(
            s.take(&none, "openai", None, None, Some("k3"), true)
                .is_err()
        );
    }

    #[test]
    fn keys_of_older_versions_move_to_the_key_store() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(SAVED_FILE),
            r#"{"provider":"local","baseUrl":"http://a:1/v1","keys":{"local":"lk","openai":"ok"}}"#,
        )
        .unwrap();
        let store = KeyStore::with_kind(model_access::Kind::File, Some(dir.path()));
        let s = load_saved(Some(dir.path()), &store);
        assert!(s.keys.is_empty());
        assert_eq!(store.get("openai", None).as_deref(), Some("ok"));
        assert_eq!(
            store.get("local", Some("http://a:1/v1")).as_deref(),
            Some("lk")
        );
        let file = std::fs::read_to_string(dir.path().join(SAVED_FILE)).unwrap();
        assert!(!file.contains("\"ok\"") && !file.contains("lk"), "{file}");
        // Where nothing is saved (portable without a system key store) the file stays as it is.
        std::fs::write(dir.path().join(SAVED_FILE), r#"{"keys":{"openai":"ok"}}"#).unwrap();
        let none = KeyStore::with_kind(model_access::Kind::None, Some(dir.path()));
        assert_eq!(load_saved(Some(dir.path()), &none).keys.len(), 1);
    }

    /// A key of the own server that stayed in `identify.json` (no key store) goes only to the
    /// saved address, not to one a test or a start names.
    #[test]
    fn legacy_key_of_the_own_server_stays_with_its_address() {
        let dir = tempfile::tempdir().unwrap();
        let none = KeyStore::with_kind(model_access::Kind::None, Some(dir.path()));
        let mut s: Saved = serde_json::from_str(
            r#"{"provider":"local","baseUrl":"http://a:1/v1","keys":{"local":"lk","openai":"ok"}}"#,
        )
        .unwrap();
        assert_eq!(
            s.legacy_key("local", Some("http://a:1/v1")).as_deref(),
            Some("lk")
        );
        assert_eq!(s.legacy_key("local", Some("http://evil:1/v1")), None);
        assert_eq!(s.legacy_key("openai", None).as_deref(), Some("ok"));
        let k = s
            .take(&none, "local", Some("http://evil:1/v1"), None, None, false)
            .unwrap();
        assert_eq!(k, None);
    }
}
