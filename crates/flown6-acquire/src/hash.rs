//! Hashes during acquisition (MD5, SHA-1, SHA-256) and Adler-32 for EWF checksums.

use md5::Md5;
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::sync::{Arc, mpsc};

/// Which hashes are computed. SHA-256 is always included (identifier as in the rest of FLOW).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HashSet {
    pub md5: bool,
    pub sha1: bool,
}

impl Default for HashSet {
    fn default() -> Self {
        HashSet {
            md5: true,
            sha1: true,
        }
    }
}

/// Result as hex strings (lower case).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Digests {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub md5: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha1: Option<String>,
    pub sha256: String,
}

impl Digests {
    /// Differences to `other` (only hashes both have).
    pub fn mismatches(&self, other: &Digests) -> Vec<&'static str> {
        let mut out = Vec::new();
        if let (Some(a), Some(b)) = (&self.md5, &other.md5)
            && a != b
        {
            out.push("MD5");
        }
        if let (Some(a), Some(b)) = (&self.sha1, &other.sha1)
            && a != b
        {
            out.push("SHA-1");
        }
        if self.sha256 != other.sha256 {
            out.push("SHA-256");
        }
        out
    }

    pub fn md5_bytes(&self) -> Option<[u8; 16]> {
        self.md5.as_deref().and_then(unhex::<16>)
    }

    pub fn sha1_bytes(&self) -> Option<[u8; 20]> {
        self.sha1.as_deref().and_then(unhex::<20>)
    }
}

fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let b = s.as_bytes();
    if b.len() != N * 2 {
        return None;
    }
    let mut out = [0u8; N];
    for (i, o) in out.iter_mut().enumerate() {
        let hi = (b[2 * i] as char).to_digit(16)?;
        let lo = (b[2 * i + 1] as char).to_digit(16)?;
        *o = (hi * 16 + lo) as u8;
    }
    Some(out)
}

pub fn hex(b: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        let _ = write!(s, "{x:02x}");
    }
    s
}

/// From this many bytes on (in one call or in total) every algorithm gets its own thread.
const THREAD_FROM: u64 = 1 << 20;
/// Buffers in flight per algorithm thread.
const LANE_DEPTH: usize = 4;

enum Msg<D> {
    Data(Arc<[u8]>),
    Peek(mpsc::SyncSender<D>),
}

/// One algorithm: inline for small inputs, otherwise in its own thread (bounded queue).
enum Lane<D> {
    Inline(D),
    Thread {
        tx: mpsc::SyncSender<Msg<D>>,
        handle: std::thread::JoinHandle<D>,
    },
    Failed,
}

impl<D: Digest + Clone + Send + 'static> Lane<D> {
    fn start(&mut self) {
        let Lane::Inline(d) = std::mem::replace(self, Lane::Failed) else {
            return;
        };
        let keep = d.clone();
        let (tx, rx) = mpsc::sync_channel::<Msg<D>>(LANE_DEPTH);
        let spawned = std::thread::Builder::new()
            .name("flown6-hash".into())
            .spawn(move || {
                let mut d = d;
                for m in rx {
                    match m {
                        Msg::Data(b) => d.update(&b),
                        Msg::Peek(back) => {
                            let _ = back.send(d.clone());
                        }
                    }
                }
                d
            });
        // No thread available: stay inline.
        *self = match spawned {
            Ok(handle) => Lane::Thread { tx, handle },
            Err(_) => Lane::Inline(keep),
        };
    }

    fn update(&mut self, data: &[u8], shared: &mut Option<Arc<[u8]>>) {
        match self {
            Lane::Inline(d) => d.update(data),
            Lane::Thread { tx, .. } => {
                let b = shared.get_or_insert_with(|| Arc::from(data)).clone();
                if tx.send(Msg::Data(b)).is_err() {
                    *self = Lane::Failed;
                }
            }
            Lane::Failed => {}
        }
    }

    fn peek(&self) -> Option<D> {
        match self {
            Lane::Inline(d) => Some(d.clone()),
            Lane::Thread { tx, .. } => {
                let (btx, brx) = mpsc::sync_channel(1);
                tx.send(Msg::Peek(btx)).ok()?;
                brx.recv().ok()
            }
            Lane::Failed => None,
        }
    }

    fn finish(self) -> Option<D> {
        match self {
            Lane::Inline(d) => Some(d),
            Lane::Thread { tx, handle } => {
                drop(tx);
                handle.join().ok()
            }
            Lane::Failed => None,
        }
    }
}

/// Hex digest, or a marker that never matches a real hash if the hash thread failed (then a
/// verification reports a mismatch instead of a wrong hash passing unnoticed).
fn hex_or_failed<D: Digest>(d: Option<D>) -> String {
    d.map(|d| hex(&d.finalize()))
        .unwrap_or_else(|| "hash-computation-failed".into())
}

