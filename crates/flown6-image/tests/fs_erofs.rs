//! EROFS reader against small images created with `mkfs.erofs` (uncompressed, chunk-based and
//! one per compression method, see `tests/data/fs/scripts/stage_erofs.sh`), plus fuzz tests.
//! Helpers as in `tests/fs_images.rs`.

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
    // x/ from `stage_erofs.sh`
    let text: Vec<u8> = (0..2000)
        .flat_map(|i| format!("line {i:05}: the quick brown fox\n").into_bytes())
        .take(50_001)
        .collect();
    let semi: Vec<u8> = rnd(20_000, 2).iter().map(|b| b & 3).collect();
    let mut dup = b"prefix!".to_vec();
    dup.extend_from_slice(&semi);
    for (name, data) in [
        ("x/random.bin", rnd(9_000, 1)),
        ("x/text.bin", text),
        ("x/semi.bin", semi),
        ("x/dup.bin", dup),
    ] {
        m.insert(name.into(), (data, T_OTHER));
    }
    m
}

/// xorshift32 bytes as in `stage_erofs.sh`.
fn rnd(n: usize, mut x: u32) -> Vec<u8> {
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect()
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

/// Checks the standard tree from `make_tree.py` completely (content, size, mtime, inode).
fn check(img: &str) -> Box<dyn FileSystem> {
    let fs = open_fs(img);
    assert_eq!(fs.kind(), "erofs");
    let entries = fs.entries();
    assert!(
        entries.windows(2).all(|w| w[0].path < w[1].path),
        "{img}: sortiert"
    );
    let tree = expected_tree();
    assert_eq!(entries.len(), tree.len(), "{img}: count (without symlink)");
    for (path, (content, mtime)) in &tree {
        let e = entries
            .iter()
            .find(|e| e.path == *path)
            .unwrap_or_else(|| panic!("{img}: {path} missing"));
        assert_eq!(e.size, content.len() as u64, "{img}: size {path}");
        assert_eq!(
            sha256(&read_all(fs.as_ref(), path)),
            sha256(content),
            "{img}: content {path}"
        );
        assert_eq!(e.mtime, Some(*mtime), "{img}: mtime {path}");
        assert!(e.inode.is_some(), "{img}: inode {path}");
        assert!(e.deleted.is_none());
    }
    assert_eq!(sha256(&read_all(fs.as_ref(), "big.bin")), BIG_SHA256);
    // Seek into the middle of a range and into the tail end
    let mut r = fs.open("big.bin").unwrap();
    let b = big();
    for off in [0u64, 131_071, 131_072, 299_990, 200_000] {
        r.seek(SeekFrom::Start(off)).unwrap();
        let mut buf = [0u8; 10];
        let n = r.read(&mut buf).unwrap();
        assert!(n > 0);
        assert_eq!(
            &buf[..n],
            &b[off as usize..off as usize + n],
            "{img}: big.bin @{off}"
        );
    }
    drop(r);
    let sparse = fs.allocated("sparse.bin").unwrap();
    // uncompressed EROFS has no holes (except chunk-based)
    assert!(sparse <= 1_050_000, "{img}: sparse.bin allocated {sparse}");
    assert!(fs.allocated("big.bin").is_some());
    assert!(matches!(fs.open("link"), Err(ImageError::NoSuchFile(_))));
    assert!(matches!(
        fs.open("does/not/exist"),
        Err(ImageError::NoSuchFile(_))
    ));
    fs
}

#[test]
fn erofs_plain() {
    let fs = check("erofs-plain");
    // uncompressed: data start known, content lies raw on the device
    let img = load("erofs-plain");
    for path in ["big.bin", "hello.txt", "dir1/dir2/nested.txt"] {
        let want = read_all(fs.as_ref(), path);
        let off = fs.data_offset(path).unwrap() as usize;
        assert_eq!(
            &img[off..off + want.len().min(4096)],
            &want[..want.len().min(4096)],
            "{path}"
        );
    }
}

#[test]
fn erofs_chunked() {
    let fs = check("erofs-chunked");
    // holes in sparse.bin are not allocated
    assert!(fs.allocated("sparse.bin").unwrap() <= 8 * 8192);
}

#[test]
fn erofs_lz4() {
    check("erofs-lz4");
}

#[test]
fn erofs_lz4hc_bigpcluster_ztailpacking() {
    check("erofs-lz4hc");
}

#[test]
fn erofs_lzma_ztailpacking() {
    check("erofs-lzma");
}

#[test]
fn erofs_deflate_legacy_indexes() {
    check("erofs-deflate");
}

#[test]
fn erofs_zstd_bigpcluster() {
    check("erofs-zstd");
}

/// Dedupe: dup.bin and semi.bin share pclusters (partial references).
#[test]
fn erofs_lz4_dedupe() {
    check("erofs-dedupe");
}

/// Fragments in the packed inode (whole files and tail ends) and "interlaced" uncompressed
/// pclusters.
#[test]
fn erofs_lz4hc_fragments_interlaced() {
    check("erofs-frag");
}

/// Unknown compression method in the map header: the list stays complete, only
/// opening this file reports `Unsupported`.
#[test]
fn erofs_unknown_algorithm_is_unsupported_per_file() {
    let mut img = load("erofs-lz4");
    let fs = open_fs("erofs-lz4");
    let n = fs.entries().len();
    let nid: usize = fs
        .entries()
        .iter()
        .find(|e| e.path == "big.bin")
        .unwrap()
        .inode
        .as_ref()
        .unwrap()
        .parse()
        .unwrap();
    drop(fs);
    let le16 = |b: &[u8], o: usize| u16::from_le_bytes([b[o], b[o + 1]]) as usize;
    let meta = u32::from_le_bytes(img[1024 + 40..1024 + 44].try_into().unwrap()) as usize * 4096;
    let off = meta + nid * 32;
    let fmt = le16(&img, off);
    assert_eq!((fmt >> 1) & 7, 3, "big.bin kompakt komprimiert");
    let isize = if fmt & 1 != 0 { 64 } else { 32 };
    let icount = le16(&img, off + 2);
    let xattr = if icount == 0 {
        0
    } else {
        12 + 4 * (icount - 1)
    };
    let hpos = (off + isize + xattr).next_multiple_of(8);
    img[hpos + 6] = 0x05; // HEAD1 method 5
    let fs = probe(Arc::new(MemDevice(img))).unwrap().unwrap();
    assert_eq!(fs.entries().len(), n);
    match fs.open("big.bin") {
        Err(ImageError::Unsupported(m)) => assert!(m.contains('5'), "{m}"),
        other => panic!("expected Unsupported, got {:?}", other.map(|_| ())),
    }
    assert_eq!(read_all(fs.as_ref(), "hello.txt"), b"Hello, Wombyte!\n");
}

/// EROFS is created read-only: no deleted files.
#[test]
fn erofs_has_no_deleted_files() {
    let fs = open_fs("erofs-lz4");
    assert!(fs.entries().iter().all(|e| e.deleted.is_none()));
}

// --- Fuzz ---------------------------------------------------------------------------------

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

fn fuzz(image: &'static str, iterations: usize) {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let base = Arc::new(load(image));
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ image.len() as u64);
        for frac in [0usize, 1, 2, 3, 5, 8, 13, 21, 34, 55, 89, 95, 99] {
            let len = base.len() * frac / 100;
            exercise(Arc::new(Mutated {
                base: base.clone(),
                len,
                flips: vec![],
            }));
        }
        // Prefer metadata: skip empty and uniform sectors as well as pattern data.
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
        for it in 0..iterations {
            let n = 1 + (rng.next() % 8) as usize;
            let flips = (0..n)
                .map(|_| {
                    let p = if it % 4 == 0 {
                        1024 + (rng.next() % 128) as usize
                    } else if it % 4 == 1 {
                        (rng.next() % base.len() as u64) as usize
                    } else {
                        targets[(rng.next() % targets.len() as u64) as usize] * 512
                            + (rng.next() % 512) as usize
                    };
                    (p, 1u8 << (rng.next() % 8))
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
                let n = std::env::var("FLOWN6_FUZZ_ITERS").ok().and_then(|v| v.parse().ok()).unwrap_or(300);
                fuzz($img, n);
            }
        )*
    };
}

fuzz_tests! {
    fuzz_erofs_plain: "erofs-plain",
    fuzz_erofs_chunked: "erofs-chunked",
    fuzz_erofs_lz4: "erofs-lz4",
    fuzz_erofs_lz4hc: "erofs-lz4hc",
    fuzz_erofs_lzma: "erofs-lzma",
    fuzz_erofs_deflate: "erofs-deflate",
    fuzz_erofs_zstd: "erofs-zstd",
    fuzz_erofs_dedupe: "erofs-dedupe",
    fuzz_erofs_frag: "erofs-frag",
}
