//! Integration tests of the XFS reader against two self-made images (v5 and v4, see
//! `tests/data/fs/README.md` and `scripts/stage_xfs.sh`), plus fuzz-like negative tests.
//!
//! mkfs.xfs requires at least 300 MiB; gzip achieves at most ~1:1000 on zeros, so
//! the images are gzip-compressed twice (`*.img.gz.gz`). In the test they are held as a sparse
//! device in memory (only non-zero blocks).

#![allow(clippy::unwrap_used)]

use flate2::read::GzDecoder;
use flown6_image::fs::{FileSystem, probe};
use flown6_image::{BlockDevice, Entry};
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
const CHUNK: usize = 64 * 1024;

/// Sparse device: only blocks with content are kept in memory.
struct SparseDev {
    size: u64,
    chunks: Vec<Option<Arc<[u8]>>>,
}

impl SparseDev {
    fn chunk(&self, i: usize) -> Option<&[u8]> {
        self.chunks.get(i).and_then(|c| c.as_deref())
    }

    fn read(&self, off: u64, len: usize) -> Vec<u8> {
        let mut buf = vec![0u8; len];
        self.read_exact_at(off, &mut buf).unwrap();
        buf
    }

    /// Overwrites bytes (for specifically modified images).
    fn write(&mut self, mut off: u64, mut data: &[u8]) {
        while !data.is_empty() {
            let i = (off / CHUNK as u64) as usize;
            let rel = (off % CHUNK as u64) as usize;
            let n = data.len().min(CHUNK - rel);
            let c = self.chunks[i].get_or_insert_with(|| Arc::from(vec![0u8; CHUNK]));
            let mut v = c.to_vec();
            v[rel..rel + n].copy_from_slice(&data[..n]);
            *c = Arc::from(v);
            off += n as u64;
            data = &data[n..];
        }
    }
}

impl BlockDevice for SparseDev {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if offset >= self.size {
            return Ok(0);
        }
        let i = (offset / CHUNK as u64) as usize;
        let rel = (offset % CHUNK as u64) as usize;
        let n = buf
            .len()
            .min(CHUNK - rel)
            .min((self.size - offset) as usize);
        match self.chunk(i) {
            Some(c) => buf[..n].copy_from_slice(&c[rel..rel + n]),
            None => buf[..n].fill(0),
        }
        Ok(n)
    }
}

fn load(name: &str) -> SparseDev {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data/fs")
        .join(format!("{name}.img.gz.gz"));
    let f = std::fs::File::open(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    let mut r = GzDecoder::new(GzDecoder::new(f));
    let mut chunks = Vec::new();
    let mut size = 0u64;
    loop {
        let mut buf = vec![0u8; CHUNK];
        let mut got = 0;
        while got < CHUNK {
            let n = r.read(&mut buf[got..]).unwrap();
            if n == 0 {
                break;
            }
            got += n;
        }
        if got == 0 {
            break;
        }
        size += got as u64;
        chunks.push(buf.iter().any(|&b| b != 0).then(|| Arc::from(buf)));
        if got < CHUNK {
            break;
        }
    }
    SparseDev { size, chunks }
}

fn open_fs(name: &str) -> Box<dyn FileSystem> {
    let dev: Arc<dyn BlockDevice> = Arc::new(load(name));
    probe(dev)
        .unwrap_or_else(|e| panic!("{name}: {e}"))
        .expect("file system recognised")
}

fn read_all(fs: &dyn FileSystem, path: &str) -> Vec<u8> {
    let mut r = fs.open(path).unwrap_or_else(|e| panic!("open {path}: {e}"));
    let mut out = Vec::new();
    r.read_to_end(&mut out)
        .unwrap_or_else(|e| panic!("read {path}: {e}"));
    out
}

fn sha256(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

fn big() -> Vec<u8> {
    (0..300_000u32)
        .map(|i| ((i * 31) + (i >> 8)) as u8)
        .collect()
}

/// Content and mtime of the files from `scripts/make_tree.py` (without symlink) plus `far.bin`
/// and `frag/*` (`scripts/extras.py`; far.bin is checked separately).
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
    let a = (0..256usize)
        .flat_map(|i| (0..4096usize).map(move |k| (i * 7 + k) as u8))
        .collect();
    let b = (0..256usize)
        .flat_map(|i| (0..4096usize).map(move |k| (i * 13 + k * 3) as u8))
        .collect();
    m.insert("frag/a.bin".into(), (a, T_OTHER));
    m.insert("frag/b.bin".into(), (b, T_OTHER));
    m
}

/// Content of the deleted files (`stage_xfs.sh`).
fn pattern(n: usize, seed: usize) -> Vec<u8> {
    (0..n).map(|i| ((i * seed) + (i >> 9)) as u8).collect()
}

fn find<'a>(fs: &'a dyn FileSystem, path: &str) -> &'a Entry {
    fs.entries()
        .iter()
        .find(|e| e.path == path)
        .unwrap_or_else(|| panic!("{path} missing"))
}

