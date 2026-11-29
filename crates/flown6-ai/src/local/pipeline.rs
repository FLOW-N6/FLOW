//! The decisions of a local transcription, the same for every engine (candle, whisper.cpp):
//! recording → pieces of at most 28 s in pauses ([`crate::audio::pieces`]) → per piece the language
//! (always detected: its certainty is the best indicator of speech these models offer), a gate
//! for pieces without speech, greedy decoding without time stamp tokens, a fallback with
//! temperature if the piece repeats itself or the model is very unsure, and flags. Each piece
//! becomes one segment with the time span of the piece in the original recording.
//!
//! An engine only computes ([`Recognizer`]); thresholds and order live here, so that the result
//! does not depend on which engine ran beyond the arithmetic itself.

use crate::audio;
use crate::catalog::WHISPER_LANGUAGES;
use crate::{RawTranscript, Result};
use flown6_case::enrich::Segment;

/// Temperatures of the fallback (reference implementation: 0.0 … 1.0 in steps of 0.2; three steps
/// keep the cost per piece bounded).
pub const TEMPERATURES: [f64; 3] = [0.0, 0.4, 0.8];
pub const SEED: u64 = 299_792_458;
/// Values of Whisper's reference implementation.
pub const NO_SPEECH_THRESHOLD: f64 = 0.6;
pub const LOGPROB_THRESHOLD: f64 = -1.0;
pub const COMPRESSION_RATIO_THRESHOLD: f64 = 2.4;
/// Below this certainty of the language detection a piece counts as without speech and is not
/// decoded.
pub const MIN_SPEECH_LANG_PROB: f64 = 0.7;
/// The same for pieces under 3 s.
pub const MIN_SPEECH_LANG_PROB_SHORT: f64 = 0.5;
/// Below this certainty the language of a piece is marked as uncertain.
pub const SURE_LANG_PROB: f64 = 0.9;

/// Result of decoding one piece.
#[derive(Debug, Clone)]
pub struct Decoded {
    pub text: String,
    pub avg_logprob: f64,
    /// NaN if the engine does not report it.
    pub no_speech_prob: f64,
    pub compression_ratio: f64,
}

