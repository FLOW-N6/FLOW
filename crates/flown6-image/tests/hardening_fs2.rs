//! Hardening against broken images: btrfs, XFS, F2FS, ISO 9660, UDF, SquashFS, EROFS, JFS,
//! ReiserFS, UFS, YAFFS2, VSS and carving. From the fixtures under `tests/data/fs`, damaged
//! versions are created with a fixed seed (truncation, bit flips, length/pointer fields set to 0,
//! u32::MAX, u64::MAX and self-references, zeroed and 0xFF ranges, copied blocks for
//! cycles). Expected: no panic, no giant allocation, finished within a few seconds.
//!
//! `FLOWN6_FUZZ_ITERS` sets the number of variants per image (default 60),
//! `FLOWN6_FUZZ_VERBOSE=1` reports each variant before the run (to narrow down an abort).

#![allow(clippy::unwrap_used)]

use flate2::read::GzDecoder;
use flown6_image::fs::{FileSystem, Snapshots, probe, probe_current};
use flown6_image::{BlockDevice, CarveOptions};
use std::alloc::{GlobalAlloc, Layout, System};
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

// ------------------------------------------------------------ Guard against giant allocations

/// Aborts on a single allocation above 512 MiB: from length fields, that is corruption.
struct Guard;

const MAX_ALLOC: usize = 512 << 20;

