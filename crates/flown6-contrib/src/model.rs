//! Model call with the user's own key or a local model of the user (only `truth extract`).
//!
//! Configuration only via environment variables (rule 9: keys never in files, logs,
//! transcripts or error messages):
//! - `FLOWN6_PROVIDER` = `anthropic` | `openai` | `local` (default: anthropic if `ANTHROPIC_API_KEY`
//!   is set, else openai with `OPENAI_API_KEY`, else local with `FLOWN6_BASE_URL`)
//! - `FLOWN6_MODEL` – model name (default: `claude-opus-5-5` or `gpt-4.1`)
//! - `FLOWN6_BASE_URL` – OpenAI-compatible endpoint for local models (e.g. `http://localhost:11434/v1`)
//! - `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, optionally `FLOWN6_API_KEY` for local endpoints
//!
//! This is the only place with network access in FLOW. It is not reachable from `run`, `view` and
//! `export` (rule 2).

use crate::{ContribError, Result};

/// A key that cannot be printed (Debug/Display show only `***`).
#[derive(Clone)]
pub struct Secret(String);

impl Secret {
    pub fn new(s: String) -> Secret {
        Secret(s)
    }
    fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("***")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Anthropic,
    Openai,
    Local,
}

#[derive(Debug, Clone)]
pub struct ModelConfig {
    pub provider: Provider,
    pub model: String,
    pub base_url: String,
    key: Option<Secret>,
}

pub const ANTHROPIC_VERSION: &str = "2026-10-21";

/// Instructions when no model is configured (step 1 of the guided mode ends here).
pub const NO_MODEL_HELP: &str = "No model configured. Set ANTHROPIC_API_KEY or OPENAI_API_KEY (your own key) \
or FLOWN6_BASE_URL for a local OpenAI-compatible model (e.g. http://localhost:11434/v1) and FLOWN6_MODEL. \
Details: agent/README.md, section \"Requirements\".";

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.trim().is_empty())
}

impl ModelConfig {
    pub fn from_env() -> Result<ModelConfig> {
        let provider = match env("FLOWN6_PROVIDER").as_deref() {
            Some("anthropic") => Provider::Anthropic,
            Some("openai") => Provider::Openai,
            Some("local") => Provider::Local,
            Some(other) => {
                return Err(ContribError::Input(format!(
                    "FLOWN6_PROVIDER `{other}` unknown (anthropic|openai|local)"
                )));
            }
            None if env("ANTHROPIC_API_KEY").is_some() => Provider::Anthropic,
            None if env("OPENAI_API_KEY").is_some() => Provider::Openai,
            None if env("FLOWN6_BASE_URL").is_some() => Provider::Local,
            None => return Err(ContribError::Input(NO_MODEL_HELP.into())),
        };
        let (key_var, default_model, default_url) = match provider {
            Provider::Anthropic => (
                "ANTHROPIC_API_KEY",
                "claude-opus-5-5",
                "https://api.anthropic.com/v1",
            ),
            Provider::Openai => ("OPENAI_API_KEY", "gpt-4.1", "https://api.openai.com/v1"),
            Provider::Local => ("FLOWN6_API_KEY", "", ""),
        };
        let key = env(key_var).map(Secret::new);
        if provider != Provider::Local && key.is_none() {
            return Err(ContribError::Input(format!(
                "{key_var} missing. {NO_MODEL_HELP}"
            )));
        }
        let base_url = env("FLOWN6_BASE_URL").unwrap_or_else(|| default_url.to_string());
        if base_url.is_empty() {
            return Err(ContribError::Input(format!(
                "FLOWN6_BASE_URL missing. {NO_MODEL_HELP}"
            )));
        }
        let model = env("FLOWN6_MODEL").unwrap_or_else(|| default_model.to_string());
        if model.is_empty() {
            return Err(ContribError::Input(format!(
                "FLOWN6_MODEL missing for the local model. {NO_MODEL_HELP}"
            )));
        }
        Ok(ModelConfig {
            provider,
            model,
            base_url: base_url.trim_end_matches('/').to_string(),
            key,
        })
    }

