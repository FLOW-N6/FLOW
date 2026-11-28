//! Deleted files on ext2/ext4 (ADR 0028) against images from
//! `tests/data/fs/scripts/stage_ext_deleted.sh` and `stage_ext_fastcommit.sh` (kernel driver,
//! loop mount).

#![allow(clippy::unwrap_used)]

use flate2::read::GzDecoder;
use flown6_image::fs::{FileSystem, probe};
use flown6_image::{BlockDevice, MemDevice};
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

fn load(name: &str) -> Vec<u8> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data/fs")
        .join(format!("{name}.img.gz"));
    let mut out = Vec::new();
    GzDecoder::new(std::fs::File::open(p).unwrap())
        .read_to_end(&mut out)
        .unwrap();
    out
}

fn open_fs(img: Vec<u8>) -> Box<dyn FileSystem> {
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img));
    probe(dev).unwrap().unwrap()
}

const T_FILE: i64 = 1_614_834_366; // 2021-03-04T05:06:06Z

fn pattern(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 7 + 3) as u8).collect()
}

fn read(fs: &dyn FileSystem, path: &str) -> Vec<u8> {
    let mut out = Vec::new();
    fs.open(path).unwrap().read_to_end(&mut out).unwrap();
    out
}

fn entry<'a>(fs: &'a dyn FileSystem, path: &str) -> &'a flown6_image::Entry {
    fs.entries()
        .iter()
        .find(|e| e.path == path)
        .unwrap_or_else(|| {
            let all: Vec<&str> = fs.entries().iter().map(|e| e.path.as_str()).collect();
            panic!("{path} missing in {all:?}")
        })
}

/// Allocated files stay as they are, paths are unique, allocated space is not "free".
fn check_live_and_free(img: &[u8], fs: &dyn FileSystem, block: u32) {
    check_live_and_free_with(img, fs, block, &["gone/reuse.bin", "keep.txt"]);
    assert_eq!(read(fs, "gone/reuse.bin"), vec![0xAA; 50_000]);
}

fn check_live_and_free_with(img: &[u8], fs: &dyn FileSystem, block: u32, want_live: &[&str]) {
    let live: Vec<&str> = fs
        .entries()
        .iter()
        .filter(|e| e.deleted.is_none())
        .map(|e| e.path.as_str())
        .collect();
    assert_eq!(live, want_live);
    assert_eq!(read(fs, "keep.txt"), b"keep\n");
    let mut paths: Vec<&str> = fs.entries().iter().map(|e| e.path.as_str()).collect();
    paths.dedup();
    assert_eq!(paths.len(), fs.entries().len());
    for e in fs.entries().iter().filter(|e| e.deleted.is_some()) {
        let state = e.deleted.as_deref().unwrap();
        assert!(
            e.path.starts_with(&format!("[deleted]/{state}/")),
            "{}",
            e.path
        );
        assert_eq!(read(fs, &e.path).len() as u64, e.size, "{}", e.path);
    }

    let free = fs.unallocated().expect("allocation information");
    assert_eq!(free.block, block);
    assert!(free.ranges.windows(2).all(|w| w[0].0 + w[0].1 < w[1].0));
    assert!(free.ranges.iter().all(|r| r.0 % u64::from(block) == 0));
    // Superblock and the data of reuse.bin (if present) are allocated.
    assert!(!free.contains(1024, 1));
    for &(off, len) in &free.ranges {
        for blk in img[off as usize..(off + len) as usize].chunks(block as usize) {
            assert!(
                !blk.iter().all(|&x| x == 0xAA),
                "block of reuse.bin counts as free"
            );
        }
    }
    assert!(fs.data_offset("keep.txt").is_none());
    // Every deleted file with content lies entirely in unallocated space.
    for e in fs
        .entries()
        .iter()
        .filter(|e| e.deleted.is_some() && e.size > 0)
    {
        let off = fs.data_offset(&e.path).expect("data_offset");
        assert!(
            free.contains(off, e.size.min(u64::from(block))),
            "{}",
            e.path
        );
    }
}

