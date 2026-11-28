//! Audio for the local engine (ADR 0071): decoding to 16 kHz mono, level adjustment, speech
//! detection and pieces of at most 30 seconds.
//!
//! - WAV (PCM 8/16/24/32 bit, float) is read directly; everything else (Opus/OGG, AMR, AAC/M4A,
//!   CAF, MP3, 3GP …) via ffmpeg (`FLOWN6_FFMPEG`, next to the program or in the `PATH`), the same
//!   external program that FLOW uses for video thumbnails.
//! - Speech detection by energy: frames of 30 ms, noise floor from the quietest frames, speech
//!   from 12 dB above it. Whisper invents text on silence and noise (often even with a
//!   VAD, almost always without one); pieces without speech never reach the model.
//! - Pieces end in pauses, so a cut does not split a word; the time stamps of the segments refer
//!   to the original recording.

use crate::{AiError, Result};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

pub const RATE: usize = 16_000;
/// Longest piece for Whisper (its window is 30 s).
pub const MAX_PIECE_S: f64 = 28.0;
const FRAME: usize = RATE * 30 / 1000;

/// ffmpeg for decoding: `FLOWN6_FFMPEG`, next to the program, or in the `PATH`.
pub fn ffmpeg() -> Option<PathBuf> {
    use std::sync::OnceLock;
    static FF: OnceLock<Option<PathBuf>> = OnceLock::new();
    FF.get_or_init(|| {
        let mut candidates: Vec<PathBuf> = vec![];
        if let Some(p) = std::env::var_os("FLOWN6_FFMPEG") {
            candidates.push(PathBuf::from(p));
        }
        if let Ok(exe) = std::env::current_exe()
            && let Some(d) = exe.parent()
        {
            candidates.push(d.join(if cfg!(windows) {
                "ffmpeg.exe"
            } else {
                "ffmpeg"
            }));
        }
        candidates.push(PathBuf::from("ffmpeg"));
        candidates.into_iter().find(|c| {
            Command::new(c)
                .arg("-version")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        })
    })
    .clone()
}

/// Demuxers ffmpeg may use for audio from the evidence (`-format_whitelist`): the containers of
/// voice messages, recordings and videos; no playlists or other indirections.
const FFMPEG_FORMATS: &str = "mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,avi,flv,mpegts,mpeg,asf,ogg,\
                              wav,w64,aiff,caf,mp3,aac,amr,amrnb,amrwb,flac,wv,ac3,eac3,ape,au,gsm";

