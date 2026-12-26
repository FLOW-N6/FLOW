//! Shadow copies (VSS) on NTFS (ADR 0028) against `tests/data/fs/ntfs-vss{1,2}.img.gz`
//! (`scripts/stage_ntfs_vss.sh`: three real states of an NTFS with mkntfs + ntfs-3g; the
//! VSS structures are written by `scripts/gen_vss.py` following the public format description).
//! This only checks agreement with our own generator, not with Windows.

#![allow(clippy::unwrap_used)]

use flate2::read::GzDecoder;
use flown6_image::fs::{FileSystem, probe};
use flown6_image::{Entry, MemDevice};
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::Duration;

const T: i64 = 1_600_000_000;
const T_EARLY: i64 = 1_614_834_366;
const BLOCK: usize = 16384;
const HEADER: usize = 0x1E00;

fn load(name: &str) -> Vec<u8> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data/fs")
        .join(name);
    let mut img = Vec::new();
    GzDecoder::new(std::fs::File::open(p).unwrap())
        .read_to_end(&mut img)
        .unwrap();
    img
}

fn open(img: Vec<u8>) -> Box<dyn FileSystem> {
    probe(Arc::new(MemDevice(img))).unwrap().unwrap()
}

fn read(fs: &dyn FileSystem, path: &str) -> Vec<u8> {
    let mut v = Vec::new();
    fs.open(path).unwrap().read_to_end(&mut v).unwrap();
    v
}

fn find<'a>(fs: &'a dyn FileSystem, path: &str) -> &'a Entry {
    fs.entries()
        .iter()
        .find(|e| e.path == path)
        .unwrap_or_else(|| panic!("{path} missing"))
}

/// Pattern of the test files (`pat` in `stage_ntfs_vss.sh`).
fn pat(n: u32, mul: u32, add: u32) -> Vec<u8> {
    (0..n).map(|i| (i * mul + add + (i >> 8)) as u8).collect()
}

fn le64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(b[off..off + 8].try_into().unwrap())
}

/// Removes the VSS header: the image is then an ordinary NTFS in its current state.
fn without_vss(mut img: Vec<u8>) -> Vec<u8> {
    img[HEADER..HEADER + 512].fill(0);
    img
}

/// (path, size) of all entries from shadow copies.
fn vss_entries(fs: &dyn FileSystem) -> Vec<(&str, u64)> {
    fs.entries()
        .iter()
        .filter(|e| e.deleted.as_deref().is_some_and(|s| s.starts_with("vss-")))
        .map(|e| (e.path.as_str(), e.size))
        .collect()
}

/// Offsets of the catalog entries of type 3, in catalog order (newest store first).
fn type3(img: &[u8]) -> Vec<usize> {
    let cat = le64(img, HEADER + 48) as usize;
    (0..127)
        .map(|i| cat + 128 + i * 128)
        .filter(|&o| le64(img, o) == 3)
        .collect()
}

/// The current state stays as it would be without shadow copies.
fn assert_current_unchanged(img: &[u8], fs: &dyn FileSystem) {
    let plain = open(without_vss(img.to_vec()));
    let cur: Vec<&Entry> = fs
        .entries()
        .iter()
        .filter(|e| !e.deleted.as_deref().is_some_and(|s| s.starts_with("vss-")))
        .collect();
    // Exception: a bare name (journal or MFT remnant without content) is dropped when a
    // shadow copy returns the same file with content.
    let from_vss: Vec<&str> = fs
        .entries()
        .iter()
        .filter(|e| e.deleted.as_deref().is_some_and(|s| s.starts_with("vss-")))
        .filter_map(|e| e.path.splitn(3, '/').nth(2))
        .collect();
    let expected: Vec<&Entry> = plain
        .entries()
        .iter()
        .filter(|e| {
            let name_only = match e.deleted.as_deref() {
                Some("usn" | "i30" | "logfile") => true,
                Some("mft") => e.size == 0,
                _ => false,
            };
            let orig = e.path.splitn(3, '/').nth(2).unwrap_or("");
            !(name_only && from_vss.contains(&orig))
        })
        .collect();
    assert_eq!(cur, expected);
    assert_eq!(fs.kind(), "ntfs");
    assert_eq!(fs.unallocated(), plain.unallocated());
    assert!(fs.unallocated().is_some());
    for e in plain.entries() {
        assert_eq!(
            fs.allocated(&e.path),
            plain.allocated(&e.path),
            "{}",
            e.path
        );
        assert_eq!(fs.data_offset(&e.path), plain.data_offset(&e.path));
        if !e.path.starts_with('$') {
            assert_eq!(
                read(fs, &e.path),
                read(plain.as_ref(), &e.path),
                "{}",
                e.path
            );
        }
    }
}

