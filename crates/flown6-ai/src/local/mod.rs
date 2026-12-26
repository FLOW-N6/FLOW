//! Local engine (ADR 0071): Whisper for transcription – whisper.cpp in a helper process with the
//! graphics card where there is one ([`whisper_cpp`], ADR 0084), candle for safetensors models
//! installed before – and T5/MADLAD-400 for translation with candle.
//!
//! Loaded models stay in memory for the process ([`Engines`]), so a FLOW node that serves other
//! machines does not load the model per request. One model runs one job at a time (a mutex per
//! model); several jobs at once need the memory several times and are limited by the setting
//! "jobs at the same time" of the service.
//!
//! Deterministic by design: greedy decoding; only when a piece repeats itself or the model is
//! very unsure, a second attempt with a temperature and a fixed seed follows (as in Whisper's
//! reference implementation), so the same input on the same model gives the same text.

pub mod mel;
pub mod pipeline;
pub mod t5;
pub mod whisper;
pub mod whisper_cpp;

use crate::models::{self, Manifest};
use crate::{AiError, Result};
use candle_core::Device;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

/// Device by setting: `auto` takes a graphics card if this build supports one.
pub fn device(setting: &str) -> Result<Device> {
    let d = match setting {
        "cpu" => Device::Cpu,
        "cuda" => Device::new_cuda(0).map_err(|e| AiError::Model(format!("CUDA: {e}")))?,
        "metal" => Device::new_metal(0).map_err(|e| AiError::Model(format!("Metal: {e}")))?,
        _ => {
            if candle_core::utils::cuda_is_available() {
                Device::cuda_if_available(0).unwrap_or(Device::Cpu)
            } else if candle_core::utils::metal_is_available() {
                Device::metal_if_available(0).unwrap_or(Device::Cpu)
            } else {
                Device::Cpu
            }
        }
    };
    Ok(d)
}

/// What this build can use: for the settings ("graphics card supported?").
pub fn capabilities() -> serde_json::Value {
    serde_json::json!({
        "local": true,
        "cuda": candle_core::utils::cuda_is_available(),
        "metal": candle_core::utils::metal_is_available(),
        "threads": candle_core::utils::get_num_threads(),
        "avx": candle_core::utils::with_avx(),
        "ffmpeg": crate::audio::ffmpeg().map(|p| p.display().to_string()),
        // whisper.cpp helper (ADR 0084): version, devices, the graphics card it takes.
        "whisperCpp": whisper_cpp::helper().map(|h| serde_json::json!({
            "program": h.program,
            "version": h.version,
            "devices": h.devices,
            "gpu": h.gpu(),
        })),
    })
}

fn device_name(d: &Device) -> &'static str {
    if d.is_cuda() {
        "cuda"
    } else if d.is_metal() {
        "metal"
    } else {
        "cpu"
    }
}

enum Loaded {
    Whisper(Arc<Mutex<whisper::Whisper>>),
    WhisperCpp(Arc<Mutex<whisper_cpp::WhisperCpp>>),
    T5(Arc<Mutex<t5::T5>>),
}

/// A loaded transcription model of either engine.
#[derive(Clone)]
pub enum WhisperModel {
    Candle(Arc<Mutex<whisper::Whisper>>),
    Cpp(Arc<Mutex<whisper_cpp::WhisperCpp>>),
}

impl WhisperModel {
    /// Engine and device for the provenance: ("candle", "cpu") or ("whisper.cpp 1.8.3", "Vulkan0: …").
    fn engine_device(&self) -> (String, String) {
        match self {
            WhisperModel::Candle(m) => (
                "candle".into(),
                m.lock()
                    .map(|m| device_name(m.device()).to_string())
                    .unwrap_or_default(),
            ),
            WhisperModel::Cpp(m) => m
                .lock()
                .map(|m| (m.version().to_string(), m.device().to_string()))
                .unwrap_or_default(),
        }
    }

    fn transcribe(&self, pcm: &[f32], language: Option<&str>) -> Result<crate::RawTranscript> {
        match self {
            WhisperModel::Candle(m) => m
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .transcribe(pcm, language),
            WhisperModel::Cpp(m) => m
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .transcribe(pcm, language),
        }
    }
}