unsafe impl GlobalAlloc for Guard {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if l.size() > MAX_ALLOC {
            big_alloc(l.size());
        }
        unsafe { System.alloc(l) }
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        if l.size() > MAX_ALLOC {
            big_alloc(l.size());
        }
        unsafe { System.alloc_zeroed(l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        if n > MAX_ALLOC {
            big_alloc(n);
        }
        unsafe { System.realloc(p, l, n) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
}

fn big_alloc(n: usize) -> ! {
    use std::io::Write;
    let mut e = io::stderr().lock();
    let _ = writeln!(e, "RIESENALLOKATION: {n} Bytes");
    std::process::abort();
}

#[global_allocator]
static GUARD: Guard = Guard;

// ------------------------------------------------------------ Device with modifications

const CHUNK: usize = 64 * 1024;

/// Sparse base image (only blocks with content in memory).
struct Base {
    size: u64,
    chunks: Vec<Option<Arc<[u8]>>>,
}

impl Base {
    fn byte(&self, off: u64) -> u8 {
        let i = (off / CHUNK as u64) as usize;
        self.chunks
            .get(i)
            .and_then(|c| c.as_deref())
            .and_then(|c| c.get((off % CHUNK as u64) as usize).copied())
            .unwrap_or(0)
    }
}

fn load_reader(mut r: impl Read) -> Base {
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
        buf.truncate(got);
        chunks.push(buf.iter().any(|&b| b != 0).then(|| Arc::from(buf)));
        if got < CHUNK {
            break;
        }
    }
    Base { size, chunks }
}

fn load(name: &str) -> Arc<Base> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(name);
    let f = std::fs::File::open(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    Arc::new(if name.ends_with(".gz.gz") {
        load_reader(GzDecoder::new(GzDecoder::new(f)))
    } else if name.ends_with(".gz") {
        load_reader(GzDecoder::new(f))
    } else {
        load_reader(f)
    })
}

/// Base image + overwritten ranges, truncated to `len`.
struct Mutated {
    base: Arc<Base>,
    len: u64,
    patches: Vec<(u64, Vec<u8>)>,
}

impl BlockDevice for Mutated {
    fn size(&self) -> u64 {
        self.len
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if offset >= self.len {
            return Ok(0);
        }
        let i = (offset / CHUNK as u64) as usize;
        let rel = (offset % CHUNK as u64) as usize;
        let n = buf.len().min(CHUNK - rel).min((self.len - offset) as usize);
        match self.base.chunks.get(i).and_then(|c| c.as_deref()) {
            Some(c) => {
                let m = n.min(c.len().saturating_sub(rel));
                buf[..m].copy_from_slice(&c[rel..rel + m]);
                buf[m..n].fill(0);
            }
            None => buf[..n].fill(0),
        }
        let end = offset + n as u64;
        for (p, data) in &self.patches {
            let pe = p + data.len() as u64;
            if pe <= offset || *p >= end {
                continue;
            }
            let from = (*p).max(offset);
            let to = pe.min(end);
            buf[(from - offset) as usize..(to - offset) as usize]
                .copy_from_slice(&data[(from - p) as usize..(to - p) as usize]);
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
    fn below(&mut self, n: u64) -> u64 {
        if n == 0 { 0 } else { self.next() % n }
    }
}

/// 4 KiB blocks with content (metadata lives there), at most 20 000 (evenly distributed).
fn targets(base: &Base) -> Vec<u64> {
    let mut v: Vec<u64> = (0..base.size / 4096)
        .filter(|&b| {
            let i = (b * 4096 / CHUNK as u64) as usize;
            base.chunks.get(i).is_some_and(|c| c.is_some())
                && (0..4096).step_by(64).any(|k| base.byte(b * 4096 + k) != 0)
        })
        .map(|b| b * 4096)
        .collect();
    if v.is_empty() {
        v.push(0);
    }
    if v.len() > 20_000 {
        let step = v.len() / 20_000;
        v = v.into_iter().step_by(step).collect();
    }
    v
}

fn mutation(rng: &mut Rng, base: &Base, t: &[u64]) -> (u64, Vec<u8>) {
    let blk = t[rng.below(t.len() as u64) as usize];
    let at = blk + rng.below(4096);
    match rng.below(9) {
        0 | 1 => {
            let b = base.byte(at) ^ (1u8 << rng.below(8));
            (at, vec![b])
        }
        2 => {
            let v: u32 = match rng.below(5) {
                0 => 0,
                1 => u32::MAX,
                2 => 0x7FFF_FFFF,
                3 => 1,
                _ => rng.next() as u32,
            };
            (at & !3, v.to_le_bytes().to_vec())
        }
        3 => {
            let v: u32 = match rng.below(3) {
                0 => 0,
                1 => u32::MAX,
                _ => (blk / 4096) as u32,
            };
            (at & !3, v.to_be_bytes().to_vec())
        }
        4 => {
            // Self-reference in common units (byte, sector, block) or extreme value.
            let v: u64 = match rng.below(6) {
                0 => blk,
                1 => blk / 512,
                2 => blk / 2048,
                3 => blk / 4096,
                4 => u64::MAX,
                _ => 0,
            };
            let mut b = v.to_le_bytes().to_vec();
            if rng.below(2) == 0 {
                b = v.to_be_bytes().to_vec();
            }
            (at & !7, b)
        }
        5 => {
            let v: u16 = match rng.below(3) {
                0 => 0,
                1 => u16::MAX,
                _ => rng.next() as u16,
            };
            (at & !1, v.to_le_bytes().to_vec())
        }
        6 => {
            let n = 16 + rng.below(1024) as usize;
            let fill = if rng.below(2) == 0 { 0 } else { 0xFF };
            (at, vec![fill; n])
        }
        _ => {
            // Copy a whole block over another one: cycles in trees and chains.
            let src = t[rng.below(t.len() as u64) as usize];
            let mut b = vec![0u8; 4096];
            for (k, x) in b.iter_mut().enumerate() {
                *x = base.byte(src + k as u64);
            }
            (blk, b)
        }
    }
}

// ------------------------------------------------------------ Run

fn exercise_fs(fs: &dyn FileSystem) {
    let _ = fs.volume_info();
    let _ = fs.unallocated();
    let _ = fs.warnings();
    let mut budget: u64 = 32 << 20;
    let mut buf = vec![0u8; 65536];
    for e in fs.entries().iter().take(1000) {
        let _ = fs.allocated(&e.path);
        let _ = fs.data_offset(&e.path);
        let Ok(mut r) = fs.open(&e.path) else {
            continue;
        };
        let mut file_budget: u64 = 2 << 20;
        while file_budget > 0 && budget > 0 {
            match r.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    file_budget = file_budget.saturating_sub(n as u64);
                    budget = budget.saturating_sub(n as u64);
                }
            }
        }
        if budget == 0 {
            break;
        }
    }
}

/// Variants that could still be opened as a file system (coverage, for information only).
static OPENED: AtomicUsize = AtomicUsize::new(0);

fn exercise(dev: Arc<dyn BlockDevice>, vss: bool) {
    if let Ok(Some(fs)) = probe(dev.clone()) {
        OPENED.fetch_add(1, Ordering::Relaxed);
        exercise_fs(fs.as_ref());
    }
    if vss {
        let _ = probe_current(dev.clone()).map(|f| f.map(|f| f.entries().len()));
        if let Some(s) = Snapshots::read(dev) {
            for i in s.list().iter().take(4) {
                if let Ok(fs) = s.open(i.number) {
                    exercise_fs(fs.as_ref());
                }
            }
        }
    }
}

/// Time limit per variant.
const LIMIT: Duration = Duration::from_secs(20);

fn iterations() -> usize {
    std::env::var("FLOWN6_FUZZ_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60)
}

fn verbose() -> bool {
    std::env::var_os("FLOWN6_FUZZ_VERBOSE").is_some()
}

/// Runs a variant in its own thread; panic or timeout as error text.
fn run_case(name: &str, f: impl FnOnce() + Send + 'static) -> Option<String> {
    if verbose() {
        eprintln!("-> {name}");
    }
    let (tx, rx) = mpsc::channel();
    let t0 = Instant::now();
    std::thread::spawn(move || {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        let _ = tx.send(r.err().map(|e| {
            e.downcast_ref::<String>()
                .cloned()
                .or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_default()
        }));
    });
    match rx.recv_timeout(LIMIT) {
        Ok(None) => {
            let d = t0.elapsed();
            (d > Duration::from_secs(5)).then(|| format!("{name}: langsam ({d:?})"))
        }
        Ok(Some(msg)) => Some(format!("{name}: Panic: {msg}")),
        Err(_) => Some(format!("{name}: hangs (> {LIMIT:?})")),
    }
}

fn fuzz_image(file: &str, seed: u64, vss: bool) -> Vec<String> {
    let base = load(file);
    let t = targets(&base);
    let mut fails = Vec::new();
    for frac in [0u64, 1, 3, 7, 15, 31, 50, 75, 93, 99] {
        let dev = Mutated {
            base: base.clone(),
            len: base.size * frac / 100,
            patches: Vec::new(),
        };
        if let Some(f) = run_case(&format!("{file} truncated {frac}%"), move || {
            exercise(Arc::new(dev), vss)
        }) {
            fails.push(f);
        }
    }
    let mut rng = Rng(seed | 1);
    for it in 0..iterations() {
        let n = 1 + rng.below(12) as usize;
        let patches = (0..n).map(|_| mutation(&mut rng, &base, &t)).collect();
        let dev = Mutated {
            base: base.clone(),
            len: base.size,
            patches,
        };
        if let Some(f) = run_case(&format!("{file} Variante {it} (seed {seed})"), move || {
            exercise(Arc::new(dev), vss)
        }) {
            fails.push(f);
        }
    }
    if verbose() {
        eprintln!(
            "{file}: {} variants opened",
            OPENED.swap(0, Ordering::Relaxed)
        );
    }
    fails
}

fn fuzz_all(files: &[&str], vss: bool) {
    let mut fails = Vec::new();
    for (i, f) in files.iter().enumerate() {
        fails.extend(fuzz_image(
            f,
            0x9E37_79B9_7F4A_7C15 ^ (i as u64 * 0x1234_5679),
            vss,
        ));
    }
    assert!(
        fails.is_empty(),
        "{} errors:\n{}",
        fails.len(),
        fails.join("\n")
    );
}

#[test]
fn harden_btrfs() {
    fuzz_all(
        &[
            "tests/data/fs/btrfs.img.gz",
            "tests/data/fs/btrfs-log.img.gz",
        ],
        false,
    );
}

#[test]
fn harden_xfs() {
    fuzz_all(
        &[
            "tests/data/fs/xfs.img.gz.gz",
            "tests/data/fs/xfs4.img.gz.gz",
        ],
        false,
    );
}

#[test]
fn harden_f2fs() {
    fuzz_all(
        &[
            "tests/data/fs/f2fs.img.gz",
            "tests/data/fs/f2fs-deleted.img.gz",
            "tests/data/fs/f2fs-fsync.img.gz",
        ],
        false,
    );
}

#[test]
fn harden_iso9660() {
    fuzz_all(
        &[
            "tests/data/fs/iso_plain.img.gz",
            "tests/data/fs/iso_joliet.img.gz",
            "tests/data/fs/iso_rr.img.gz",
            "tests/data/fs/iso_rrj_boot.img.gz",
            "tests/data/fs/iso_multi.img.gz",
            "tests/data/fs/iso_hybrid.img.gz",
            "tests/data/fs/iso_zisofs.img.gz",
            "tests/data/optical/s1.iso.gz",
        ],
        false,
    );
}

#[test]
fn harden_udf() {
    fuzz_all(
        &[
            "tests/data/fs/udf102.img.gz",
            "tests/data/fs/udf150.img.gz",
            "tests/data/fs/udf201.img.gz",
            "tests/data/fs/udf250.img.gz",
            "tests/data/fs/udf260.img.gz",
            "tests/data/fs/udfvat150.img.gz",
            "tests/data/fs/udfvat260.img.gz",
            "tests/data/fs/udf-bridge.img.gz",
            "tests/data/fs/udf-table.img.gz",
        ],
        false,
    );
}

#[test]
fn harden_squashfs() {
    fuzz_all(
        &[
            "tests/data/fs/squashfs-gzip.img.gz",
            "tests/data/fs/squashfs-lz4.img.gz",
            "tests/data/fs/squashfs-lzma.img.gz",
            "tests/data/fs/squashfs-lzo.img.gz",
            "tests/data/fs/squashfs-plain.img.gz",
            "tests/data/fs/squashfs-xz.img.gz",
            "tests/data/fs/squashfs-zstd.img.gz",
        ],
        false,
    );
}

#[test]
fn harden_erofs() {
    fuzz_all(
        &[
            "tests/data/fs/erofs-plain.img.gz",
            "tests/data/fs/erofs-chunked.img.gz",
            "tests/data/fs/erofs-dedupe.img.gz",
            "tests/data/fs/erofs-deflate.img.gz",
            "tests/data/fs/erofs-frag.img.gz",
            "tests/data/fs/erofs-lz4.img.gz",
            "tests/data/fs/erofs-lz4hc.img.gz",
            "tests/data/fs/erofs-lzma.img.gz",
            "tests/data/fs/erofs-zstd.img.gz",
        ],
        false,
    );
}

#[test]
fn harden_jfs_reiserfs() {
    fuzz_all(
        &[
            "tests/data/fs/jfs.img.gz",
            "tests/data/fs/reiserfs.img.gz",
            "tests/data/fs/reiserfs35.img.gz",
        ],
        false,
    );
}

#[test]
fn harden_ufs() {
    fuzz_all(
        &[
            "tests/data/fs/ufs1.img.gz",
            "tests/data/fs/ufs2.img.gz",
            "tests/data/fs/ufs2-be.img.gz",
        ],
        false,
    );
}

#[test]
fn harden_yaffs2() {
    fuzz_all(
        &[
            "tests/data/fs/yaffs2.img.gz",
            "tests/data/fs/yaffs2-inband.img.gz",
        ],
        false,
    );
}

#[test]
fn harden_vss() {
    fuzz_all(
        &[
            "tests/data/fs/ntfs-vss1.img.gz",
            "tests/data/fs/ntfs-vss2.img.gz",
        ],
        true,
    );
}

// ------------------------------------------------------------ Carving

/// Headers of all formats that carving knows, with arbitrary following bytes.
const HEADS: &[&[u8]] = &[
    b"\xFF\xD8\xFF\xE0\x00\x10JFIF\x00",
    b"\xFF\xD8\xFF\xDB\xFF\xFF",
    b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR",
    b"\x89PNG\r\n\x1a\n\xFF\xFF\xFF\xFFIHDR",
    b"GIF89a\x40\x00\x40\x00",
    b"BM\xFF\xFF\xFF\xFF\x00\x00\x00\x00\x36\x00\x00\x00\x28\x00",
    b"RIFF\xFF\xFF\xFF\xFFWEBP",
    b"RIFF\xFF\xFF\xFF\x7FAVI LIST",
    b"RIFF\x00\x00\x00\x00WAVE",
    b"Rar!\x1a\x07\x00",
    b"Rar!\x1a\x07\x01\x00",
    b"7z\xBC\xAF\x27\x1C\x00\x04",
    b"\x1A\x45\xDF\xA3\x9F\x42\x86\x81\x01",
    b"\x1A\x45\xDF\xA3\x01\xFF\xFF\xFF\xFF\xFF\xFF\xFF",
    b"ElfFile\x00",
    b"regf",
    b"%PDF-1.7\n",
    b"PK\x03\x04\x14\x00\x00\x00",
    b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1",
    b"{\\rtf1",
    b"SQLite format 3\x00",
    b"<<< Oracle VM VirtualBox Disk Image >>>\n",
    b"KDMV\x01\x00\x00\x00",
    b"vhdxfile",
    b"QFI\xFB\x00\x00\x00\x03",
    b"conectix",
    b"II*\x00\x08\x00\x00\x00",
    b"MM\x00*\x00\x00\x00\x08",
    b"\x00\x00\x00\x18ftypisom",
    b"\x00\x00\x00\x01ftypheic",
];

/// Device of garbage: at many block starts a header, followed by random data, extreme values or
/// repetitions of the header; random bytes over length fields so that absurd lengths arise.
fn garbage(seed: u64, size: usize, block: usize) -> Vec<u8> {
    let mut rng = Rng(seed | 1);
    let mut v = vec![0u8; size];
    for b in v.iter_mut() {
        *b = rng.next() as u8;
    }
    for blk in (0..size / block).map(|b| b * block) {
        match rng.below(4) {
            0 => continue,
            1 => {
                // Bytes 0xFF over the following bytes: maximum lengths.
                let end = (blk + 64).min(size);
                v[blk..end].fill(0xFF);
            }
            _ => {}
        }
        let h = HEADS[rng.below(HEADS.len() as u64) as usize];
        let end = (blk + h.len()).min(size);
        v[blk..end].copy_from_slice(&h[..end - blk]);
    }
    v
}

fn carve_dev(dev: &dyn BlockDevice, block: u32, fragments: bool) {
    let free = flown6_image::fs::FreeSpace::new(block, vec![(0, dev.size())], dev.size());
    let opts = CarveOptions {
        fragments,
        threads: 2,
        min_pixels: None,
    };
    let _ = flown6_image::carve::carve_full(dev, &free, &opts, &[], None, &mut |_, _| {});
}

#[test]
fn harden_carving_garbage() {
    let mut fails = Vec::new();
    for (i, &(block, size)) in [(512usize, 8usize << 20), (4096, 16 << 20), (512, 2 << 20)]
        .iter()
        .enumerate()
    {
        for fragments in [false, true] {
            let img = garbage(0xC0FFEE ^ i as u64, size, block);
            if let Some(f) = run_case(
                &format!("carving garbage {i} block {block} fragments={fragments}"),
                move || {
                    let dev = flown6_image::MemDevice(img);
                    carve_dev(&dev, block as u32, fragments);
                },
            ) {
                fails.push(f);
            }
        }
    }
    assert!(
        fails.is_empty(),
        "{} errors:\n{}",
        fails.len(),
        fails.join("\n")
    );
}

/// Real sample files of carving, several in a row and damaged.
#[test]
fn harden_carving_mutated() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/carve");
    let mut sample = Vec::new();
    let mut names: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        // Only sample files: no generator scripts, no `__pycache__` left by running them.
        .filter(|p| p.is_file())
        .filter(|p| !matches!(p.extension().and_then(|e| e.to_str()), Some("py" | "sh")))
        .collect();
    names.sort();
    for p in names {
        let mut b = std::fs::read(&p).unwrap();
        b.resize(b.len().div_ceil(512) * 512, 0);
        sample.extend(b);
    }
    let base = Arc::new(load_reader(&sample[..]));
    let t: Vec<u64> = (0..sample.len() as u64 / 512).map(|b| b * 512).collect();
    let mut rng = Rng(0xDEAD_BEEF);
    let mut fails = Vec::new();
    for it in 0..iterations() {
        let n = 1 + rng.below(24) as usize;
        let patches: Vec<_> = (0..n)
            .map(|_| {
                let (mut at, d) = mutation(&mut rng, &base, &t);
                at = at.min(base.size.saturating_sub(d.len() as u64));
                (at, d)
            })
            .collect();
        let dev = Mutated {
            base: base.clone(),
            len: base.size - rng.below(base.size / 4),
            patches,
        };
        let fragments = it % 2 == 0;
        if let Some(f) = run_case(&format!("carving variant {it}"), move || {
            carve_dev(&dev, 512, fragments)
        }) {
            fails.push(f);
        }
    }
    assert!(
        fails.is_empty(),
        "{} errors:\n{}",
        fails.len(),
        fails.join("\n")
    );
}

// ------------------------------------------------------------ Decompressors (public)

#[test]
fn harden_mscomp() {
    use flown6_image::fs::mscomp::{lzx, xpress_huffman, xpress_plain};
    let mut rng = Rng(0x5EED);
    let t0 = Instant::now();
    for it in 0..3000u64 {
        let len = rng.below(4096) as usize;
        let mut inp: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
        if it % 3 == 0 {
            // Lots of 0xFF/0x00: long matches, extreme lengths.
            for b in inp.iter_mut().step_by(2) {
                *b = if it % 2 == 0 { 0xFF } else { 0 };
            }
        }
        let out_len = match it % 4 {
            0 => 0,
            1 => 65536,
            2 => rng.below(1 << 20) as usize,
            _ => 4096,
        };
        for r in [
            lzx(&inp, out_len),
            xpress_plain(&inp, out_len),
            xpress_huffman(&inp, out_len),
        ]
        .into_iter()
        .flatten()
        {
            assert!(r.len() <= out_len, "output larger than specified");
        }
    }
    assert!(t0.elapsed() < Duration::from_secs(60), "zu langsam");
}

/// Run time per format on garbage (only for narrowing down, `--ignored`).
#[test]
#[ignore]
fn carving_profile() {
    for (k, h) in HEADS.iter().enumerate() {
        let mut rng = Rng(0xABC ^ k as u64);
        let size = 4usize << 20;
        let mut v: Vec<u8> = (0..size).map(|_| rng.next() as u8).collect();
        for blk in (0..size / 512).map(|b| b * 512) {
            if rng.below(2) == 0 {
                v[blk..blk + 64].fill(0xFF);
            }
            v[blk..blk + h.len()].copy_from_slice(h);
        }
        let t0 = Instant::now();
        let dev = flown6_image::MemDevice(v);
        carve_dev(&dev, 512, true);
        eprintln!(
            "{k:2} {:?}: {:?}",
            String::from_utf8_lossy(&h[..h.len().min(8)]),
            t0.elapsed()
        );
    }
}

/// VSS passes on the notes of the NTFS (current state and shadow copies), without
/// repetitions: an MFT entry with a broken fixup appears in the run report.
#[test]
fn vss_forwards_ntfs_warnings() {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/fs/ntfs-vss1.img.gz");
    let mut img = Vec::new();
    GzDecoder::new(std::fs::File::open(p).unwrap())
        .read_to_end(&mut img)
        .unwrap();
    // MFT entries (1 KiB, signature FILE); user files start at no. 40.
    let recs: Vec<usize> = (0..img.len() / 1024)
        .map(|i| i * 1024)
        .filter(|&o| img[o..o + 4] == *b"FILE")
        .collect();
    assert!(recs.len() > 45, "too few MFT entries");
    let at = recs[42];
    // End of the first sector no longer matches the update sequence number.
    img[at + 510] ^= 0x5A;
    let dev: Arc<dyn BlockDevice> = Arc::new(flown6_image::MemDevice(img));
    assert!(Snapshots::read(dev.clone()).is_some(), "no shadow copies");
    let plain = probe_current(dev.clone()).unwrap().unwrap().warnings();
    assert!(
        plain.iter().any(|w| w.contains("fixup")),
        "NTFS does not report the damage: {plain:?}"
    );
    let w = probe(dev).unwrap().unwrap().warnings();
    for x in &plain {
        assert!(w.contains(x), "missing: {x} in {w:?}");
    }
    let mut d = w.clone();
    d.sort();
    d.dedup();
    assert_eq!(d.len(), w.len(), "duplicate notes: {w:?}");
    assert!(w.len() <= 100);
}
