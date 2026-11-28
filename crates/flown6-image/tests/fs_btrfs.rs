//! Integration tests of the btrfs reader against a small self-made image
//! (`tests/data/fs/btrfs.img.gz`, see `scripts/stage_btrfs.sh` and `README.md`), plus
//! fuzz-like negative tests (truncation, bit flips: only errors, never a panic or hang).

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

fn load() -> Vec<u8> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/fs/btrfs.img.gz");
    let f = std::fs::File::open(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    let mut out = Vec::new();
    GzDecoder::new(f).read_to_end(&mut out).unwrap();
    out
}

fn open_fs() -> Box<dyn FileSystem> {
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(load()));
    probe(dev).unwrap().expect("btrfs erkannt")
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

/// Content and mtime of the files from `scripts/make_tree.py` (without symlink).
fn expected_tree() -> BTreeMap<String, (Vec<u8>, i64)> {
    let mut m = BTreeMap::new();
    m.insert("hello.txt".into(), (b"Hello, Wombyte!\n".to_vec(), T_HELLO));
    m.insert("empty.txt".into(), (Vec::new(), T_OTHER));
    m.insert(
        "dir1/dir2/nested.txt".into(),
        (b"nested file\n".to_vec(), T_OTHER),
    );
    let big: Vec<u8> = (0..300_000u32)
        .map(|i| ((i * 31) + (i >> 8)) as u8)
        .collect();
    m.insert("big.bin".into(), (big, T_OTHER));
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

/// Additions from `stage_btrfs.sh` (without subvolumes and deleted files).
fn extras() -> BTreeMap<String, Vec<u8>> {
    let mut m = BTreeMap::new();
    let mut pre = vec![0u8; 16384];
    pre[..4096].fill(b'P');
    m.insert("prealloc.bin".into(), pre);
    for alg in ["zlib", "lzo", "zstd"] {
        let mut d: Vec<u8> = (0..6000)
            .flat_map(|i| {
                format!("{alg} line {i:06}: the quick brown fox jumps over the lazy dog\n")
                    .into_bytes()
            })
            .collect();
        d[65636..65636 + 4096].fill(b'#');
        m.insert(format!("cmp/{alg}.txt"), d);
        m.insert(
            format!("cmp/{alg}-inline.txt"),
            format!("{alg} inline ").repeat(100).into_bytes(),
        );
    }
    m
}

#[test]
fn btrfs_image() {
    let fs = open_fs();
    assert_eq!(fs.kind(), "btrfs");
    let entries = fs.entries();
    assert!(
        entries.windows(2).all(|w| w[0].path < w[1].path),
        "sorted and unique"
    );
    let find = |path: &str| {
        entries
            .iter()
            .find(|e| e.path == path)
            .unwrap_or_else(|| panic!("{path} missing"))
    };
    let tree = expected_tree();
    for (path, (content, mtime)) in &tree {
        let e = find(path);
        assert_eq!(e.size, content.len() as u64, "size {path}");
        assert_eq!(
            sha256(&read_all(fs.as_ref(), path)),
            sha256(content),
            "content {path}"
        );
        assert_eq!(e.mtime, Some(*mtime), "mtime {path}");
        assert!(e.btime.is_some(), "btime {path}");
        assert!(
            e.inode.as_deref().unwrap().starts_with("5:"),
            "inode {path}"
        );
        assert!(e.deleted.is_none());
    }
    assert_eq!(sha256(&read_all(fs.as_ref(), "big.bin")), BIG_SHA256);
    let extras = extras();
    for (path, content) in &extras {
        let e = find(path);
        assert_eq!(e.size, content.len() as u64, "size {path}");
        assert_eq!(read_all(fs.as_ref(), path), *content, "content {path}");
        assert_eq!(e.mtime, Some(T_OTHER), "mtime {path}");
    }
    // Subvolume and snapshot under their path, inode `<subvol>:<ino>`.
    let home = find("@home/user/notes.txt");
    assert_eq!(
        read_all(fs.as_ref(), &home.path),
        b"notes v2 (after snapshot)\n"
    );
    assert_eq!(home.mtime, Some(T_HELLO));
    let snap = find(".snapshots/1/snapshot/user/notes.txt");
    assert_eq!(read_all(fs.as_ref(), &snap.path), b"notes v1\n");
    assert_eq!(snap.mtime, Some(T_OTHER));
    let (h, s) = (
        home.inode.as_deref().unwrap(),
        snap.inode.as_deref().unwrap(),
    );
    assert!(
        h.starts_with("256:") && !s.starts_with("256:") && !s.starts_with("5:"),
        "{h} {s}"
    );
    // Deleted files from an older state (backup_roots).
    let deleted: Vec<_> = entries.iter().filter(|e| e.deleted.is_some()).collect();
    assert_eq!(
        deleted.len(),
        2,
        "{:?}",
        deleted.iter().map(|e| &e.path).collect::<Vec<_>>()
    );
    for e in &deleted {
        let state = e.deleted.as_deref().unwrap();
        assert!(state.starts_with("gen-"), "{state}");
        assert!(
            e.path
                .starts_with(&format!("[deleted]/{state}/trash/gone.")),
            "{}",
            e.path
        );
    }
    let txt = deleted
        .iter()
        .find(|e| e.path.ends_with("gone.txt"))
        .unwrap();
    assert_eq!(
        read_all(fs.as_ref(), &txt.path),
        b"deleted but still in an old tree root\n"
    );
    let bin = deleted
        .iter()
        .find(|e| e.path.ends_with("gone.bin"))
        .unwrap();
    let want: Vec<u8> = (0..20000u32).map(|i| (i * 7) as u8).collect();
    assert_eq!(read_all(fs.as_ref(), &bin.path), want);
    // Nothing else unexpected; symlink skipped.
    for e in entries {
        let known = tree.contains_key(&e.path)
            || extras.contains_key(&e.path)
            || e.deleted.is_some()
            || e.path == home.path
            || e.path == snap.path;
        assert!(known, "unexpected file {}", e.path);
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
fn btrfs_seek_allocated_offset() {
    let img = load();
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img.clone()));
    let fs = probe(dev).unwrap().unwrap();
    let cmp = extras();
    for alg in ["zlib", "lzo", "zstd"] {
        let path = format!("cmp/{alg}.txt");
        let want = &cmp[&path];
        let mut r = fs.open(&path).unwrap();
        // Read from the middle of the doubly referenced compressed extent.
        for off in [65_000u64, 70_000, 131_072, 300_000] {
            r.seek(SeekFrom::Start(off)).unwrap();
            let mut b = vec![0u8; 5000];
            r.read_exact(&mut b).unwrap();
            assert_eq!(
                b,
                want[off as usize..off as usize + 5000],
                "{path} at {off}"
            );
        }
        let a = fs.allocated(&path).unwrap();
        assert!(a > 0 && a < want.len() as u64 / 4, "{path}: allocated {a}");
    }
    assert_eq!(fs.allocated("sparse.bin"), Some(8 * 4096));
    let big = fs.allocated("big.bin").unwrap();
    assert!((300_000..=304_128).contains(&big), "big.bin {big}");
    assert_eq!(fs.allocated("does/not/exist"), None);
    // data_offset: raw data on the device = start of the file.
    let off = fs.data_offset("big.bin").unwrap() as usize;
    assert_eq!(
        img[off..off + 4096],
        read_all(fs.as_ref(), "big.bin")[..4096]
    );
    let off = fs.data_offset("sparse.bin").unwrap() as usize;
    assert!(img[off..off + 4096].iter().all(|&b| b == 1));
    assert_eq!(fs.data_offset("hello.txt"), None, "inline");
}

#[test]
fn btrfs_multi_device_is_rejected() {
    let mut img = load();
    // num_devices = 2 in the superblock; the chunks only refer to devid 1, so everything stays
    // readable – only a foreign devid in the system chunk leads to rejection.
    img[0x10000 + 0x88] = 2;
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img.clone()));
    assert!(probe(dev).unwrap().is_some());
    img[0x10000 + 0xc9] = 7; // own devid ≠ 1
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img));
    match probe(dev) {
        Err(ImageError::Unsupported(m)) => assert!(m.contains("multi-device"), "{m}"),
        Err(e) => panic!("wrong error: {e}"),
        Ok(_) => panic!("multi-device must be rejected"),
    }
}

