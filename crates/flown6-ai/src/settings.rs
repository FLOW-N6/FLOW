//! `ai.json` in the configuration folder: enrichment on/off, which service transcribes and which
//! translates, target language, local models, offering this machine to other nodes.
//!
//! Off by default. The keys of the services are not in this file: they live in the key store of the
//! operating system, or where there is none in `keys.json` (crate `flown6-keys`, ADR 0077), and are
//! never returned by the API ([`AiSettings::public`]). Unlike the keys of the language models they
//! are always saved: enrichment runs unattended and in other processes (Processing, nodes), where
//! a key held in memory would not arrive. [`AiSettings::read`] fills them in, [`AiSettings::write`]
//! puts them away.

use flown6_keys::{KeyStore, Kind, write_private};
use serde::{Deserialize, Serialize};
use serde_json::{Value as J, json};
use std::path::{Path, PathBuf};

pub const FILE: &str = "ai.json";

/// Names of the two keys in the key store.
const KEY_TRANSCRIPTION: &str = "ai-transcription";
const KEY_TRANSLATION: &str = "ai-translation";
const KEY_EMBEDDINGS: &str = "ai-embeddings";

/// Where a task is done.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    /// Task switched off.
    #[default]
    Off,
    /// Engine and model on this machine.
    Local,
    /// Existing service (LAN or cloud) via its URL.
    Endpoint,
    /// FLOW node with the role "AI" (network mode).
    Node,
}

/// Interface of an existing translation service.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TranslateApi {
    /// LibreTranslate-compatible `POST /translate`.
    #[default]
    Libretranslate,
    /// OpenAI-compatible language model (`/chat/completions`): LM Studio, Ollama, vLLM, cloud.
    OpenaiChat,
}

/// Which recordings are transcribed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    /// Audio attached to chat messages and recordings recognised by path/name (voice memos,
    /// dictations, call recordings); no music, ringtones, system sounds.
    #[default]
    Voice,
    /// Every audio file up to the maximum length.
    All,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Remote {
    /// Base URL, e.g. `http://gpu-pc:8000/v1` or `http://localhost:5000`.
    pub base_url: String,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// Requests at the same time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parallel: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Transcription {
    pub provider: Provider,
    pub endpoint: Remote,
    /// Identifier of the AI node (network mode).
    pub node: String,
    /// Model from the local catalog (`models`).
    pub local_model: String,
    /// Spoken language if known for the whole case (ISO 639-1); empty = detect per recording.
    pub language: String,
    pub scope: Scope,
    /// Longer recordings are skipped (minutes).
    pub max_minutes: u32,
}

impl Default for Transcription {
    fn default() -> Self {
        Transcription {
            provider: Provider::Off,
            endpoint: Remote::default(),
            node: String::new(),
            local_model: "whisper-large-v3-turbo".into(),
            language: String::new(),
            scope: Scope::Voice,
            max_minutes: 30,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Translation {
    pub provider: Provider,
    pub api: TranslateApi,
    pub endpoint: Remote,
    pub node: String,
    pub local_model: String,
    /// Target language (ISO 639-1). The default is English; the settings dialog proposes the
    /// UI language instead on the first setup (no `ai.json` yet), see [`AiSettings::exists`].
    pub target: String,
    /// Translate chat messages.
    pub messages: bool,
    /// Translate transcripts.
    pub transcripts: bool,
    /// Shorter texts are not translated ("ok", emoji).
    pub min_chars: u32,
}

impl Default for Translation {
    fn default() -> Self {
        Translation {
            provider: Provider::Off,
            api: TranslateApi::Libretranslate,
            endpoint: Remote::default(),
            node: String::new(),
            local_model: "madlad400-3b-mt-q4k".into(),
            target: "en".into(),
            messages: true,
            transcripts: true,
            min_chars: 4,
        }
    }
}

/// Offering the local engine to other machines (network mode, role "AI").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Serve {
    pub enabled: bool,
    /// Jobs at the same time (a graphics card: 1–2; CPU: 1).
    pub parallel: u32,
}

impl Default for Serve {
    fn default() -> Self {
        Serve {
            enabled: false,
            parallel: 1,
        }
    }
}

/// Consent to send case data to a cloud service (host), given in the settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudConsent {
    pub host: String,
    pub author: String,
    pub granted_ms: i64,
}

/// Embeddings (ADR 0080): vectors of texts and images for search by meaning.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Embeddings {
    /// `off` or `endpoint` (a service with the OpenAI embeddings interface, e.g. vLLM).
    pub provider: Provider,
    pub endpoint: Remote,
    /// Length of the vectors; 0 = what the model gives. Models with Matryoshka training
    /// (e.g. Qwen3-VL-Embedding) give shorter vectors on request.
    pub dimensions: u32,
    /// Also embed images (needs a model that takes images).
    pub images: bool,
    /// Texts shorter than this are left out.
    pub min_chars: u32,
    /// Instruction for what is stored (system message).
    pub instruction: String,
    /// Instruction for a search query.
    pub query_instruction: String,
    /// New Processing runs create embeddings by default (can be changed per run).
    pub after_processing: bool,
}

