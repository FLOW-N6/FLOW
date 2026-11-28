//! Access to language models, shared by FLOW Identify and the agent search in FLOW Explore
//! (ADR 0077): the three providers, their addresses and where a saved API key lives.
//!
//! A key is saved only if the user asks for it. It then goes into the key store of the operating
//! system (Windows Credential Manager, macOS Keychain, Secret Service on Linux). Only where there
//! is none – a Linux without a desktop session, a configuration folder set explicitly – it falls
//! back to the file `keys.json` in the configuration folder (0600), and the UI says so. In
//! portable mode nothing is ever written next to the program: with a system key store the key
//! stays on the computer it was typed on, without one it is not saved.
//!
//! `keys.json` is also the index: which provider has a saved key, and for the own server the
//! address the key belongs to (a key is never sent to another address). With the system key store
//! the file holds no key.
//!
//! A typed key that is not saved stays in the memory of the process ([`session_key`]). The store
//! itself is the crate `flown6-keys`, which the AI services use too.

pub use flown6_keys::{KeyStore, Kind, STORE_ENV, write_private};
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

/// The providers both programs offer.
pub const PROVIDERS: [&str; 3] = ["anthropic", "openai", "local"];
/// Address of a model server when nothing else is given (Ollama's default).
pub const DEFAULT_LOCAL_URL: &str = "http://localhost:11434/v1";
pub fn is_provider(p: &str) -> bool {
    PROVIDERS.contains(&p)
}

/// Environment variable that carries the provider's key.
pub fn key_var(provider: &str) -> Option<&'static str> {
    match provider {
        "anthropic" => Some("ANTHROPIC_API_KEY"),
        "openai" => Some("OPENAI_API_KEY"),
        "local" => Some("FLOWN6_API_KEY"),
        _ => None,
    }
}

/// OpenAI-compatible base URL of the cloud providers (`None`: own server, address from the form).
pub fn cloud_base_url(provider: &str) -> Option<&'static str> {
    match provider {
        "anthropic" => Some("https://api.anthropic.com/v1"),
        "openai" => Some("https://api.openai.com/v1"),
        _ => None,
    }
}

/// Model used when the form names none (cloud providers only).
pub fn default_model(provider: &str) -> Option<&'static str> {
    match provider {
        "anthropic" => Some("claude-opus-5-5"),
        "openai" => Some("gpt-4.1"),
        _ => None,
    }
}

pub fn env_set(k: &str) -> bool {
    std::env::var(k).is_ok_and(|v| !v.trim().is_empty())
}

fn opt(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|s| !s.is_empty())
}

/// Address of the own server: from the form, otherwise the environment's, otherwise the default.
/// `None` for the cloud providers, whose address is fixed.
pub fn effective_base_url(provider: &str, form: Option<&str>) -> Option<String> {
    (provider == "local").then(|| {
        opt(form)
            .map(str::to_string)
            .or_else(|| {
                std::env::var("FLOWN6_BASE_URL")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            })
            .unwrap_or_else(|| DEFAULT_LOCAL_URL.to_string())
    })
}

/// `host[:port]` of a URL, lower case and without credentials (`http://user:pw@host` stays secret).
pub fn url_authority(url: &str) -> Option<String> {
    let rest = url.trim().split_once("://").map_or(url.trim(), |x| x.1);
    let auth = rest.split(['/', '?', '#']).next()?;
    let auth = auth.rsplit_once('@').map_or(auth, |x| x.1);
    (!auth.is_empty()).then(|| auth.to_ascii_lowercase())
}

/// Does the URL point to this computer? Anything unreadable counts as "not here".
pub fn is_loopback_url(url: &str) -> bool {
    let Some(auth) = url_authority(url) else {
        return false;
    };
    let host = match auth.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => auth.rsplit_once(':').map_or(auth.as_str(), |x| x.0),
    };
    host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

// ------------------------------------------------------------------ keys of this session

type SessionKeys = Mutex<BTreeMap<(String, String), String>>;

/// Per provider and address (empty for the providers with a fixed address).
fn session() -> &'static SessionKeys {
    static S: OnceLock<SessionKeys> = OnceLock::new();
    S.get_or_init(Default::default)
}

fn slot(provider: &str, base_url: Option<&str>) -> (String, String) {
    (
        provider.to_string(),
        base_url.unwrap_or_default().to_string(),
    )
}

/// Keeps a typed key for this run of the program (never written anywhere).
pub fn set_session_key(provider: &str, base_url: Option<&str>, key: &str) {
    session()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(slot(provider, base_url), key.to_string());
}

/// The key typed in this run for this address.
pub fn session_key(provider: &str, base_url: Option<&str>) -> Option<String> {
    session()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&slot(provider, base_url))
        .cloned()
}

/// Forgets the key typed in this run for this address.
pub fn forget_session_key(provider: &str, base_url: Option<&str>) {
    session()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&slot(provider, base_url));
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn session_keys_belong_to_an_address() {
        set_session_key("local", Some("http://a/v1"), "k1");
        assert_eq!(
            session_key("local", Some("http://a/v1")).as_deref(),
            Some("k1")
        );
        assert_eq!(session_key("local", Some("http://b/v1")), None);
        forget_session_key("local", Some("http://a/v1"));
        assert_eq!(session_key("local", Some("http://a/v1")), None);
    }

    #[test]
    fn authority_hides_credentials() {
        assert_eq!(
            url_authority("http://user:pw@Host:8080/v1").as_deref(),
            Some("host:8080")
        );
        assert!(is_loopback_url("http://127.0.0.1:11434/v1"));
        assert!(is_loopback_url("http://[::1]:1234/v1"));
        assert!(!is_loopback_url("http://10.0.0.5/v1"));
    }
}
