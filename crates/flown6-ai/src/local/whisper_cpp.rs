//! Whisper with whisper.cpp in the helper process `flown6-whisper` (ADR 0084): graphics card via
//! Vulkan (AMD, Intel, NVIDIA on Windows/Linux) or Metal (macOS), otherwise the CPU – chosen by the
//! helper at start, nothing to set up. The helper lives in the folder `whisper/` next to the
//! program (`FLOWN6_WHISPER` = path of the helper for tests and own builds); its source is
//! `packaging/whisper/`.
//!
//! One helper per loaded model keeps the model in memory (as candle does in this process); the
//! decisions stay in [`super::pipeline`]. A crash of the helper (graphics driver) costs that one
//! recording an error, the next one starts a new helper. Protocol: see `flown6-whisper.cpp`.

use super::pipeline::{self, Decoded};
use crate::catalog::WHISPER_LANGUAGES;
use crate::{AiError, Result};
use serde_json::{Value as J, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::OnceLock;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

#[cfg(windows)]
const PROGRAM: &str = "flown6-whisper.exe";
#[cfg(not(windows))]
const PROGRAM: &str = "flown6-whisper";
/// Folder of the helper next to the programs.
pub const FOLDER: &str = "whisper";
/// Loading a model (1.6 GB from a slow disk, upload to the graphics card).
const START_TIMEOUT: Duration = Duration::from_secs(300);
/// One request: a piece of at most 28 s; on a slow CPU with large-v3 a few minutes.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(900);
const PROBE_TIMEOUT: Duration = Duration::from_secs(60);

/// `FLOWN6_WHISPER`, otherwise `whisper/flown6-whisper(.exe)` next to the running program (test
/// programs in `deps/`: one level above), otherwise the `PATH`.
pub fn program() -> PathBuf {
    if let Some(p) = std::env::var_os("FLOWN6_WHISPER") {
        return PathBuf::from(p);
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| {
            let dir = exe.parent()?;
            let dir = if dir.ends_with("deps") || dir.ends_with("examples") {
                dir.parent()?
            } else {
                dir
            };
            Some(dir.join(FOLDER).join(PROGRAM))
        })
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from(PROGRAM))
}

fn command(program: &Path) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: no console window under the desktop programs.
        cmd.creation_flags(0x0800_0000);
    }
    cmd
}

/// A device the helper can compute on.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct HelperDevice {
    pub name: String,
    pub description: String,
    /// `gpu`, `igpu`, `cpu`.
    #[serde(rename = "type")]
    pub kind: String,
}

/// The helper of this installation, if present.
#[derive(Debug, Clone, serde::Serialize)]
pub struct HelperInfo {
    pub program: String,
    pub version: String,
    pub devices: Vec<HelperDevice>,
}

impl HelperInfo {
    /// First graphics device, as the helper takes it ("Vulkan0: AMD Radeon …").
    pub fn gpu(&self) -> Option<String> {
        self.devices
            .iter()
            .find(|d| d.kind == "gpu" || d.kind == "igpu")
            .map(|d| format!("{}: {}", d.name, d.description.trim()))
    }
}

/// Runs `--devices` once per process; `None` if the helper is missing or does not answer.
pub fn helper() -> Option<&'static HelperInfo> {
    static H: OnceLock<Option<HelperInfo>> = OnceLock::new();
    H.get_or_init(|| probe(&program())).as_ref()
}

fn probe(program: &Path) -> Option<HelperInfo> {
    let mut child = command(program)
        .arg("--devices")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let out = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // At most 1 MiB: the answer is a short JSON line.
        let mut line = String::new();
        let _ = BufReader::new(out.take(1 << 20)).read_line(&mut line);
        let _ = tx.send(line);
    });
    let line = rx.recv_timeout(PROBE_TIMEOUT).ok();
    let _ = child.kill();
    let _ = child.wait();
    parse_devices(&line?, program)
}

