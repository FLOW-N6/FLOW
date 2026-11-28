//! ISO 9660 with Joliet, Rock Ridge, zisofs, El Torito, multisession and hybrid MBR against
//! images from xorriso/genisoimage (`tests/data/fs/scripts/stage_iso.sh`), plus fuzz tests.

#![allow(clippy::unwrap_used)]

use flate2::read::GzDecoder;
use flown6_image::fs::{FileSystem, probe};
use flown6_image::{BlockDevice, ImageSource, MemDevice, VolumeSource};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

const T_HELLO: i64 = 1_614_834_366;
const T_OTHER: i64 = 1_600_000_000;
const UNICODE: &str = "\u{fc}n\u{ef}c\u{f6}d\u{e9}-\u{6587}\u{4ef6}.txt";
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

fn open_dev(dev: Arc<dyn BlockDevice>) -> Box<dyn FileSystem> {
    let fs = probe(dev).unwrap().expect("ISO recognised");
    assert_eq!(fs.kind(), "iso9660");
    let e = fs.entries();
    assert!(e.windows(2).all(|w| w[0].path < w[1].path), "sortiert");
    for x in e {
        assert_eq!(
            flown6_image::normalize_path(&x.path).as_deref(),
            Some(x.path.as_str())
        );
    }
    fs
}

fn open_fs(name: &str) -> Box<dyn FileSystem> {
    open_dev(Arc::new(MemDevice(load(name))))
}

