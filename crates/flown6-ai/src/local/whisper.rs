//! Whisper on this machine with candle (safetensors models, ADR 0071). The decisions (pieces,
//! language gate, fallback, flags) are in [`super::pipeline`]; this engine only computes.
//! New downloads use whisper.cpp ([`super::whisper_cpp`], ADR 0084); candle stays for models in
//! safetensors that are already installed or imported.

use super::pipeline::{self, Decoded, SEED};
use crate::catalog::WHISPER_LANGUAGES;
use crate::models::Manifest;
use crate::{AiError, RawTranscript, Result};
use candle_core::{D, Device, IndexOp, Tensor};
use candle_nn::ops::softmax;
use candle_transformers::generation::LogitsProcessor;
use candle_transformers::models::whisper::{self as m, Config};
use std::path::Path;
use tokenizers::Tokenizer;

pub fn params_json(device: &str) -> serde_json::Value {
    pipeline::params_json("candle", device)
}

fn me(e: impl std::fmt::Display) -> AiError {
    AiError::Model(e.to_string())
}

pub struct Whisper {
    model: m::model::Whisper,
    tokenizer: Tokenizer,
    config: Config,
    filters: Vec<f32>,
    device: Device,
    sot: u32,
    transcribe: u32,
    eot: u32,
    no_timestamps: u32,
    no_speech: Option<u32>,
    langs: Vec<(&'static str, u32)>,
    suppress: Tensor,
}

impl Whisper {
    pub fn load(dir: &Path, man: &Manifest, device: Device) -> Result<Whisper> {
        let config: Config = serde_json::from_slice(&std::fs::read(dir.join("config.json"))?)
            .map_err(|e| AiError::Model(format!("config.json: {e}")))?;
        let tokenizer = Tokenizer::from_file(dir.join("tokenizer.json"))
            .map_err(|e| AiError::Model(format!("tokenizer.json: {e}")))?;
        let weights: Vec<std::path::PathBuf> = man
            .files
            .iter()
            .filter(|f| f.name.ends_with(".safetensors"))
            .map(|f| dir.join(&f.name))
            .collect();
        if weights.is_empty() {
            return Err(AiError::Model("no .safetensors weights".into()));
        }
        // SAFETY: the files are mapped read-only; the manifest guarantees the model folder, and
        // the files are not changed while FLOW runs (download writes into `.partial`).
        let vb = unsafe {
            candle_nn::VarBuilder::from_mmaped_safetensors(&weights, m::DTYPE, &device)
                .map_err(me)?
        };
        let model = m::model::Whisper::load(&vb, config.clone()).map_err(me)?;
        let tok = |s: &str| -> Result<u32> {
            tokenizer
                .token_to_id(s)
                .ok_or_else(|| AiError::Model(format!("token {s} missing in tokenizer.json")))
        };
        let sot = tok(m::SOT_TOKEN)?;
        let transcribe = tok(m::TRANSCRIBE_TOKEN)?;
        let eot = tok(m::EOT_TOKEN)?;
        let no_timestamps = tok(m::NO_TIMESTAMPS_TOKEN)?;
        let no_speech = m::NO_SPEECH_TOKENS
            .iter()
            .find_map(|t| tokenizer.token_to_id(t));
        let langs: Vec<(&'static str, u32)> = WHISPER_LANGUAGES
            .iter()
            .filter_map(|l| {
                tokenizer
                    .token_to_id(&format!("<|{l}|>"))
                    .map(|id| (*l, id))
            })
            .collect();
        if langs.is_empty() {
            return Err(AiError::Model(
                "this Whisper model knows only English (no language tokens); choose a multilingual one".into(),
            ));
        }
        // Suppressed: the tokens of `suppress_tokens` and every special token after
        // <|endoftext|> (language, task, time stamps), so the text contains only words.
        let mask: Vec<f32> = (0..config.vocab_size as u32)
            .map(|i| {
                if i > eot || config.suppress_tokens.contains(&i) {
                    f32::NEG_INFINITY
                } else {
                    0.0
                }
            })
            .collect();
        let suppress = Tensor::new(mask.as_slice(), &device).map_err(me)?;
        let filters = super::mel::filters(config.num_mel_bins);
        Ok(Whisper {
            model,
            tokenizer,
            config,
            filters,
            device,
            sot,
            transcribe,
            eot,
            no_timestamps,
            no_speech,
            langs,
            suppress,
        })
    }

    pub fn device(&self) -> &Device {
        &self.device
    }

    fn features(&mut self, pcm: &[f32]) -> Result<Tensor> {
        let mel = m::audio::pcm_to_mel(&self.config, pcm, &self.filters);
        let n = self.config.num_mel_bins;
        let len = mel.len() / n;
        let t = Tensor::from_vec(mel, (1, n, len), &self.device).map_err(me)?;
        let t = t.narrow(2, 0, m::N_FRAMES.min(len)).map_err(me)?;
        self.model.encoder.forward(&t, true).map_err(me)
    }

    fn detect_language(&mut self, features: &Tensor) -> Result<(&'static str, u32, f64)> {
        let tokens = Tensor::new(&[[self.sot]], &self.device).map_err(me)?;
        let ys = self
            .model
            .decoder
            .forward(&tokens, features, true)
            .map_err(me)?;
        let logits = self
            .model
            .decoder
            .final_linear(&ys.i(..1).map_err(me)?)
            .and_then(|l| l.i(0)?.i(0))
            .map_err(me)?;
        let ids: Vec<u32> = self.langs.iter().map(|l| l.1).collect();
        let ids = Tensor::new(ids.as_slice(), &self.device).map_err(me)?;
        let probs = softmax(&logits.index_select(&ids, 0).map_err(me)?, D::Minus1)
            .and_then(|p| p.to_vec1::<f32>())
            .map_err(me)?;
        let (best, p) = probs
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))
            .map(|(i, p)| (i, *p))
            .unwrap_or((0, 0.0));
        let (code, id) = self.langs[best];
        Ok((code, id, p as f64))
    }