fn check_tree(fs: &dyn FileSystem, btime: bool) {
    assert_eq!(fs.kind(), "xfs");
    let entries = fs.entries();
    assert!(entries.windows(2).all(|w| w[0].path < w[1].path));
    let tree = expected_tree();
    for (path, (content, mtime)) in &tree {
        let e = find(fs, path);
        assert_eq!(e.size, content.len() as u64, "size {path}");
        assert_eq!(
            sha256(&read_all(fs, path)),
            sha256(content),
            "content {path}"
        );
        assert_eq!(e.mtime, Some(*mtime), "mtime {path}");
        assert_eq!(e.btime.is_some(), btime, "btime {path}");
        assert!(e.inode.as_deref().unwrap().parse::<u64>().is_ok());
        assert!(e.deleted.is_none());
    }
    assert_eq!(sha256(&read_all(fs, "big.bin")), BIG_SHA256);
    // only regular files: no symlink, no directories
    assert!(entries.iter().all(|e| e.path != "link" && e.path != "dir1"));
    let live: Vec<_> = entries.iter().filter(|e| e.deleted.is_none()).collect();
    assert_eq!(live.len(), tree.len() + 1, "plus far.bin");
    // far.bin: 9 GiB + 4 KiB, sparse
    let e = find(fs, "far.bin");
    assert_eq!(e.size, (9 << 30) + 4096);
    let mut r = fs.open("far.bin").unwrap();
    let mut buf = vec![0u8; 4096];
    for (off, val) in [
        (0u64, 0x11u8),
        (5 << 20, 0x22),
        (13 << 20, 0x33),
        (9 << 30, 0x44),
    ] {
        r.seek(SeekFrom::Start(off)).unwrap();
        r.read_exact(&mut buf).unwrap();
        assert!(buf.iter().all(|&b| b == val), "far.bin at {off}");
        r.seek(SeekFrom::Start(off.saturating_sub(4096))).unwrap();
        r.read_exact(&mut buf).unwrap();
        assert!(off == 0 || buf.iter().all(|&b| b == 0), "hole before {off}");
    }
    assert_eq!(fs.allocated("far.bin"), Some(4 * 4096));
    assert_eq!(fs.allocated("sparse.bin"), Some(8 * 4096));
    assert_eq!(fs.allocated("big.bin"), Some(300_000));
    assert_eq!(fs.allocated("empty.txt"), Some(0));
    assert_eq!(fs.data_offset("empty.txt"), None);
    let off = fs.data_offset("hello.txt").unwrap();
    assert_eq!(off % 4096, 0);
}

fn check_deleted(fs: &dyn FileSystem, gone: &str) {
    let del: Vec<_> = fs
        .entries()
        .iter()
        .filter(|e| e.deleted.is_some())
        .collect();
    assert_eq!(del.len(), 2, "{del:?}");
    for (path, want) in [
        (
            "[deleted]/unalloc/many/deleted.bin",
            pattern(3 * 4096 + 100, 7),
        ),
        (gone, pattern(20000, 11)),
    ] {
        let e = find(fs, path);
        assert_eq!(e.deleted.as_deref(), Some("unalloc"));
        assert_eq!(e.size, want.len() as u64, "{path}");
        assert_eq!(read_all(fs, path), want, "{path}");
        assert!(e.mtime.is_some() && e.inode.is_some());
    }
}

/// Truncated image (second half missing): the volume says the image is truncated, and files
/// that drop out of the list because their inode lies beyond the end are counted.
#[test]
fn truncated_xfs_is_reported() {
    use flown6_image::ImageSource;
    let full = open_fs("xfs").entries().len();
    let mut dev = load("xfs");
    dev.size /= 2;
    let src =
        flown6_image::VolumeSource::open_with(Arc::new(dev), "raw", vec![], &probe).expect("opens");
    let sk = src.skipped();
    assert!(sk.iter().any(|w| w.contains("truncated image")), "{sk:?}");
    if src.entries().len() < full {
        assert!(sk.iter().any(|w| w.contains("skipped")), "{sk:?}");
    }
}

#[test]
fn xfs_v5_image() {
    let fs = open_fs("xfs");
    check_tree(fs.as_ref(), true);
    // Label and UUID as given to mkfs.xfs (`stage_xfs.sh`).
    let info = fs.volume_info();
    assert_eq!(info.label.as_deref(), Some("buddler"));
    assert_eq!(
        info.uuid.as_deref(),
        Some("01234567-89ab-cdef-0123-456789abcdef")
    );
    // Root is shortform: the name of gone.bin is lost on deletion.
    let gone = fs
        .entries()
        .iter()
        .find(|e| e.path.starts_with("[deleted]/unalloc/inode-"))
        .unwrap()
        .path
        .clone();
    check_deleted(fs.as_ref(), &gone);
}

#[test]
fn xfs_v4_image() {
    let fs = open_fs("xfs4");
    check_tree(fs.as_ref(), false);
    check_deleted(fs.as_ref(), "[deleted]/unalloc/gone.bin");
}