fn big() -> Vec<u8> {
    (0..300_000u32)
        .map(|i| ((i * 31) + (i >> 8)) as u8)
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

/// Standard tree from `make_tree.py` (without symlink); ISO 9660 has no sparse files.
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
        UNICODE.into(),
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

/// Checks the standard tree; `extra` are further allowed paths (prefixes).
fn check_tree(
    fs: &dyn FileSystem,
    img: &str,
    tree: &BTreeMap<String, (Vec<u8>, i64)>,
    extra: &[&str],
) {
    let entries = fs.entries();
    for (path, (content, mtime)) in tree {
        let e = entries
            .iter()
            .find(|e| e.path == *path)
            .unwrap_or_else(|| panic!("{img}: {path} missing"));
        assert_eq!(e.size, content.len() as u64, "{img}: size {path}");
        assert_eq!(
            sha256(&read_all(fs, path)),
            sha256(content),
            "{img}: content {path}"
        );
        assert_eq!(e.mtime, Some(*mtime), "{img}: mtime {path}");
        assert!(e.inode.is_some(), "{img}: inode {path}");
        assert!(e.deleted.is_none());
        let off = fs.data_offset(path).unwrap();
        assert_eq!(
            off,
            e.inode.as_ref().unwrap().parse::<u64>().unwrap() * 2048
        );
    }
    for e in entries {
        assert!(
            tree.contains_key(&e.path) || extra.iter().any(|p| e.path.starts_with(p)),
            "{img}: unexpected file {}",
            e.path
        );
    }
    assert!(!entries.iter().any(|e| e.path == "link"), "{img}: Symlink");
    assert!(matches!(
        fs.open("does/not/exist"),
        Err(flown6_image::ImageError::NoSuchFile(_))
    ));
}

#[test]
fn plain_level1() {
    let fs = open_fs("iso_plain");
    let get = |p: &str| read_all(fs.as_ref(), p);
    assert_eq!(get("HELLO.TXT"), b"Hello, Wombyte!\n");
    assert_eq!(get("DIR1/DIR2/NESTED.TXT"), b"nested file\n");
    assert_eq!(sha256(&get("BIG.BIN")), BIG_SHA256);
    assert_eq!(get("SPARSE.BIN").len(), 1_050_000);
    assert!(get("EMPTY.TXT").is_empty());
    let hello = fs.entries().iter().find(|e| e.path == "HELLO.TXT").unwrap();
    assert_eq!(hello.mtime, Some(T_HELLO));
    let many = fs
        .entries()
        .iter()
        .filter(|e| e.path.starts_with("MANY/"))
        .count();
    assert_eq!(many, 150);
    assert_eq!(fs.entries().len(), 156);
    assert!(fs.entries().iter().all(|e| !e.path.starts_with('[')));
}

#[test]
fn joliet() {
    let fs = open_fs("iso_joliet");
    // Main tree Joliet; the ISO tree shows the same data and does not appear additionally.
    check_tree(fs.as_ref(), "iso_joliet", &expected_tree(), &[]);
}

#[test]
fn rock_ridge_hidden_and_relocated() {
    let fs = open_fs("iso_rr");
    let mut tree = expected_tree();
    tree.insert(
        "d1/d2/d3/d4/d5/d6/d7/d8/d9/deep.txt".into(),
        (b"deep\n".to_vec(), T_OTHER),
    );
    // hello.txt carries the "hidden" flag
    check_tree(fs.as_ref(), "iso_rr", &tree, &[]);
}

#[test]
fn rock_ridge_joliet_el_torito() {
    let fs = open_fs("iso_rrj_boot");
    let mut tree = expected_tree();
    tree.insert(
        "rronly.txt".into(),
        (b"only rock ridge\n".to_vec(), T_OTHER),
    );
    tree.insert(
        "[joliet]/jolietonly.txt".into(),
        (b"only joliet\n".to_vec(), T_OTHER),
    );
    let mut boot = vec![0xB0u8; 2048];
    boot.extend_from_slice(&[0xB1; 2048]);
    let mut floppy = vec![0xF1u8; 512];
    floppy.resize(1_474_560, 0);
    tree.insert("boot/boot.img".into(), (boot.clone(), T_OTHER));
    tree.insert("boot/floppy.img".into(), (floppy.clone(), T_OTHER));
    tree.insert("boot/efi.img".into(), (vec![0xE1; 8192], T_OTHER));
    check_tree(
        fs.as_ref(),
        "iso_rrj_boot",
        &tree,
        &["boot/boot.cat", "[boot]/"],
    );
    // Boot images: no-emulation with 4 virtual sectors, 1.44 MB floppy, EFI
    assert_eq!(read_all(fs.as_ref(), "[boot]/boot-1-x86.img"), boot[..2048]);
    assert_eq!(read_all(fs.as_ref(), "[boot]/boot-2-x86.img"), floppy);
    assert_eq!(
        read_all(fs.as_ref(), "[boot]/boot-3-efi.img"),
        vec![0xE1; 8192]
    );
    assert_eq!(
        fs.data_offset("[boot]/boot-1-x86.img"),
        fs.data_offset("boot/boot.img")
    );
    assert!(!fs.entries().iter().any(|e| e.path == "[joliet]/hello.txt"));
}

#[test]
fn zisofs() {
    let fs = open_fs("iso_zisofs");
    check_tree(fs.as_ref(), "iso_zisofs", &expected_tree(), &[]);
    // stored compressed, unpacked transparently
    let alloc = fs.allocated("sparse.bin").unwrap();
    assert!(alloc < 100_000, "sparse.bin allocated {alloc}");
    let mut r = fs.open("big.bin").unwrap();
    let mut b = [0u8; 8];
    r.seek(SeekFrom::Start(200_001)).unwrap();
    r.read_exact(&mut b).unwrap();
    assert_eq!(b, big()[200_001..200_009]);
}

fn check_multi(fs: &dyn FileSystem, img: &str, third: bool) {
    let mut tree = expected_tree();
    tree.remove("hello.txt");
    tree.insert(
        "dir1/dir2/nested.txt".into(),
        (b"nested file, second version\n".to_vec(), T_OTHER),
    );
    tree.insert(
        "added.txt".into(),
        (b"added in session 2\n".to_vec(), T_OTHER),
    );
    if third {
        tree.insert(
            "third.txt".into(),
            (b"added in session 3\n".to_vec(), T_OTHER),
        );
    }
    check_tree(fs, img, &tree, &["[deleted]/"]);
    let deleted: Vec<_> = fs
        .entries()
        .iter()
        .filter(|e| e.deleted.is_some())
        .collect();
    let names: Vec<&str> = deleted.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(
        names,
        [
            "[deleted]/session-1/dir1/dir2/nested.txt",
            "[deleted]/session-1/hello.txt"
        ],
        "{img}"
    );
    assert!(
        deleted
            .iter()
            .all(|e| e.deleted.as_deref() == Some("session-1"))
    );
    assert_eq!(
        read_all(fs, "[deleted]/session-1/hello.txt"),
        b"Hello, Wombyte!\n"
    );
    assert_eq!(deleted[1].mtime, Some(T_HELLO));
    assert_eq!(
        read_all(fs, "[deleted]/session-1/dir1/dir2/nested.txt"),
        b"nested file\n"
    );
}

#[test]
fn multisession_emulated_toc() {
    // xorriso -dev on a file: sessions from 32, sector 16 carries a copy of the last one.
    let fs = open_fs("iso_multi");
    check_multi(fs.as_ref(), "iso_multi", true);
}

#[test]
fn multisession_dd_with_gap() {
    // as read with dd from a CD: absolute LBAs, gap of 11 400 sectors
    let fs = open_fs("iso_multi_dd");
    check_multi(fs.as_ref(), "iso_multi_dd", false);
}

/// Device whose container knows the session starts (like cue/nrg/mds/cdi).
struct WithSessions(MemDevice, Vec<u64>);

impl BlockDevice for WithSessions {
    fn size(&self) -> u64 {
        self.0.size()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read_at(offset, buf)
    }
    fn session_starts(&self) -> Vec<u64> {
        self.1.clone()
    }
}

#[test]
fn multisession_from_container_toc() {
    let dev = WithSessions(MemDevice(load("iso_multi_dd")), vec![0, 12415]);
    check_multi(open_dev(Arc::new(dev)).as_ref(), "toc dd", false);
    let dev = WithSessions(MemDevice(load("iso_multi")), vec![32, 928, 992]);
    check_multi(open_dev(Arc::new(dev)).as_ref(), "toc emuliert", true);
    // only the first session known: state after session 1, nothing deleted
    let dev = WithSessions(MemDevice(load("iso_multi_dd")), vec![0]);
    let fs = open_dev(Arc::new(dev));
    check_tree(fs.as_ref(), "toc nur 1", &expected_tree(), &[]);
}

#[test]
fn hybrid_mbr_iso_wins() {
    let img = load("iso_hybrid");
    // real MBR partition table (ISO as partition 1, appended partition 2)
    assert_eq!(img[510..512], [0x55, 0xAA]);
    assert_ne!(img[446 + 16 + 4], 0, "partition 2 missing");
    let p = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("iso_hybrid.iso");
    std::fs::write(&p, &img).unwrap();
    let src = flown6_image::open_image(&p).unwrap();
    assert!(src.kind().contains("iso9660"), "{}", src.kind());
    assert!(src.entries().iter().all(|e| !e.path.starts_with("p1/")));
    let mut buf = Vec::new();
    src.open("hello.txt")
        .unwrap()
        .read_to_end(&mut buf)
        .unwrap();
    assert_eq!(buf, b"Hello, Wombyte!\n");
    assert_eq!(src.entries().len(), 156);
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img));
    let vs = VolumeSource::open(dev, "raw", vec![]).unwrap();
    assert!(vs.entry("big.bin").is_some());
}

// --- Fuzz-like negative tests (as in tests/fs_images.rs) -----------------------------------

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
    fuzz_iso_rrj_boot: "iso_rrj_boot",
    fuzz_iso_zisofs: "iso_zisofs",
    fuzz_iso_rr: "iso_rr",
    fuzz_iso_multi: "iso_multi",
}