#[test]
fn two_snapshots_deliver_files_missing_today() {
    let img = load("ntfs-vss2.img.gz");
    let fs = open(img.clone());
    let fs = fs.as_ref();
    assert!(fs.entries().windows(2).all(|w| w[0].path < w[1].path));
    assert_current_unchanged(&img, fs);

    let live: Vec<&str> = fs
        .entries()
        .iter()
        .filter(|e| e.deleted.is_none() && !e.path.starts_with('$'))
        .map(|e| e.path.as_str())
        .collect();
    assert_eq!(
        live,
        ["changing.txt", "docs/report.txt", "fill2.bin", "keep.txt"]
    );
    assert_eq!(read(fs, "changing.txt"), b"version three\n");

    // Versions (ADR 0064): what is missing today and what differs from the next newer state (size
    // or modification time). twice.bin has its own version in both shadow copies;
    // changing.txt from vss-2 differs from today, the one from vss-1 equals the one from vss-2 in size
    // and time (test data with fixed times) and is dropped. No deleted files of the
    // shadow copies themselves.
    assert_eq!(
        vss_entries(fs),
        [
            ("[deleted]/vss-1/both/twice.bin", 40_000),
            ("[deleted]/vss-1/fill1.bin", 0),
            ("[deleted]/vss-1/old/early.bin", 60_000),
            ("[deleted]/vss-1/old/early.txt", 35),
            ("[deleted]/vss-1/old/early.txt:note", 20),
            ("[deleted]/vss-2/both/twice.bin", 45_000),
            ("[deleted]/vss-2/changing.txt", 12),
            (
                "[deleted]/vss-2/fill1.bin",
                find(fs, "[deleted]/vss-2/fill1.bin").size
            ),
            ("[deleted]/vss-2/fill2.bin", 0),
            ("[deleted]/vss-2/mid/only2.bin", 30_000),
            ("[deleted]/vss-2/over.bin", 50_000),
        ]
    );
    // Earlier version of a file that exists today.
    assert_ne!(read(fs, "[deleted]/vss-2/changing.txt"), b"version three\n");

    // Content: from the oldest shadow copy (chain across both stores) …
    let e = find(fs, "[deleted]/vss-1/old/early.bin");
    assert_eq!(e.deleted.as_deref(), Some("vss-1"));
    assert_eq!(e.mtime, Some(T_EARLY));
    assert!(e.inode.is_some());
    assert_eq!(read(fs, &e.path), pat(60_000, 31, 0));
    assert_eq!(
        read(fs, "[deleted]/vss-1/old/early.txt"),
        b"deleted before the second snapshot\n"
    );
    assert_eq!(
        read(fs, "[deleted]/vss-1/old/early.txt:note"),
        b"stream in a snapshot"
    );
    // … and from the newest: twice.bin in the second version.
    let e = find(fs, "[deleted]/vss-2/both/twice.bin");
    assert_eq!(e.mtime, Some(T));
    assert_eq!(read(fs, &e.path), pat(45_000, 11, 2));
    assert_eq!(
        read(fs, "[deleted]/vss-2/mid/only2.bin"),
        pat(30_000, 17, 3)
    );
    assert_eq!(fs.allocated("[deleted]/vss-2/mid/only2.bin"), Some(32_768));
    assert_eq!(fs.data_offset("[deleted]/vss-2/over.bin"), None);
    let fill1 = read(fs, "[deleted]/vss-2/fill1.bin");
    assert!(!fill1.is_empty() && fill1.iter().all(|&b| b == 0xAB));

    // Overwritten blocks come from the store: the clusters of over.bin now belong to
    // fill2.bin; the free MFT entry returns no content and is therefore dropped next to the
    // shadow copy that has the file completely.
    assert!(
        fs.entries()
            .iter()
            .all(|e| e.path != "[deleted]/mft/over.bin")
    );
    assert_eq!(read(fs, "[deleted]/vss-2/over.bin"), pat(50_000, 13, 5));

    // Seek in the stream
    use std::io::{Seek, SeekFrom};
    let mut r = fs.open("[deleted]/vss-2/over.bin").unwrap();
    r.seek(SeekFrom::Start(40_000)).unwrap();
    let mut b = [0u8; 16];
    r.read_exact(&mut b).unwrap();
    assert_eq!(b[..], pat(50_000, 13, 5)[40_000..40_016]);

    // There are no paths outside entries() (no earlier version via the path).
    assert!(fs.open("[deleted]/vss-1/changing.txt").is_err());
    assert!(fs.open("[deleted]/vss-1/over.bin").is_err());
    assert!(fs.open("[deleted]/vss-9/over.bin").is_err());
}