fn parse_devices(line: &str, program: &Path) -> Option<HelperInfo> {
    let v: J = serde_json::from_str(line.trim()).ok()?;
    let devices = v["devices"]
        .as_array()?
        .iter()
        .map(|d| HelperDevice {
            name: d["name"].as_str().unwrap_or_default().to_string(),
            description: d["description"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_string(),
            kind: d["type"].as_str().unwrap_or_default().to_string(),
        })
        .collect();
    Some(HelperInfo {
        program: program.display().to_string(),
        version: format!("whisper.cpp {}", v["version"].as_str()?),
        devices,
    })
}

/// A running helper with a loaded model.
pub struct WhisperCpp {
    model: PathBuf,
    cpu: bool,
    proc: Option<Proc>,
    /// Device of the last start: "Vulkan0: AMD Radeon …" or "cpu".
    device: String,
    version: String,
}

struct Proc {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
}

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn he(e: impl std::fmt::Display) -> AiError {
    AiError::Model(format!("whisper.cpp: {e}"))
}

impl WhisperCpp {
    /// Starts the helper with the model file; `cpu`: never the graphics card.
    pub fn start(model: &Path, cpu: bool) -> Result<WhisperCpp> {
        let mut w = WhisperCpp {
            model: model.to_path_buf(),
            cpu,
            proc: None,
            device: String::new(),
            version: String::new(),
        };
        w.spawn()?;
        Ok(w)
    }

    /// "Vulkan0: AMD Radeon …" or "cpu".
    pub fn device(&self) -> &str {
        &self.device
    }

    /// "whisper.cpp 1.8.3".
    pub fn version(&self) -> &str {
        &self.version
    }

    fn spawn(&mut self) -> Result<()> {
        self.proc = None;
        let program = program();
        let mut cmd = command(&program);
        cmd.arg("--model").arg(&self.model);
        if self.cpu {
            cmd.arg("--cpu");
        }
        let debug = std::env::var_os("FLOWN6_AI_DEBUG").is_some();
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(if debug { Stdio::inherit() } else { Stdio::null() })
            .spawn()
            .map_err(|e| {
                AiError::Model(format!(
                    "{} could not be started ({e}); the folder “{FOLDER}” next to the program is missing",
                    program.display()
                ))
            })?;
        let stdin = child.stdin.take().ok_or_else(|| he("no input"))?;
        let stdout = child.stdout.take().ok_or_else(|| he("no output"))?;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut r = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                match (&mut r).take(64 << 20).read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if tx.send(line).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        let mut p = Proc {
            child,
            stdin,
            lines: rx,
        };
        let ready = next_json(&mut p, START_TIMEOUT)?;
        if ready["ready"] != J::Bool(true) {
            return Err(he(ready["error"].as_str().unwrap_or("no ready line")));
        }
        self.device = ready["gpu"].as_str().unwrap_or("cpu").to_string();
        self.version = format!("whisper.cpp {}", ready["version"].as_str().unwrap_or("?"));
        self.proc = Some(p);
        Ok(())
    }

    /// One request; a helper that died is started again first, one that hangs is ended.
    fn request(&mut self, header: J, samples: &[f32]) -> Result<J> {
        if self.proc.is_none() {
            self.spawn()?;
        }
        let Some(p) = self.proc.as_mut() else {
            return Err(he("not running"));
        };
        let mut buf = Vec::with_capacity(samples.len() * 4 + 128);
        buf.extend_from_slice(header.to_string().as_bytes());
        buf.push(b'\n');
        for s in samples {
            buf.extend_from_slice(&s.to_le_bytes());
        }
        let sent = p.stdin.write_all(&buf).and_then(|_| p.stdin.flush());
        let answer = match sent {
            Ok(()) => next_json(p, REQUEST_TIMEOUT),
            Err(e) => Err(he(format!("helper ended ({e})"))),
        };
        match answer {
            Ok(v) if v.get("error").is_some() => Err(he(v["error"].as_str().unwrap_or("error"))),
            Ok(v) => Ok(v),
            Err(e) => {
                // Ended, hung or garbled: a new helper for the next request.
                self.proc = None;
                Err(e)
            }
        }
    }
}

fn next_json(p: &mut Proc, timeout: Duration) -> Result<J> {
    match p.lines.recv_timeout(timeout) {
        Ok(line) => serde_json::from_str(line.trim()).map_err(|e| he(format!("answer: {e}"))),
        Err(RecvTimeoutError::Timeout) => {
            Err(he(format!("no answer within {} s", timeout.as_secs())))
        }
        Err(RecvTimeoutError::Disconnected) => {
            let status = p.child.wait().map(|s| s.to_string()).unwrap_or_default();
            Err(he(format!("helper ended ({status})")))
        }
    }
}

impl pipeline::Recognizer for WhisperCpp {
    type Piece = Vec<f32>;

    fn prepare(&mut self, samples: &[f32]) -> Result<Vec<f32>> {
        Ok(samples.to_vec())
    }

    fn detect(&mut self, piece: &Vec<f32>) -> Result<(&'static str, f64)> {
        let v = self.request(json!({"op": "detect", "samples": piece.len()}), piece)?;
        let code = v["language"].as_str().unwrap_or_default();
        let lang = WHISPER_LANGUAGES
            .iter()
            .find(|l| **l == code)
            .copied()
            .ok_or_else(|| he(format!("unknown language “{code}”")))?;
        Ok((lang, v["prob"].as_f64().unwrap_or(0.0)))
    }

    fn decode(
        &mut self,
        piece: &Vec<f32>,
        lang: &'static str,
        temperature: f64,
    ) -> Result<Decoded> {
        let v = self.request(
            json!({"op": "decode", "samples": piece.len(), "language": lang, "temperature": temperature}),
            piece,
        )?;
        let text = v["text"].as_str().unwrap_or_default().trim().to_string();
        Ok(Decoded {
            compression_ratio: pipeline::compression_ratio(&text),
            avg_logprob: v["avg_logprob"].as_f64().unwrap_or(0.0),
            no_speech_prob: v["no_speech_prob"].as_f64().unwrap_or(f64::NAN),
            text,
        })
    }
}

impl WhisperCpp {
    /// Transcribes 16 kHz mono samples.
    pub fn transcribe(
        &mut self,
        pcm: &[f32],
        language: Option<&str>,
    ) -> Result<crate::RawTranscript> {
        pipeline::transcribe(self, pcm, language)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn devices_answer() {
        let line = r#"{"version":"1.8.3","devices":[{"name":"Vulkan0","description":"AMD Radeon(TM) 8060S Graphics","type":"igpu"},{"name":"CPU","description":"AMD RYZEN AI MAX+ PRO 395      ","type":"cpu"}]}"#;
        let h = parse_devices(line, Path::new("w")).unwrap();
        assert_eq!(h.version, "whisper.cpp 1.8.3");
        assert_eq!(
            h.gpu().as_deref(),
            Some("Vulkan0: AMD Radeon(TM) 8060S Graphics")
        );
        assert_eq!(h.devices[1].description, "AMD RYZEN AI MAX+ PRO 395");
        let cpu_only =
            r#"{"version":"1.8.3","devices":[{"name":"CPU","description":"x","type":"cpu"}]}"#;
        assert_eq!(parse_devices(cpu_only, Path::new("w")).unwrap().gpu(), None);
        assert!(parse_devices("garbage", Path::new("w")).is_none());
    }

    /// A helper that answers with a script (Unix): protocol, error answers, restart after a
    /// crash.
    #[cfg(unix)]
    #[test]
    fn protocol_with_a_stand_in_helper() {
        use pipeline::Recognizer;
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("fake-whisper");
        // Reads the header line and the samples (4 bytes each), answers; "crash" in the model
        // name: ends after the first request.
        std::fs::write(
            &bin,
            r#"#!/usr/bin/env python3
import sys, json
model = sys.argv[sys.argv.index("--model") + 1]
cpu = "--cpu" in sys.argv
print(json.dumps({"ready": True, "version": "9.9.9", "gpu": None if cpu else "Vulkan0: Fake"}), flush=True)
while True:
    line = sys.stdin.buffer.readline()
    if not line:
        break
    req = json.loads(line)
    sys.stdin.buffer.read(4 * req["samples"])
    if req["op"] == "detect":
        print(json.dumps({"language": "de", "prob": 0.97}), flush=True)
    elif req["op"] == "decode":
        print(json.dumps({"text": " Hallo %s %.1f" % (req["language"], req["temperature"]), "avg_logprob": -0.1, "tokens": 3}), flush=True)
    else:
        print(json.dumps({"error": "unknown op"}), flush=True)
    if "crash" in model:
        sys.exit(3)
"#,
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        // The environment variable is read by program(); only this test sets it.
        unsafe { std::env::set_var("FLOWN6_WHISPER", &bin) };
        let mut w = WhisperCpp::start(Path::new("model.bin"), false).unwrap();
        assert_eq!(w.device(), "Vulkan0: Fake");
        assert_eq!(w.version(), "whisper.cpp 9.9.9");
        let piece = vec![0.1f32; 1600];
        assert_eq!(w.detect(&piece).unwrap(), ("de", 0.97));
        let d = w.decode(&piece, "de", 0.4).unwrap();
        assert_eq!(d.text, "Hallo de 0.4");
        assert!(d.no_speech_prob.is_nan());
        assert!(w.request(json!({"op": "x", "samples": 0}), &[]).is_err());
        assert!(w.proc.is_some(), "an error answer keeps the helper");

        let cpu = WhisperCpp::start(Path::new("model.bin"), true).unwrap();
        assert_eq!(cpu.device(), "cpu");

        let mut c = WhisperCpp::start(Path::new("crash.bin"), false).unwrap();
        assert!(c.detect(&piece).is_ok());
        assert!(c.detect(&piece).is_err(), "helper ended");
        assert!(c.proc.is_none());
        assert!(c.detect(&piece).is_ok(), "started again");
        unsafe { std::env::remove_var("FLOWN6_WHISPER") };
    }
}
