//! Crash during imaging (periodic checkpoints, ADR 0021 addendum): the acquisition runs in a
//! child process that is killed hard (SIGKILL) after a periodic checkpoint was written, as if
//! the process had been killed or the power had failed. Torn data is appended after the
//! checkpoint. Resuming must truncate it, continue and yield an image whose hashes equal those
//! of the source and that verifies (E01: also with `ewfverify` if installed).
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

use flown6_acquire::source::{Source, SourceInfo};
use flown6_acquire::{Format, Options, Repair, acquire_from};
use sha2::{Digest, Sha256};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

const CHILD: &str = "FLOWN6_TEST_CRASH_CHILD";
/// Source size: more than two E01 groups / AFF4 bevies (64 MiB each).
const SIZE: u64 = 160 << 20;
/// From here on the child reads slowly, so that it is killed mid-run.
const SLOW_FROM: u64 = 72 << 20;

/// Deterministic source data, generated per 4 KiB block: every third block compressible,
/// the others pseudo-random (so chunks are stored compressed and raw).
fn block(k: u64, out: &mut [u8; 4096]) {
    if k.is_multiple_of(3) {
        out.fill((k % 251) as u8);
        return;
    }
    let mut x = k.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    for w in out.as_chunks_mut::<8>().0 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        w.copy_from_slice(&x.to_le_bytes());
    }
}

fn fill(offset: u64, buf: &mut [u8]) {
    let mut b = [0u8; 4096];
    let mut done = 0usize;
    while done < buf.len() {
        let pos = offset + done as u64;
        block(pos / 4096, &mut b);
        let at = (pos % 4096) as usize;
        let n = (4096 - at).min(buf.len() - done);
        buf[done..done + n].copy_from_slice(&b[at..at + n]);
        done += n;
    }
}

fn source_sha256() -> String {
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 4 << 20];
    let mut pos = 0;
    while pos < SIZE {
        let n = (SIZE - pos).min(buf.len() as u64) as usize;
        fill(pos, &mut buf[..n]);
        h.update(&buf[..n]);
        pos += n as u64;
    }
    hex(&h.finalize())
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

struct Generated {
    info: SourceInfo,
    /// Delay per MiB read from `SLOW_FROM` on.
    slow: Option<Duration>,
}

impl Generated {
    fn new(slow: Option<Duration>) -> Generated {
        Generated {
            info: SourceInfo {
                path: "/dev/sim".into(),
                kind: "disk".into(),
                size: SIZE,
                sector_size: 512,
                read_only: Some(true),
                ..SourceInfo::default()
            },
            slow,
        }
    }
}

impl Source for Generated {
    fn info(&self) -> &SourceInfo {
        &self.info
    }
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        if let Some(d) = self.slow.filter(|_| offset >= SLOW_FROM) {
            std::thread::sleep(d.mul_f64(buf.len() as f64 / f64::from(1u32 << 20)));
        }
        fill(offset, buf);
        Ok(())
    }
}

fn opts(target: PathBuf, f: Format) -> Options {
    let mut o = Options::new(PathBuf::from("/dev/sim"), target, f);
    o.repair = Repair::Auto;
    o.device_wait_secs = Some(0);
    if f == Format::E01 {
        o.segment_size = Some(16 << 20);
    }
    o
}

fn format_of(s: &str) -> Format {
    match s {
        "e01" => Format::E01,
        "aff4" => Format::Aff4,
        _ => Format::Raw,
    }
}

/// The acquisition in the child process; killed by the parent.
#[test]
fn crash_child() {
    let Ok(spec) = std::env::var(CHILD) else {
        return;
    };
    let (f, target) = spec.split_once('|').unwrap();
    let mut o = opts(PathBuf::from(target), format_of(f));
    o.checkpoint_bytes = Some(8 << 20);
    let mut src = Generated::new(Some(Duration::from_millis(40)));
    let _ = acquire_from(&o, &mut src, &mut |_| {}, &AtomicBool::new(false));
}