/// Decodes to 16 kHz mono `f32`.
pub fn decode(bytes: &[u8], ext_hint: &str) -> Result<Vec<f32>> {
    if let Some(s) = wav(bytes) {
        return Ok(s);
    }
    let ff = ffmpeg().ok_or_else(|| {
        AiError::Audio("ffmpeg not found (needed for this format; FLOWN6_FFMPEG or PATH)".into())
    })?;
    // A file instead of stdin: MP4/M4A/CAF need to seek.
    let ext: String = ext_hint
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect();
    let mut tmp = tempfile::Builder::new()
        .prefix("flown6-audio-")
        .suffix(&format!(".{}", if ext.is_empty() { "bin" } else { &ext }))
        .tempfile()?;
    std::io::Write::write_all(&mut tmp, bytes)?;
    let mut child = Command::new(ff)
        .args(["-nostdin", "-hide_banner", "-v", "error"])
        // Evidence: only local files and only audio/video containers – a playlist (HLS,
        // concat) would make ffmpeg read other files of this machine into the transcript.
        .args([
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            FFMPEG_FORMATS,
            "-i",
        ])
        .arg(tmp.path())
        .args(["-vn", "-ac", "1", "-ar", "16000", "-f", "f32le", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // Read stdout in a thread; time limit for broken files.
    let mut out = child
        .stdout
        .take()
        .ok_or_else(|| AiError::Audio("no output".into()))?;
    let mut err = child
        .stderr
        .take()
        .ok_or_else(|| AiError::Audio("no output".into()))?;
    let reader = std::thread::spawn(move || {
        let mut v = vec![];
        let _ = std::io::Read::read_to_end(&mut out, &mut v);
        v
    });
    let err_reader = std::thread::spawn(move || {
        let mut v = String::new();
        let _ = std::io::Read::read_to_string(&mut err, &mut v);
        v
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(300);
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(AiError::Audio("ffmpeg time limit exceeded".into()));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let raw = reader.join().unwrap_or_default();
    let msg = err_reader.join().unwrap_or_default();
    if !status.success() || raw.is_empty() {
        let m: String = msg.trim().chars().take(300).collect();
        return Err(AiError::Audio(if m.is_empty() {
            "ffmpeg could not decode the file".into()
        } else {
            m
        }));
    }
    Ok(raw
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect())
}

/// RIFF/WAVE with PCM or float samples; resampled linearly to 16 kHz mono.
fn wav(b: &[u8]) -> Option<Vec<f32>> {
    if b.len() < 44 || &b[..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return None;
    }
    let le16 = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
    let le32 = |o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
    let mut pos = 12;
    let mut fmt: Option<(u16, u16, u32, u16)> = None;
    while pos + 8 <= b.len() {
        let id = &b[pos..pos + 4];
        let len = le32(pos + 4) as usize;
        let body = pos + 8;
        if id == b"fmt " && body + 16 <= b.len() {
            let mut tag = le16(body);
            if tag == 0xFFFE && body + 26 <= b.len() {
                tag = le16(body + 24);
            }
            fmt = Some((tag, le16(body + 2), le32(body + 4), le16(body + 14)));
        } else if id == b"data" {
            let (tag, ch, rate, bits) = fmt?;
            if ch == 0 || rate == 0 {
                return None;
            }
            let data = &b[body..(body + len).min(b.len())];
            let ch = ch as usize;
            let frames: Vec<f32> = match (tag, bits) {
                (1, 8) => mix(data.iter().map(|&x| (x as f32 - 128.0) / 128.0), ch),
                (1, 16) => mix(
                    data.as_chunks::<2>()
                        .0
                        .iter()
                        .map(|c| i16::from_le_bytes(*c) as f32 / 32768.0),
                    ch,
                ),
                (1, 24) => mix(
                    data.as_chunks::<3>().0.iter().map(|c| {
                        (i32::from_le_bytes([0, c[0], c[1], c[2]]) >> 8) as f32 / 8_388_608.0
                    }),
                    ch,
                ),
                (1, 32) => mix(
                    data.as_chunks::<4>()
                        .0
                        .iter()
                        .map(|c| i32::from_le_bytes(*c) as f32 / 2_147_483_648.0),
                    ch,
                ),
                (3, 32) => mix(
                    data.as_chunks::<4>()
                        .0
                        .iter()
                        .map(|c| f32::from_le_bytes(*c)),
                    ch,
                ),
                _ => return None,
            };
            return Some(resample(&frames, rate as usize));
        }
        pos = body + len + (len & 1);
    }
    None
}

fn mix(samples: impl Iterator<Item = f32>, ch: usize) -> Vec<f32> {
    let v: Vec<f32> = samples.collect();
    if ch == 1 {
        return v;
    }
    v.chunks_exact(ch)
        .map(|c| c.iter().sum::<f32>() / ch as f32)
        .collect()
}

/// Linear resampling to 16 kHz (enough for speech; ffmpeg does it properly for other formats).
pub fn resample(x: &[f32], rate: usize) -> Vec<f32> {
    if rate == RATE || x.is_empty() {
        return x.to_vec();
    }
    let n = (x.len() as f64 * RATE as f64 / rate as f64) as usize;
    let step = rate as f64 / RATE as f64;
    (0..n)
        .map(|i| {
            let p = i as f64 * step;
            let j = p as usize;
            let f = (p - j as f64) as f32;
            let a = x[j.min(x.len() - 1)];
            let b = x[(j + 1).min(x.len() - 1)];
            a + (b - a) * f
        })
        .collect()
}

fn db(rms: f32) -> f32 {
    20.0 * rms.max(1e-9).log10()
}

/// Speech ranges in seconds.
pub fn speech_ranges(x: &[f32]) -> Vec<(f64, f64)> {
    if x.len() < FRAME {
        return vec![];
    }
    let energies: Vec<f32> = x
        .chunks(FRAME)
        .map(|c| db((c.iter().map(|s| s * s).sum::<f32>() / c.len() as f32).sqrt()))
        .collect();
    let mut sorted = energies.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let floor = sorted[sorted.len() / 10];
    let peak = sorted[sorted.len() * 98 / 100];
    // Digital silence or a constant level: nothing to hear.
    if peak < -60.0 || peak - floor < 6.0 && peak < -35.0 {
        return vec![];
    }
    let thr = (floor + 12.0).max(-55.0).min(peak - 6.0);
    let frame_s = FRAME as f64 / RATE as f64;
    let mut ranges: Vec<(f64, f64)> = vec![];
    let mut start: Option<usize> = None;
    let mut quiet = 0usize;
    // 300 ms hangover.
    let hang = 10;
    for (i, &e) in energies.iter().enumerate() {
        if e >= thr {
            if start.is_none() {
                start = Some(i);
            }
            quiet = 0;
        } else if let Some(s) = start {
            quiet += 1;
            if quiet > hang {
                ranges.push((s as f64 * frame_s, (i - quiet + 1) as f64 * frame_s));
                start = None;
                quiet = 0;
            }
        }
    }
    if let Some(s) = start {
        ranges.push((s as f64 * frame_s, energies.len() as f64 * frame_s));
    }
    // Pauses under 0.5 s join, pieces under 0.25 s are clicks.
    let mut merged: Vec<(f64, f64)> = vec![];
    for r in ranges {
        match merged.last_mut() {
            Some(l) if r.0 - l.1 < 0.5 => l.1 = r.1,
            _ => merged.push(r),
        }
    }
    let total = x.len() as f64 / RATE as f64;
    merged
        .into_iter()
        .filter(|r| r.1 - r.0 >= 0.25)
        .map(|(a, b)| ((a - 0.2).max(0.0), (b + 0.2).min(total)))
        .collect()
}

/// A piece for the model: time span in the original and its samples (level adjusted). Silence
/// before the first and after the last speech range is not part of any piece.
pub struct Piece {
    pub start: f64,
    pub end: f64,
    pub samples: Vec<f32>,
}

/// Pieces of at most [`MAX_PIECE_S`], cut between speech ranges (an overlong range hard).
pub fn pieces(x: &[f32]) -> Vec<Piece> {
    let mut spans: Vec<(f64, f64)> = vec![];
    for (a, b) in speech_ranges(x) {
        let mut s = a;
        while b - s > MAX_PIECE_S {
            spans.push((s, s + MAX_PIECE_S));
            s += MAX_PIECE_S;
        }
        spans.push((s, b));
    }
    let mut groups: Vec<(f64, f64)> = vec![];
    for (a, b) in spans {
        match groups.last_mut() {
            Some(g) if b - g.0 <= MAX_PIECE_S => g.1 = b,
            _ => groups.push((a, b)),
        }
    }
    groups
        .into_iter()
        .map(|(a, b)| {
            let i = ((a * RATE as f64) as usize).min(x.len());
            let j = ((b * RATE as f64) as usize).min(x.len());
            Piece {
                start: a,
                end: b,
                samples: normalize(&x[i..j]),
            }
        })
        .collect()
}

/// Brings quiet speech to about −24 dBFS (at most +30 dB, never above the peak); loud recordings
/// stay as they are.
pub fn normalize(x: &[f32]) -> Vec<f32> {
    if x.is_empty() {
        return vec![];
    }
    let rms = (x.iter().map(|s| s * s).sum::<f32>() / x.len() as f32).sqrt();
    let peak = x.iter().fold(0f32, |m, s| m.max(s.abs())).max(1e-9);
    let level = db(rms);
    if level >= -24.0 {
        return x.to_vec();
    }
    let gain_db = (-24.0 - level).min(30.0);
    let gain = 10f32.powf(gain_db / 20.0).min(0.99 / peak);
    x.iter().map(|s| s * gain).collect()
}

pub fn duration_s(x: &[f32]) -> f64 {
    x.len() as f64 / RATE as f64
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn tone(sec: f64, amp: f32) -> Vec<f32> {
        (0..(sec * RATE as f64) as usize)
            .map(|i| amp * (i as f32 * 2.0 * std::f32::consts::PI * 220.0 / RATE as f32).sin())
            .collect()
    }

    fn wav_bytes(samples: &[i16], rate: u32, ch: u16) -> Vec<u8> {
        let mut b = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
        b.extend(16u32.to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend(ch.to_le_bytes());
        b.extend(rate.to_le_bytes());
        b.extend((rate * 2 * ch as u32).to_le_bytes());
        b.extend((2 * ch).to_le_bytes());
        b.extend(16u16.to_le_bytes());
        b.extend(b"data");
        b.extend(((samples.len() * 2) as u32).to_le_bytes());
        for s in samples {
            b.extend(s.to_le_bytes());
        }
        b
    }

    #[test]
    fn reads_wav_and_resamples() {
        let s: Vec<i16> = (0..8000).map(|i| ((i % 100) * 100) as i16).collect();
        let x = decode(&wav_bytes(&s, 8000, 1), "wav").unwrap();
        assert_eq!(x.len(), 16000);
        let st: Vec<i16> = (0..32000).map(|i| (i % 7) as i16).collect();
        let x = decode(&wav_bytes(&st, 16000, 2), "wav").unwrap();
        assert_eq!(x.len(), 16000);
    }

    #[test]
    fn silence_has_no_speech_and_tone_is_cut_in_pauses() {
        assert!(speech_ranges(&vec![0.0; RATE * 5]).is_empty());
        let mut x = vec![0.0f32; RATE];
        x.extend(tone(2.0, 0.3));
        x.extend(vec![0.0; RATE * 2]);
        x.extend(tone(1.0, 0.3));
        let r = speech_ranges(&x);
        assert_eq!(r.len(), 2, "{r:?}");
        assert!(
            (r[0].0 - 0.8).abs() < 0.1 && (r[0].1 - 3.2).abs() < 0.15,
            "{r:?}"
        );
        // Long speech is cut into pieces of at most 28 s.
        let long = tone(70.0, 0.2);
        let p = pieces(&long);
        assert!(p.len() >= 3);
        assert!(p.iter().all(|p| p.end - p.start <= MAX_PIECE_S + 0.01));
        // Quiet speech is raised.
        let n = normalize(&tone(1.0, 0.001));
        assert!(n.iter().fold(0f32, |m, s| m.max(s.abs())) > 0.01);
    }
}