pub const DEFAULT_EMBED_INSTRUCTION: &str = "Represent the user's input.";
pub const DEFAULT_EMBED_QUERY_INSTRUCTION: &str =
    "Retrieve images or text relevant to the user's query.";

impl Default for Embeddings {
    fn default() -> Self {
        Embeddings {
            provider: Provider::Off,
            endpoint: Remote::default(),
            dimensions: 512,
            images: true,
            min_chars: 20,
            instruction: DEFAULT_EMBED_INSTRUCTION.into(),
            query_instruction: DEFAULT_EMBED_QUERY_INSTRUCTION.into(),
            after_processing: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AiSettings {
    pub enabled: bool,
    pub transcription: Transcription,
    pub translation: Translation,
    pub embeddings: Embeddings,
    /// New Processing runs enrich the case by default (can be changed per run).
    pub after_processing: bool,
    pub serve: Serve,
    /// Folder of the local models; empty = `<config>/models`.
    pub models_dir: String,
    /// Where the catalog models are downloaded from (mirror for closed networks).
    pub model_source: String,
    /// `auto` (graphics card if this build supports one), `cpu`, `cuda`, `metal`.
    pub device: String,
    pub cloud_consent: Vec<CloudConsent>,
}

pub const DEFAULT_MODEL_SOURCE: &str = "https://huggingface.co";

impl Default for AiSettings {
    fn default() -> Self {
        AiSettings {
            enabled: false,
            transcription: Transcription::default(),
            translation: Translation::default(),
            embeddings: Embeddings::default(),
            after_processing: true,
            serve: Serve::default(),
            models_dir: String::new(),
            model_source: DEFAULT_MODEL_SOURCE.into(),
            device: "auto".into(),
            cloud_consent: vec![],
        }
    }
}

impl AiSettings {
    /// Whether settings were ever saved in this configuration folder. Before that, the settings
    /// dialog is a first setup and proposes the UI language as translation target.
    pub fn exists(config_dir: Option<&Path>) -> bool {
        config_dir.is_some_and(|d| d.join(FILE).exists())
    }

    /// The settings as the file has them, without looking into the key store.
    fn read_file(config_dir: Option<&Path>) -> AiSettings {
        match Self::read_file_strict(config_dir) {
            Ok((s, warning)) => {
                if let Some(w) = warning {
                    let _ = w;
                    flown6_log::warn!(crate::diag::codes::SETTINGS_WARNING);
                }
                s
            }
            Err(_) => AiSettings::default(),
        }
    }

    /// The file loaded strictly: missing = defaults; damaged = set aside as
    /// `ai.json.damaged-<timestamp>` (kept) with a warning, then defaults; not readable = error,
    /// so that a save never overwrites what could not be read.
    fn read_file_strict(
        config_dir: Option<&Path>,
    ) -> std::io::Result<(AiSettings, Option<String>)> {
        let Some(d) = config_dir else {
            return Ok((AiSettings::default(), None));
        };
        Ok(flown6_guard::files::load_strict(&d.join(FILE), |b| {
            serde_json::from_slice::<AiSettings>(b).map_err(|e| e.to_string())
        })?
        .or_else(AiSettings::default))
    }

    fn endpoints(&mut self) -> [(&'static str, &mut Remote); 3] {
        [
            (KEY_TRANSCRIPTION, &mut self.transcription.endpoint),
            (KEY_TRANSLATION, &mut self.translation.endpoint),
            (KEY_EMBEDDINGS, &mut self.embeddings.endpoint),
        ]
    }

    /// The settings with the keys of the services: from the key store, or (older versions, or
    /// where nothing else can be saved) from the file itself.
    ///
    /// A damaged file is set aside (see [`AiSettings::read_checked`]) and reported on stderr; an
    /// unreadable one gives the defaults (and [`AiSettings::write`] then refuses to overwrite it).
    pub fn read(config_dir: Option<&Path>) -> AiSettings {
        match Self::read_checked(config_dir) {
            Ok((s, warning)) => {
                if let Some(w) = warning {
                    let _ = w;
                    flown6_log::warn!(crate::diag::codes::SETTINGS_WARNING);
                }
                s
            }
            Err(_) => AiSettings::default(),
        }
    }

    /// Like [`AiSettings::read`], strict: the warning if the file was damaged (it is kept as
    /// `ai.json.damaged-<timestamp>`, the defaults are used), an error if it cannot be read.
    pub fn read_checked(
        config_dir: Option<&Path>,
    ) -> std::io::Result<(AiSettings, Option<String>)> {
        let (mut s, warning) = Self::read_file_strict(config_dir)?;
        if config_dir.is_some() {
            let store = KeyStore::for_dir(config_dir);
            for (name, ep) in s.endpoints() {
                if ep.api_key.is_none() {
                    ep.api_key = store.get(name, Some(&ep.base_url));
                }
            }
        }
        Ok((s, warning))
    }

    /// Writes the settings; the keys go into the key store and stay out of the file. A key belongs
    /// to the address of its service. Where no key can be saved (portable mode on a computer
    /// without a system key store) a key an older version left in the file stays there, a new one
    /// is an error.
    pub fn write(&self, config_dir: &Path) -> std::io::Result<()> {
        self.write_to(config_dir, &KeyStore::for_dir(Some(config_dir)))
    }

    fn write_to(&self, config_dir: &Path, store: &KeyStore) -> std::io::Result<()> {
        // Strict: a file that cannot be read is never overwritten.
        let (mut old, warning) = Self::read_file_strict(Some(config_dir))?;
        if let Some(w) = warning {
            let _ = w;
            flown6_log::warn!(crate::diag::codes::SETTINGS_WARNING);
        }
        let mut file = self.clone();
        for ((name, ep), (_, was)) in file.endpoints().into_iter().zip(old.endpoints()) {
            match ep.api_key.take() {
                None => {
                    let _ = store.forget(name);
                }
                Some(k) if store.get(name, Some(&ep.base_url)).as_deref() == Some(&k) => {}
                Some(k) => match store.set(name, Some(&ep.base_url), &k) {
                    Ok(()) => {}
                    Err(_) if store.kind() == Kind::None && was.api_key.as_deref() == Some(&k) => {
                        ep.api_key = Some(k);
                    }
                    Err(e) => return Err(std::io::Error::other(e)),
                },
            }
        }
        write_private(
            &config_dir.join(FILE),
            &serde_json::to_vec_pretty(&file).map_err(std::io::Error::other)?,
        )
    }

    /// Moves keys an older version left in `ai.json` into the key store. Best effort: what the
    /// store does not take stays where it is.
    pub fn migrate_keys(config_dir: &Path) {
        let mut raw = Self::read_file(Some(config_dir));
        if raw.endpoints().iter().any(|(_, ep)| ep.api_key.is_some()) {
            let _ = Self::read(Some(config_dir)).write(config_dir);
        }
    }

    pub fn models_dir(&self, config_dir: Option<&Path>) -> Option<PathBuf> {
        if !self.models_dir.trim().is_empty() {
            return Some(PathBuf::from(self.models_dir.trim()));
        }
        config_dir.map(|d| d.join("models"))
    }

    /// Is anything to do (on, and at least one task not off)?
    pub fn active(&self) -> bool {
        self.enabled
            && (self.transcription.provider != Provider::Off
                || self.translation.provider != Provider::Off)
    }

    /// Are embeddings switched on (AI on, and a service is set)?
    pub fn embeddings_active(&self) -> bool {
        self.enabled && self.embeddings.provider == Provider::Endpoint
    }

    /// Host of a task's service if it is used (`Endpoint`) and is not on this machine or the LAN.
    fn cloud_host(provider: Provider, ep: &Remote) -> Option<String> {
        if provider != Provider::Endpoint {
            return None;
        }
        let ep = flown6_net::llm::Endpoint::parse(&ep.base_url).ok()?;
        (!ep.is_local()).then(|| ep.authority())
    }

    /// Cloud hosts of the given tasks, sorted and without duplicates.
    fn hosts(tasks: &[(Provider, &Remote)]) -> Vec<String> {
        let mut v: Vec<String> = tasks
            .iter()
            .filter_map(|(p, ep)| Self::cloud_host(*p, ep))
            .collect();
        v.sort();
        v.dedup();
        v
    }

    fn without_consent(&self, hosts: Vec<String>) -> Vec<String> {
        hosts
            .into_iter()
            .filter(|h| !self.cloud_consent.iter().any(|c| &c.host == h))
            .collect()
    }

    /// Hosts of cloud services that the active tasks use (for consent and the activity log).
    pub fn cloud_hosts(&self) -> Vec<String> {
        Self::hosts(&[
            (self.transcription.provider, &self.transcription.endpoint),
            (self.translation.provider, &self.translation.endpoint),
            (self.embeddings.provider, &self.embeddings.endpoint),
        ])
    }

    /// Cloud hosts without consent.
    pub fn missing_consent(&self) -> Vec<String> {
        self.without_consent(self.cloud_hosts())
    }

    /// Cloud hosts of enrichment (transcription / translation), approved or not.
    pub fn enrich_cloud_hosts(&self) -> Vec<String> {
        Self::hosts(&[
            (self.transcription.provider, &self.transcription.endpoint),
            (self.translation.provider, &self.translation.endpoint),
        ])
    }

    /// Cloud hosts of enrichment (transcription / translation) without consent.
    pub fn enrich_missing_consent(&self) -> Vec<String> {
        self.without_consent(self.enrich_cloud_hosts())
    }

    /// Cloud host of the embedding service, approved or not (empty if local).
    pub fn embeddings_cloud_hosts(&self) -> Vec<String> {
        Self::hosts(&[(self.embeddings.provider, &self.embeddings.endpoint)])
    }

    /// Cloud host of the embedding service without consent (empty if local or approved).
    pub fn embeddings_missing_consent(&self) -> Vec<String> {
        self.without_consent(self.embeddings_cloud_hosts())
    }

    /// For the UI and logs: everything except the keys (`keySet` instead).
    pub fn public(&self) -> J {
        let mut v = serde_json::to_value(self).unwrap_or(J::Null);
        for task in ["transcription", "translation", "embeddings"] {
            let set = v[task]["endpoint"]["apiKey"]
                .as_str()
                .is_some_and(|k| !k.is_empty());
            if let Some(ep) = v[task]["endpoint"].as_object_mut() {
                ep.remove("apiKey");
                ep.insert("keySet".into(), json!(set));
            }
        }
        v
    }

    /// Takes over the values of `new` (from the UI); keys only if given (empty = delete).
    pub fn merge_from_ui(&mut self, new: &J) -> Result<(), String> {
        let keep_t = self.transcription.endpoint.api_key.clone();
        let keep_l = self.translation.endpoint.api_key.clone();
        let keep_e = self.embeddings.endpoint.api_key.clone();
        let consent = self.cloud_consent.clone();
        let mut merged = serde_json::to_value(&*self).map_err(|e| e.to_string())?;
        merge_json(&mut merged, new);
        let mut s: AiSettings =
            serde_json::from_value(merged).map_err(|e| format!("Invalid setting: {e}"))?;
        // A kept key stays with its address: a change of the address without a key typed with
        // it must not carry the key to the new one (a key is never sent to another address).
        let same = |old: &str, new: &str| old.trim() == new.trim();
        if new["transcription"]["endpoint"].get("apiKey").is_none() {
            s.transcription.endpoint.api_key = keep_t.filter(|_| {
                same(
                    &self.transcription.endpoint.base_url,
                    &s.transcription.endpoint.base_url,
                )
            });
        }
        if new["translation"]["endpoint"].get("apiKey").is_none() {
            s.translation.endpoint.api_key = keep_l.filter(|_| {
                same(
                    &self.translation.endpoint.base_url,
                    &s.translation.endpoint.base_url,
                )
            });
        }
        if new["embeddings"]["endpoint"].get("apiKey").is_none() {
            s.embeddings.endpoint.api_key = keep_e.filter(|_| {
                same(
                    &self.embeddings.endpoint.base_url,
                    &s.embeddings.endpoint.base_url,
                )
            });
        }
        for k in [
            &mut s.transcription.endpoint.api_key,
            &mut s.translation.endpoint.api_key,
            &mut s.embeddings.endpoint.api_key,
        ] {
            if k.as_deref().is_some_and(|k| k.trim().is_empty()) {
                *k = None;
            }
        }
        if new.get("cloudConsent").is_none() {
            s.cloud_consent = consent;
        }
        s.validate()?;
        *self = s;
        Ok(())
    }

    pub fn validate(&self) -> Result<(), String> {
        for (task, ep, provider) in [
            (
                "transcription",
                &self.transcription.endpoint,
                self.transcription.provider,
            ),
            (
                "translation",
                &self.translation.endpoint,
                self.translation.provider,
            ),
            (
                "embeddings",
                &self.embeddings.endpoint,
                self.embeddings.provider,
            ),
        ] {
            if !ep.base_url.trim().is_empty() {
                flown6_net::llm::Endpoint::parse(&ep.base_url)
                    .map_err(|e| format!("{task}: {e}"))?;
            } else if provider == Provider::Endpoint {
                return Err(format!("{task}: address of the service missing"));
            }
            if ep.model.len() > 200 || ep.api_key.as_deref().is_some_and(|k| k.len() > 4096) {
                return Err(format!("{task}: invalid value"));
            }
        }
        let e = &self.embeddings;
        if !matches!(e.provider, Provider::Off | Provider::Endpoint) {
            return Err("embeddings: only a service address is supported".into());
        }
        if e.provider == Provider::Endpoint && e.endpoint.model.trim().is_empty() {
            return Err("embeddings: model missing".into());
        }
        if !(e.dimensions == 0 || (32..=8192).contains(&e.dimensions))
            || e.min_chars > 10_000
            || e.instruction.len() > 1000
            || e.query_instruction.len() > 1000
        {
            return Err("embeddings: invalid value".into());
        }
        if !valid_lang(&self.translation.target) {
            return Err("Invalid target language".into());
        }
        if !self.transcription.language.is_empty() && !valid_lang(&self.transcription.language) {
            return Err("Invalid language".into());
        }
        if !matches!(self.device.as_str(), "auto" | "cpu" | "cuda" | "metal") {
            return Err("Invalid device".into());
        }
        if !(1..=16).contains(&self.serve.parallel) {
            return Err("Invalid value".into());
        }
        if !self.model_source.trim().is_empty() {
            flown6_net::download::Url::parse(&self.model_source)
                .map_err(|e| format!("Model source: {e}"))?;
        }
        Ok(())
    }

    /// Records the consent for a cloud host (or removes it).
    pub fn set_consent(&mut self, host: &str, on: bool, author: &str) {
        self.cloud_consent.retain(|c| c.host != host);
        if on {
            self.cloud_consent.push(CloudConsent {
                host: host.to_string(),
                author: author.to_string(),
                granted_ms: crate::now_ms(),
            });
        }
    }
}

fn valid_lang(s: &str) -> bool {
    (2..=3).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase())
}

/// Deep merge: objects field by field, everything else replaced.
fn merge_json(base: &mut J, new: &J) {
    match (base, new) {
        (J::Object(b), J::Object(n)) => {
            for (k, v) in n {
                merge_json(b.entry(k.clone()).or_insert(J::Null), v);
            }
        }
        (b, n) => *b = n.clone(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn keys_never_public_and_kept_on_merge() {
        let mut s = AiSettings::default();
        s.merge_from_ui(&json!({
            "enabled": true,
            "transcription": {"provider": "endpoint", "endpoint": {"baseUrl": "https://api.example.com/v1", "apiKey": "sk-1", "model": "whisper-1"}},
        }))
        .unwrap();
        assert_eq!(s.transcription.endpoint.api_key.as_deref(), Some("sk-1"));
        let p = s.public();
        assert!(!p.to_string().contains("sk-1"));
        assert_eq!(p["transcription"]["endpoint"]["keySet"], true);
        // Without a key in the change it stays; empty deletes it.
        s.merge_from_ui(&json!({"transcription": {"endpoint": {"model": "x"}}}))
            .unwrap();
        assert_eq!(s.transcription.endpoint.api_key.as_deref(), Some("sk-1"));
        // The same address sent again keeps it too.
        s.merge_from_ui(
            &json!({"transcription": {"endpoint": {"baseUrl": "https://api.example.com/v1"}}}),
        )
        .unwrap();
        assert_eq!(s.transcription.endpoint.api_key.as_deref(), Some("sk-1"));
        assert_eq!(s.missing_consent(), vec!["api.example.com".to_string()]);
        s.set_consent("api.example.com", true, "me");
        assert!(s.missing_consent().is_empty());
        s.merge_from_ui(&json!({"transcription": {"endpoint": {"apiKey": ""}}}))
            .unwrap();
        assert_eq!(s.transcription.endpoint.api_key, None);
        assert!(
            s.merge_from_ui(&json!({"translation": {"target": "Deutsch"}}))
                .is_err()
        );
        assert!(
            s.merge_from_ui(&json!({"transcription": {"endpoint": {"baseUrl": "ftp://x"}}}))
                .is_err()
        );
        // Local endpoint: no consent needed.
        s.merge_from_ui(
            &json!({"transcription": {"endpoint": {"baseUrl": "http://192.168.1.5:8000/v1"}}}),
        )
        .unwrap();
        assert!(s.cloud_hosts().is_empty());
        let dir = tempfile::tempdir().unwrap();
        s.write(dir.path()).unwrap();
        assert_eq!(AiSettings::read(Some(dir.path())), s);
        assert!(!AiSettings::default().active());
    }

    #[test]
    fn a_damaged_file_is_kept_an_unreadable_one_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(FILE), b"{ not json").unwrap();
        let (s, warning) = AiSettings::read_checked(Some(dir.path())).unwrap();
        assert_eq!(s, AiSettings::default());
        assert!(warning.unwrap().contains("damaged"));
        assert!(!dir.path().join(FILE).exists());
        let kept = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .find(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("ai.json.damaged-")
            })
            .expect("damaged copy kept");
        assert_eq!(std::fs::read(kept.path()).unwrap(), b"{ not json");
        // Saving afterwards writes a new file and leaves the copy alone.
        s.write(dir.path()).unwrap();
        assert!(dir.path().join(FILE).exists() && kept.path().exists());

        #[cfg(unix)]
        {
            // Not readable as a file (a folder in its place, works as root too): error, no save.
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir(dir.path().join(FILE)).unwrap();
            assert!(AiSettings::read_checked(Some(dir.path())).is_err());
            assert!(AiSettings::default().write(dir.path()).is_err());
            assert!(dir.path().join(FILE).is_dir());
        }
    }

    #[test]
    fn translation_target_defaults_to_english_and_first_setup_is_known() {
        // English default (product default language, ADR 0062); the dialog proposes the UI
        // language while no settings were saved yet.
        assert_eq!(AiSettings::default().translation.target, "en");
        let dir = tempfile::tempdir().unwrap();
        assert!(!AiSettings::exists(Some(dir.path())));
        assert!(!AiSettings::exists(None));
        let mut s = AiSettings::default();
        s.merge_from_ui(&json!({"translation": {"target": "fr"}}))
            .unwrap();
        s.write(dir.path()).unwrap();
        assert!(AiSettings::exists(Some(dir.path())));
        assert_eq!(AiSettings::read(Some(dir.path())).translation.target, "fr");
    }

    #[test]
    fn a_new_address_does_not_take_the_key_along() {
        let mut s = AiSettings::default();
        s.merge_from_ui(&json!({
            "translation": {"provider": "endpoint", "endpoint": {"baseUrl": "https://mt.example.com/v1", "apiKey": "sk-mt"}},
            "embeddings": {"endpoint": {"baseUrl": "https://em.example.com/v1", "apiKey": "sk-em"}},
        }))
        .unwrap();
        // Only the address changes (as a page that is not the user's could send it).
        s.merge_from_ui(
            &json!({"translation": {"endpoint": {"baseUrl": "https://elsewhere.example/v1"}}}),
        )
        .unwrap();
        assert_eq!(s.translation.endpoint.api_key, None);
        assert_eq!(s.embeddings.endpoint.api_key.as_deref(), Some("sk-em"));
        // Typed together with the new address, it is taken.
        s.merge_from_ui(&json!({"translation": {"endpoint": {"baseUrl": "https://elsewhere.example/v1", "apiKey": "sk-new"}}}))
            .unwrap();
        assert_eq!(s.translation.endpoint.api_key.as_deref(), Some("sk-new"));
    }

    #[test]
    fn keys_live_in_the_key_store_not_in_ai_json() {
        let dir = tempfile::tempdir().unwrap();
        let file = || std::fs::read_to_string(dir.path().join(FILE)).unwrap();
        let keys = || std::fs::read_to_string(dir.path().join("keys.json")).unwrap_or_default();
        // A folder set explicitly keeps its keys with it, in keys.json (flown6-keys).
        let mut s = AiSettings::default();
        s.transcription.endpoint.base_url = "http://10.0.0.5:8000/v1".into();
        s.transcription.endpoint.api_key = Some("sk-tr".into());
        s.write(dir.path()).unwrap();
        assert!(!file().contains("sk-tr"), "{}", file());
        assert!(keys().contains("sk-tr"));
        assert_eq!(AiSettings::read(Some(dir.path())), s);
        // The key belongs to the address: another service does not get it.
        let mut moved = AiSettings::read_file(Some(dir.path()));
        moved.transcription.endpoint.base_url = "http://elsewhere.example/v1".into();
        write_private(&dir.path().join(FILE), &serde_json::to_vec(&moved).unwrap()).unwrap();
        assert_eq!(
            AiSettings::read(Some(dir.path()))
                .transcription
                .endpoint
                .api_key,
            None
        );
        // Deleting the key removes it from the store.
        s.transcription.endpoint.api_key = None;
        s.write(dir.path()).unwrap();
        assert!(!keys().contains("sk-tr"));

        // A key an older version left in ai.json is moved over.
        std::fs::write(
            dir.path().join(FILE),
            r#"{"translation":{"endpoint":{"baseUrl":"http://a/v1","apiKey":"sk-alt"}}}"#,
        )
        .unwrap();
        assert_eq!(
            AiSettings::read(Some(dir.path()))
                .translation
                .endpoint
                .api_key
                .as_deref(),
            Some("sk-alt")
        );
        AiSettings::migrate_keys(dir.path());
        assert!(!file().contains("sk-alt") && keys().contains("sk-alt"));
        assert_eq!(
            AiSettings::read(Some(dir.path()))
                .translation
                .endpoint
                .api_key
                .as_deref(),
            Some("sk-alt")
        );

        // Nowhere to save (portable mode without a system key store): an old key stays in the file
        // and the settings can still be written; a new key is refused.
        let dir = tempfile::tempdir().unwrap();
        let none = KeyStore::with_kind(Kind::None, Some(dir.path()));
        std::fs::write(
            dir.path().join(FILE),
            r#"{"translation":{"endpoint":{"baseUrl":"http://a/v1","apiKey":"sk-alt"}}}"#,
        )
        .unwrap();
        let mut s = AiSettings::read_file(Some(dir.path()));
        s.enabled = true;
        s.write_to(dir.path(), &none).unwrap();
        let left = std::fs::read_to_string(dir.path().join(FILE)).unwrap();
        assert!(
            left.contains("sk-alt") && left.contains("\"enabled\": true"),
            "{left}"
        );
        s.translation.endpoint.api_key = Some("sk-neu".into());
        assert!(s.write_to(dir.path(), &none).is_err());
    }
}