/// Models loaded in this process, by `<model sha256>/<device>`.
struct Engines {
    map: Mutex<HashMap<String, Loaded>>,
}

fn engines() -> &'static Engines {
    static E: OnceLock<Engines> = OnceLock::new();
    E.get_or_init(|| Engines {
        map: Mutex::new(HashMap::new()),
    })
}

/// Releases all loaded models (after a change in the settings or deleting a model).
pub fn unload_all() {
    if let Ok(mut m) = engines().map.lock() {
        m.clear();
    }
}

// The loaders below check every model file against its manifest before loading (once per
// process): the transcript names the model by that hash, so a file changed after the
// installation must not be used under it.
fn installed(models_dir: &Path, id: &str) -> Result<(std::path::PathBuf, Manifest)> {
    models::installed(models_dir, id).ok_or_else(|| {
        AiError::Model(format!(
            "model “{id}” is not installed (AI settings › Models)"
        ))
    })
}

/// Whisper model, loaded once per process: whisper.cpp models in the helper, safetensors models
/// with candle.
pub fn whisper(
    models_dir: &Path,
    id: &str,
    device_setting: &str,
) -> Result<(WhisperModel, Manifest)> {
    let (dir, man) = installed(models_dir, id)?;
    match man.engine() {
        Some(crate::catalog::Engine::Whisper) => {
            let (m, man) = whisper_candle(&dir, man, device_setting)?;
            Ok((WhisperModel::Candle(m), man))
        }
        Some(crate::catalog::Engine::WhisperCpp) => {
            let file = man
                .files
                .iter()
                .find(|f| f.name.ends_with(".bin"))
                .map(|f| dir.join(&f.name))
                .ok_or_else(|| AiError::Model(format!("“{id}”: no .bin model file")))?;
            // `cpu` keeps the graphics card out; every other setting lets the helper choose.
            let cpu = device_setting == "cpu";
            let key = format!(
                "{}/whisper.cpp/{}",
                man.model_sha256(),
                if cpu { "cpu" } else { "auto" }
            );
            let mut map = engines().map.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(Loaded::WhisperCpp(w)) = map.get(&key) {
                return Ok((WhisperModel::Cpp(w.clone()), man));
            }
            models::verify(&dir, &man)?;
            let w = Arc::new(Mutex::new(whisper_cpp::WhisperCpp::start(&file, cpu)?));
            map.insert(key, Loaded::WhisperCpp(w.clone()));
            Ok((WhisperModel::Cpp(w), man))
        }
        _ => Err(AiError::Model(format!("“{id}” is not a Whisper model"))),
    }
}

fn whisper_candle(
    dir: &Path,
    man: Manifest,
    device_setting: &str,
) -> Result<(Arc<Mutex<whisper::Whisper>>, Manifest)> {
    let dev = device(device_setting)?;
    let key = format!("{}/{}", man.model_sha256(), device_name(&dev));
    let mut map = engines().map.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(Loaded::Whisper(w)) = map.get(&key) {
        return Ok((w.clone(), man));
    }
    models::verify(dir, &man)?;
    let w = Arc::new(Mutex::new(whisper::Whisper::load(dir, &man, dev)?));
    map.insert(key, Loaded::Whisper(w.clone()));
    Ok((w, man))
}

/// T5 translation model, loaded once per process.
pub fn t5(
    models_dir: &Path,
    id: &str,
    device_setting: &str,
) -> Result<(Arc<Mutex<t5::T5>>, Manifest)> {
    let (dir, man) = installed(models_dir, id)?;
    if man.engine() != Some(crate::catalog::Engine::T5) {
        return Err(AiError::Model(format!("“{id}” is not a translation model")));
    }
    let dev = device(device_setting)?;
    let key = format!("{}/{}", man.model_sha256(), device_name(&dev));
    let mut map = engines().map.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(Loaded::T5(w)) = map.get(&key) {
        return Ok((w.clone(), man));
    }
    models::verify(&dir, &man)?;
    let w = Arc::new(Mutex::new(t5::T5::load(&dir, &man, dev)?));
    map.insert(key, Loaded::T5(w.clone()));
    Ok((w, man))
}