/// Older kernels leave the extent list in the freed inode. Reproduced: erase the log
/// (otherwise the log path would find the file) and write the extent of `gone.bin` back into the
/// literal area of the free inode.
#[test]
fn xfs_deleted_from_literal_area() {
    let mut dev = load("xfs");
    let sb = dev.read(0, 512);
    let be32 = |b: &[u8], o: usize| u32::from_be_bytes(b[o..o + 4].try_into().unwrap()) as u64;
    let be64 = |b: &[u8], o: usize| u64::from_be_bytes(b[o..o + 8].try_into().unwrap());
    let (agblocks, agblklog, inopblog) = (be32(&sb, 84), sb[124] as u32, sb[123] as u32);
    let fsb_byte = |fsb: u64| ((fsb >> agblklog) * agblocks + (fsb & ((1 << agblklog) - 1))) * 4096;
    // find gone.bin via the normal path
    let (ino, phys) = {
        let fs = probe(Arc::new(SparseDev {
            size: dev.size,
            chunks: dev.chunks.clone(),
        }))
        .unwrap()
        .unwrap();
        let e = fs
            .entries()
            .iter()
            .find(|e| e.path.starts_with("[deleted]/unalloc/inode-"))
            .unwrap();
        let ino: u64 = e.inode.as_deref().unwrap().parse().unwrap();
        (ino, fs.data_offset(&e.path).unwrap())
    };
    let log = fsb_byte(be64(&sb, 48));
    dev.write(log, &vec![0u8; (be32(&sb, 96) * 4096) as usize]);
    let without_log = probe(Arc::new(SparseDev {
        size: dev.size,
        chunks: dev.chunks.clone(),
    }))
    .unwrap()
    .unwrap();
    assert!(without_log.entries().iter().all(|e| e.deleted.is_none()));
    // Extent: offset 0, start block (AG 0), 5 blocks
    let agbno = phys / 4096;
    assert!(agbno < agblocks, "Testannahme: AG 0");
    let l0: u64 = agbno >> 43;
    let l1: u64 = (agbno << 21) | 5;
    let mut rec = l0.to_be_bytes().to_vec();
    rec.extend_from_slice(&l1.to_be_bytes());
    let ino_off = ((ino >> inopblog) * 4096) + (ino & ((1 << inopblog) - 1)) * 512;
    assert_eq!(&dev.read(ino_off, 2), b"IN");
    dev.write(ino_off + 176, &rec);
    let fs = probe(Arc::new(dev)).unwrap().unwrap();
    let path = format!("[deleted]/unalloc/inode-{ino}");
    let e = find(fs.as_ref(), &path);
    assert_eq!(e.size, 5 * 4096, "size from the extents");
    let data = read_all(fs.as_ref(), &path);
    assert_eq!(&data[..20000], &pattern(20000, 11)[..]);
}

struct Mutated {
    base: Arc<SparseDev>,
    len: u64,
    flips: Vec<(u64, u8)>,
}

impl BlockDevice for Mutated {
    fn size(&self) -> u64 {
        self.len
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if offset >= self.len {
            return Ok(0);
        }
        let want = buf.len().min((self.len - offset) as usize);
        let n = self.base.read_at(offset, &mut buf[..want])?;
        for &(p, v) in &self.flips {
            if p >= offset && p < offset + n as u64 {
                buf[(p - offset) as usize] ^= v;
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
        // Prefer metadata: only non-empty, non-uniform sectors without file patterns.
        let mut targets = Vec::new();
        for (i, c) in base.chunks.iter().enumerate() {
            let Some(c) = c else { continue };
            for s in 0..CHUNK / 512 {
                let b = &c[s * 512..(s + 1) * 512];
                let pattern = b
                    .windows(2)
                    .filter(|w| matches!(w[1].wrapping_sub(w[0]), 1 | 3 | 7 | 13 | 31 | 32))
                    .count()
                    > 400;
                if !b.iter().all(|&x| x == b[0]) && !pattern {
                    targets.push((i * CHUNK + s * 512) as u64);
                }
            }
        }
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ image.len() as u64);
        for frac in [0u64, 1, 2, 3, 5, 8, 13, 21, 34, 55, 89] {
            exercise(Arc::new(Mutated {
                base: base.clone(),
                len: base.size * frac / 100,
                flips: vec![],
            }));
        }
        for _ in 0..iterations {
            let n = 1 + (rng.next() % 16) as usize;
            let flips = (0..n)
                .map(|_| {
                    let s = targets[(rng.next() % targets.len() as u64) as usize];
                    (s + rng.next() % 512, 1u8 << (rng.next() % 8))
                })
                .collect();
            exercise(Arc::new(Mutated {
                base: base.clone(),
                len: base.size,
                flips,
            }));
        }
        let _ = tx.send(());
    });
    rx.recv_timeout(Duration::from_secs(600))
        .unwrap_or_else(|_| panic!("{image}: fuzz run hangs or crashed"));
}

fn fuzz_iters() -> usize {
    std::env::var("FLOWN6_FUZZ_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300)
}

#[test]
fn fuzz_xfs() {
    fuzz("xfs", fuzz_iters());
}

#[test]
fn fuzz_xfs4() {
    fuzz("xfs4", fuzz_iters());
}
