//! YAFFS2 reader against synthetic NAND dumps from `tests/data/fs/scripts/gen_yaffs2.py`
//! (standard tree, history with overwritten, truncated and deleted files) plus
//! fuzz tests (truncation, bit flips: only errors, never a panic or hang).

#![allow(clippy::unwrap_used)]

use flate2::read::GzDecoder;
use flown6_image::fs::{FileSystem, probe};
use flown6_image::{BlockDevice, ImageError, MemDevice};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

const T_HELLO: i64 = 1_614_834_366;
const T_OTHER: i64 = 1_600_000_000;
const UNICODE_NFC: &str = "\u{fc}n\u{ef}c\u{f6}d\u{e9}-\u{6587}\u{4ef6}.txt";
const BIG_SHA256: &str = "7746f603692a686cd64102485f55a005fd9521e026974d885676c0a486c0b2ae";

fn load(name: &str) -> Vec<u8> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data/fs")
        .join(format!("{name}.img.gz"));
    let f = std::fs::File::open(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    let mut out = Vec::new();
    GzDecoder::new(f).read_to_end(&mut out).unwrap();
    out
}

fn open_fs(name: &str) -> Box<dyn FileSystem> {
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(load(name)));
    probe(dev)
        .unwrap_or_else(|e| panic!("{name}: {e}"))
        .expect("file system recognised")
}

fn big() -> Vec<u8> {
    (0..300_000u32)
        .map(|i| ((i * 31) + (i >> 8)) as u8)
        .collect()
}

fn expected_tree() -> BTreeMap<String, (Vec<u8>, i64)> {
    let mut m = BTreeMap::new();
    m.insert("hello.txt".into(), (b"Hello, Wombyte!\n".to_vec(), T_HELLO));
    m.insert("empty.txt".into(), (Vec::new(), T_OTHER));
    m.insert(
        "dir1/dir2/nested.txt".into(),
        (b"nested file\n".to_vec(), T_OTHER),
    );
    m.insert("big.bin".into(), (big(), T_OTHER));
    m.insert(
        UNICODE_NFC.into(),
        ("unicode \u{2713}\n".as_bytes().to_vec(), T_OTHER),
    );
    let mut sparse = vec![0u8; 1_050_000];
    for k in 0..8usize {
        sparse[k * 131_072..k * 131_072 + 4096].fill(k as u8 + 1);
    }
    m.insert("sparse.bin".into(), (sparse, T_OTHER));
    for i in 0..150 {
        let p = format!("many/entry_with_a_fairly_long_name_{i:04}.txt");
        m.insert(p, (format!("file {i}\n").into_bytes(), T_OTHER));
    }
    m
}

fn sha256(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

fn read_all(fs: &dyn FileSystem, path: &str) -> Vec<u8> {
    let mut r = fs.open(path).unwrap_or_else(|e| panic!("open {path}: {e}"));
    let mut out = Vec::new();
    r.read_to_end(&mut out)
        .unwrap_or_else(|e| panic!("read {path}: {e}"));
    out
}

/// Checks content, size, mtime and inode of the expected files.
fn check_files(fs: &dyn FileSystem, files: &BTreeMap<String, (Vec<u8>, i64)>) {
    for (path, (content, mtime)) in files {
        let e = fs
            .entries()
            .iter()
            .find(|e| &e.path == path)
            .unwrap_or_else(|| panic!("{path} missing"));
        assert_eq!(e.size, content.len() as u64, "size {path}");
        assert_eq!(
            sha256(&read_all(fs, path)),
            sha256(content),
            "content {path}"
        );
        assert_eq!(e.mtime, Some(*mtime), "mtime {path}");
        assert!(e.inode.is_some(), "inode {path}");
        assert!(e.deleted.is_none(), "{path} not deleted");
    }
}

/// Single entry under `[deleted]/<prefix>…/<path>`.
fn deleted<'a>(fs: &'a dyn FileSystem, prefix: &str, path: &str) -> &'a flown6_image::Entry {
    let hits: Vec<_> = fs
        .entries()
        .iter()
        .filter(|e| {
            e.path.starts_with(&format!("[deleted]/{prefix}"))
                && e.path.ends_with(&format!("/{path}"))
        })
        .collect();
    assert_eq!(hits.len(), 1, "[deleted]/{prefix}…/{path}: {hits:?}");
    hits[0]
}

