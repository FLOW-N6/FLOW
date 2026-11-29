//! AI enrichment (ADR 0071): transcription of voice messages and recordings, translation of chat
//! texts and transcripts.
//!
//! Every service is reached through the same two interfaces, [`Transcriber`] and [`Translator`]:
//!
//! - an **existing service** (OpenAI-compatible `/audio/transcriptions`, LibreTranslate,
//!   an OpenAI-compatible language model), local in the LAN or in the cloud,
//! - a **FLOW node** with the role "AI" in network mode (ADR 0034), e.g. the one machine with a
//!   graphics card,
//! - **locally** on this machine with models downloaded from the catalog (candle: Whisper,
//!   MADLAD-400).
//!
//! A FLOW node serves its local engine through the same OpenAI-compatible endpoints that FLOW
//! uses for foreign services ([`service`]), so the client side is one path.
//!
//! - [`settings`]: `ai.json` in the configuration folder (off by default; keys never in a
//!   response).
//! - [`catalog`], [`models`]: catalog of downloadable models, installed models, download,
//!   import/export as a package for machines without internet.
//! - [`audio`]: decoding (WAV, otherwise ffmpeg) to 16 kHz mono, speech detection, pieces.
//! - [`quality`]: plausibility checks against known Whisper failures (made-up text on silence,
//!   repetitions).
//! - [`langid`]: language of a text.
//! - [`remote`], [`local`]: the engines.
//! - [`enrich`]: one enrichment run over a case: candidates, deduplication, results into the
//!   sidecar (`flown6_case::enrich`).
//!
//! Nothing here opens a connection unless enrichment is switched on and a run is started or the
//! user tests a connection or downloads a model (rule 2 of the implementation guide).

pub mod diag;
pub mod audio;
pub mod catalog;
pub mod embed;
pub mod enrich;
pub mod langid;
#[cfg(feature = "local")]
pub mod local;
pub mod models;
pub mod quality;
pub mod remote;
pub mod service;
pub mod settings;

use serde::Serialize;

#[derive(Debug, thiserror::Error)]
pub enum AiError {
    #[error("{0}")]
    Input(String),
    #[error("{0}")]
    Service(String),
    #[error("audio not decodable: {0}")]
    Audio(String),
    #[error("model: {0}")]
    Model(String),
    #[error("cancelled")]
    Cancelled,
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("case: {0}")]
    Case(#[from] flown6_case::CaseError),
    #[error("SQLite: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("network: {0}")]
    Net(#[from] flown6_net::NetError),
}

pub type Result<T> = std::result::Result<T, AiError>;

/// Audio handed to a transcriber: the original bytes (for services that decode themselves) and,
/// for local engines, the decoded samples.
pub struct AudioInput<'a> {
    pub bytes: &'a [u8],
    /// File name for the service (extension helps it to decode), e.g. `voice.opus`.
    pub filename: &'a str,
    pub mime: Option<&'a str>,
}

/// Raw result of a transcription service, before plausibility checks.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RawTranscript {
    pub language: Option<String>,
    pub language_prob: Option<f64>,
    pub duration_s: Option<f64>,
    pub segments: Vec<flown6_case::enrich::Segment>,
    /// Model as reported by the service (or configured).
    pub model: String,
    pub model_sha256: Option<String>,
}

impl RawTranscript {
    pub fn text(&self) -> String {
        let mut s = String::new();
        for seg in &self.segments {
            let t = seg.text.trim();
            if t.is_empty() {
                continue;
            }
            if !s.is_empty() {
                s.push(' ');
            }
            s.push_str(t);
        }
        s
    }
}

/// Transcribes one recording.
pub trait Transcriber: Send {
    /// `language`: ISO 639-1 if known (otherwise the engine detects it).
    fn transcribe(
        &mut self,
        audio: &AudioInput<'_>,
        language: Option<&str>,
    ) -> Result<RawTranscript>;
    /// Engine (`local`, `openai`, `node`), model and service for the provenance.
    fn provenance(&self) -> flown6_case::enrich::Provenance;
}

/// One text to translate.
#[derive(Debug, Clone)]
pub struct TextItem {
    pub text: String,
    /// ISO 639-1 if known.
    pub source: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TranslatedText {
    pub text: String,
    /// Source language as reported by the service.
    pub source: Option<String>,
}

/// Translates texts; several in one call where the service allows it (context stays with the
/// language model, fewer round trips).
pub trait Translator: Send {
    fn translate(&mut self, items: &[TextItem], target: &str) -> Result<Vec<TranslatedText>>;
    fn provenance(&self) -> flown6_case::enrich::Provenance;
    /// Number of texts per call.
    fn batch(&self) -> usize {
        1
    }
}

/// SHA-256 (hex) of bytes.
pub fn sha256_hex(b: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    flown6_catalog::hex(&Sha256::digest(b))
}

/// Milliseconds since 1970.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// A current-thread runtime for the network calls of a blocking run.
pub(crate) fn runtime() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(AiError::Io)
}
