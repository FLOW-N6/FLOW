//! ReiserFS reader against images from `tests/data/fs/scripts/stage_reiserfs.sh` (mkreiserfs +
//! kernel driver in User-Mode Linux): 3.6 with standard tree, tails (direct items) and
//! indirect items, 3.5 flat; two deleted files each (copies in the journal); plus fuzz tests.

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

fn mixed() -> Vec<u8> {
    (0..9000u32).map(|i| (i * 7 + 3) as u8).collect()
}

fn deleted_big() -> Vec<u8> {
    (0..20_000u32).map(|i| (i * 13 + 5) as u8).collect()
}

/// Checks the two deleted files under `[deleted]/<state>/<dir>`.
fn check_deleted(fs: &dyn FileSystem, state: &str, dir: &str) {
    let d: Vec<_> = fs
        .entries()
        .iter()
        .filter(|e| e.deleted.is_some())
        .collect();
    assert_eq!(d.len(), 2, "{d:?}");
    for (name, content) in [
        ("deleted_big.bin", deleted_big()),
        ("deleted_tail.txt", b"deleted reiserfs tail\n".repeat(20)),
    ] {
        let p = format!("[deleted]/{state}/{dir}{name}");
        let e = d
            .iter()
            .find(|e| e.path == p)
            .unwrap_or_else(|| panic!("{p} missing: {d:?}"));
        assert_eq!(e.deleted.as_deref(), Some(state));
        assert_eq!(e.size, content.len() as u64);
        assert_eq!(e.mtime, Some(T_OTHER), "mtime {p}");
        assert_eq!(read_all(fs, &p), content, "content {p}");
    }
}

#[test]
fn reiserfs36_image() {
    let fs = open_fs("reiserfs");
    let fs = fs.as_ref();
    assert_eq!(fs.kind(), "reiserfs");
    let entries = fs.entries();
    assert!(entries.windows(2).all(|w| w[0].path < w[1].path));
    let mut files = expected_tree();
    files.insert("gone/keep.txt".into(), (b"kept\n".to_vec(), T_OTHER));
    files.insert("tail/mixed.bin".into(), (mixed(), T_OTHER));
    files.insert(
        "tail/small.txt".into(),
        (b"small tail\n".repeat(5), T_OTHER),
    );
    check_files(fs, &files);
    assert_eq!(sha256(&read_all(fs, "big.bin")), BIG_SHA256);
    assert!(!entries.iter().any(|e| e.path == "link"), "Symlink");
    // sparse.bin: 8 blocks plus the tail (1424 bytes of zeros in the direct item).
    assert_eq!(fs.allocated("sparse.bin"), Some(8 * 4096 + 1424));
    assert!(fs.data_offset("hello.txt").is_some());
    // Seek across the indirect → direct boundary.
    let mut r = fs.open("tail/mixed.bin").unwrap();
    r.seek(SeekFrom::Start(8000)).unwrap();
    let mut b = [0u8; 1000];
    r.read_exact(&mut b).unwrap();
    assert_eq!(&b[..], &mixed()[8000..]);
    check_deleted(fs, "journal", "gone/");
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
fn reiserfs35_image() {
    let fs = open_fs("reiserfs35");
    let fs = fs.as_ref();
    assert_eq!(fs.kind(), "reiserfs");
    let mut files = BTreeMap::new();
    files.insert(
        "hello.txt".to_string(),
        (b"Hello, Wombyte!\n".to_vec(), T_HELLO),
    );
    files.insert("big.bin".into(), (big(), T_OTHER));
    files.insert("keep.txt".into(), (b"kept\n".to_vec(), T_OTHER));
    files.insert("mixed.bin".into(), (mixed(), T_OTHER));
    files.insert("small.txt".into(), (b"small tail\n".repeat(5), T_OTHER));
    check_files(fs, &files);
    check_deleted(fs, "journal", "");
    assert_eq!(fs.entries().len(), files.len() + 2);
}

/// Old leaf nodes in free blocks: the journal copies are moved into free blocks and the
/// journal is erased; the deleted files then appear under `unalloc`.
#[test]
fn reiserfs_deleted_from_free_leaves() {
    let mut img = load("reiserfs35");
    let bs = 4096;
    // Journal: blocks 18..=530 (mkreiserfs -s 513), file system 3072 blocks.
    let mut target = 2900;
    for blk in 18..531 {
        let b = img[blk * bs..(blk + 1) * bs].to_vec();
        let leaf = b[0..2] == [1, 0];
        if leaf && b.windows(21).any(|w| w == b"deleted reiserfs tail") {
            img[target * bs..(target + 1) * bs].copy_from_slice(&b);
            target += 1;
        }
    }
    assert!(target > 2900, "no journal copy found");
    img[18 * bs..531 * bs].fill(0);
    let fs = probe(Arc::new(MemDevice(img))).unwrap().unwrap();
    check_deleted(fs.as_ref(), "unalloc", "");
}

/// No ReiserFS without the superblock magic; broken superblock → error instead of panic.
#[test]
fn reiserfs_superblock_checks() {
    let base = load("reiserfs");
    let mut img = base.clone();
    img[65536 + 52] = b'X';
    assert!(
        probe(Arc::new(MemDevice(img)))
            .map(|f| f.is_none_or(|f| f.kind() != "reiserfs"))
            .unwrap_or(true)
    );
    let mut img = base.clone();
    img[65536 + 44..65536 + 46].copy_from_slice(&3000u16.to_le_bytes());
    assert!(probe(Arc::new(MemDevice(img))).is_err());
    let mut img = base;
    img[65536 + 8..65536 + 12].copy_from_slice(&5u32.to_le_bytes());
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
fn fuzz_reiserfs() {
    fuzz("reiserfs", iters(300));
}

#[test]
fn fuzz_reiserfs35() {
    fuzz("reiserfs35", iters(200));
}
