//! Integration tests of the UDF reader against small self-made images
//! (`tests/data/fs/scripts/stage_udf.sh`, see `tests/data/fs/README.md`), plus fuzz-like
//! negative tests (truncation, bit flips: only errors, never a panic or hang).
//! Helpers taken from `tests/fs_images.rs`.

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

const T_HELLO: i64 = 1_614_834_366; // 2021-03-04T05:06:06Z
const T_OTHER: i64 = 1_600_000_000; // 2020-09-13T12:26:40Z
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

fn open_img(img: Vec<u8>) -> Box<dyn FileSystem> {
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img));
    probe(dev).unwrap().expect("file system recognised")
}

fn open_fs(name: &str) -> Box<dyn FileSystem> {
    open_img(load(name))
}

fn big() -> Vec<u8> {
    (0..300_000u32)
        .map(|i| ((i * 31) + (i >> 8)) as u8)
        .collect()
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

/// Checks the standard tree; `extra` = further allowed paths, `btime` = extended file entries.
fn check_tree(img: &str, fs: &dyn FileSystem, extra: &[&str], btime: bool) {
    assert_eq!(fs.kind(), "udf", "{img}");
    let entries = fs.entries();
    assert!(
        entries.windows(2).all(|w| w[0].path < w[1].path),
        "{img}: sorted and unique"
    );
    let tree = expected_tree();
    for (path, (content, mtime)) in &tree {
        let e = entries
            .iter()
            .find(|e| &e.path == path)
            .unwrap_or_else(|| panic!("{img}: {path} missing"));
        assert_eq!(e.size, content.len() as u64, "{img}: size {path}");
        assert_eq!(
            sha256(&read_all(fs, path)),
            sha256(content),
            "{img}: content {path}"
        );
        assert_eq!(e.mtime, Some(*mtime), "{img}: mtime {path}");
        assert!(
            e.atime.is_some() && e.ctime.is_some(),
            "{img}: Zeiten {path}"
        );
        assert_eq!(e.btime.is_some(), btime, "{img}: btime {path}");
        assert!(e.inode.is_some(), "{img}: inode {path}");
        assert!(e.deleted.is_none(), "{img}: {path}");
    }
    assert_eq!(sha256(&read_all(fs, "big.bin")), BIG_SHA256, "{img}");
    for e in entries {
        assert!(
            tree.contains_key(&e.path) || extra.contains(&e.path.as_str()),
            "{img}: unexpected file {}",
            e.path
        );
        assert_eq!(
            flown6_image::normalize_path(&e.path).as_deref(),
            Some(e.path.as_str()),
            "{img}: path"
        );
    }
    assert!(matches!(
        fs.open("does/not/exist"),
        Err(ImageError::NoSuchFile(_))
    ));
    assert_eq!(fs.allocated("big.bin"), Some(300_000), "{img}");
    assert_eq!(fs.allocated("empty.txt"), Some(0), "{img}");
    assert_eq!(fs.data_offset("empty.txt"), None, "{img}");
    assert!(fs.data_offset("big.bin").is_some(), "{img}");
    assert_eq!(fs.allocated("does/not/exist"), None, "{img}");
}

/// Linux driver: sparse.bin with 8 recorded extents of 4096 bytes, the rest holes.
fn check_sparse(img: &str, fs: &dyn FileSystem) {
    assert_eq!(fs.allocated("sparse.bin"), Some(8 * 4096), "{img}");
}

#[test]
fn udf102_512_byte_blocks() {
    let fs = open_fs("udf102");
    check_tree("udf102", fs.as_ref(), &[], false);
    check_sparse("udf102", fs.as_ref());
}

#[test]
fn udf150_sparable() {
    let fs = open_fs("udf150");
    // mkudffs creates the file "Non-Allocatable Space" on CD-RW (UDF 1.50, 2.3.13).
    check_tree("udf150", fs.as_ref(), &["Non-Allocatable Space"], false);
    check_sparse("udf150", fs.as_ref());
}

#[test]
fn udf201_strategy4096_and_deleted() {
    let fs = open_fs("udf201");
    let gone = "[deleted]/deleted/gone.txt";
    check_tree("udf201", fs.as_ref(), &[gone], true);
    check_sparse("udf201", fs.as_ref());
    let e = fs.entries().iter().find(|e| e.path == gone).unwrap();
    assert_eq!(e.deleted.as_deref(), Some("deleted"));
    assert_eq!(e.mtime, Some(T_OTHER));
    assert_eq!(read_all(fs.as_ref(), gone), b"this file was deleted\n");
    // The Linux driver sets the size of a deleted directory to 0 immediately:
    // trash/sub/inner.bin is no longer reachable and does not appear.
    assert!(!fs.entries().iter().any(|e| e.path.contains("inner.bin")));
}

/// Main VDS and anchor at sector 256 destroyed → anchor at the end and reserve VDS.
#[test]
fn reserve_vds_and_backup_anchor() {
    let mut img = load("udf201");
    let av = 256 * 2048;
    let len = u32::from_le_bytes(img[av + 16..av + 20].try_into().unwrap()) as usize;
    let loc = u32::from_le_bytes(img[av + 20..av + 24].try_into().unwrap()) as usize;
    let res = u32::from_le_bytes(img[av + 28..av + 32].try_into().unwrap()) as usize;
    assert_ne!(loc, res);
    img[loc * 2048..loc * 2048 + len].fill(0);
    img[av..av + 2048].fill(0);
    let fs = open_img(img);
    check_tree("udf201", fs.as_ref(), &["[deleted]/deleted/gone.txt"], true);
}

#[test]
fn udf250_metadata_partition() {
    let fs = open_fs("udf250");
    check_tree("udf250", fs.as_ref(), &[], true);
    check_sparse("udf250", fs.as_ref());
}

#[test]
fn udf260_metadata_partition_4k() {
    let fs = open_fs("udf260");
    check_tree("udf260", fs.as_ref(), &[], true);
    check_sparse("udf260", fs.as_ref());
}

/// Blocks (size `bs`) with an extended file entry of file type `ft`.
fn efe_blocks(img: &[u8], bs: usize, ft: u8) -> Vec<usize> {
    (0..img.len() / bs)
        .filter(|&b| img[b * bs..b * bs + 2] == [0x0A, 0x01] && img[b * bs + 27] == ft)
        .collect()
}

#[test]
fn metadata_mirror_fallback() {
    for (name, bs) in [("udf250", 2048usize), ("udf260", 4096)] {
        let base = load(name);
        let main = efe_blocks(&base, bs, 250);
        let mirror = efe_blocks(&base, bs, 251);
        assert_eq!((main.len(), mirror.len()), (1, 1), "{name}");
        // metadata file destroyed → mirror
        let mut img = base.clone();
        img[main[0] * bs..(main[0] + 1) * bs].fill(0);
        let fs = open_img(img);
        check_tree(name, fs.as_ref(), &[], true);
        // both destroyed → error instead of an empty tree
        let mut img = base;
        img[main[0] * bs..(main[0] + 1) * bs].fill(0);
        img[mirror[0] * bs..(mirror[0] + 1) * bs].fill(0);
        let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img));
        assert!(probe(dev).is_err(), "{name}");
    }
}

