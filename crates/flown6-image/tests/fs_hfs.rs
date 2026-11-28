//! Integration tests of the HFS reader (Mac OS Standard) against `tests/data/fs/hfs.img.gz`
//! (hfsutils, see `tests/data/fs/scripts/stage_hfs.sh`), plus fuzz tests.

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

fn open_fs() -> Box<dyn FileSystem> {
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(load("hfs")));
    probe(dev).unwrap().expect("HFS recognised")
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

/// Standard tree for HFS: without symlink, `sparse.bin` written out (HFS has no
/// holes), `many/entry_NNNN.txt` (names at most 31 characters), Unicode name only with
/// MacRoman characters.
fn expected() -> BTreeMap<String, (Vec<u8>, i64)> {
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
        "\u{fc}n\u{ef}c\u{f6}d\u{e9}.txt".into(),
        ("unicode \u{2713}\n".as_bytes().to_vec(), T_OTHER),
    );
    let mut sparse = vec![0u8; 1_050_000];
    for k in 0..8usize {
        sparse[k * 131_072..k * 131_072 + 4096].fill(k as u8 + 1);
    }
    m.insert("sparse.bin".into(), (sparse, T_OTHER));
    for i in 0..150 {
        m.insert(
            format!("many/entry_{i:04}.txt"),
            (format!("file {i}\n").into_bytes(), T_OTHER),
        );
    }
    // `/` in the HFS name becomes `:` as under macOS.
    m.insert("12:24.txt".into(), (b"slash\n".to_vec(), T_OTHER));
    // File with a resource fork (MacBinary via hcopy -m).
    m.insert("forked.txt".into(), (b"data fork\n".to_vec(), T_OTHER));
    let rsrc: Vec<u8> = (0..1000u32).map(|i| (i * 7) as u8).collect();
    m.insert("forked.txt:rsrc".into(), (rsrc, T_OTHER));
    // Fragmented (15 pieces of 1 KiB) → extents overflow tree.
    let frag: Vec<u8> = (0..15 * 1024u32)
        .map(|i| ((i * 13) + (i >> 10)) as u8)
        .collect();
    m.insert("frag.bin".into(), (frag, T_OTHER));
    for i in (1..30).step_by(2) {
        m.insert(
            format!("holes/hole_{i:02}.txt"),
            (vec![b'h'; 1024], T_OTHER),
        );
    }
    m
}

#[test]
fn hfs_image() {
    let fs = open_fs();
    assert_eq!(fs.kind(), "hfs");
    let entries = fs.entries();
    assert!(entries.windows(2).all(|w| w[0].path < w[1].path));
    let tree = expected();
    for (path, (content, mtime)) in &tree {
        let e = entries
            .iter()
            .find(|e| &e.path == path)
            .unwrap_or_else(|| panic!("{path} missing"));
        assert_eq!(e.size, content.len() as u64, "size {path}");
        assert_eq!(
            sha256(&read_all(fs.as_ref(), path)),
            sha256(content),
            "content {path}"
        );
        assert_eq!(e.mtime, Some(*mtime), "mtime {path}");
        assert_eq!(e.btime, Some(*mtime), "btime {path}");
        // Classic HFS: local time of the writing computer, zone unknown.
        assert_eq!(
            flown6_image::local_time_names(e.local_times).as_deref(),
            Some("mtime,btime"),
            "local times {path}"
        );
        assert!(e.inode.is_some(), "inode {path}");
        assert!(e.deleted.is_none());
    }
    assert_eq!(sha256(&read_all(fs.as_ref(), "big.bin")), BIG_SHA256);
    for e in entries {
        assert!(
            tree.contains_key(&e.path) || e.path.starts_with("[deleted]/"),
            "unexpected file {}",
            e.path
        );
    }
    // Data and resource fork belong to the same file.
    let id = |p: &str| entries.iter().find(|e| e.path == p).unwrap().inode.clone();
    assert_eq!(id("forked.txt"), id("forked.txt:rsrc"));
    assert!(matches!(
        fs.open("does/not/exist"),
        Err(ImageError::NoSuchFile(_))
    ));
    // Allocation and data start
    let big = fs.allocated("big.bin").unwrap();
    assert!((300_000..=304_128).contains(&big), "big.bin {big}");
    let img = load("hfs");
    let off = fs.data_offset("hello.txt").unwrap() as usize;
    assert_eq!(&img[off..off + 16], b"Hello, Wombyte!\n");
    assert_eq!(fs.data_offset("empty.txt"), None);
}

