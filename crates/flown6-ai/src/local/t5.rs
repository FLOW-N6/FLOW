//! Translation with a T5 model on this machine (candle, quantized GGUF): MADLAD-400 takes the
//! target language as a prefix token (`<2de> text`) and needs no source language. Greedy decoding;
//! long texts are translated line by line and in pieces of sentences, so the model's context is not
//! exceeded and nothing is cut off.

use crate::models::Manifest;
use crate::{AiError, Result};
use candle_core::{D, Device, Tensor};
use candle_transformers::models::quantized_t5 as t5;
use std::path::Path;
use tokenizers::Tokenizer;

/// Longest piece of text per call (characters).
const MAX_PIECE: usize = 400;

fn me(e: impl std::fmt::Display) -> AiError {
    AiError::Model(e.to_string())
}

pub struct T5 {
    model: t5::T5ForConditionalGeneration,
    tokenizer: Tokenizer,
    config: t5::Config,
    device: Device,
}

impl T5 {
    pub fn load(dir: &Path, man: &Manifest, device: Device) -> Result<T5> {
        let config: t5::Config = serde_json::from_slice(&std::fs::read(dir.join("config.json"))?)
            .map_err(|e| AiError::Model(format!("config.json: {e}")))?;
        let tokenizer = Tokenizer::from_file(dir.join("tokenizer.json"))
            .map_err(|e| AiError::Model(format!("tokenizer.json: {e}")))?;
        let gguf = man
            .files
            .iter()
            .find(|f| f.name.ends_with(".gguf"))
            .ok_or_else(|| AiError::Model("no .gguf weights".into()))?;
        let vb = candle_transformers::quantized_var_builder::VarBuilder::from_gguf(
            dir.join(&gguf.name),
            &device,
        )
        .map_err(me)?;
        let model = t5::T5ForConditionalGeneration::load(vb, &config).map_err(me)?;
        Ok(T5 {
            model,
            tokenizer,
            config,
            device,
        })
    }

    pub fn device(&self) -> &Device {
        &self.device
    }

    fn piece(&mut self, text: &str, target: &str) -> Result<String> {
        let prompt = format!("<2{target}> {text}");
        let ids = self
            .tokenizer
            .encode(prompt, true)
            .map_err(|e| AiError::Model(e.to_string()))?
            .get_ids()
            .to_vec();
        self.model.clear_kv_cache();
        let input = Tensor::new(ids.as_slice(), &self.device)
            .and_then(|t| t.unsqueeze(0))
            .map_err(me)?;
        let encoded = self.model.encode(&input).map_err(me)?;
        let start = self
            .config
            .decoder_start_token_id
            .unwrap_or(self.config.pad_token_id) as u32;
        let eos = self.config.eos_token_id as u32;
        let mut out = vec![start];
        let max = (ids.len() * 3 + 16).min(512);
        for i in 0..max {
            let dec = if i == 0 || !self.config.use_cache {
                Tensor::new(out.as_slice(), &self.device)
            } else {
                Tensor::new(&out[out.len() - 1..], &self.device)
            }
            .and_then(|t| t.unsqueeze(0))
            .map_err(me)?;
            let logits = self
                .model
                .decode(&dec, &encoded)
                .and_then(|l| l.squeeze(0))
                .map_err(me)?;
            let next = logits
                .argmax(D::Minus1)
                .and_then(|t| t.to_scalar::<u32>())
                .map_err(me)?;
            if next == eos {
                break;
            }
            out.push(next);
        }
        self.model.clear_kv_cache();
        Ok(self
            .tokenizer
            .decode(&out[1..], true)
            .map_err(|e| AiError::Model(e.to_string()))?
            .trim()
            .to_string())
    }

    /// Translates `text` into `target` (ISO 639-1); line breaks stay.
    ///
    /// MADLAD-400 tends to drop everything after the first sentence (measured: "Yarın sabah
    /// istasyonda buluşalım. Parayı getir." lost "Bring the money"). Every sentence is therefore
    /// translated on its own, and longer sentences clause by clause: completeness comes before
    /// fluency.
    pub fn translate(&mut self, text: &str, target: &str) -> Result<String> {
        let mut lines = vec![];
        for line in text.split('\n') {
            if line.trim().is_empty() {
                lines.push(String::new());
                continue;
            }
            let mut parts = vec![];
            for sentence in split_sentences(line, MAX_PIECE) {
                let clauses = split_clauses(&sentence);
                let mut out = vec![];
                for c in &clauses {
                    out.push(self.piece(c, target)?);
                }
                parts.push(join_clauses(&out));
            }
            lines.push(parts.join(" "));
        }
        Ok(lines.join("\n"))
    }
}