#[test]
fn vat_with_history() {
    let a: &[u8] = b"first version of a\n";
    let b1: Vec<u8> = (0..5000u32).map(|i| (i * 7) as u8).collect();
    let b2: Vec<u8> = (0..6000u32).map(|i| (i * 11 + 3) as u8).collect();
    for name in ["udfvat150", "udfvat201", "udfvat260"] {
        let fs = open_fs(name);
        assert_eq!(fs.kind(), "udf");
        let got: Vec<(&str, Option<&str>, u64, Option<i64>)> = fs
            .entries()
            .iter()
            .map(|e| (e.path.as_str(), e.deleted.as_deref(), e.size, e.mtime))
            .collect();
        assert_eq!(
            got,
            [
                (
                    "[deleted]/vat-50/a.txt",
                    Some("vat-50"),
                    19,
                    Some(1_610_000_000)
                ),
                (
                    "[deleted]/vat-50/b.bin",
                    Some("vat-50"),
                    5000,
                    Some(1_610_000_100)
                ),
                ("b.bin", None, 6000, Some(1_620_000_000)),
                ("c.txt", None, 11, Some(1_620_000_100)),
            ],
            "{name}"
        );
        assert_eq!(read_all(fs.as_ref(), "[deleted]/vat-50/a.txt"), a, "{name}");
        assert_eq!(
            read_all(fs.as_ref(), "[deleted]/vat-50/b.bin"),
            b1,
            "{name}"
        );
        assert_eq!(read_all(fs.as_ref(), "b.bin"), b2, "{name}");
        assert_eq!(read_all(fs.as_ref(), "c.txt"), b"third file\n", "{name}");
        // Data areas lie behind the first VAT (block 299) in physical space.
        assert!(fs.data_offset("b.bin").unwrap() > 300 * 2048, "{name}");
    }
}

