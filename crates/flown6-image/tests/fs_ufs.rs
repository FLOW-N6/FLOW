//! UFS1/UFS2 reader against images from `tests/data/fs/scripts/stage_ufs.sh` (NetBSD makefs, UFS1
//! and UFS2 little-endian, UFS2 big-endian): standard tree, `far.bin` (double indirect
//! block), two files deleted with `ufs_delete.py` (name in the slack or deleted); plus
//! superblock at 256 KiB and fuzz tests.

#![allow(clippy::unwrap_used)]

use flate2::read::GzDecoder;
use flown6_image::fs::{FileSystem, probe};
use flown6_image::{BlockDevice, ImageError, MemDevice};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

const T_HELLO: i64 = 1_614_834_366;
const T_OTHER: i64 = 1_600_000_000;
/// Creation time of hello.txt set by `ufs_delete.py --btime` (UFS2 only).
const T_BIRTH: i64 = 1_500_000_000;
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

fn far() -> Vec<u8> {
    let mut v = vec![0u8; 2_200_000];
    v.extend(b"far away\n".repeat(455));
    v
}

fn check_image(name: &str, kind: &str) {
    let fs = open_fs(name);
    let fs = fs.as_ref();
    assert_eq!(fs.kind(), kind, "{name}");
    let entries = fs.entries();
    assert!(entries.windows(2).all(|w| w[0].path < w[1].path));
    let mut files = expected_tree();
    files.insert("gone/keep.txt".into(), (b"kept\n".to_vec(), T_OTHER));
    files.insert("far.bin".into(), (far(), T_OTHER));
    check_files(fs, &files);
    assert_eq!(sha256(&read_all(fs, "big.bin")), BIG_SHA256);
    assert!(!entries.iter().any(|e| e.path == "link"), "Symlink");
    let hello = entries.iter().find(|e| e.path == "hello.txt").unwrap();
    let btime = (kind == "ufs2").then_some(T_BIRTH);
    assert_eq!(hello.btime, btime, "{name}: btime");
    assert!(fs.allocated("sparse.bin").is_some());
    assert!(fs.data_offset("hello.txt").is_some());
    // Seek into the area behind the double indirect block.
    let mut r = fs.open("far.bin").unwrap();
    r.seek(SeekFrom::Start(2_199_990)).unwrap();
    let mut b = [0u8; 30];
    r.read_exact(&mut b).unwrap();
    assert_eq!(&b[..], &far()[2_199_990..2_200_020]);

    // Deleted: free inodes with intact block pointers; name from the slack or inode-<n>.
    let d: Vec<_> = entries.iter().filter(|e| e.deleted.is_some()).collect();
    assert_eq!(d.len(), 2, "{name}: {d:?}");
    assert_eq!(d[0].path, "[deleted]/unalloc/gone/deleted_ufs_file.txt");
    assert_eq!(d[0].deleted.as_deref(), Some("unalloc"));
    assert_eq!(d[0].mtime, Some(T_OTHER));
    assert_eq!(read_all(fs, &d[0].path), b"deleted ufs file\n".repeat(300));
    assert!(
        d[1].path.starts_with("[deleted]/unalloc/inode-"),
        "{}",
        d[1].path
    );
    let wiped: Vec<u8> = (0..20).flat_map(|_| 0u8..=255).collect();
    assert_eq!(read_all(fs, &d[1].path), wiped);
    for e in entries {
        assert!(
            files.contains_key(&e.path) || e.deleted.is_some(),
            "unexpected file {}",
            e.path
        );
        assert_eq!(
            flown6_image::normalize_path(&e.path).as_deref(),
            Some(e.path.as_str())
        );
    }
    assert!(matches!(
        fs.open("does/not/exist"),
        Err(ImageError::NoSuchFile(_))
    ));
}

#[test]
fn ufs1_image() {
    check_image("ufs1", "ufs1");
}

#[test]
fn ufs2_image() {
    check_image("ufs2", "ufs2");
}

#[test]
fn ufs2_big_endian_image() {
    check_image("ufs2-be", "ufs2");
}

/// Superblock only at 256 KiB (outside the 128 KiB that `probe` reads ahead).
#[test]
fn superblock_at_256k() {
    let mut img = load("ufs1");
    let sb = img[8192..8192 + 2048].to_vec();
    img[8192..8192 + 2048].fill(0);
    img[262_144..262_144 + 2048].copy_from_slice(&sb);
    let fs = probe(Arc::new(MemDevice(img))).unwrap().unwrap();
    assert_eq!(fs.kind(), "ufs1");
    assert_eq!(read_all(fs.as_ref(), "hello.txt"), b"Hello, Wombyte!\n");
}

/// No UFS without magic; broken superblock → error instead of panic.
#[test]
fn superblock_checks() {
    let base = load("ufs2");
    let mut img = base.clone();
    img[8192 + 1372] ^= 0xFF;
    assert!(
        probe(Arc::new(MemDevice(img)))
            .map(|f| f.is_none_or(|f| !f.kind().starts_with("ufs")))
            .unwrap_or(true)
    );
    let mut img = base.clone();
    img[8192 + 48..8192 + 52].copy_from_slice(&3000u32.to_le_bytes());
    assert!(probe(Arc::new(MemDevice(img))).is_err());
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

fn fuzz(image: &'static str, iterations: usize) {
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
        for frac in [0usize, 1, 2, 3, 5, 8, 13, 21, 34, 55, 89] {
            let len = base.len() * frac / 100;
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
fn fuzz_ufs1() {
    fuzz("ufs1", iters(300));
}

#[test]
fn fuzz_ufs2() {
    fuzz("ufs2", iters(300));
}

#[test]
fn fuzz_ufs2_be() {
    fuzz("ufs2-be", iters(300));
}