/// Clauses of a sentence with at least five words: cut after `,` `;` `:` (and their full-width
/// forms) where at least three words stand before and two after.
pub fn split_clauses(s: &str) -> Vec<String> {
    let words = s.split_whitespace().count();
    if words < 5 {
        return vec![s.to_string()];
    }
    let mut out: Vec<String> = vec![];
    let mut cur = String::new();
    let tokens: Vec<&str> = s.split_whitespace().collect();
    for (i, w) in tokens.iter().enumerate() {
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(w);
        let left = cur.split_whitespace().count();
        let right = tokens.len() - i - 1;
        if w.ends_with([',', ';', ':', '，', '；', '：', '،']) && left >= 3 && right >= 2 {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Joins translated clauses; a clause that lost its trailing comma gets one back.
fn join_clauses(parts: &[String]) -> String {
    let mut s = String::new();
    for (i, p) in parts.iter().enumerate() {
        let p = p.trim();
        if i + 1 < parts.len() {
            let p = p.trim_end_matches(['.', '。']);
            s.push_str(p);
            if !p.ends_with([',', ';', ':', '，', '；', '：', '،']) {
                s.push(',');
            }
            s.push(' ');
        } else {
            s.push_str(p);
        }
    }
    s
}

/// Pieces of at most `max` characters, cut after sentence ends (else at spaces, else hard).
pub fn split_sentences(s: &str, max: usize) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let flush = |cur: &mut String, out: &mut Vec<String>| {
        if !cur.trim().is_empty() {
            out.push(cur.trim().to_string());
        }
        cur.clear();
    };
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        cur.push(c);
        let end = matches!(c, '.' | '!' | '?' | '。' | '！' | '？' | '؟')
            && chars.get(i + 1).is_none_or(|n| n.is_whitespace());
        if end {
            flush(&mut cur, &mut out);
        } else if cur.chars().count() >= max {
            // Cut at the last space if there is one.
            match cur.rfind(' ') {
                Some(p) if p > 0 => {
                    let rest = cur[p + 1..].to_string();
                    cur.truncate(p);
                    flush(&mut cur, &mut out);
                    cur = rest;
                }
                _ => flush(&mut cur, &mut out),
            }
        }
        i += 1;
    }
    flush(&mut cur, &mut out);
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn splits_long_text_without_losing_words() {
        let s = "Erster Satz. ".repeat(80);
        let parts = super::split_sentences(&s, 100);
        assert!(parts.iter().all(|p| p.chars().count() <= 100));
        assert_eq!(parts.join(" ").split_whitespace().count(), 160);
        assert_eq!(
            super::split_sentences("Erster Satz. Zweiter! Dritter?", 100),
            vec!["Erster Satz.", "Zweiter!", "Dritter?"]
        );
        assert_eq!(
            super::split_clauses("Yarın sabah istasyonda buluşalım, parayı getir hemen lütfen."),
            vec![
                "Yarın sabah istasyonda buluşalım,",
                "parayı getir hemen lütfen."
            ]
        );
        assert_eq!(
            super::split_clauses("Ja, klar, mach ich."),
            vec!["Ja, klar, mach ich."]
        );
        assert_eq!(
            super::split_clauses("Yarın sabah istasyonda buluşalım, parayı getir."),
            vec!["Yarın sabah istasyonda buluşalım,", "parayı getir."]
        );
        assert_eq!(
            super::join_clauses(&["Treffen wir uns morgen.".into(), "bring das Geld.".into()]),
            "Treffen wir uns morgen, bring das Geld."
        );
        let one = super::split_sentences("kurz", 100);
        assert_eq!(one, vec!["kurz".to_string()]);
        let nospace = "x".repeat(250);
        assert_eq!(super::split_sentences(&nospace, 100).concat().len(), 250);
    }
}
