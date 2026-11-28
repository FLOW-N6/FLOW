//! The local engine as a service for other machines (ADR 0071): a FLOW node with the role "AI"
//! answers the same requests that FLOW sends to foreign services —
//! `POST …/audio/transcriptions` (OpenAI-compatible, multipart, answer like `verbose_json`) and
//! `POST …/translate` (LibreTranslate-compatible), plus `GET …/models`.
//!
//! The HTTP routes live in the viewer server (`flown6-view`, behind the mutual TLS of network
//! mode); here are the request handlers without a web framework and the limit of jobs at the same
//! time. The node uses its own models (AI settings of the node: local transcription and
//! translation model); it never decides about the client's case.

use crate::settings::AiSettings;
use crate::{AiError, Result};
use serde_json::{Value as J, json};
use std::path::Path;
use std::sync::{Condvar, Mutex, OnceLock};

/// Jobs at the same time on this machine (setting `serve.parallel`).
struct Slots {
    busy: Mutex<u32>,
    freed: Condvar,
}

fn slots() -> &'static Slots {
    static S: OnceLock<Slots> = OnceLock::new();
    S.get_or_init(|| Slots {
        busy: Mutex::new(0),
        freed: Condvar::new(),
    })
}

/// Held while a job runs.
pub struct Slot;

impl Drop for Slot {
    fn drop(&mut self) {
        let s = slots();
        let mut b = s.busy.lock().unwrap_or_else(|e| e.into_inner());
        *b = b.saturating_sub(1);
        s.freed.notify_one();
    }
}

/// Waits for a free slot (at most `wait`); `None` if none became free.
pub fn acquire(parallel: u32, wait: std::time::Duration) -> Option<Slot> {
    let s = slots();
    let deadline = std::time::Instant::now() + wait;
    let mut b = s.busy.lock().unwrap_or_else(|e| e.into_inner());
    while *b >= parallel.max(1) {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return None;
        }
        b = s
            .freed
            .wait_timeout(b, left)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
    *b += 1;
    Some(Slot)
}

/// Jobs running right now (status display).
pub fn busy() -> u32 {
    *slots().busy.lock().unwrap_or_else(|e| e.into_inner())
}

/// One part of a multipart body.
#[derive(Debug, Clone, PartialEq)]
pub struct Part {
    pub name: String,
    pub filename: Option<String>,
    pub data: Vec<u8>,
}

/// Parses `multipart/form-data`.
pub fn parse_multipart(content_type: &str, body: &[u8]) -> Result<Vec<Part>> {
    let boundary = content_type
        .split(';')
        .map(str::trim)
        .find_map(|p| p.strip_prefix("boundary="))
        .map(|b| b.trim_matches('"'))
        .filter(|b| !b.is_empty())
        .ok_or_else(|| AiError::Input("multipart boundary missing".into()))?;
    let delim = format!("--{boundary}").into_bytes();
    let find = |hay: &[u8], needle: &[u8], from: usize| -> Option<usize> {
        if from > hay.len() {
            return None;
        }
        hay[from..]
            .windows(needle.len())
            .position(|w| w == needle)
            .map(|p| p + from)
    };
    let mut parts = vec![];
    let mut pos = find(body, &delim, 0).ok_or_else(|| AiError::Input("empty multipart".into()))?;
    loop {
        let start = pos + delim.len();
        if body.get(start..start + 2) == Some(b"--") {
            break;
        }
        let head_start = start + 2; // \r\n
        let head_end = find(body, b"\r\n\r\n", head_start)
            .ok_or_else(|| AiError::Input("multipart part without header".into()))?;
        let head = String::from_utf8_lossy(&body[head_start..head_end]).to_string();
        let data_start = head_end + 4;
        let mut next_delim = delim.clone();
        next_delim.splice(0..0, *b"\r\n");
        let data_end = find(body, &next_delim, data_start)
            .ok_or_else(|| AiError::Input("multipart part not terminated".into()))?;
        let disp = head
            .lines()
            .find(|l| l.to_ascii_lowercase().starts_with("content-disposition"))
            .unwrap_or("");
        let attr = |k: &str| -> Option<String> {
            disp.split(';').map(str::trim).find_map(|p| {
                p.strip_prefix(&format!("{k}="))
                    .map(|v| v.trim_matches('"').to_string())
            })
        };
        parts.push(Part {
            name: attr("name").unwrap_or_default(),
            filename: attr("filename"),
            data: body[data_start..data_end].to_vec(),
        });
        pos = data_end + 2;
    }
    Ok(parts)
}

/// `GET …/models`: the local models of this node.
pub fn models(s: &AiSettings, config_dir: Option<&Path>) -> J {
    let installed = s
        .models_dir(config_dir)
        .map(|d| crate::models::list(&d))
        .unwrap_or_default();
    let data: Vec<J> = installed
        .iter()
        .map(|m| {
            json!({
                "id": m.id, "object": "model", "task": m.task, "engine": m.engine,
                "modelSha256": m.model_sha256(),
                "active": m.id == s.transcription.local_model || m.id == s.translation.local_model,
            })
        })
        .collect();
    json!({
        "object": "list",
        "data": data,
        "info": {
            "transcription": s.transcription.local_model,
            "translation": s.translation.local_model,
            "parallel": s.serve.parallel,
            "busy": busy(),
            "capabilities": capabilities(),
        }
    })
}