/// Extent (byte offset) of a file in the ISO 9660 root directory (only for this test).
fn iso_root_extent(img: &[u8], name: &str) -> Option<u64> {
    let pvd = &img[16 * 2048..17 * 2048];
    assert_eq!(&pvd[1..6], b"CD001");
    let root = &pvd[156..190];
    let loc = u32::from_le_bytes(root[2..6].try_into().unwrap()) as usize;
    let len = u32::from_le_bytes(root[10..14].try_into().unwrap()) as usize;
    let dir = &img[loc * 2048..loc * 2048 + len];
    let mut off = 0;
    while off < dir.len() {
        let rl = dir[off] as usize;
        if rl == 0 {
            off = (off / 2048 + 1) * 2048;
            continue;
        }
        let r = &dir[off..off + rl];
        let n = r[32] as usize;
        let id = std::str::from_utf8(&r[33..33 + n]).unwrap_or("");
        if id.split(';').next() == Some(name) {
            return Some(u32::from_le_bytes(r[2..6].try_into().unwrap()) as u64 * 2048);
        }
        off += rl;
    }
    None
}

#[test]
fn bridge_disc() {
    let img = load("udf-bridge");
    let fs = open_img(img.clone());
    // The placeholder ISO reader of this copy recognises nothing: only UDF. With the ISO 9660 reader
    // optical.rs returns `udf,iso9660`.
    assert!(["udf", "udf,iso9660"].contains(&fs.kind()));
    let mut tree = expected_tree();
    tree.remove("sparse.bin");
    let entries = fs.entries();
    for (path, (content, mtime)) in &tree {
        let e = entries.iter().find(|e| &e.path == path).unwrap();
        assert_eq!(e.mtime, Some(*mtime), "{path}");
        assert_eq!(
            sha256(&read_all(fs.as_ref(), path)),
            sha256(content),
            "{path}"
        );
    }
    // genisoimage writes sparse.bin out completely
    assert_eq!(fs.allocated("sparse.bin"), Some(1_050_000));
    // UDF and ISO 9660 point to the same data (cross-check in optical.rs).
    for (udf, iso) in [("hello.txt", "HELLO.TXT"), ("big.bin", "BIG.BIN")] {
        assert_eq!(fs.data_offset(udf), iso_root_extent(&img, iso), "{udf}");
    }
}

// --- Fuzz-like negative tests -------------------------------------------------------------

/// Device with overlay (flipped bytes) and truncation, without copying the image.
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