    fn decode(&mut self, features: &Tensor, lang: u32, temperature: f64) -> Result<Decoded> {
        let mut tokens = vec![self.sot, lang, self.transcribe, self.no_timestamps];
        let prefix = tokens.len();
        let sample_len = self.config.max_target_positions / 2;
        let mut sum_logprob = 0f64;
        let mut no_speech_prob = f64::NAN;
        let mut sampler = LogitsProcessor::new(SEED, Some(temperature), None);
        for i in 0..sample_len {
            let t = Tensor::new(tokens.as_slice(), &self.device)
                .and_then(|t| t.unsqueeze(0))
                .map_err(me)?;
            let ys = self
                .model
                .decoder
                .forward(&t, features, i == 0)
                .map_err(me)?;
            if i == 0
                && let Some(ns) = self.no_speech
            {
                let l = self
                    .model
                    .decoder
                    .final_linear(&ys.i(..1).map_err(me)?)
                    .and_then(|l| l.i(0)?.i(0))
                    .map_err(me)?;
                no_speech_prob = softmax(&l, 0)
                    .and_then(|p| p.i(ns as usize)?.to_scalar::<f32>())
                    .map_err(me)? as f64;
            }
            let (_, seq_len, _) = ys.dims3().map_err(me)?;
            let logits = self
                .model
                .decoder
                .final_linear(&ys.i((..1, seq_len - 1..)).map_err(me)?)
                .and_then(|l| l.i(0)?.i(0))
                .and_then(|l| l.broadcast_add(&self.suppress))
                .map_err(me)?;
            let next = if temperature > 0.0 {
                sampler.sample(&logits).map_err(me)?
            } else {
                logits
                    .argmax(D::Minus1)
                    .and_then(|t| t.to_scalar::<u32>())
                    .map_err(me)?
            };
            let prob = softmax(&logits, D::Minus1)
                .and_then(|p| p.i(next as usize)?.to_scalar::<f32>())
                .map_err(me)? as f64;
            if next == self.eot || tokens.len() > self.config.max_target_positions {
                break;
            }
            tokens.push(next);
            sum_logprob += prob.max(1e-12).ln();
        }
        let n = (tokens.len() - prefix).max(1);
        let text = self
            .tokenizer
            .decode(&tokens[prefix..], true)
            .map_err(|e| AiError::Model(e.to_string()))?
            .trim()
            .to_string();
        Ok(Decoded {
            compression_ratio: pipeline::compression_ratio(&text),
            avg_logprob: sum_logprob / n as f64,
            no_speech_prob,
            text,
        })
    }

    /// Transcribes 16 kHz mono samples.
    pub fn transcribe(&mut self, pcm: &[f32], language: Option<&str>) -> Result<RawTranscript> {
        pipeline::transcribe(self, pcm, language)
    }
}

impl pipeline::Recognizer for Whisper {
    type Piece = Tensor;

    fn prepare(&mut self, samples: &[f32]) -> Result<Tensor> {
        self.features(samples)
    }

    fn detect(&mut self, features: &Tensor) -> Result<(&'static str, f64)> {
        let (code, _, prob) = self.detect_language(features)?;
        Ok((code, prob))
    }

    fn decode(
        &mut self,
        features: &Tensor,
        lang: &'static str,
        temperature: f64,
    ) -> Result<Decoded> {
        let id = self
            .langs
            .iter()
            .find(|l| l.0 == lang)
            .map(|l| l.1)
            .ok_or_else(|| AiError::Model(format!("language {lang} unknown to the model")))?;
        Whisper::decode(self, features, id, temperature)
    }

    fn knows(&self, lang: &str) -> bool {
        self.langs.iter().any(|l| l.0 == lang)
    }
}