pub fn capabilities() -> J {
    #[cfg(feature = "local")]
    {
        crate::local::capabilities()
    }
    #[cfg(not(feature = "local"))]
    {
        json!({"local": false})
    }
}

/// `POST …/audio/transcriptions` with the local Whisper model of this node.
pub fn transcribe(
    s: &AiSettings,
    config_dir: Option<&Path>,
    content_type: &str,
    body: &[u8],
) -> Result<J> {
    let parts = parse_multipart(content_type, body)?;
    let file = parts
        .iter()
        .find(|p| p.name == "file")
        .ok_or_else(|| AiError::Input("field “file” missing".into()))?;
    let field = |n: &str| {
        parts
            .iter()
            .find(|p| p.name == n)
            .map(|p| String::from_utf8_lossy(&p.data).trim().to_string())
            .filter(|v| !v.is_empty())
    };
    let language = field("language");
    let filename = file.filename.clone().unwrap_or_else(|| "audio.bin".into());
    #[cfg(feature = "local")]
    {
        use crate::Transcriber;
        let models = s
            .models_dir(config_dir)
            .ok_or_else(|| AiError::Input("no models folder".into()))?;
        let mut t =
            crate::local::LocalTranscriber::new(&models, &s.transcription.local_model, &s.device)?;
        let r = t.transcribe(
            &crate::AudioInput {
                bytes: &file.data,
                filename: &filename,
                mime: None,
            },
            language.as_deref(),
        )?;
        let segs: Vec<J> = r
            .segments
            .iter()
            .enumerate()
            .map(|(i, x)| {
                json!({"id": i, "start": x.start, "end": x.end, "text": x.text,
                       "no_speech_prob": x.no_speech, "flags": x.flags})
            })
            .collect();
        Ok(json!({
            "task": "transcribe",
            "language": r.language,
            "language_probability": r.language_prob,
            "duration": r.duration_s,
            "text": r.text(),
            "segments": segs,
            "model": r.model,
            "model_sha256": r.model_sha256,
            "params": t.provenance().params,
        }))
    }
    #[cfg(not(feature = "local"))]
    {
        let _ = (s, config_dir, language, filename);
        Err(AiError::Input("this build has no local engine".into()))
    }
}

/// `POST …/translate` (LibreTranslate-compatible) with the local translation model of this node.
pub fn translate(s: &AiSettings, config_dir: Option<&Path>, req: &J) -> Result<J> {
    let single = req["q"].is_string();
    let texts: Vec<String> = match &req["q"] {
        J::String(t) => vec![t.clone()],
        J::Array(a) => a
            .iter()
            .map(|x| x.as_str().unwrap_or("").to_string())
            .collect(),
        _ => return Err(AiError::Input("field “q” missing".into())),
    };
    if texts.len() > 200 {
        return Err(AiError::Input("at most 200 texts per request".into()));
    }
    let target = req["target"]
        .as_str()
        .filter(|t| (2..=3).contains(&t.len()))
        .ok_or_else(|| AiError::Input("field “target” missing".into()))?;
    let source = req["source"].as_str().filter(|x| *x != "auto");
    #[cfg(feature = "local")]
    {
        use crate::Translator;
        let models = s
            .models_dir(config_dir)
            .ok_or_else(|| AiError::Input("no models folder".into()))?;
        let mut t =
            crate::local::LocalTranslator::new(&models, &s.translation.local_model, &s.device)?;
        let items: Vec<crate::TextItem> = texts
            .iter()
            .map(|x| crate::TextItem {
                text: x.clone(),
                source: source.map(str::to_string),
            })
            .collect();
        let out = t.translate(&items, target)?;
        let detected: Vec<J> = texts
            .iter()
            .map(|x| match source {
                Some(l) => json!({"language": l, "confidence": 100}),
                None => crate::langid::detect(x)
                    .map(|d| json!({"language": d.lang, "confidence": (d.confidence * 100.0).round()}))
                    .unwrap_or(J::Null),
            })
            .collect();
        let prov = t.provenance();
        let translated: Vec<J> = out.into_iter().map(|x| J::String(x.text)).collect();
        Ok(json!({
            "translatedText": if single { translated[0].clone() } else { J::Array(translated) },
            "detectedLanguage": if single { detected[0].clone() } else { J::Array(detected) },
            "model": prov.model,
            "model_sha256": prov.model_sha256,
        }))
    }
    #[cfg(not(feature = "local"))]
    {
        let _ = (s, config_dir, single, source, target);
        Err(AiError::Input("this build has no local engine".into()))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn multipart_roundtrip_with_remote_builder() {
        let (ct, body) =
            crate::remote::multipart(&[("language", "de")], ("file", "x.ogg", b"\r\n--AB\r\nbin"));
        let parts = parse_multipart(&ct, &body).unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].name, "language");
        assert_eq!(parts[0].data, b"de");
        assert_eq!(parts[1].filename.as_deref(), Some("x.ogg"));
        assert_eq!(parts[1].data, b"\r\n--AB\r\nbin");
    }

    #[test]
    fn slots_limit_parallel_jobs() {
        let a = acquire(1, std::time::Duration::from_millis(10)).unwrap();
        assert!(acquire(1, std::time::Duration::from_millis(20)).is_none());
        drop(a);
        assert!(acquire(1, std::time::Duration::from_millis(10)).is_some());
    }
}