#[test]
fn one_snapshot_with_overlays() {
    let img = load("ntfs-vss1.img.gz");
    let fs = open(img.clone());
    let fs = fs.as_ref();
    assert_current_unchanged(&img, fs);
    // Serial number of the current volume also with shadow copies (boot sector 0x48, lower 32 bits).
    let low = u32::from_le_bytes(img[0x48..0x4C].try_into().unwrap());
    assert_eq!(
        fs.volume_info().serial,
        Some(format!("{:04X}-{:04X}", low >> 16, low & 0xFFFF))
    );
    assert_eq!(
        vss_entries(fs).iter().map(|e| e.0).collect::<Vec<_>>(),
        [
            "[deleted]/vss-1/both/twice.bin",
            "[deleted]/vss-1/changing.txt",
            "[deleted]/vss-1/fill1.bin",
            "[deleted]/vss-1/fill2.bin",
            "[deleted]/vss-1/mid/only2.bin",
            "[deleted]/vss-1/over.bin",
        ]
    );
    assert_eq!(
        read(fs, "[deleted]/vss-1/both/twice.bin"),
        pat(45_000, 11, 2)
    );
    assert_eq!(
        read(fs, "[deleted]/vss-1/mid/only2.bin"),
        pat(30_000, 17, 3)
    );
    assert_eq!(read(fs, "[deleted]/vss-1/over.bin"), pat(50_000, 13, 5));
    // The image contains overlay entries (flag 0x02); otherwise this test would not check them.
    let list = le64(&img, type3(&img)[0] + 8) as usize;
    let overlays = (0..508)
        .filter(|i| img[list + 128 + i * 32 + 24] & 2 != 0)
        .count();
    assert!(overlays > 0);
}

/// Runs `f` in a thread with a time limit (no hang on broken input).
fn within<F: FnOnce() + Send + 'static>(secs: u64, f: F) {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        f();
        let _ = tx.send(());
    });
    rx.recv_timeout(Duration::from_secs(secs))
        .expect("time limit exceeded or panic");
}

#[test]
fn broken_catalog_or_store_never_prevents_opening() {
    let img = load("ntfs-vss2.img.gz");
    let plain: Vec<Entry> = open(without_vss(img.clone())).entries().to_vec();
    let cat = le64(&img, HEADER + 48) as usize;
    let t3 = type3(&img);
    assert_eq!(t3.len(), 2);
    // Order in the catalog: newest store first.
    let (new, old) = (t3[0], t3[1]);
    let list = |e: usize| le64(&img, e + 8) as usize;

    let states = |img: Vec<u8>| -> Vec<String> {
        let fs = open(img);
        let mut s: Vec<String> = fs
            .entries()
            .iter()
            .filter_map(|e| e.deleted.clone())
            .filter(|s| s.starts_with("vss-"))
            .collect();
        s.dedup();
        // The current state is always completely there – except for bare names or MFT remnants without
        // content of files that a shadow copy returns completely.
        let cur: Vec<Entry> = fs
            .entries()
            .iter()
            .filter(|e| !e.deleted.as_deref().is_some_and(|s| s.starts_with("vss-")))
            .cloned()
            .collect();
        let from_vss: Vec<&str> = fs
            .entries()
            .iter()
            .filter(|e| e.deleted.as_deref().is_some_and(|s| s.starts_with("vss-")))
            .filter_map(|e| e.path.splitn(3, '/').nth(2))
            .collect();
        let expected: Vec<Entry> = plain
            .iter()
            .filter(|e| {
                let name_only = match e.deleted.as_deref() {
                    Some("usn" | "i30" | "logfile") => true,
                    Some("mft") => e.size == 0,
                    _ => false,
                };
                !(name_only && from_vss.contains(&e.path.splitn(3, '/').nth(2).unwrap_or("")))
            })
            .cloned()
            .collect();
        assert_eq!(cur, expected);
        s
    };
    assert_eq!(states(img.clone()), ["vss-1", "vss-2"]);

    // Catalog without identifier, catalog offset behind the device, catalog chain in a cycle.
    let mut x = img.clone();
    x[cat] ^= 0xFF;
    assert!(states(x.clone()).is_empty());
    let w = open(x).warnings();
    assert!(
        w.iter()
            .any(|w| w.starts_with("Catalog of the shadow copies")),
        "{w:?}"
    );
    let mut x = img.clone();
    x[HEADER + 48..HEADER + 56].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(states(x).is_empty());
    let mut x = img.clone();
    x[cat + 40..cat + 48].copy_from_slice(&(cat as u64).to_le_bytes());
    assert!(states(x).is_empty());

    // Older store broken: the newer shadow copy remains. over.bin still only exists
    // from vss-2.
    let mut x = img.clone();
    x[list(old) + 20] = 7;
    assert_eq!(states(x.clone()), ["vss-2"]);
    let w = open(x).warnings();
    assert!(
        w.iter()
            .any(|w| w.starts_with("Shadow copy 1: store not readable")),
        "{w:?}"
    );
    // Newer store broken: the older one leads through it, so none.
    let mut x = img.clone();
    x[list(new) + 20] = 7;
    assert!(states(x).is_empty());
    // Block list of the older store in a cycle.
    let mut x = img.clone();
    let second = le64(&x, list(old) + 40) as usize;
    assert_ne!(second, 0, "block list should be chained");
    x[second + 40..second + 48].copy_from_slice(&(list(old) as u64).to_le_bytes());
    assert_eq!(states(x), ["vss-2"]);
    // Saved blocks of the older store point to garbage: the NTFS of the shadow copy is
    // unreadable or returns less – no panic, current state unchanged.
    let mut x = img.clone();
    for i in 0..6 {
        let o = list(old) + 128 + i * 32 + 16;
        x[o..o + 8].copy_from_slice(&(cat as u64).to_le_bytes());
    }
    let _ = states(x);
    // Truncated in the middle of the stores.
    let mut x = img.clone();
    x.truncate(list(new) + BLOCK / 2);
    let fs = open(x);
    assert!(vss_entries(fs.as_ref()).is_empty());
}