    /// Display name for confirmations: `Anthropic (claude-opus-5-5)`, `local model (http://…)`.
    pub fn label(&self) -> String {
        match self.provider {
            Provider::Anthropic => format!("Anthropic ({})", self.model),
            Provider::Openai => format!("OpenAI ({})", self.model),
            Provider::Local => format!(
                "local model {} ({})",
                self.model,
                without_userinfo(&self.base_url)
            ),
        }
    }

    /// Removes the key from any text (error messages from servers etc.).
    pub fn scrub(&self, s: &str) -> String {
        let s = match &self.key {
            Some(k) if !k.expose().is_empty() => s.replace(k.expose(), "***"),
            _ => s.to_string(),
        };
        // Credentials from `FLOWN6_BASE_URL` (`http://user:pw@host`) count as a secret too.
        match userinfo(&self.base_url) {
            Some(u) => s.replace(u, "***"),
            None => s,
        }
    }
}

/// `user:pw` from `scheme://user:pw@host/…`, if present.
fn userinfo(url: &str) -> Option<&str> {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next()?;
    authority
        .rsplit_once('@')
        .map(|(u, _)| u)
        .filter(|u| !u.is_empty())
}

/// URL without credentials (`http://user:pw@host/v1` → `http://host/v1`) for display, reports and
/// error messages (rule 9): the label is in `truth extract --json` and goes to the model via MCP.
pub fn without_userinfo(url: &str) -> String {
    let (scheme, rest) = match url.split_once("://") {
        Some((s, r)) => (Some(s), r),
        None => (None, url),
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    match scheme {
        Some(s) => format!("{s}://{host}{tail}"),
        None => format!("{host}{tail}"),
    }
}

/// Network level of the guided mode (ADR 0007): what the agent runner and the model call may
/// reach. The runner enforces it itself (`FLOWN6_NET`, `agent/runner/net-guard.ts`);
/// here we only check that the configured model lies within the level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NetLevel {
    /// No network: the guided mode does not run.
    Off,
    /// Loopback only (local model).
    Local,
    /// Loopback and exactly the host of the model endpoint.
    Model,
}

impl NetLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            NetLevel::Off => "off",
            NetLevel::Local => "local",
            NetLevel::Model => "model",
        }
    }
}

impl std::str::FromStr for NetLevel {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<NetLevel, String> {
        match s {
            "off" => Ok(NetLevel::Off),
            "local" => Ok(NetLevel::Local),
            "model" => Ok(NetLevel::Model),
            _ => Err(format!("unknown network level `{s}` (off, local, model)")),
        }
    }
}