/// ext2 driver: the inode keeps size and block pointers, the directory entry loses the
/// inode number. Content under `[orphan]/inode-<n>`, names as `dirent`.
#[test]
fn ext2_deleted_from_inode() {
    let img = load("ext2del");
    let fs = open_fs(img.clone());
    assert_eq!(fs.kind(), "ext2");
    check_live_and_free(&img, fs.as_ref(), 1024);

    let by_size = |size: u64| {
        fs.entries()
            .iter()
            .find(|e| e.deleted.as_deref() == Some("inode") && e.size == size)
            .unwrap_or_else(|| panic!("deleted inode with {size} bytes missing"))
    };
    let big = by_size(300_000);
    let ino = big.inode.clone().unwrap();
    assert_eq!(big.path, format!("[deleted]/inode/[orphan]/inode-{ino}"));
    assert_eq!(big.mtime, Some(T_FILE));
    assert_eq!(read(fs.as_ref(), &big.path), pattern(300_000));
    let off = fs.data_offset(&big.path).unwrap() as usize;
    assert_eq!(img[off..off + 1024], pattern(1024));
    assert_eq!(read(fs.as_ref(), &by_size(17).path), b"deleted ext file\n");
    assert_eq!(read(fs.as_ref(), &by_size(9).path), b"a in sub\n");
    assert_eq!(read(fs.as_ref(), &by_size(20_000).path), pattern(20_000));

    // Names without inode: size 0, no times.
    for name in ["big.bin", "deleted.txt"] {
        let e = entry(fs.as_ref(), &format!("[deleted]/dirent/gone/{name}"));
        assert_eq!((e.size, e.mtime, e.inode.as_deref()), (0, None, None));
        assert!(read(fs.as_ref(), &e.path).is_empty());
    }
    // over.bin: its blocks now belong to reuse.bin – without name and content, no entry.
    assert!(
        fs.entries()
            .iter()
            .filter(|e| e.deleted.as_deref() == Some("inode"))
            .all(|e| e.size != 50_000 && e.size != 0)
    );
}

/// ext3/ext4: inode cleared on the device, older copy including indirect blocks or extents in the
/// journal; names from older copies of the directory blocks in the journal.
fn journal_image(name: &str, kind: &str, block: u32) {
    let img = load(name);
    let fs = open_fs(img.clone());
    assert_eq!(fs.kind(), kind);
    check_live_and_free(&img, fs.as_ref(), block);

    let cases: [(&str, Vec<u8>); 4] = [
        ("gone/big.bin", pattern(300_000)),
        ("gone/deleted.txt", b"deleted ext file\n".to_vec()),
        ("sub/a.txt", b"a in sub\n".to_vec()),
        ("sub/deep/b.txt", pattern(20_000)),
    ];
    for (path, want) in &cases {
        let e = entry(fs.as_ref(), &format!("[deleted]/journal/{path}"));
        assert_eq!(e.deleted.as_deref(), Some("journal"));
        assert_eq!(e.size, want.len() as u64, "{path}");
        assert_eq!(e.mtime, Some(T_FILE), "{path}");
        assert!(e.inode.is_some());
        assert_eq!(&read(fs.as_ref(), &e.path), want, "{path}");
    }
    let big = "[deleted]/journal/gone/big.bin";
    let off = fs.data_offset(big).unwrap() as usize;
    assert_eq!(img[off..off + block as usize], pattern(block as usize));
    assert_ne!(
        fs.data_offset("[deleted]/journal/sub/deep/b.txt"),
        Some(off as u64)
    );
    // Overwritten: name and times remain, size 0.
    let over = entry(fs.as_ref(), "[deleted]/journal/gone/over.bin");
    assert_eq!((over.size, over.mtime), (0, Some(T_FILE)));
    // The size from the inode stays (content overwritten, not an empty file, no hash).
    assert_eq!(over.recorded_size, Some(50_000));
    assert!(flown6_image::versions::entry_content_unknown(over));
    assert!(read(fs.as_ref(), &over.path).is_empty());
    assert!(fs.data_offset(&over.path).is_none());
    // pad.txt: the inode now belongs to reuse.bin → no entry.
    assert!(!fs.entries().iter().any(|e| e.path.ends_with("pad.txt")));
    assert_eq!(
        fs.entries().iter().filter(|e| e.deleted.is_some()).count(),
        5
    );
}

#[test]
fn ext3_deleted_from_journal() {
    journal_image("ext3del", "ext3", 1024);
}

#[test]
fn ext4_deleted_from_journal() {
    journal_image("ext4del", "ext4", 4096);
}