#[test]
fn hfs_deleted_file() {
    let fs = open_fs();
    let path = "[deleted]/catalog/del/gone.txt";
    let e = fs
        .entries()
        .iter()
        .find(|e| e.path == path)
        .unwrap_or_else(|| panic!("{path} missing"));
    assert_eq!(e.deleted.as_deref(), Some("catalog"));
    assert_eq!(e.mtime, Some(T_OTHER));
    assert_eq!(
        read_all(fs.as_ref(), path),
        b"this file was deleted\n".repeat(50)
    );
    // Otherwise only files the script really deleted (filler.bin and gap fillers,
    // as far as their record is not yet overwritten); no old copies of live files.
    let del: Vec<&str> = fs
        .entries()
        .iter()
        .filter(|e| e.deleted.is_some())
        .map(|e| e.path.as_str())
        .collect();
    for p in &del {
        let ok = *p == path
            || *p == "[deleted]/catalog/filler.bin"
            || p.strip_prefix("[deleted]/catalog/holes/hole_")
                .and_then(|n| n.strip_suffix(".txt"))
                .and_then(|n| n.parse::<u32>().ok())
                .is_some_and(|n| n % 2 == 0);
        assert!(ok, "unexpected deleted file {p} in {del:?}");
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

#[test]
fn fuzz_hfs() {
    let iterations = std::env::var("FLOWN6_FUZZ_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(400usize);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let base = Arc::new(load("hfs"));
        let targets: Vec<usize> = (0..base.len() / 512)
            .filter(|&s| {
                let b = &base[s * 512..(s + 1) * 512];
                let uniform = b.iter().all(|&x| x == b[0]);
                let pattern = b
                    .windows(2)
                    .filter(|w| matches!(w[1].wrapping_sub(w[0]), 31 | 32))
                    .count()
                    > 400;
                !uniform && !pattern
            })
            .collect();
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ base.len() as u64);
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
        .unwrap_or_else(|_| panic!("hfs: fuzz run hangs or crashed"));
}

/// A leaf node freed by the B-tree (map bit 0) keeps its records: copy of the
/// leaf with `nested.txt` into a free node, file ID changed → deleted find with
/// path via the still existing parent folders.
#[test]
fn hfs_deleted_in_free_node() {
    let mut img = load("hfs");
    let be16 = |b: &[u8], o: usize| u16::from_be_bytes([b[o], b[o + 1]]) as usize;
    let mdb = 1024;
    let al_bl_st = be16(&img, mdb + 0x1C) * 512;
    let bs = u32::from_be_bytes(img[mdb + 0x14..mdb + 0x18].try_into().unwrap()) as usize;
    // Catalog nodes via the three extents in the MDB (512-byte nodes)
    let exts: Vec<(usize, usize)> = (0..3)
        .map(|i| {
            (
                be16(&img, mdb + 0x96 + 4 * i),
                be16(&img, mdb + 0x98 + 4 * i),
            )
        })
        .collect();
    let nodes = exts.iter().map(|e| e.1 * bs / 512).sum::<usize>();
    let node = |n: usize| {
        let mut n = n;
        for &(start, count) in &exts {
            let k = count * bs / 512;
            if n < k {
                return al_bl_st + start * bs + n * 512;
            }
            n -= k;
        }
        unreachable!()
    };
    let hdr = node(0);
    let map_off = hdr + be16(&img, hdr + 512 - 6);
    let used = |img: &[u8], n: usize| img[map_off + n / 8] & (0x80 >> (n % 8)) != 0;
    let leaf = (1..nodes)
        .find(|&n| {
            let b = &img[node(n)..node(n) + 512];
            used(&img, n) && b[8] == 0xFF && b.windows(10).any(|w| w == b"nested.txt")
        })
        .expect("leaf with nested.txt");
    let free = (1..nodes).find(|&n| !used(&img, n)).expect("free node");
    let copy = img[node(leaf)..node(leaf) + 512].to_vec();
    img[node(free)..node(free) + 512].copy_from_slice(&copy);
    let pos = copy.windows(10).position(|w| w == b"nested.txt").unwrap();
    // Name from key+7, data from (1+keyLen) rounded; filFlNum at data+20.
    let rec = pos - 7;
    let data = rec + (1 + copy[rec] as usize).next_multiple_of(2);
    let at = node(free) + data + 20;
    img[at..at + 4].copy_from_slice(&9999u32.to_be_bytes());
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img));
    let fs = probe(dev).unwrap().unwrap();
    let path = "[deleted]/catalog/dir1/dir2/nested.txt";
    let e = fs
        .entries()
        .iter()
        .find(|e| e.path == path)
        .unwrap_or_else(|| panic!("{path} missing"));
    assert_eq!(e.inode.as_deref(), Some("9999"));
    assert_eq!(read_all(fs.as_ref(), path), b"nested file\n");
    // The other (live) records of the copy do not appear twice (the
    // overwritten free node may itself have contained deleted data before).
    let before = open_fs();
    let known: Vec<&str> = before
        .entries()
        .iter()
        .filter(|e| e.deleted.is_some())
        .map(|e| e.path.as_str())
        .collect();
    for e in fs.entries().iter().filter(|e| e.deleted.is_some()) {
        assert!(
            e.path == path || known.contains(&e.path.as_str()),
            "{}",
            e.path
        );
    }
}