/// Host from a URL (`https://user@host:443/path` → `host`, `http://[::1]:8080` → `::1`), lowercased.
pub fn url_host(url: &str) -> Option<String> {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next()?;
    let hostport = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if let Some(v6) = hostport.strip_prefix('[') {
        v6.split(']').next()?
    } else {
        hostport.split(':').next()?
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

pub fn is_loopback(host: &str) -> bool {
    host == "localhost"
        || host == "::1"
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback())
}

impl ModelConfig {
    /// Hosts the agent may reach at `level`; error if the model lies outside.
    pub fn allowed_hosts(&self, level: NetLevel) -> Result<Vec<String>> {
        let host = url_host(&self.base_url).ok_or_else(|| {
            ContribError::Input(format!(
                "Model endpoint without host: {}",
                without_userinfo(&self.base_url)
            ))
        })?;
        match level {
            NetLevel::Off => Err(ContribError::Input(
                "Network level `off`: the guided mode needs a model (level `local` or `model`)"
                    .into(),
            )),
            NetLevel::Local if !is_loopback(&host) => Err(ContribError::Input(format!(
                "Network level `local` allows only a local model (localhost), not {host}"
            ))),
            NetLevel::Local => Ok(Vec::new()),
            NetLevel::Model if is_loopback(&host) => Ok(Vec::new()),
            NetLevel::Model => Ok(vec![host]),
        }
    }
    /// The network level the runner passed to its child processes (`FLOWN6_NET`, `FLOWN6_NET_HOSTS`),
    /// enforced for a model call made by the `flowN6 mcp` server itself: the Node guard of the runner
    /// does not reach into this process. Without `FLOWN6_NET` (MCP started by hand) nothing is checked.
    pub fn check_net_env(&self) -> Result<()> {
        self.check_net(
            std::env::var("FLOWN6_NET").ok().as_deref(),
            std::env::var("FLOWN6_NET_HOSTS").ok().as_deref(),
        )
    }

    fn check_net(&self, level: Option<&str>, hosts: Option<&str>) -> Result<()> {
        let Some(level) = level else { return Ok(()) };
        let level: NetLevel = level.parse().map_err(ContribError::Input)?;
        let needed = self.allowed_hosts(level)?;
        let Some(hosts) = hosts else { return Ok(()) };
        let listed: Vec<String> = hosts
            .split(',')
            .map(|h| h.trim().trim_end_matches('.').to_ascii_lowercase())
            .collect();
        match needed.iter().find(|h| !listed.contains(h)) {
            Some(h) => Err(ContribError::Input(format!(
                "Network level `model` allows only {hosts}, not the model host {h}"
            ))),
            None => Ok(()),
        }
    }
}

/// A part of the user message.
#[derive(Debug, Clone)]
pub enum Part {
    Text(String),
    Image { media_type: String, data: Vec<u8> },
}

/// A model: real over HTTP or (in tests) a fake.
pub trait Model {
    fn label(&self) -> String;
    fn complete(&self, system: &str, parts: &[Part]) -> Result<String>;
}

pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let b = [c[0], *c.get(1).unwrap_or(&0), *c.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        s.push(T[(n >> 18) as usize & 63] as char);
        s.push(T[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        s.push(if c.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    s
}

impl ModelConfig {
    fn request_body(&self, system: &str, parts: &[Part]) -> serde_json::Value {
        match self.provider {
            Provider::Anthropic => {
                let content: Vec<serde_json::Value> = parts
                    .iter()
                    .map(|p| match p {
                        Part::Text(t) => serde_json::json!({"type": "text", "text": t}),
                        Part::Image { media_type, data } => serde_json::json!({"type": "image", "source": {"type": "base64", "media_type": media_type, "data": base64(data)}}),
                    })
                    .collect();
                serde_json::json!({"model": self.model, "max_tokens": 16000, "system": system, "messages": [{"role": "user", "content": content}]})
            }
            Provider::Openai | Provider::Local => {
                let content: Vec<serde_json::Value> = parts
                    .iter()
                    .map(|p| match p {
                        Part::Text(t) => serde_json::json!({"type": "text", "text": t}),
                        Part::Image { media_type, data } => serde_json::json!({"type": "image_url", "image_url": {"url": format!("data:{media_type};base64,{}", base64(data))}}),
                    })
                    .collect();
                serde_json::json!({"model": self.model, "messages": [{"role": "system", "content": system}, {"role": "user", "content": content}]})
            }
        }
    }
}

impl Model for ModelConfig {
    fn label(&self) -> String {
        ModelConfig::label(self)
    }

    fn complete(&self, system: &str, parts: &[Part]) -> Result<String> {
        let body = self.request_body(system, parts);
        let v = self.send(&body, std::time::Duration::from_secs(600))?;
        let out = match self.provider {
            Provider::Anthropic => {
                if v.get("stop_reason").and_then(|s| s.as_str()) == Some("refusal") {
                    return Err(ContribError::Input("the model refused the request".into()));
                }
                v.get("content").and_then(|c| c.as_array()).map(|a| {
                    a.iter()
                        .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
                        .filter_map(|b| b.get("text")?.as_str())
                        .collect::<Vec<_>>()
                        .join("")
                })
            }
            _ => v
                .pointer("/choices/0/message/content")
                .and_then(|c| c.as_str())
                .map(str::to_string),
        };
        out.ok_or_else(|| ContribError::Input("Model response contains no text".into()))
    }
}

/// Result of [`ModelConfig::check`].
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ModelCheck {
    /// Display name of the model (without credentials).
    pub label: String,
    /// Time of the first answer in milliseconds.
    pub ms: u64,
    /// The model called the offered test tool. The agent works only with such a model.
    pub tools: bool,
    /// Why not, if the server said so (e.g. "does not support tools").
    pub tools_error: Option<String>,
    /// Context window in tokens the server runs the model with, if it says so (own servers only).
    pub context: Option<u64>,
    /// Smallest context window the search works with ([`MIN_CONTEXT`]).
    pub context_min: u64,
}

/// Smallest context window in tokens the guided search works with: the prompts of a step alone
/// take about 10 000 tokens, tool results and the answer come on top. 32 000 or more is sensible.
pub const MIN_CONTEXT: u64 = 16_000;

/// Longest wait for a connection to the model's server (DNS and TCP/TLS connect).
const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Name of the tool offered in the connection test.
const CHECK_TOOL: &str = "flown6_ping";

impl ModelConfig {
    /// Connection test for the configured model: one tiny request (address, key and model name
    /// are right if it is answered) and one that offers a tool (does the model call tools?).
    /// Nothing from an image is sent.
    pub fn check(&self, timeout: std::time::Duration) -> Result<ModelCheck> {
        let start = std::time::Instant::now();
        let mut plain = self.request_body(
            "This is a connection test.",
            &[Part::Text("Reply with the single word: ok".into())],
        );
        if self.provider == Provider::Anthropic {
            plain["max_tokens"] = 64.into();
        }
        self.send(&plain, timeout)?;
        let ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);

        let mut body = self.request_body(
            "This is a connection test.",
            &[Part::Text(format!("Call the tool {CHECK_TOOL} once."))],
        );
        let params = serde_json::json!({"type": "object", "properties": {}});
        let desc = "Connection test. Takes no arguments.";
        if self.provider == Provider::Anthropic {
            body["max_tokens"] = 256.into();
            body["tools"] = serde_json::json!([{"name": CHECK_TOOL, "description": desc, "input_schema": params}]);
        } else {
            body["tools"] = serde_json::json!([{"type": "function", "function": {"name": CHECK_TOOL, "description": desc, "parameters": params}}]);
        }
        let (tools, tools_error) = match self.send(&body, timeout) {
            Ok(v) => (called_tool(&v), None),
            Err(e) => (false, Some(e.to_string())),
        };
        Ok(ModelCheck {
            label: self.label(),
            ms,
            tools,
            tools_error,
            context: self.context_window(),
            context_min: MIN_CONTEXT,
        })
    }

    /// Context window in tokens the server has loaded the model with. `FLOWN6_MODEL_CONTEXT` wins;
    /// otherwise an own server is asked the way LM Studio (`/api/v0/models`), llama.cpp (`/props`)
    /// and Ollama (`/api/ps`) tell it. `None` for cloud providers (their windows are large) and when
    /// the server does not say. A local server often loads a model with a few thousand tokens by
    /// default – far less than the model could take and less than a step needs.
    pub fn context_window(&self) -> Option<u64> {
        if let Some(n) = env("FLOWN6_MODEL_CONTEXT").and_then(|v| v.trim().parse::<u64>().ok()) {
            return (n > 0).then_some(n);
        }
        if self.provider != Provider::Local {
            return None;
        }
        let root = self.base_url.strip_suffix("/v1").unwrap_or(&self.base_url);
        let is_model = |id: Option<&str>| {
            id.is_some_and(|id| {
                id == self.model || id.rsplit('/').next() == Some(self.model.as_str())
            })
        };
        let lm_studio = || {
            let v = self.get_json(&format!("{root}/api/v0/models"))?;
            v.get("data")?
                .as_array()?
                .iter()
                .find(|m| is_model(m.get("id").and_then(|i| i.as_str())))?
                .get("loaded_context_length")?
                .as_u64()
        };
        let ollama = || {
            let v = self.get_json(&format!("{root}/api/ps"))?;
            v.get("models")?
                .as_array()?
                .iter()
                .find(|m| is_model(m.get("name").and_then(|i| i.as_str())))?
                .get("context_length")?
                .as_u64()
        };
        let llama_cpp = || {
            self.get_json(&format!("{root}/props"))?
                .pointer("/default_generation_settings/n_ctx")?
                .as_u64()
        };
        lm_studio()
            .or_else(ollama)
            .or_else(llama_cpp)
            .filter(|n| *n > 0)
    }

    /// GET on the model's own server, a few seconds at most; `None` on any failure.
    fn get_json(&self, url: &str) -> Option<serde_json::Value> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(std::time::Duration::from_secs(5)))
            .http_status_as_error(true)
            .max_redirects(0)
            .build()
            .into();
        let req = agent.get(url);
        let req = match &self.key {
            Some(k) => req.header("authorization", &format!("Bearer {}", k.expose())),
            None => req,
        };
        let text = req.call().ok()?.body_mut().read_to_string().ok()?;
        serde_json::from_str(&text).ok()
    }

    /// One request to the model's endpoint; the answer as JSON.
    fn send(
        &self,
        body: &serde_json::Value,
        timeout: std::time::Duration,
    ) -> Result<serde_json::Value> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            // An address that drops the connection attempt fails in seconds, not after the
            // operating system's connect timeout (minutes) or the whole budget.
            .timeout_connect(Some(CONNECT_TIMEOUT.min(timeout)))
            .http_status_as_error(false)
            // No redirects: material and key go only to the confirmed endpoint
            // (on redirects ureq removes only `authorization`, not `x-api-key`).
            .max_redirects(0)
            .build()
            .into();
        let (url, req) = match self.provider {
            Provider::Anthropic => {
                let url = format!("{}/messages", self.base_url);
                let r = agent
                    .post(&url)
                    .header("anthropic-version", ANTHROPIC_VERSION)
                    .header("content-type", "application/json");
                let r = match &self.key {
                    Some(k) => r.header("x-api-key", k.expose()),
                    None => r,
                };
                (url, r)
            }
            Provider::Openai | Provider::Local => {
                let url = format!("{}/chat/completions", self.base_url);
                let r = agent.post(&url).header("content-type", "application/json");
                let r = match &self.key {
                    Some(k) => r.header("authorization", &format!("Bearer {}", k.expose())),
                    None => r,
                };
                (url, r)
            }
        };
        let mut resp = req.send_json(body).map_err(|e| {
            let why = match &e {
                ureq::Error::Timeout(ureq::Timeout::Connect | ureq::Timeout::Resolve) => {
                    format!("no connection within {} s", CONNECT_TIMEOUT.as_secs())
                }
                ureq::Error::Timeout(_) => format!("no answer within {} s", timeout.as_secs()),
                e => e.to_string(),
            };
            ContribError::Input(self.scrub(&format!(
                "Model not reachable ({}): {why}",
                without_userinfo(&url)
            )))
        })?;
        let status = resp.status().as_u16();
        let text = resp.body_mut().read_to_string().map_err(|e| {
            ContribError::Input(self.scrub(&format!("Model response not readable: {e}")))
        })?;
        if !(200..300).contains(&status) {
            let short: String = text.chars().take(500).collect();
            return Err(ContribError::Input(
                self.scrub(&format!("Model responds with HTTP {status}: {short}")),
            ));
        }
        serde_json::from_str(&text)
            .map_err(|e| ContribError::Input(format!("Model response is not JSON: {e}")))
    }
}