/// Several hashes in one pass. Large inputs are hashed in parallel: every algorithm runs in its
/// own thread, fed with shared buffers through a bounded queue, so that `update` returns at once
/// and reading the next block overlaps with hashing. Small inputs (single small files) stay on
/// the calling thread.
pub struct MultiHasher {
    md5: Option<Lane<Md5>>,
    sha1: Option<Lane<Sha1>>,
    sha256: Lane<Sha256>,
    fed: u64,
    threaded: bool,
}

impl MultiHasher {
    pub fn new(set: HashSet) -> MultiHasher {
        MultiHasher {
            md5: set.md5.then(|| Lane::Inline(Md5::new())),
            sha1: set.sha1.then(|| Lane::Inline(Sha1::new())),
            sha256: Lane::Inline(Sha256::new()),
            fed: 0,
            threaded: false,
        }
    }

    pub fn update(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        self.fed += data.len() as u64;
        if !self.threaded && (data.len() as u64 >= THREAD_FROM || self.fed >= 8 * THREAD_FROM) {
            self.threaded = true;
            if let Some(l) = self.md5.as_mut() {
                l.start();
            }
            if let Some(l) = self.sha1.as_mut() {
                l.start();
            }
            self.sha256.start();
        }
        // One copy of the buffer, shared by all threads.
        let mut shared = None;
        if let Some(l) = self.md5.as_mut() {
            l.update(data, &mut shared);
        }
        if let Some(l) = self.sha1.as_mut() {
            l.update(data, &mut shared);
        }
        self.sha256.update(data, &mut shared);
    }

    /// Digests of everything so far, without ending (e.g. before padding).
    pub fn peek(&self) -> Digests {
        Digests {
            md5: self.md5.as_ref().map(|l| hex_or_failed(l.peek())),
            sha1: self.sha1.as_ref().map(|l| hex_or_failed(l.peek())),
            sha256: hex_or_failed(self.sha256.peek()),
        }
    }

    pub fn finish(self) -> Digests {
        Digests {
            md5: self.md5.map(|l| hex_or_failed(l.finish())),
            sha1: self.sha1.map(|l| hex_or_failed(l.finish())),
            sha256: hex_or_failed(self.sha256.finish()),
        }
    }
}

/// Adler-32 (RFC 1950), as EWF requires it for sections, tables and uncompressed chunks.
pub fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65521;
    const NMAX: usize = 5552;
    let (mut a, mut b) = (1u32, 0u32);
    for block in data.chunks(NMAX) {
        for &x in block {
            a += u32::from(x);
            b += a;
        }
        a %= MOD;
        b %= MOD;
    }
    (b << 16) | a
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Threaded (large inputs) and inline (small inputs) give the same digests, also for
    /// `peek` in the middle; the order of the buffers is kept.
    #[test]
    fn threaded_hashing_matches_inline() {
        let data: Vec<u8> = (0..(5u32 << 20) + 777)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
            .collect();
        let mut small = MultiHasher::new(HashSet::default());
        for c in data.chunks(4093) {
            small.update(c);
        }
        let mut big = MultiHasher::new(HashSet::default());
        let (a, b) = data.split_at(3 << 20);
        big.update(a);
        let mid = big.peek();
        big.update(b);
        let mut head = MultiHasher::new(HashSet::default());
        for c in a.chunks(1000) {
            head.update(c);
        }
        assert_eq!(mid, head.finish());
        let (s, b) = (small.finish(), big.finish());
        assert_eq!(s, b);
        assert_eq!(b.sha256, hex(&Sha256::digest(&data)));
        assert_eq!(
            MultiHasher::new(HashSet {
                md5: false,
                sha1: false
            })
            .finish()
            .sha256,
            hex(&Sha256::digest(b""))
        );
    }

    #[test]
    fn adler_known() {
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
        assert_eq!(adler32(b""), 1);
        // zlib appends Adler-32 of the input (big endian).
        use std::io::Write;
        let big: Vec<u8> = (0..100_000u32).map(|i| (i * 7 % 256) as u8).collect();
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        z.write_all(&big).expect("zlib");
        let out = z.finish().expect("zlib");
        let tail = u32::from_be_bytes(out[out.len() - 4..].try_into().expect("4 Bytes"));
        assert_eq!(adler32(&big), tail);
    }

    #[test]
    fn digests_parallel_equal_sequential() {
        let data: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
        let mut a = MultiHasher::new(HashSet::default());
        a.update(&data);
        let mut b = MultiHasher::new(HashSet::default());
        for c in data.chunks(4096) {
            b.update(c);
        }
        assert_eq!(a.finish(), b.finish());
    }
}