#[test]
fn random_damage_in_vss_area_never_panics() {
    let img = load("ntfs-vss2.img.gz");
    let cat = le64(&img, HEADER + 48) as usize;
    within(300, move || {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        // Metadata blocks: everything from the catalog on that carries the VSS identifier.
        let meta: Vec<usize> = (cat..img.len())
            .step_by(BLOCK)
            .filter(|&o| img[o..o + 4] == [0x6B, 0x87, 0x08, 0x38])
            .collect();
        for _ in 0..40 {
            let mut x = img.clone();
            for _ in 0..3 {
                let b = meta[rnd() as usize % meta.len()];
                x[b + rnd() as usize % 320] = rnd() as u8;
            }
            let fs = open(x);
            for e in fs.entries().iter().filter(|e| e.deleted.is_some()) {
                if let Ok(mut r) = fs.open(&e.path) {
                    let _ = std::io::copy(&mut r, &mut std::io::sink());
                }
            }
        }
    });
}

/// Individually opened shadow copies (ADR 0061): full old state, not only what is missing today.
#[test]
fn snapshots_open_one_at_a_time() {
    use flown6_image::fs::Snapshots;
    let img = load("ntfs-vss2.img.gz");
    let snaps = Snapshots::read(Arc::new(MemDevice(img.clone()))).unwrap();
    let list = snaps.list();
    assert_eq!(list.iter().map(|s| s.number).collect::<Vec<_>>(), [1, 2]);
    assert!(list.iter().all(|s| s.readable && s.size > 0));
    assert!(list[0].created <= list[1].created);

    let older = snaps.open(1).unwrap();
    let e = find(older.as_ref(), "old/early.bin");
    assert_eq!(e.mtime, Some(T_EARLY));
    assert_eq!(read(older.as_ref(), "old/early.bin"), pat(60_000, 31, 0));
    assert!(older.entries().windows(2).all(|w| w[0].path < w[1].path));

    let newer = snaps.open(2).unwrap();
    assert_eq!(read(newer.as_ref(), "both/twice.bin"), pat(45_000, 11, 2));
    assert!(newer.entries().iter().all(|e| e.path != "old/early.bin"));
    // Earlier version of a file still present today (missing in `[deleted]/vss-*`).
    assert_ne!(read(newer.as_ref(), "changing.txt"), b"version three\n");

    assert!(snaps.open(3).is_err());
    // Without VSS header or without NTFS: no shadow copies.
    assert!(Snapshots::read(Arc::new(MemDevice(without_vss(img)))).is_none());
    assert!(Snapshots::read(Arc::new(MemDevice(vec![0; 1 << 20]))).is_none());
}