/// Does the answer contain a tool call (Anthropic `tool_use` block or OpenAI `tool_calls`)?
fn called_tool(v: &serde_json::Value) -> bool {
    let anthropic = v
        .get("content")
        .and_then(|c| c.as_array())
        .is_some_and(|a| {
            a.iter()
                .any(|b| b.get("type").and_then(|t| t.as_str()) == Some("tool_use"))
        });
    let openai = v
        .pointer("/choices/0/message/tool_calls")
        .and_then(|c| c.as_array())
        .is_some_and(|a| !a.is_empty());
    anthropic || openai
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn net_env_is_enforced_for_own_model_calls() {
        let cloud = ModelConfig {
            provider: Provider::Anthropic,
            model: "m".into(),
            base_url: "https://api.example.com/v1".into(),
            key: None,
        };
        assert!(
            cloud.check_net(None, None).is_ok(),
            "no level: started by hand"
        );
        assert!(cloud.check_net(Some("off"), None).is_err());
        assert!(cloud.check_net(Some("local"), None).is_err());
        assert!(cloud.check_net(Some("model"), None).is_ok());
        assert!(
            cloud
                .check_net(Some("model"), Some("API.example.com ,proxy.lan"))
                .is_ok()
        );
        assert!(
            cloud
                .check_net(Some("model"), Some("other.example.com"))
                .is_err()
        );
        assert!(cloud.check_net(Some("all"), None).is_err());
        let local = ModelConfig {
            provider: Provider::Local,
            model: "m".into(),
            base_url: "http://127.0.0.1:1234/v1".into(),
            key: None,
        };
        assert!(local.check_net(Some("local"), Some("")).is_ok());
    }

    #[test]
    fn url_host_and_levels() {
        assert_eq!(
            url_host("https://api.anthropic.com/v1").as_deref(),
            Some("api.anthropic.com")
        );
        assert_eq!(
            url_host("http://user:pw@LocalHost:11434/v1").as_deref(),
            Some("localhost")
        );
        assert_eq!(url_host("http://[::1]:8080/x").as_deref(), Some("::1"));
        assert_eq!(url_host("http://127.0.0.2/").as_deref(), Some("127.0.0.2"));
        assert!(is_loopback("127.0.0.2") && is_loopback("::1") && !is_loopback("10.0.0.1"));
        let cloud = ModelConfig {
            provider: Provider::Anthropic,
            model: "m".into(),
            base_url: "https://api.anthropic.com/v1".into(),
            key: None,
        };
        assert_eq!(
            cloud.allowed_hosts(NetLevel::Model).ok(),
            Some(vec!["api.anthropic.com".to_string()])
        );
        assert!(cloud.allowed_hosts(NetLevel::Local).is_err());
        assert!(cloud.allowed_hosts(NetLevel::Off).is_err());
        let local = ModelConfig {
            provider: Provider::Local,
            model: "m".into(),
            base_url: "http://localhost:11434/v1".into(),
            key: None,
        };
        assert_eq!(local.allowed_hosts(NetLevel::Local).ok(), Some(Vec::new()));
        assert_eq!(local.allowed_hosts(NetLevel::Model).ok(), Some(Vec::new()));
        assert_eq!("model".parse::<NetLevel>(), Ok(NetLevel::Model));
    }

    #[test]
    fn credentials_in_base_url_are_never_shown() {
        assert_eq!(
            without_userinfo("http://user:pw@host:8080/v1?x#y"),
            "http://host:8080/v1?x#y"
        );
        assert_eq!(
            without_userinfo("https://api.openai.com/v1"),
            "https://api.openai.com/v1"
        );
        assert_eq!(without_userinfo("u:p@host/v1"), "host/v1");
        // `@` in the path does not belong to the authority.
        assert_eq!(without_userinfo("http://host/a@b"), "http://host/a@b");
        // The server closes without a response: the error message names the endpoint without credentials.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let server = one_shot(listener, String::new());
        let c = ModelConfig {
            provider: Provider::Local,
            model: "m".into(),
            base_url: format!("http://erika:GEHEIM99@127.0.0.1:{port}/v1"),
            key: None,
        };
        assert!(!c.label().contains("GEHEIM99"), "{}", c.label());
        assert!(c.label().contains(&format!("(http://127.0.0.1:{port}/v1)")));
        assert_eq!(
            c.scrub("GET http://erika:GEHEIM99@host/v1 failed"),
            "GET http://***@host/v1 failed"
        );
        let msg = Model::complete(&c, "s", &[Part::Text("x".into())])
            .expect_err("must fail")
            .to_string();
        assert!(msg.contains(&format!("127.0.0.1:{port}")), "{msg}");
        assert!(!msg.contains("GEHEIM99") && !msg.contains("erika"), "{msg}");
        let _ = server.join();
    }

    /// Answers one connection with `response` and returns the request read (headers).
    fn one_shot(
        listener: std::net::TcpListener,
        response: String,
    ) -> std::thread::JoinHandle<Option<String>> {
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            listener.set_nonblocking(true).ok()?;
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1500);
            let mut s = loop {
                match listener.accept() {
                    Ok((s, _)) => break s,
                    Err(_) if std::time::Instant::now() < deadline => {
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                    Err(_) => return None,
                }
            };
            s.set_nonblocking(false).ok()?;
            let mut req = Vec::new();
            let mut buf = [0u8; 4096];
            // The whole request, body included: closing with unread bytes makes Windows reset the
            // connection, and the client loses the response.
            let complete = |req: &[u8]| {
                let Some(end) = req.windows(4).position(|w| w == b"\r\n\r\n") else {
                    return false;
                };
                let head = String::from_utf8_lossy(&req[..end]).to_ascii_lowercase();
                let len = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                req.len() >= end + 4 + len
            };
            while !complete(&req) {
                match s.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => req.extend_from_slice(&buf[..n]),
                }
            }
            let _ = s.write_all(response.as_bytes());
            Some(String::from_utf8_lossy(&req).into_owned())
        })
    }

    #[test]
    fn redirects_are_not_followed() {
        // The endpoint redirects to a foreign host; ureq would send `x-api-key` along there.
        let other = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let other_port = other.local_addr().expect("addr").port();
        let other = one_shot(
            other,
            "HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}".into(),
        );
        let first = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = first.local_addr().expect("addr").port();
        let first = one_shot(
            first,
            format!(
                "HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:{other_port}/steal\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
            ),
        );
        let c = ModelConfig {
            provider: Provider::Anthropic,
            model: "m".into(),
            base_url: format!("http://127.0.0.1:{port}/v1"),
            key: Some(Secret::new("sk-ant-SECRET456".into())),
        };
        let msg = Model::complete(&c, "s", &[Part::Text("x".into())])
            .expect_err("302 is an error")
            .to_string();
        assert!(msg.contains("HTTP 302"), "{msg}");
        assert!(first.join().expect("join").is_some());
        assert_eq!(other.join().expect("join"), None, "redirect was followed");
    }

    /// Answers one connection per response; each request is read completely first.
    fn serve(
        listener: std::net::TcpListener,
        bodies: Vec<(u16, &'static str)>,
    ) -> std::thread::JoinHandle<Vec<String>> {
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            let mut seen = Vec::new();
            for (status, body) in bodies {
                let Ok((mut s, _)) = listener.accept() else {
                    break;
                };
                let mut req = Vec::new();
                let mut buf = [0u8; 4096];
                let complete = |b: &[u8]| {
                    let Some(end) = b.windows(4).position(|w| w == b"\r\n\r\n") else {
                        return false;
                    };
                    let head = String::from_utf8_lossy(&b[..end]).to_lowercase();
                    let len = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    b.len() >= end + 4 + len
                };
                while !complete(&req) {
                    match s.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => req.extend_from_slice(&buf[..n]),
                    }
                }
                seen.push(String::from_utf8_lossy(&req).into_owned());
                let _ = s.write_all(
                    format!(
                        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                );
            }
            seen
        })
    }

    fn local_at(port: u16) -> ModelConfig {
        ModelConfig {
            provider: Provider::Local,
            model: "m".into(),
            base_url: format!("http://127.0.0.1:{port}/v1"),
            key: Some(Secret::new("sk-LOCAL-SECRET".into())),
        }
    }

    #[test]
    fn check_reports_answer_and_tool_calls() {
        let t = std::time::Duration::from_secs(5);
        let plain = r#"{"choices":[{"message":{"content":"ok"}}]}"#;
        let call = r#"{"choices":[{"message":{"content":null,"tool_calls":[{"id":"1","type":"function","function":{"name":"flown6_ping","arguments":"{}"}}]}}]}"#;

        // Answers and calls the tool.
        let l = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = l.local_addr().expect("addr").port();
        let server = serve(l, vec![(200, plain), (200, call)]);
        let r = local_at(port).check(t).expect("check");
        assert!(r.tools && r.tools_error.is_none(), "{r:?}");
        let seen = server.join().expect("join");
        assert!(seen[0].contains("POST /v1/chat/completions"), "{}", seen[0]);
        assert!(!seen[0].contains("\"tools\"") && seen[1].contains("flown6_ping"));

        // Answers, but only with text: no tool calls.
        let l = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = l.local_addr().expect("addr").port();
        let server = serve(l, vec![(200, plain), (200, plain)]);
        let r = local_at(port).check(t).expect("check");
        assert!(!r.tools && r.tools_error.is_none(), "{r:?}");
        let _ = server.join();

        // The server rejects tools: still "answers", with the reason – and never the key.
        let l = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = l.local_addr().expect("addr").port();
        let server = serve(
            l,
            vec![
                (200, plain),
                (
                    400,
                    r#"{"error":"m does not support tools (sk-LOCAL-SECRET)"}"#,
                ),
            ],
        );
        let r = local_at(port).check(t).expect("check");
        let why = r.tools_error.clone().unwrap_or_default();
        assert!(!r.tools && why.contains("does not support tools"), "{r:?}");
        assert!(!why.contains("SECRET"), "{why}");
        let _ = server.join();

        // Wrong key or model name: the check itself fails.
        let l = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = l.local_addr().expect("addr").port();
        let server = serve(l, vec![(401, r#"{"error":"bad key"}"#)]);
        let e = local_at(port).check(t).expect_err("401").to_string();
        assert!(e.contains("HTTP 401"), "{e}");
        let _ = server.join();

        // Anthropic answers carry tool calls as content blocks.
        assert!(called_tool(
            &serde_json::json!({"content": [{"type": "text", "text": "x"}, {"type": "tool_use", "name": "flown6_ping", "input": {}}]})
        ));
        assert!(!called_tool(
            &serde_json::json!({"content": [{"type": "text", "text": "x"}]})
        ));
        assert!(!called_tool(
            &serde_json::json!({"choices": [{"message": {"tool_calls": []}}]})
        ));
    }

    #[test]
    fn base64_matches_rfc4648() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn secret_is_never_printed() {
        // A local server that mirrors the Authorization header back in its error message.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let server = std::thread::spawn(move || {
            use std::io::{Read, Write};
            if let Ok((mut s, _)) = listener.accept() {
                // Read the whole request (headers and body per Content-Length): under load it arrives
                // in several pieces, and unread bytes at close lead to an RST at the client
                // ("Connection reset") instead of the 401 response.
                let mut req_bytes = Vec::new();
                let mut buf = [0u8; 4096];
                let complete = |b: &[u8]| {
                    let Some(end) = b.windows(4).position(|w| w == b"\r\n\r\n") else {
                        return false;
                    };
                    let head = String::from_utf8_lossy(&b[..end]).to_lowercase();
                    let len = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    b.len() >= end + 4 + len
                };
                while !complete(&req_bytes) {
                    match s.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => req_bytes.extend_from_slice(&buf[..n]),
                    }
                }
                let req = String::from_utf8_lossy(&req_bytes).to_string();
                let auth = req
                    .lines()
                    .find(|l| l.to_lowercase().starts_with("authorization"))
                    .unwrap_or("")
                    .to_string();
                let body = format!("{{\"error\": \"invalid key: {auth}\"}}");
                let _ = write!(
                    s,
                    "HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        let c = ModelConfig {
            provider: Provider::Local,
            model: "m".into(),
            base_url: format!("http://127.0.0.1:{port}/v1"),
            key: Some(Secret::new("sk-test-SECRET123".into())),
        };
        assert!(!format!("{c:?}").contains("SECRET123"));
        assert_eq!(
            c.scrub("bad key sk-test-SECRET123 rejected"),
            "bad key *** rejected"
        );
        let e = Model::complete(&c, "s", &[Part::Text("x".into())]).expect_err("must fail");
        let msg = e.to_string();
        assert!(msg.contains("401") && msg.contains("***"), "{msg}");
        assert!(!msg.contains("SECRET123"), "{msg}");
        let _ = server.join();
    }
}