/// What an engine computes; the decisions are in [`transcribe`].
pub trait Recognizer {
    /// Whatever the engine wants to keep per piece between detection and decoding (candle: the
    /// encoder output; whisper.cpp: the samples).
    type Piece;
    fn prepare(&mut self, samples: &[f32]) -> Result<Self::Piece>;
    /// Most likely language (code of [`WHISPER_LANGUAGES`]) and its probability.
    fn detect(&mut self, piece: &Self::Piece) -> Result<(&'static str, f64)>;
    /// Greedy (temperature 0) or sampled decoding in the given language.
    fn decode(
        &mut self,
        piece: &Self::Piece,
        lang: &'static str,
        temperature: f64,
    ) -> Result<Decoded>;
    /// Does the model know this language?
    fn knows(&self, lang: &str) -> bool {
        WHISPER_LANGUAGES.contains(&lang)
    }
}

/// Ratio of text length to its zlib-compressed length (repetitions compress well).
pub fn compression_ratio(text: &str) -> f64 {
    use std::io::Write;
    if text.is_empty() {
        return 0.0;
    }
    let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    let _ = e.write_all(text.as_bytes());
    let c = e.finish().map(|v| v.len()).unwrap_or(1).max(1);
    text.len() as f64 / c as f64
}

/// Parameters for the provenance of a result.
pub fn params_json(engine: &str, device: &str) -> serde_json::Value {
    serde_json::json!({
        "engine": engine,
        "decoding": "greedy, fallback with temperature",
        "temperatures": TEMPERATURES,
        "seed": SEED,
        "speechDetection": "energy",
        "pieceMaxS": audio::MAX_PIECE_S,
        "noSpeechThreshold": NO_SPEECH_THRESHOLD,
        "logprobThreshold": LOGPROB_THRESHOLD,
        "compressionRatioThreshold": COMPRESSION_RATIO_THRESHOLD,
        "minSpeechLanguageProb": MIN_SPEECH_LANG_PROB,
        "minSpeechLanguageProbShort": MIN_SPEECH_LANG_PROB_SHORT,
        "device": device,
    })
}

fn debug() -> bool {
    std::env::var_os("FLOWN6_AI_DEBUG").is_some()
}

/// Greedy first; with temperature again if the text repeats itself or the model is very unsure
/// (unless it is sure there is no speech).
fn decode_with_fallback<R: Recognizer>(
    r: &mut R,
    piece: &R::Piece,
    lang: &'static str,
) -> Result<Decoded> {
    let mut last = None;
    for (i, &t) in TEMPERATURES.iter().enumerate() {
        let d = r.decode(piece, lang, t)?;
        let needs =
            d.compression_ratio > COMPRESSION_RATIO_THRESHOLD || d.avg_logprob < LOGPROB_THRESHOLD;
        if !needs || d.no_speech_prob > NO_SPEECH_THRESHOLD || i == TEMPERATURES.len() - 1 {
            return Ok(d);
        }
        last = Some(d);
    }
    last.ok_or_else(|| crate::AiError::Model("no decoding".into()))
}

/// Transcribes 16 kHz mono samples.
pub fn transcribe<R: Recognizer>(
    r: &mut R,
    pcm: &[f32],
    language: Option<&str>,
) -> Result<RawTranscript> {
    let duration = audio::duration_s(pcm);
    let given: Option<&'static str> = language
        .filter(|l| r.knows(l))
        .and_then(|l| WHISPER_LANGUAGES.iter().find(|x| **x == l).copied());
    let mut segments = vec![];
    // Seconds of speech per language (the language of the whole recording is the one with the
    // most speech).
    let mut per_lang: Vec<(&'static str, f64, f64)> = vec![];
    for p in audio::pieces(pcm) {
        let t0 = std::time::Instant::now();
        let piece = r.prepare(&p.samples)?;
        // Language detection always runs: its certainty is the best indicator of speech that
        // these models offer (`no_speech` of large-v3 turbo is always about 0). Measured on speech
        // in 0 dB noise and under music: ≥ 0.98; noise, music, dial tone: 0.36–0.55.
        let (det_code, det_prob) = r.detect(&piece)?;
        if debug() {
            // Developer output (debug switch of the pipeline): terminal only.
            flown6_log::say(&format!(
                "[whisper] prepare+detect {} ms",
                t0.elapsed().as_millis()
            ));
        }
        // Short pieces get a lower bar: 1-second speech was measured at 0.71.
        let bar = if p.end - p.start < 3.0 {
            MIN_SPEECH_LANG_PROB_SHORT
        } else {
            MIN_SPEECH_LANG_PROB
        };
        if det_prob < bar {
            segments.push(Segment {
                start: (p.start * 100.0).round() / 100.0,
                end: (p.end * 100.0).round() / 100.0,
                text: String::new(),
                no_speech: None,
                flags: vec![format!("no-speech:{:.2}", det_prob)],
            });
            continue;
        }
        let (code, prob) = match given {
            Some(c) => (c, 1.0),
            None => (det_code, det_prob),
        };
        let started = std::time::Instant::now();
        let d = decode_with_fallback(r, &piece, code)?;
        if debug() {
            // The transcript is content of the evidence: terminal only, never a log.
            flown6_log::say(&format!(
                "[whisper] {:.1}-{:.1}s lang={code} p={prob:.3} logprob={:.2} compr={:.2} nospeech={:.3} {} ms: {}",
                p.start,
                p.end,
                d.avg_logprob,
                d.compression_ratio,
                d.no_speech_prob,
                started.elapsed().as_millis(),
                d.text
            ));
        }
        // Model sure there is no speech and unsure about the text: nothing was said.
        if d.no_speech_prob > NO_SPEECH_THRESHOLD && d.avg_logprob < LOGPROB_THRESHOLD
            || d.text.is_empty()
        {
            continue;
        }
        match per_lang.iter_mut().find(|x| x.0 == code) {
            Some(x) => {
                x.1 += p.end - p.start;
                x.2 = x.2.max(prob);
            }
            None => per_lang.push((code, p.end - p.start, prob)),
        }
        let mut flags = vec![];
        if d.compression_ratio > COMPRESSION_RATIO_THRESHOLD {
            flags.push("repetition".to_string());
        }
        if d.avg_logprob < LOGPROB_THRESHOLD {
            flags.push("low-confidence".to_string());
        }
        if given.is_none() {
            flags.push(format!("language:{code}"));
            if prob < SURE_LANG_PROB {
                flags.push(format!("language-uncertain:{prob:.2}"));
            }
        }
        segments.push(Segment {
            start: (p.start * 100.0).round() / 100.0,
            end: (p.end * 100.0).round() / 100.0,
            text: d.text,
            no_speech: d
                .no_speech_prob
                .is_finite()
                .then(|| (d.no_speech_prob * 1000.0).round() / 1000.0),
            flags,
        });
    }
    per_lang.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    let main = per_lang.first().copied();
    // The language note is only useful where a piece differs from the main language.
    if let Some((lang, _, _)) = main {
        let own = format!("language:{lang}");
        for s in &mut segments {
            s.flags.retain(|f| f != &own);
        }
    }
    Ok(RawTranscript {
        language: main.map(|m| m.0.to_string()),
        language_prob: main.map(|m| (m.2 * 1000.0).round() / 1000.0),
        duration_s: Some((duration * 100.0).round() / 100.0),
        segments,
        model: String::new(),
        model_sha256: None,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Scripted engine: language and text per piece index.
    struct Fake {
        calls: Vec<(usize, f64)>,
        n: usize,
        detect: Vec<(&'static str, f64)>,
        decode: fn(usize, f64) -> Decoded,
    }

    impl Recognizer for Fake {
        type Piece = usize;
        fn prepare(&mut self, _: &[f32]) -> Result<usize> {
            self.n += 1;
            Ok(self.n - 1)
        }
        fn detect(&mut self, p: &usize) -> Result<(&'static str, f64)> {
            Ok(self.detect[*p])
        }
        fn decode(&mut self, p: &usize, _: &'static str, t: f64) -> Result<Decoded> {
            self.calls.push((*p, t));
            Ok((self.decode)(*p, t))
        }
    }

    fn tone(seconds: f64) -> Vec<f32> {
        (0..(seconds * 16000.0) as usize)
            .map(|i| (i as f32 * 0.07).sin() * 0.3)
            .collect()
    }

    fn ok(text: &str) -> Decoded {
        Decoded {
            text: text.into(),
            avg_logprob: -0.2,
            no_speech_prob: 0.01,
            compression_ratio: compression_ratio(text),
        }
    }

    #[test]
    fn gate_fallback_and_flags() {
        // One piece of speech (10 s).
        let mut f = Fake {
            calls: vec![],
            n: 0,
            detect: vec![("de", 0.99)],
            decode: |_, t| {
                if t == 0.0 {
                    Decoded {
                        avg_logprob: -1.5,
                        ..ok("ja ja ja ja ja ja ja ja ja ja ja ja ja ja ja ja ja ja ja ja ja")
                    }
                } else {
                    ok("Hallo, wie geht es dir?")
                }
            },
        };
        let r = transcribe(&mut f, &tone(10.0), None).unwrap();
        assert_eq!(f.calls, [(0, 0.0), (0, 0.4)], "fallback after repetition");
        assert_eq!(r.language.as_deref(), Some("de"));
        assert_eq!(r.segments.len(), 1);
        assert_eq!(r.segments[0].text, "Hallo, wie geht es dir?");
        assert!(r.segments[0].flags.is_empty(), "{:?}", r.segments[0].flags);

        // Unsure language → no decoding, a segment without text with the certainty.
        let mut f = Fake {
            calls: vec![],
            n: 0,
            detect: vec![("en", 0.4)],
            decode: |_, _| ok("never"),
        };
        let r = transcribe(&mut f, &tone(10.0), Some("de")).unwrap();
        assert!(f.calls.is_empty());
        assert_eq!(r.segments[0].flags, ["no-speech:0.40"]);
        assert_eq!(r.language, None);
    }

    #[test]
    fn compression_of_repetitions() {
        assert!(compression_ratio(&"ja ".repeat(50)) > COMPRESSION_RATIO_THRESHOLD);
        assert!(compression_ratio("Hallo Thomas, hier ist Sandra.") < COMPRESSION_RATIO_THRESHOLD);
        assert_eq!(compression_ratio(""), 0.0);
    }
}