#[test]
fn yaffs2_oob_image() {
    let fs = open_fs("yaffs2");
    let fs = fs.as_ref();
    assert_eq!(fs.kind(), "yaffs2");
    let entries = fs.entries();
    assert!(entries.windows(2).all(|w| w[0].path < w[1].path));
    let mut files = expected_tree();
    files.insert(
        "dir1/hard.txt".into(),
        (b"Hello, Wombyte!\n".to_vec(), T_HELLO),
    );
    files.insert(
        "versions.txt".into(),
        (b"version two!\n".repeat(300), T_OTHER + 60),
    );
    let trunc: Vec<u8> = (0..5000u32).map(|i| (i * 7) as u8).collect();
    files.insert("trunc.bin".into(), (trunc[..100].to_vec(), T_OTHER + 120));
    check_files(fs, &files);
    assert_eq!(sha256(&read_all(fs, "big.bin")), BIG_SHA256);
    assert!(!entries.iter().any(|e| e.path == "link"), "Symlink");
    // Holes in sparse.bin occupy no chunks.
    assert_eq!(fs.allocated("sparse.bin"), Some(8 * 4096));
    assert!(fs.data_offset("hello.txt").is_some());

    // Deleted: unlinked/deleted with the last real name, older states by sequence.
    let d = deleted(fs, "unlinked/", "gone/deleted.txt");
    assert_eq!(d.path, "[deleted]/unlinked/gone/deleted.txt");
    assert_eq!(d.deleted.as_deref(), Some("unlinked"));
    assert_eq!(read_all(fs, &d.path), b"deleted yaffs2 file\n".repeat(150));
    let v = deleted(fs, "seq-", "versions.txt");
    assert_eq!(read_all(fs, &v.path), b"version one\n".repeat(400));
    assert!(v.deleted.as_deref().unwrap().starts_with("seq-"));
    let t = deleted(fs, "seq-", "trunc.bin");
    assert_eq!(read_all(fs, &t.path), trunc);
    let known = |p: &str| files.contains_key(p) || p.starts_with("[deleted]/");
    for e in entries {
        assert!(known(&e.path), "unexpected file {}", e.path);
        assert_eq!(
            flown6_image::normalize_path(&e.path).as_deref(),
            Some(e.path.as_str())
        );
    }
    assert_eq!(
        entries.iter().filter(|e| e.deleted.is_some()).count(),
        3,
        "only three deleted states: {:?}",
        entries
            .iter()
            .filter(|e| e.deleted.is_some())
            .map(|e| &e.path)
            .collect::<Vec<_>>()
    );
    assert!(matches!(
        fs.open("does/not/exist"),
        Err(ImageError::NoSuchFile(_))
    ));
}

#[test]
fn yaffs2_inband_image() {
    let fs = open_fs("yaffs2-inband");
    let fs = fs.as_ref();
    assert_eq!(fs.kind(), "yaffs2");
    let all = expected_tree();
    let mut files: BTreeMap<_, _> = all
        .into_iter()
        .filter(|(p, _)| ["hello.txt", "dir1/dir2/nested.txt", "big.bin"].contains(&p.as_str()))
        .collect();
    files.insert(
        "versions.txt".into(),
        (b"version two!\n".repeat(300), T_OTHER + 60),
    );
    check_files(fs, &files);
    let v = deleted(fs, "seq-", "versions.txt");
    assert_eq!(read_all(fs, &v.path), b"version one\n".repeat(400));
    assert_eq!(fs.entries().len(), files.len() + 1);
}

