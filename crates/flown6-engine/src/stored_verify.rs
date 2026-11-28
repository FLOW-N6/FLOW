//! Optional check of the hashes an E01/Ex01 or AFF4 container stores about its media data
//! (`flowN6 run --verify-stored-hashes`, option "Verify the hashes stored in the image" in FLOW
//! Process; ADR 0065 addendum 2026-11-27). Off by default: it reads the whole image once more,
//! which takes about as long as `flowN6 image verify`.
//!
//! The run reads the image file by file; whether those bytes are the bytes the acquisition
//! recorded is only shown by hashing the whole media data and comparing it with the hashes the
//! acquiring tool stored in the container. The result goes into the run report
//! (`image.stored_hashes_check`) and the run summary; a mismatch or damage also becomes a notice of
//! the image access (`image.warnings`, `errors.jsonl`, `--strict`).

use crate::EngineError;
use flown6_image::{BlockDevice, HashAlgos};
use serde::Serialize;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};

/// Read block of the check.
const BLOCK: usize = 4 << 20;

/// Result of the check (`image.stored_hashes_check` in the run report).
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct StoredHashCheck {
    /// `verified` (every stored hash matches), `mismatch`, `damaged` (the hashes match or not,
    /// but parts of the container could not be read and were read as zeros, or its own chunk
    /// checksums failed) or `not_applicable` (no E01/AFF4 container, or it stores no hash).
    pub result: String,
    /// Algorithms compared (`md5`, `sha1`, `sha256`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub compared: Vec<String>,
    /// Algorithms whose computed hash differs from the stored one.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mismatches: Vec<String>,
    /// Hashes computed over the media data.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub computed: BTreeMap<String, String>,
    /// Bytes of media data read.
    pub bytes: u64,
    /// Bytes read as zeros because the container is damaged there.
    #[serde(skip_serializing_if = "is_zero")]
    pub bad_bytes: u64,
    /// Notes of the container while reading (damage).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    pub seconds: f64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

impl StoredHashCheck {
    fn not_applicable() -> StoredHashCheck {
        StoredHashCheck {
            result: "not_applicable".into(),
            ..Default::default()
        }
    }

    /// One line for logs and summaries.
    pub fn summary(&self) -> String {
        let list = |v: &[String]| {
            v.iter()
                .map(|a| a.to_uppercase().replace("SHA", "SHA-"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        match self.result.as_str() {
            "verified" => format!(
                "Hashes stored in the image verified: {} match",
                list(&self.compared)
            ),
            "mismatch" => format!(
                "Hashes stored in the image do NOT match: {} differ",
                list(&self.mismatches)
            ),
            "damaged" => format!(
                "Hashes stored in the image: image damaged ({} bytes unreadable, {} note(s)); {}",
                self.bad_bytes,
                self.warnings.len(),
                if self.mismatches.is_empty() {
                    format!("{} match", list(&self.compared))
                } else {
                    format!("{} differ", list(&self.mismatches))
                }
            ),
            _ => "Hashes stored in the image: not applicable (no E01/AFF4 container with stored hashes)".into(),
        }
    }
}

/// Hashes the media data of the container at `path` and compares them with `stored` (the object
/// the run records as `image.stored_hashes`: `md5`, `sha1`, `sha256`, only those present).
/// `progress` receives `Verifying the hashes stored in the image … n %` lines; `cancel` stops
/// between blocks with [`EngineError::Cancelled`].
pub fn verify(
    path: &Path,
    stored: Option<&serde_json::Value>,
    cancel: Option<&AtomicBool>,
    progress: &mut dyn FnMut(&str),
) -> Result<StoredHashCheck, EngineError> {
    let started = std::time::Instant::now();
    let want = |k: &str| {
        stored
            .and_then(|s| s[k].as_str())
            .map(|v| v.trim().to_ascii_lowercase())
    };
    let (md5, sha1, sha256) = (want("md5"), want("sha1"), want("sha256"));
    if md5.is_none() && sha1.is_none() && sha256.is_none() {
        return Ok(StoredHashCheck::not_applicable());
    }
    let device = match flown6_image::open_container(path)? {
        flown6_image::Container::Block { device, .. } => device,
        flown6_image::Container::Files(_) => return Ok(StoredHashCheck::not_applicable()),
    };
    let size = device.size();
    let readers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 8);
    progress("Verifying the hashes stored in the image …");
    let stopped = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));
    let mut last = std::time::Instant::now();
    let mut on_read = |done: u64| {
        if last.elapsed() >= std::time::Duration::from_secs(1) {
            last = std::time::Instant::now();
            progress(&format!(
                "Verifying the hashes stored in the image … {} %",
                (done * 100).checked_div(size).unwrap_or(100)
            ));
        }
    };
    let algos = HashAlgos {
        md5: md5.is_some(),
        sha1: sha1.is_some(),
    };
    let hashes = hash_device(
        device.as_ref(),
        size,
        algos,
        readers,
        &stopped,
        &mut on_read,
    )
    .map_err(|e| {
        if stopped() {
            EngineError::Cancelled
        } else {
            EngineError::Other(format!("Verifying the hashes stored in the image: {e}"))
        }
    })?;
    let mut check = StoredHashCheck {
        bytes: size,
        bad_bytes: device
            .damaged_ranges()
            .iter()
            .map(|r| r.1)
            .fold(0u64, u64::saturating_add),
        warnings: device.warnings(),
        ..Default::default()
    };
    for (name, want, have) in [
        ("md5", md5, hashes.md5.clone()),
        ("sha1", sha1, hashes.sha1.clone()),
        ("sha256", sha256, Some(hashes.sha256.clone())),
    ] {
        let (Some(want), Some(have)) = (want, have) else {
            continue;
        };
        check.compared.push(name.into());
        if !want.eq_ignore_ascii_case(&have) {
            check.mismatches.push(name.into());
        }
        check.computed.insert(name.into(), have);
    }
    check.result = if check.bad_bytes > 0 || !check.warnings.is_empty() {
        "damaged"
    } else if !check.mismatches.is_empty() {
        "mismatch"
    } else {
        "verified"
    }
    .into();
    check.seconds = started.elapsed().as_secs_f64();
    progress(&check.summary());
    Ok(check)
}

/// Hashes `dev` from 0 to `size`. `readers` threads read (and decompress) blocks ahead, at most two
/// per reader; the hashes see the bytes strictly in order.
fn hash_device(
    dev: &dyn BlockDevice,
    size: u64,
    algos: HashAlgos,
    readers: usize,
    stopped: &(dyn Fn() -> bool + Sync),
    on_read: &mut dyn FnMut(u64),
) -> std::io::Result<flown6_image::Hashes> {
    struct State {
        ready: BTreeMap<u64, std::io::Result<Vec<u8>>>,
        consumed: u64,
        next: u64,
        stop: bool,
    }
    let blocks = size.div_ceil(BLOCK as u64);
    let window = 2 * readers.max(1) as u64;
    let st = Mutex::new(State {
        ready: BTreeMap::new(),
        consumed: 0,
        next: 0,
        stop: false,
    });
    let cv = Condvar::new();
    let lock = || st.lock().unwrap_or_else(|p| p.into_inner());
    let halt = AtomicBool::new(false);
    std::thread::scope(|s| {
        for _ in 0..readers.max(1) {
            s.spawn(|| {
                loop {
                    let i = {
                        let mut g = lock();
                        while !g.stop && g.next < blocks && g.next >= g.consumed + window {
                            g = cv.wait(g).unwrap_or_else(|p| p.into_inner());
                        }
                        if g.stop || g.next >= blocks {
                            return;
                        }
                        g.next += 1;
                        g.next - 1
                    };
                    let pos = i * BLOCK as u64;
                    let n = (size - pos).min(BLOCK as u64) as usize;
                    let mut buf = vec![0u8; n];
                    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        dev.read_exact_at(pos, &mut buf)
                    }))
                    .unwrap_or_else(|_| {
                        Err(std::io::Error::other(format!(
                            "image reader crashed at byte {pos}"
                        )))
                    });
                    lock().ready.insert(i, r.map(|()| buf));
                    cv.notify_all();
                }
            });
        }
        struct Ordered<'s> {
            next_block: u64,
            blocks: u64,
            buf: Vec<u8>,
            at: usize,
            done: u64,
            take: &'s mut dyn FnMut(u64) -> std::io::Result<Vec<u8>>,
            on_read: &'s mut dyn FnMut(u64),
        }
        impl Read for Ordered<'_> {
            fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
                if self.at == self.buf.len() {
                    if self.next_block >= self.blocks {
                        return Ok(0);
                    }
                    self.buf = (self.take)(self.next_block)?;
                    self.next_block += 1;
                    self.at = 0;
                    self.done += self.buf.len() as u64;
                    (self.on_read)(self.done);
                }
                let n = out.len().min(self.buf.len() - self.at);
                out[..n].copy_from_slice(&self.buf[self.at..self.at + n]);
                self.at += n;
                Ok(n)
            }
        }
        let mut take = |i: u64| -> std::io::Result<Vec<u8>> {
            if stopped() || halt.load(Ordering::Relaxed) {
                return Err(std::io::Error::other("cancelled"));
            }
            let r = {
                let mut g = lock();
                loop {
                    if let Some(r) = g.ready.remove(&i) {
                        g.consumed = i + 1;
                        break r;
                    }
                    g = cv.wait(g).unwrap_or_else(|p| p.into_inner());
                }
            };
            cv.notify_all();
            r
        };
        let mut reader = Ordered {
            next_block: 0,
            blocks,
            buf: Vec::new(),
            at: 0,
            done: 0,
            take: &mut take,
            on_read,
        };
        let r = flown6_image::hash_reader_with(&mut reader, algos, Some(size));
        // Stop the readers (also after an error or a cancellation).
        halt.store(true, Ordering::Relaxed);
        lock().stop = true;
        cv.notify_all();
        r
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The ordered parallel read gives the same hashes as a plain sequential read, also with a
    /// last block shorter than the others.
    #[test]
    fn parallel_hash_matches_sequential() {
        let data: Vec<u8> = (0..(BLOCK * 3 + 12345))
            .map(|i| (i * 31 % 251) as u8)
            .collect();
        let dev = flown6_image::MemDevice(data.clone());
        let algos = HashAlgos {
            md5: true,
            sha1: true,
        };
        let mut seen = 0;
        let got = hash_device(&dev, data.len() as u64, algos, 4, &|| false, &mut |d| {
            seen = d
        })
        .expect("test");
        let want =
            flown6_image::hash_reader_with(&mut data.as_slice(), algos, Some(data.len() as u64))
                .expect("test");
        assert_eq!(got, want);
        assert_eq!(seen, data.len() as u64);
        // Cancelled: an error, no hang.
        assert!(hash_device(&dev, data.len() as u64, algos, 4, &|| true, &mut |_| {}).is_err());
    }

    /// Without stored hashes there is nothing to compare.
    #[test]
    fn nothing_stored_is_not_applicable() {
        let r = verify(Path::new("/nonexistent"), None, None, &mut |_| {}).expect("test");
        assert_eq!(r.result, "not_applicable");
    }
}