/// Transcriber on this machine.
pub struct LocalTranscriber {
    model: WhisperModel,
    manifest: Manifest,
}

impl LocalTranscriber {
    pub fn new(models_dir: &Path, id: &str, device_setting: &str) -> Result<LocalTranscriber> {
        let (model, manifest) = whisper(models_dir, id, device_setting)?;
        Ok(LocalTranscriber { model, manifest })
    }

    /// Engine and device of the loaded model, e.g. ("whisper.cpp 1.8.3", "Vulkan0: AMD Radeon …").
    pub fn engine_device(&self) -> (String, String) {
        self.model.engine_device()
    }
}

impl crate::Transcriber for LocalTranscriber {
    fn transcribe(
        &mut self,
        a: &crate::AudioInput<'_>,
        language: Option<&str>,
    ) -> Result<crate::RawTranscript> {
        let ext = a.filename.rsplit('.').next().unwrap_or("");
        let pcm = crate::audio::decode(a.bytes, ext)?;
        let mut r = self.model.transcribe(&pcm, language)?;
        r.model = self.manifest.id.clone();
        r.model_sha256 = Some(self.manifest.model_sha256());
        Ok(r)
    }

    fn provenance(&self) -> flown6_case::enrich::Provenance {
        flown6_case::enrich::Provenance {
            engine: "local".into(),
            model: self.manifest.id.clone(),
            model_sha256: Some(self.manifest.model_sha256()),
            service: Some("local".into()),
            params: {
                // The device of the last start (a restarted helper chooses the same).
                let (engine, device) = self.model.engine_device();
                pipeline::params_json(&engine, &device)
            },
        }
    }
}

/// Translator on this machine.
pub struct LocalTranslator {
    model: Arc<Mutex<t5::T5>>,
    manifest: Manifest,
    device: String,
}

impl LocalTranslator {
    pub fn new(models_dir: &Path, id: &str, device_setting: &str) -> Result<LocalTranslator> {
        let (model, manifest) = t5(models_dir, id, device_setting)?;
        let device = model
            .lock()
            .map(|m| device_name(m.device()).to_string())
            .unwrap_or_default();
        Ok(LocalTranslator {
            model,
            manifest,
            device,
        })
    }
}

impl crate::Translator for LocalTranslator {
    fn translate(
        &mut self,
        items: &[crate::TextItem],
        target: &str,
    ) -> Result<Vec<crate::TranslatedText>> {
        let mut m = self.model.lock().unwrap_or_else(|e| e.into_inner());
        items
            .iter()
            .map(|it| {
                Ok(crate::TranslatedText {
                    text: m.translate(&it.text, target)?,
                    source: it.source.clone(),
                })
            })
            .collect()
    }

    fn provenance(&self) -> flown6_case::enrich::Provenance {
        flown6_case::enrich::Provenance {
            engine: "local".into(),
            model: self.manifest.id.clone(),
            model_sha256: Some(self.manifest.model_sha256()),
            service: Some("local".into()),
            params: serde_json::json!({"decoding": "greedy", "segmentation": "sentence, clause", "device": self.device}),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::catalog::Engine;

    /// A model file changed after the installation is not loaded: the provenance would name the
    /// hash of the original.
    #[test]
    fn changed_model_files_are_not_loaded() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        for f in ["config.json", "tokenizer.json", "model.safetensors"] {
            std::fs::write(src.join(f), b"{}").unwrap();
        }
        let models = d.path().join("models");
        for (id, engine) in [("w", Engine::Whisper), ("t", Engine::T5)] {
            models::import_own(&models, &src, id, engine).unwrap();
            std::fs::write(models.join(id).join("config.json"), b"[]").unwrap();
        }
        let e = whisper(&models, "w", "cpu").err().unwrap().to_string();
        assert!(e.contains("does not match the manifest"), "{e}");
        let e = t5(&models, "t", "cpu").err().unwrap().to_string();
        assert!(e.contains("does not match the manifest"), "{e}");
    }
}