/// Checkpoint position of the child: `kept` of the resume state, or the end of the finished
/// range of the raw map.
fn checkpoint_pos(dir: &Path, f: Format) -> Option<u64> {
    if f == Format::Raw {
        let text = std::fs::read_to_string(dir.join("img.map")).ok()?;
        let line = text
            .lines()
            .filter(|l| !l.starts_with('#'))
            .nth(1)
            .filter(|l| l.split_whitespace().nth(2) == Some("+"))?;
        let len = line.split_whitespace().nth(1)?;
        return u64::from_str_radix(len.trim_start_matches("0x"), 16).ok();
    }
    let b = std::fs::read(dir.join("img.resume.json")).ok()?;
    let v: serde_json::Value = serde_json::from_slice(&b).ok()?;
    v["kept"].as_u64()
}

/// Last file of the partial image (gets torn data appended).
fn last_file(dir: &Path, f: Format) -> PathBuf {
    match f {
        Format::Raw => dir.join("img.raw"),
        Format::Aff4 => dir.join("img.aff4"),
        Format::E01 => {
            let mut segs: Vec<PathBuf> = std::fs::read_dir(dir)
                .unwrap()
                .map(|e| e.unwrap().path())
                .filter(|p| {
                    p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.len() == 3 && e.starts_with('E'))
                })
                .collect();
            segs.sort();
            segs.pop().unwrap()
        }
    }
}

fn crash_and_resume(f: Format, name: &str) {
    let dir = tempfile::tempdir().unwrap();
    let target = match f {
        Format::Raw => dir.path().join("img.raw"),
        _ => dir.path().join("img"),
    };
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "crash_child", "--test-threads=1"])
        .env(CHILD, format!("{name}|{}", target.display()))
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    // Wait for a checkpoint beyond the start of the image, then kill hard.
    let t0 = Instant::now();
    let kept = loop {
        if let Some(k) = checkpoint_pos(dir.path(), f).filter(|k| *k >= 32 << 20) {
            break k;
        }
        if let Some(st) = child.try_wait().unwrap() {
            panic!("{name}: child ended before a checkpoint: {st}");
        }
        assert!(
            t0.elapsed() < Duration::from_secs(300),
            "{name}: no checkpoint"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    child.kill().unwrap();
    let st = child.wait().unwrap();
    assert!(!st.success(), "{name}: child finished before it was killed");
    assert!(kept < SIZE, "{name}: {kept}");
    // Torn writes after the checkpoint: must be cut off on resume.
    let mut torn = std::fs::OpenOptions::new()
        .append(true)
        .open(last_file(dir.path(), f))
        .unwrap();
    torn.write_all(&[0xA5; 100_000]).unwrap();
    drop(torn);

    let mut o = opts(target, f);
    o.resume = true;
    let r = acquire_from(
        &o,
        &mut Generated::new(None),
        &mut |_| {},
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(r.state, "done", "{name}: {:?}", r.error);
    assert_eq!(r.verification.ok, Some(true), "{name}");
    assert_eq!(r.hashes.as_ref().unwrap().sha256, source_sha256(), "{name}");
    assert!(!dir.path().join("img.resume.json").exists(), "{name}");
    assert!(r.repair.resume_file.is_none(), "{name}");
    // Read the image back independently.
    let first = PathBuf::from(&r.target.files[0]);
    let c = flown6_image::open_container(&first).unwrap();
    let flown6_image::Container::Block { device, .. } = c else {
        panic!("{name}: no block image");
    };
    assert_eq!(device.size(), SIZE, "{name}");
    let (mut got, mut want) = (vec![0u8; 4 << 20], vec![0u8; 4 << 20]);
    let mut pos = 0;
    while pos < SIZE {
        let n = (SIZE - pos).min(got.len() as u64) as usize;
        device.read_exact_at(pos, &mut got[..n]).unwrap();
        fill(pos, &mut want[..n]);
        assert!(got[..n] == want[..n], "{name}: differs in {pos}..");
        pos += n as u64;
    }
    if f == Format::E01 && which("ewfverify") {
        let out = std::process::Command::new("ewfverify")
            .arg("-q")
            .arg(&first)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{name}: ewfverify: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

fn which(cmd: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(cmd).is_file()))
}

#[test]
fn crash_resume_e01() {
    crash_and_resume(Format::E01, "e01");
}

#[test]
fn crash_resume_aff4() {
    crash_and_resume(Format::Aff4, "aff4");
}

#[test]
fn crash_resume_raw() {
    crash_and_resume(Format::Raw, "raw");
}