/// ext4 with `fast_commit`: files created and deleted via `fsync` without a full
/// transaction ever seeing them. Name (CREAT/UNLINK), inode (INODE) and block mapping (ADD_RANGE,
/// `fcbig.bin` has an extent leaf outside the inode) come from the fast commit area.
/// Applies to the cleanly unmounted image and to the copy taken while running.
fn fast_commit_image(name: &str) {
    let img = load(name);
    let fs = open_fs(img.clone());
    assert_eq!(fs.kind(), "ext4");
    check_live_and_free_with(
        &img,
        fs.as_ref(),
        4096,
        &["gone/reuse.bin", "keep.txt", "log.txt"],
    );
    assert_eq!(read(fs.as_ref(), "gone/reuse.bin"), vec![0xAA; 30_000]);

    let cases: [(&str, Vec<u8>); 3] = [
        ("gone/fc1.txt", b"fast commit one\n".to_vec()),
        ("gone/fcbig.bin", pattern(100_000)),
        ("sub/inner.txt", b"inner fast\n".to_vec()),
    ];
    for (path, want) in &cases {
        let e = entry(fs.as_ref(), &format!("[deleted]/fast-commit/{path}"));
        assert_eq!(e.deleted.as_deref(), Some("fast-commit"));
        assert_eq!(e.size, want.len() as u64, "{path}");
        assert_eq!(e.mtime, Some(T_FILE), "{path}");
        assert!(e.inode.is_some());
        assert_eq!(&read(fs.as_ref(), &e.path), want, "{path}");
    }
    // over.bin and fc1.txt successively had the same inode number, pad.txt that of
    // reuse.bin: the older names (fast commits of an earlier transaction that are still in
    // the area) must not point to the newer content.
    assert!(
        !fs.entries()
            .iter()
            .any(|e| e.path.ends_with("over.bin") || e.path.ends_with("pad.txt"))
    );
    assert_eq!(
        fs.entries().iter().filter(|e| e.deleted.is_some()).count(),
        3
    );
}

#[test]
fn ext4_deleted_from_fast_commit() {
    fast_commit_image("ext4fc");
}

#[test]
fn ext4_deleted_from_fast_commit_without_unmount() {
    fast_commit_image("ext4fc-crash");
}

/// A tag sequence with a wrong CRC does not count: without the sequences with the names of `fcbig.bin`
/// the file remains only via its inode copy from another, valid sequence.
#[test]
fn fast_commit_sequence_with_bad_crc_is_ignored() {
    let mut img = load("ext4fc-crash");
    let needle = b"fcbig.bin";
    let hits: Vec<usize> = (0..img.len() - needle.len())
        .filter(|&i| &img[i..i + needle.len()] == needle)
        .collect();
    assert_eq!(hits.len(), 2, "CREAT and UNLINK");
    for i in hits {
        img[i] = b'F';
    }
    let fs = open_fs(img);
    let gone: Vec<&str> = fs
        .entries()
        .iter()
        .filter(|e| e.deleted.is_some())
        .map(|e| e.path.as_str())
        .collect();
    // The sequences with CREAT (including fc1.txt and inner.txt) and UNLINK fc1/fcbig are invalid;
    // the sequence with UNLINK inner.txt/sub and the one with the inode copies remain.
    assert!(
        gone.iter().all(|p| !p.to_lowercase().contains("fcbig")),
        "{gone:?}"
    );
    assert!(
        gone.contains(&"[deleted]/fast-commit/sub/inner.txt"),
        "{gone:?}"
    );
    let orphan = fs
        .entries()
        .iter()
        .find(|e| e.size == 100_000 && e.deleted.is_some())
        .expect("inode copy of fcbig.bin");
    assert!(
        orphan
            .path
            .starts_with("[deleted]/fast-commit/[orphan]/inode-")
    );
    assert_eq!(read(fs.as_ref(), &orphan.path), pattern(100_000));
}

