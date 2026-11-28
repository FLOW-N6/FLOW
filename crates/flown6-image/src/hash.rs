//! File hashes in one read pass: SHA-256 always, MD5 and SHA-1 as selected.
//!
//! SHA-256 is the identity of a file in the case file (media, duplicates) and is therefore always
//! computed. For large files every further algorithm runs in its own thread on
//! the same read buffers, so that a single huge file does not process all algorithms one after
//! another on one core.

use md5::Md5;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::sync::{Arc, mpsc};

/// From this size on, the algorithms run in their own threads.
const PARALLEL_FROM: u64 = 64 << 20;
/// Read buffer: large enough that container chunks (E01: 32 KiB) at buffer boundaries are rarely
/// read and decompressed twice when many threads share the chunk cache.
const CHUNK: usize = 1 << 20;
/// Buffers kept for reuse in [`hash_parallel`] (more than the lanes hold in flight).
const RECYCLE: usize = 8;

/// Selection of hash algorithms. SHA-256 is always included; MD5 and SHA-1 are added.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HashAlgos {
    pub md5: bool,
    pub sha1: bool,
}

impl Default for HashAlgos {
    /// SHA-256 and MD5 (the previous behaviour).
    fn default() -> Self {
        HashAlgos {
            md5: true,
            sha1: false,
        }
    }
}

impl HashAlgos {
    pub const NAMES: [&'static str; 3] = ["sha256", "md5", "sha1"];

    /// Parses a list like `sha256,md5,sha1` (separator `,`, `+` or space).
    /// SHA-256 is always computed, even if it is missing.
    pub fn parse(list: &str) -> Result<HashAlgos, String> {
        let mut a = HashAlgos {
            md5: false,
            sha1: false,
        };
        for name in list
            .split([',', '+', ' '])
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            match name.to_ascii_lowercase().replace('-', "").as_str() {
                "sha256" => {}
                "md5" => a.md5 = true,
                "sha1" => a.sha1 = true,
                other => {
                    return Err(format!(
                        "unknown hash algorithm `{other}` (possible: sha256, md5, sha1)"
                    ));
                }
            }
        }
        Ok(a)
    }

    /// The selected algorithms in fixed order.
    pub fn names(&self) -> Vec<&'static str> {
        let mut v = vec!["sha256"];
        if self.md5 {
            v.push("md5");
        }
        if self.sha1 {
            v.push("sha1");
        }
        v
    }
}

impl std::fmt::Display for HashAlgos {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.names().join(","))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hashes {
    pub sha256: String,
    /// Only if MD5 is selected.
    pub md5: Option<String>,
    /// Only if SHA-1 is selected.
    pub sha1: Option<String>,
    /// Bytes hashed.
    pub size: u64,
    /// Why the hashes do not cover the whole file (`not hashed: …`, `partial: …`); set by the
    /// caller that decided to skip or cap the reading (`source_files.hash_note`). `None` here.
    pub note: Option<String>,
}

/// SHA-256 and MD5 (default selection).
pub fn hash_reader(r: &mut dyn Read) -> std::io::Result<Hashes> {
    hash_reader_with(r, HashAlgos::default(), None)
}

/// Hashes `r` with the selected algorithms. With `size_hint` from 64 MiB and more than one algorithm
/// the algorithms run in parallel.
pub fn hash_reader_with(
    r: &mut dyn Read,
    algos: HashAlgos,
    size_hint: Option<u64>,
) -> std::io::Result<Hashes> {
    if (algos.md5 || algos.sha1) && size_hint.is_some_and(|s| s >= PARALLEL_FROM) {
        return hash_parallel(r, algos);
    }
    // Small files do not need a 1 MiB buffer. The buffer is kept per thread: a run hashes
    // hundreds of thousands of files, and a fresh zeroed 1 MiB per file cost a page fault per
    // 4 KiB each time.
    let cap = size_hint.map_or(CHUNK, |s| (s as usize).saturating_add(1).clamp(4096, CHUNK));
    thread_local! {
        static BUF: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    // Taken out of the slot (a nested call on the same thread simply gets a new one).
    let mut owned = BUF.with(|b| std::mem::take(&mut *b.borrow_mut()));
    if owned.len() < cap {
        owned.resize(cap, 0);
    }
    let result = hash_into(r, &mut owned[..cap], sha_md_s1(algos));
    BUF.with(|b| *b.borrow_mut() = owned);
    result
}

type Digests = (Sha256, Option<Md5>, Option<Sha1>);

fn sha_md_s1(algos: HashAlgos) -> Digests {
    (
        Sha256::new(),
        algos.md5.then(Md5::new),
        algos.sha1.then(Sha1::new),
    )
}

fn hash_into(r: &mut dyn Read, buf: &mut [u8], digests: Digests) -> std::io::Result<Hashes> {
    let (mut sha, mut md, mut s1) = digests;
    let mut size = 0u64;
    loop {
        let n = match read_some(r, buf)? {
            0 => break,
            n => n,
        };
        sha.update(&buf[..n]);
        if let Some(m) = &mut md {
            m.update(&buf[..n]);
        }
        if let Some(s) = &mut s1 {
            s.update(&buf[..n]);
        }
        size += n as u64;
    }
    Ok(Hashes {
        sha256: hex(&sha.finalize()),
        md5: md.map(|m| hex(&m.finalize())),
        sha1: s1.map(|s| hex(&s.finalize())),
        size,
        note: None,
    })
}

fn read_some(r: &mut dyn Read, buf: &mut [u8]) -> std::io::Result<usize> {
    loop {
        match r.read(buf) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            other => return other,
        }
    }
}