/// Reads all files (bounded); errors are allowed, panics are not.
fn exercise(dev: Arc<dyn BlockDevice>) {
    let Ok(Some(fs)) = probe(dev) else { return };
    let _ = fs.unallocated();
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

fn fuzz(image: &'static str, iterations: usize) {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let base = Arc::new(load(image));
        // Prefer metadata: skip empty and uniform sectors as well as the big.bin pattern.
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
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ image.len() as u64);
        for frac in [0usize, 1, 2, 3, 5, 8, 13, 21, 34, 55, 89, 99] {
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

macro_rules! fuzz_tests {
    ($($name:ident: $img:literal,)*) => {
        $(
            #[test]
            fn $name() {
                // FLOWN6_FUZZ_ITERS allows longer runs (e.g. 20000 in release mode).
                let n = std::env::var("FLOWN6_FUZZ_ITERS").ok().and_then(|v| v.parse().ok()).unwrap_or(400);
                fuzz($img, n);
            }
        )*
    };
}

fuzz_tests! {
    fuzz_udf102: "udf102",
    fuzz_udf150: "udf150",
    fuzz_udf201: "udf201",
    fuzz_udf250: "udf250",
    fuzz_udf260: "udf260",
    fuzz_udfvat150: "udfvat150",
    fuzz_udfvat201: "udfvat201",
    fuzz_udf_bridge: "udf-bridge",
}

fn crc16(data: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn tag_sum(t: &[u8]) -> u8 {
    t[..16]
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != 4)
        .fold(0u8, |s, (_, b)| s.wrapping_add(*b))
}

/// Bit flips in descriptors with recalculated CRC and tag checksum – so the
/// errors reach the parsers instead of only the tag check.
#[test]
fn fuzz_resealed() {
    let n = std::env::var("FLOWN6_FUZZ_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300usize);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for image in [
            "udf102",
            "udf150",
            "udf201",
            "udf250",
            "udfvat201",
            "udfvat150",
        ] {
            let base = load(image);
            // (offset, CRC length) of all valid descriptors on 4-byte boundaries
            let descs: Vec<(usize, usize)> = (0..base.len().saturating_sub(16) / 4)
                .map(|i| i * 4)
                .filter(|&o| {
                    let t = &base[o..o + 16];
                    let id = u16::from_le_bytes([t[0], t[1]]);
                    let cl = u16::from_le_bytes([t[10], t[11]]) as usize;
                    ((1..=9).contains(&id) || (256..=266).contains(&id))
                        && t.iter().any(|&b| b != 0)
                        && tag_sum(t) == t[4]
                        && o + 16 + cl <= base.len()
                        && crc16(&base[o + 16..o + 16 + cl]) == u16::from_le_bytes([t[8], t[9]])
                })
                .map(|o| (o, u16::from_le_bytes([base[o + 10], base[o + 11]]) as usize))
                .collect();
            assert!(descs.len() > 20, "{image}: {} Descriptoren", descs.len());
            let mut rng = Rng(0xA9F5_0123_4567_89AB ^ base.len() as u64);
            for _ in 0..n {
                let mut img = base.clone();
                for _ in 0..1 + rng.next() % 3 {
                    let (o, cl) = descs[(rng.next() % descs.len() as u64) as usize];
                    let span = 16 + cl.max(1);
                    let p = o + (rng.next() % span as u64) as usize;
                    img[p] ^= 1 << (rng.next() % 8);
                    let cl = u16::from_le_bytes([img[o + 10], img[o + 11]]) as usize;
                    if o + 16 + cl <= img.len() {
                        let c = crc16(&img[o + 16..o + 16 + cl]).to_le_bytes();
                        img[o + 8..o + 10].copy_from_slice(&c);
                    }
                    img[o + 4] = tag_sum(&img[o..o + 16]);
                }
                exercise(Arc::new(MemDevice(img)));
            }
        }
        let _ = tx.send(());
    });
    rx.recv_timeout(Duration::from_secs(900))
        .unwrap_or_else(|_| panic!("udf: fuzz run hangs or crashed"));
}

/// Bridge disc with both readers (ADR 0026): UDF is the main tree, ISO 9660 returns nothing twice.
#[test]
fn bridge_with_iso_reader_has_no_duplicates() {
    let raw = {
        let p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data/fs/udf-bridge.img.gz");
        let mut v = Vec::new();
        flate2::read::GzDecoder::new(std::fs::File::open(p).unwrap())
            .read_to_end(&mut v)
            .unwrap();
        v
    };
    let dev: std::sync::Arc<dyn flown6_image::BlockDevice> =
        std::sync::Arc::new(flown6_image::MemDevice(raw));
    let fs = flown6_image::fs::probe(dev).unwrap().unwrap();
    assert_eq!(fs.kind(), "udf,iso9660");
    let extra: Vec<&str> = fs
        .entries()
        .iter()
        .map(|e| e.path.as_str())
        .filter(|p| p.starts_with('['))
        .collect();
    assert!(extra.is_empty(), "{extra:?}");
    assert!(fs.entries().iter().any(|e| e.path == "hello.txt"));
}