// --- Fuzz-like negative tests -------------------------------------------------------------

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
        let _ = fs.allocated(&e.path);
        let _ = fs.data_offset(&e.path);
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

/// Bit flips preferably in metadata: btrfs tree nodes (header with the image's fsid) and the
/// superblock; plus truncation to 0–89 %.
#[test]
fn fuzz_btrfs() {
    let iterations = std::env::var("FLOWN6_FUZZ_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(400usize);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let base = Arc::new(load());
        let fsid = base[0x10020..0x10030].to_vec();
        let mut targets: Vec<usize> = (0..base.len() / 4096)
            .filter(|&b| base[b * 4096 + 0x20..b * 4096 + 0x30] == fsid[..])
            .flat_map(|b| (0..4).map(move |k| b * 4096 + k * 1024))
            .collect();
        targets.push(0x10000);
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        for frac in [0usize, 1, 2, 3, 5, 8, 13, 21, 34, 55, 89] {
            exercise(Arc::new(Mutated {
                base: base.clone(),
                len: base.len() * frac / 100,
                flips: vec![],
            }));
        }
        for _ in 0..iterations {
            let n = 1 + (rng.next() % 16) as usize;
            let flips = (0..n)
                .map(|_| {
                    let s = targets[(rng.next() % targets.len() as u64) as usize];
                    (s + (rng.next() % 1024) as usize, 1u8 << (rng.next() % 8))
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
        .unwrap_or_else(|_| panic!("btrfs: fuzz run hangs or crashed"));
}