/// An additional algorithm in its own thread: buffer in, hex digest out.
type Lane<'s> = Option<(
    mpsc::SyncSender<Arc<Vec<u8>>>,
    std::thread::ScopedJoinHandle<'s, String>,
)>;

/// One thread per additional algorithm; the reading thread computes SHA-256.
fn hash_parallel(r: &mut dyn Read, algos: HashAlgos) -> std::io::Result<Hashes> {
    fn spawn<'s, D: Digest + Send + 's>(s: &'s std::thread::Scope<'s, '_>, on: bool) -> Lane<'s> {
        on.then(|| {
            let (tx, rx) = mpsc::sync_channel::<Arc<Vec<u8>>>(4);
            let h = s.spawn(move || {
                let mut d = D::new();
                for chunk in rx {
                    d.update(&chunk[..]);
                }
                hex(&d.finalize())
            });
            (tx, h)
        })
    }
    std::thread::scope(|s| {
        let md = spawn::<Md5>(s, algos.md5);
        let s1 = spawn::<Sha1>(s, algos.sha1);
        let mut sha = Sha256::new();
        let mut size = 0u64;
        // Buffers handed to the lanes, oldest first: one whose lanes are done with it is
        // reused instead of allocating (and page-faulting in) a fresh 1 MiB per chunk.
        let mut sent: std::collections::VecDeque<Arc<Vec<u8>>> = Default::default();
        let read = (|| {
            loop {
                let mut buf = match sent.front_mut().and_then(Arc::get_mut) {
                    Some(b) => {
                        let mut b = std::mem::take(b);
                        sent.pop_front();
                        b.resize(CHUNK, 0);
                        b
                    }
                    None => vec![0u8; CHUNK],
                };
                let mut filled = 0;
                while filled < CHUNK {
                    match read_some(r, &mut buf[filled..])? {
                        0 => break,
                        n => filled += n,
                    }
                }
                if filled == 0 {
                    return Ok(());
                }
                buf.truncate(filled);
                sha.update(&buf);
                size += filled as u64;
                let chunk = Arc::new(buf);
                for (tx, _) in md.iter().chain(&s1) {
                    // A finished receiver can only be missing after a panic; join reports it.
                    let _ = tx.send(chunk.clone());
                }
                if sent.len() >= RECYCLE {
                    sent.pop_front();
                }
                sent.push_back(chunk);
                if filled < CHUNK {
                    return Ok(());
                }
            }
        })();
        let finish = |t: Lane<'_>| {
            t.map(|(tx, h)| {
                drop(tx);
                h.join().unwrap_or_else(|p| std::panic::resume_unwind(p))
            })
        };
        let (md, s1) = (finish(md), finish(s1));
        read.map(|()| Hashes {
            sha256: hex(&sha.finalize()),
            md5: md,
            sha1: s1,
            size,
            note: None,
        })
    })
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 15) as usize] as char);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_names() {
        let a = HashAlgos::parse("MD5, sha-1").expect("parse");
        assert_eq!(a.names(), ["sha256", "md5", "sha1"]);
        assert_eq!(
            HashAlgos::parse("sha256").expect("parse").names(),
            ["sha256"]
        );
        assert!(HashAlgos::parse("crc32").is_err());
        assert_eq!(HashAlgos::default().to_string(), "sha256,md5");
    }

    #[test]
    fn parallel_equals_serial() {
        let data: Vec<u8> = (0..(PARALLEL_FROM as usize + 12345))
            .map(|i| (i * 31 % 251) as u8)
            .collect();
        let all = HashAlgos {
            md5: true,
            sha1: true,
        };
        let serial = hash_reader_with(&mut &data[..], all, None).expect("serial");
        let par = hash_reader_with(&mut &data[..], all, Some(data.len() as u64)).expect("par");
        assert_eq!(serial, par);
        assert_eq!(par.size, data.len() as u64);
        let only = hash_reader_with(&mut &b"abc"[..], HashAlgos::parse("").expect("p"), None)
            .expect("only");
        assert_eq!(
            only.sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!((only.md5, only.sha1), (None, None));
    }
}