/// Empty flash, zeroed and random data are not YAFFS2.
#[test]
fn yaffs2_no_false_positives() {
    let mut rng = Rng(0x1234_5678_9ABC_DEF1);
    let random: Vec<u8> = (0..4 << 20).map(|_| rng.next() as u8).collect();
    for img in [vec![0xFFu8; 4 << 20], vec![0u8; 4 << 20], random] {
        let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img));
        assert!(probe(dev).unwrap().is_none());
    }
    // The YAFFS2 dump with a changed tag offset (spare shifted by 6 bytes) is recognised with
    // the new offset.
    let base = load("yaffs2");
    let mut moved = base.clone();
    for c in 0..base.len() / 2112 {
        let s = c * 2112 + 2048;
        moved[s..s + 64].fill(0xFF);
        moved[s + 8..s + 8 + 28].copy_from_slice(&base[s + 2..s + 30]);
    }
    let fs = probe(Arc::new(MemDevice(moved))).unwrap().unwrap();
    assert_eq!(read_all(fs.as_ref(), "hello.txt"), b"Hello, Wombyte!\n");
}

// --- Fuzz -----------------------------------------------------------------------------

struct Mutated {
    base: Arc<Vec<u8>>,
    len: usize,
    flips: Vec<(usize, u8)>,
}

impl BlockDevice for Mutated {
    fn size(&self) -> u64 {
        self.len as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let Ok(off) = usize::try_from(offset) else {
            return Ok(0);
        };
        if off >= self.len {
            return Ok(0);
        }
        let n = buf.len().min(self.len - off);
        buf[..n].copy_from_slice(&self.base[off..off + n]);
        for &(p, v) in &self.flips {
            if p >= off && p < off + n {
                buf[p - off] ^= v;
            }
        }
        Ok(n)
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn exercise(dev: Arc<dyn BlockDevice>) {
    let Ok(Some(fs)) = probe(dev) else { return };
    let mut budget: u64 = 64 << 20;
    let mut buf = vec![0u8; 65536];
    for e in fs.entries().iter().take(2000) {
        let Ok(mut r) = fs.open(&e.path) else {
            continue;
        };
        let mut file_budget: u64 = 4 << 20;
        while file_budget > 0 && budget > 0 {
            match r.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    file_budget = file_budget.saturating_sub(n as u64);
                    budget = budget.saturating_sub(n as u64);
                }
            }
        }
    }
}

fn fuzz(image: &'static str, iterations: usize, unit: usize) {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let base = Arc::new(load(image));
        let targets: Vec<usize> = (0..base.len() / 512)
            .filter(|&s| {
                let b = &base[s * 512..(s + 1) * 512];
                !b.iter().all(|&x| x == b[0])
            })
            .collect();
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ image.len() as u64);
        // Truncate to whole chunks (otherwise no geometry fits any more).
        for frac in [0usize, 1, 2, 3, 5, 8, 13, 21, 34, 55, 89] {
            let len = base.len() * frac / 100 / unit * unit;
            exercise(Arc::new(Mutated {
                base: base.clone(),
                len,
                flips: vec![],
            }));
        }
        for _ in 0..iterations {
            let n = 1 + (rng.next() % 16) as usize;
            let flips = (0..n)
                .map(|_| {
                    let s = targets[(rng.next() % targets.len() as u64) as usize];
                    (
                        s * 512 + (rng.next() % 512) as usize,
                        1u8 << (rng.next() % 8),
                    )
                })
                .collect();
            exercise(Arc::new(Mutated {
                base: base.clone(),
                len: base.len(),
                flips,
            }));
        }
        let _ = tx.send(());
    });
    rx.recv_timeout(Duration::from_secs(600))
        .unwrap_or_else(|_| panic!("{image}: fuzz run hangs or crashed"));
}

fn iters(default: usize) -> usize {
    std::env::var("FLOWN6_FUZZ_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

#[test]
fn fuzz_yaffs2() {
    fuzz("yaffs2", iters(150), 2112);
}

#[test]
fn fuzz_yaffs2_inband() {
    fuzz("yaffs2-inband", iters(150), 4096);
}