/// Revoke: after `rm -r old`, the directory block of `old/` belongs to the new directory
/// `new/`. The older journal copy of the block names `a1.txt`; it must not appear under `new/`.
/// The name of `old/` itself is nowhere any more, so the file stays without a name.
#[test]
fn ext4_revoked_directory_block_is_not_mixed_up() {
    let fs = open_fs(load("ext4rev"));
    let live: Vec<&str> = fs
        .entries()
        .iter()
        .filter(|e| e.deleted.is_none())
        .map(|e| e.path.as_str())
        .collect();
    assert_eq!(live, ["new/n1.txt"]);
    let gone: Vec<&flown6_image::Entry> = fs
        .entries()
        .iter()
        .filter(|e| e.deleted.is_some())
        .collect();
    assert_eq!(
        gone.len(),
        1,
        "{:?}",
        gone.iter().map(|e| &e.path).collect::<Vec<_>>()
    );
    let e = gone[0];
    assert!(
        e.path.starts_with("[deleted]/journal/[orphan]/inode-"),
        "{}",
        e.path
    );
    assert_eq!(e.mtime, Some(T_FILE));
    assert_eq!(read(fs.as_ref(), &e.path), b"in old dir\n");
}

/// External journal: `probe` only sees the file system's device (no journal → no
/// finds) and rejects the journal device with a clear message. The evaluation with the journal device
/// is checked by the module test in `fs/ext4.rs`.
#[test]
fn ext4_external_journal_is_recognised() {
    let fs = open_fs(load("ext4xj"));
    assert_eq!(fs.kind(), "ext4");
    let paths: Vec<&str> = fs.entries().iter().map(|e| e.path.as_str()).collect();
    assert_eq!(paths, ["keep.txt"]);
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(load("ext4xj-journal")));
    match probe(dev) {
        Err(flown6_image::ImageError::Unsupported(m)) => {
            assert!(m.contains("external journal"), "{m}")
        }
        Err(e) => panic!("unexpected error: {e}"),
        Ok(_) => panic!("journal device opened as a file system"),
    }
}

/// The existing images without deletions return no deleted entries, and their free
/// space matches the value in the superblock.
#[test]
fn clean_images_have_no_deleted_entries() {
    for name in ["ext2", "ext4"] {
        let img = load(name);
        let fs = open_fs(img.clone());
        assert!(fs.entries().iter().all(|e| e.deleted.is_none()), "{name}");
        let sb = &img[1024..2048];
        let bs = 1024u64 << u32::from_le_bytes(sb[24..28].try_into().unwrap());
        let free_blocks = u64::from(u32::from_le_bytes(sb[12..16].try_into().unwrap()));
        let free = fs.unallocated().unwrap();
        assert_eq!(free.bytes(), free_blocks * bs, "{name}");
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

fn exercise(img: Vec<u8>) {
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img));
    let Ok(Some(fs)) = probe(dev) else { return };
    let _ = fs.unallocated();
    for e in fs.entries().iter().filter(|e| e.deleted.is_some()) {
        let _ = fs.data_offset(&e.path);
        let _ = fs.allocated(&e.path);
        if let Ok(r) = fs.open(&e.path) {
            let mut sink = Vec::new();
            let _ = r.take(1 << 20).read_to_end(&mut sink);
        }
    }
}

/// Truncated and bit-flipped images: no panic, no endless loop.
#[test]
fn deleted_recovery_survives_damage() {
    let n: usize = std::env::var("FLOWN6_FUZZ_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(150);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for name in ["ext2del", "ext3del", "ext4del", "ext4fc", "ext4rev"] {
            let base = load(name);
            for frac in [0usize, 1, 3, 8, 21, 55, 89] {
                exercise(base[..base.len() * frac / 100].to_vec());
            }
            // Only sectors with content that are not file data (metadata, journal).
            let targets: Vec<usize> = (0..base.len() / 512)
                .filter(|&s| {
                    let b = &base[s * 512..(s + 1) * 512];
                    let uniform = b.iter().all(|&x| x == b[0]);
                    let data = b
                        .windows(2)
                        .filter(|w| w[1].wrapping_sub(w[0]) == 7)
                        .count()
                        > 400;
                    !uniform && !data
                })
                .collect();
            let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ base.len() as u64);
            for _ in 0..n {
                let mut img = base.clone();
                for _ in 0..1 + rng.next() % 16 {
                    let s = targets[(rng.next() % targets.len() as u64) as usize];
                    img[s * 512 + (rng.next() % 512) as usize] ^= 1 << (rng.next() % 8);
                }
                exercise(img);
            }
        }
        let _ = tx.send(());
    });
    rx.recv_timeout(Duration::from_secs(600))
        .expect("fuzz run hangs or crashed");
}
