//! Deleted files and unallocated space in F2FS (ADR 0028) against `f2fs-deleted.img.gz`:
//! filled by the kernel driver, `trash/` deleted, new data written afterwards
//! (`tests/data/fs/scripts/stage_f2fs_deleted.sh`).

#![allow(clippy::unwrap_used)]

use flate2::read::GzDecoder;
use flown6_image::fs::{FileSystem, probe};
use flown6_image::{BlockDevice, MemDevice};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::Duration;

const BLOCK: usize = 4096;
const T_OTHER: i64 = 1_600_000_000;
const T_GONE: i64 = 1_614_834_366;

fn load() -> Vec<u8> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/fs/f2fs-deleted.img.gz");
    let mut out = Vec::new();
    GzDecoder::new(std::fs::File::open(p).unwrap())
        .read_to_end(&mut out)
        .unwrap();
    out
}

fn open(img: Vec<u8>) -> Box<dyn FileSystem> {
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img));
    probe(dev).unwrap().expect("F2FS recognised")
}

/// Pattern from the generation script: block k = (k as u32 LE + tag) × 512.
fn blocks(tag: &[u8; 4], count: u32) -> Vec<u8> {
    (0..count)
        .flat_map(|k| {
            let mut unit = k.to_le_bytes().to_vec();
            unit.extend_from_slice(tag);
            unit.repeat(512)
        })
        .collect()
}

fn read(fs: &dyn FileSystem, path: &str) -> Vec<u8> {
    let mut out = Vec::new();
    fs.open(path).unwrap().read_to_end(&mut out).unwrap();
    out
}

fn le32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

/// Truncated image (half of it missing): the volume says so, and an allocated file with blocks
/// beyond the end fails to read instead of reading zeros in their place under its name and size.
#[test]
fn truncated_image_is_reported_and_missing_blocks_are_errors() {
    let mut img = load();
    let full = open(img.clone());
    let total = img.len();
    img.truncate(total / 2);
    let src =
        flown6_image::VolumeSource::open_with(Arc::new(MemDevice(img)), "raw", vec![], &probe)
            .unwrap();
    let sk = src.skipped();
    assert!(sk.iter().any(|w| w.contains("truncated image")), "{sk:?}");
    use flown6_image::ImageSource;
    let mut lost = 0;
    for e in full.entries().iter().filter(|e| e.deleted.is_none()) {
        let want = read(full.as_ref(), &e.path);
        let mut got = Vec::new();
        match src.open(&e.path).map(|mut r| r.read_to_end(&mut got)) {
            Ok(Ok(_)) => assert_eq!(got, want, "{} read differently", e.path),
            _ => lost += 1,
        }
    }
    assert!(lost > 0, "no file lies beyond the cut");
}

/// Tag of a data block from the generation script.
fn tag(img: &[u8], blk: usize) -> &[u8] {
    &img[blk * BLOCK + 4..blk * BLOCK + 8]
}

const GONE_BIN: &str = "[deleted]/node/trash/gone.bin";
const GONE_TXT: &str = "[deleted]/node/trash/gone.txt";
const OVER_BIN: &str = "[deleted]/node/trash/over.bin";
const DEEP_BIN: &str = "[deleted]/node/trash/sub/deep.bin";

#[test]
fn deleted_files_from_stale_inode_blocks() {
    let img = load();
    let fs = open(img.clone());
    let paths: Vec<&str> = fs.entries().iter().map(|e| e.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            GONE_BIN,
            GONE_TXT,
            OVER_BIN,
            DEEP_BIN,
            "after.txt",
            "filler.bin",
            "keep.txt",
            "pin.bin"
        ]
    );
    let get = |p: &str| fs.entries().iter().find(|e| e.path == p).unwrap().clone();

    // Allocated files: unchanged, not marked as deleted.
    for p in ["after.txt", "filler.bin", "keep.txt", "pin.bin"] {
        assert!(get(p).deleted.is_none(), "{p}");
        assert_eq!(fs.data_offset(p), None);
    }
    assert_eq!(read(fs.as_ref(), "keep.txt"), b"keep me\n");
    assert_eq!(read(fs.as_ref(), "filler.bin"), blocks(b"FILL", 700));
    assert_eq!(read(fs.as_ref(), "pin.bin"), blocks(b"PINN", 10));

    // gone.bin: 5 MiB via inode addresses and a direct node block, written in ten steps with
    // fsync – the newest version of the inode block applies.
    let e = get(GONE_BIN);
    assert_eq!(e.deleted.as_deref(), Some("node"));
    assert_eq!(e.size, 5 << 20);
    assert_eq!(e.mtime, Some(T_GONE));
    assert_eq!(e.atime, Some(T_OTHER));
    assert!(e.btime.is_some() && e.ctime.is_some());
    assert!(e.inode.as_deref().unwrap().parse::<u32>().unwrap() > 3);
    assert!(read(fs.as_ref(), GONE_BIN) == blocks(b"GONE", 1280));
    assert_eq!(fs.allocated(GONE_BIN), Some(5 << 20));
    let off = fs.data_offset(GONE_BIN).unwrap();
    assert_eq!(off % BLOCK as u64, 0);
    assert_eq!(
        &img[off as usize..off as usize + 8],
        &blocks(b"GONE", 1)[..8]
    );
    // Seek into the middle of the area behind the direct node block.
    let mut r = fs.open(GONE_BIN).unwrap();
    r.seek(SeekFrom::Start(1000 * BLOCK as u64)).unwrap();
    let mut b = [0u8; 8];
    r.read_exact(&mut b).unwrap();
    assert_eq!(&b[..4], &1000u32.to_le_bytes());
    assert_eq!(&b[4..], b"GONE");

    // Inline data lies in the inode block.
    let e = get(GONE_TXT);
    assert_eq!((e.size, e.mtime), (20, Some(T_OTHER)));
    assert_eq!(read(fs.as_ref(), GONE_TXT), b"deleted inline file\n");
    assert_eq!(fs.data_offset(GONE_TXT), None);

    // File in a subdirectory that is also deleted: path via the deleted directories.
    let e = get(DEEP_BIN);
    assert_eq!((e.size, e.mtime), (10_000, Some(T_OTHER)));
    assert_eq!(read(fs.as_ref(), DEEP_BIN), &blocks(b"DEEP", 3)[..10_000]);
    assert!(fs.data_offset(DEEP_BIN).is_some());

    // over.bin: part of the blocks now belongs to filler.bin → only name and times, size 0.
    let e = get(OVER_BIN);
    assert_eq!(e.deleted.as_deref(), Some("node"));
    assert_eq!((e.size, e.mtime), (0, Some(T_OTHER)));
    assert!(read(fs.as_ref(), OVER_BIN).is_empty());
    assert_eq!(fs.data_offset(OVER_BIN), None);
    assert_eq!(fs.allocated(OVER_BIN), Some(0));
}

#[test]
fn unallocated_follows_the_sit() {
    let img = load();
    let fs = open(img.clone());
    let free = fs.unallocated().expect("SIT readable");
    assert_eq!(free.block, BLOCK as u32);
    let main = le32(&img, 1024 + 92) as u64 * BLOCK as u64;
    assert!(free.ranges[0].0 >= main, "metadata area is never free");
    assert!(free.ranges.windows(2).all(|w| w[0].0 + w[0].1 < w[1].0));
    let (mut gone, mut live_in_free) = (0, 0);
    for blk in 0..img.len() / BLOCK {
        let is_free = free.contains((blk * BLOCK) as u64, BLOCK as u64);
        match tag(&img, blk) {
            b"FILL" | b"PINN" if is_free => live_in_free += 1,
            b"GONE" | b"DEEP" => {
                assert!(is_free, "block {blk} of the deleted file is free");
                gone += 1;
            }
            _ => {}
        }
    }
    assert_eq!(live_in_free, 0, "data of allocated files in free space");
    assert_eq!(gone, 1280 + 3);
    for p in [GONE_BIN, DEEP_BIN] {
        assert!(free.contains(fs.data_offset(p).unwrap(), BLOCK as u64));
    }
    // The old, intact part of over.bin is free as well (and thus carvable).
    assert!(
        (0..img.len() / BLOCK)
            .any(|b| tag(&img, b) == b"OVER" && free.contains((b * BLOCK) as u64, BLOCK as u64))
    );
    assert!(free.bytes() < img.len() as u64 - main);

    // The existing image without deletions also returns free ranges.
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/fs/f2fs.img.gz");
    let mut plain = Vec::new();
    GzDecoder::new(std::fs::File::open(p).unwrap())
        .read_to_end(&mut plain)
        .unwrap();
    let fs = open(plain);
    assert!(fs.unallocated().unwrap().bytes() > 0);
    assert!(fs.entries().iter().all(|e| e.deleted.is_none()));
}

/// The summary area (SSA) names a different node for the first data block of gone.bin:
/// the block was reallocated in the meantime, the content counts as lost.
#[test]
fn foreign_owner_in_ssa_means_lost() {
    let mut img = load();
    let off = open(img.clone()).data_offset(GONE_BIN).unwrap() as usize / BLOCK;
    let (ssa, main) = (
        le32(&img, 1024 + 88) as usize,
        le32(&img, 1024 + 92) as usize,
    );
    let (seg, k) = ((off - main) / 512, (off - main) % 512);
    let at = (ssa + seg) * BLOCK + k * 7;
    assert_ne!(le32(&img, at), 0, "SSA entry present");
    img[at..at + 4].copy_from_slice(&0x0123_4567u32.to_le_bytes());
    let fs = open(img);
    let e = fs.entries().iter().find(|e| e.path == GONE_BIN).unwrap();
    assert_eq!(e.size, 0);
    assert_eq!(fs.data_offset(GONE_BIN), None);
    // The other deleted files stay readable.
    assert_eq!(read(fs.as_ref(), DEEP_BIN).len(), 10_000);
}

/// If the direct node block is missing, the file cannot be fully recovered; if the
/// inode blocks of the deleted directories are missing, the files end up under `[orphan]`.
#[test]
fn missing_nodes_and_orphans() {
    let base = load();
    let main = le32(&base, 1024 + 92) as usize;
    let footer = |img: &[u8], b: usize| (le32(img, b * BLOCK + 4072), le32(img, b * BLOCK + 4076));
    let name = |img: &[u8], b: usize| {
        let n = le32(img, b * BLOCK + 88) as usize;
        img[b * BLOCK + 92..b * BLOCK + 92 + n.min(255)].to_vec()
    };
    let gone_ino: u32 = open(base.clone())
        .entries()
        .iter()
        .find(|e| e.path == GONE_BIN)
        .and_then(|e| e.inode.as_deref()?.parse().ok())
        .unwrap();

    // Zero the direct node blocks of gone.bin (nid != ino).
    let mut img = base.clone();
    let mut wiped = 0;
    for b in main..img.len() / BLOCK {
        let (nid, ino) = footer(&img, b);
        if ino == gone_ino && nid != ino && nid != 0 {
            img[b * BLOCK..(b + 1) * BLOCK].fill(0);
            wiped += 1;
        }
    }
    assert!(wiped > 0);
    let fs = open(img);
    assert_eq!(
        fs.entries()
            .iter()
            .find(|e| e.path == GONE_BIN)
            .unwrap()
            .size,
        0
    );

    // Zero the inode blocks of the deleted directories trash and sub.
    let mut img = base.clone();
    for b in main..img.len() / BLOCK {
        let (nid, ino) = footer(&img, b);
        if nid == ino && nid != 0 && matches!(name(&img, b).as_slice(), b"trash" | b"sub") {
            img[b * BLOCK..(b + 1) * BLOCK].fill(0);
        }
    }
    let fs = open(img);
    let deleted: Vec<&str> = fs
        .entries()
        .iter()
        .filter(|e| e.deleted.is_some())
        .map(|e| e.path.as_str())
        .collect();
    assert_eq!(
        deleted,
        [
            "[deleted]/node/[orphan]/deep.bin",
            "[deleted]/node/[orphan]/gone.bin",
            "[deleted]/node/[orphan]/gone.txt",
            "[deleted]/node/[orphan]/over.bin",
        ]
    );
    assert!(read(fs.as_ref(), "[deleted]/node/[orphan]/gone.bin") == blocks(b"GONE", 1280));
}

/// Truncated or bit-flipped image.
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
        let off = offset as usize;
        if off >= self.len || buf.is_empty() {
            return Ok(0);
        }
        let n = buf.len().min(self.len - off);
        buf[..n].copy_from_slice(&self.base[off..off + n]);
        for &(at, mask) in &self.flips {
            if at >= off && at < off + n {
                buf[at - off] ^= mask;
            }
        }
        Ok(n)
    }
}

fn exercise(dev: Arc<dyn BlockDevice>) {
    let Ok(Some(fs)) = probe(dev) else { return };
    let _ = fs.unallocated();
    let mut buf = vec![0u8; 64 * 1024];
    for e in fs.entries().iter().filter(|e| e.deleted.is_some()).take(64) {
        let _ = fs.data_offset(&e.path);
        let _ = fs.allocated(&e.path);
        if let Ok(mut r) = fs.open(&e.path) {
            let mut left = 4 << 20;
            while left > 0 {
                match r.read(&mut buf) {
                    Ok(n) if n > 0 => left -= n.min(left),
                    _ => break,
                }
            }
        }
    }
}

/// Broken images never lead to a panic, endless loop or unbounded memory.
#[test]
fn fuzz_f2fs_deleted() {
    let n: u64 = std::env::var("FLOWN6_FUZZ_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let base = Arc::new(load());
        // Metadata only: sectors without data pattern, not empty.
        let targets: Vec<usize> = (0..base.len() / 512)
            .filter(|&s| {
                let b = &base[s * 512..(s + 1) * 512];
                b.iter().any(|&x| x != b[0]) && b[..8] != b[8..16]
            })
            .collect();
        for frac in [0usize, 1, 2, 3, 5, 8, 13, 21, 26, 27, 28, 30, 34, 55, 89] {
            exercise(Arc::new(Mutated {
                base: base.clone(),
                len: base.len() * frac / 100,
                flips: vec![],
            }));
        }
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..n {
            let flips = (0..1 + next() % 16)
                .map(|_| {
                    let s = targets[(next() % targets.len() as u64) as usize];
                    (s * 512 + (next() % 512) as usize, 1u8 << (next() % 8))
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
        .expect("fuzz run hangs or crashed");
}

// --- Roll-forward chain (fsync without checkpoint) ----------------------------------------

fn load_fsync() -> Vec<u8> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/fs/f2fs-fsync.img.gz");
    let mut out = Vec::new();
    GzDecoder::new(std::fs::File::open(p).unwrap())
        .read_to_end(&mut out)
        .unwrap();
    out
}

/// `f2fs-fsync.img.gz` (`scripts/stage_f2fs_fsync.sh`): after the last checkpoint three new
/// files and one extended file, each with fsync, then powered off without umount. The driver
/// recovers exactly these files on mount (control run in the script); the reader returns
/// them as allocated files, not under `[deleted]/node/`.
#[test]
fn fsynced_files_without_checkpoint_are_live() {
    let img = load_fsync();
    let fs = open(img.clone());
    let paths: Vec<&str> = fs.entries().iter().map(|e| e.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "[deleted]/node/trash/old.bin",
            "base.bin",
            "d/big.bin",
            "d/new.bin",
            "inline.txt",
            "keep.txt"
        ]
    );
    let get = |p: &str| fs.entries().iter().find(|e| e.path == p).unwrap().clone();
    // Sizes and times as after replay by the driver (RF_VERIFY in the script).
    for (p, size, mtime) in [
        ("base.bin", 25 * BLOCK as u64, T_OTHER),
        ("d/big.bin", 1100 * BLOCK as u64, T_OTHER),
        ("d/new.bin", 300 * BLOCK as u64, T_GONE),
        ("inline.txt", 20, T_OTHER),
        ("keep.txt", 8, T_OTHER),
    ] {
        let e = get(p);
        assert!(e.deleted.is_none(), "{p}");
        assert_eq!((e.size, e.mtime), (size, Some(mtime)), "{p}");
        assert!(e.inode.is_some());
    }
    assert!(read(fs.as_ref(), "base.bin") == blocks(b"BASE", 25));
    // big.bin: inode addresses and a direct node block, both from the chain.
    assert!(read(fs.as_ref(), "d/big.bin") == blocks(b"BIGF", 1100));
    assert!(read(fs.as_ref(), "d/new.bin") == blocks(b"NEWF", 300));
    assert_eq!(read(fs.as_ref(), "inline.txt"), b"fsynced inline file\n");
    assert_eq!(fs.allocated("d/big.bin"), Some(1100 * BLOCK as u64));

    // The file deleted before the checkpoint stays deleted. Its blocks are free according to
    // the checkpoint's SIT, but meanwhile carry data of the replayed files (the image no longer
    // contains a block with `OLDF`): recognised as allocated via the chain → size 0.
    let e = get("[deleted]/node/trash/old.bin");
    assert_eq!(e.deleted.as_deref(), Some("node"));
    assert_eq!((e.size, e.mtime), (0, Some(T_OTHER)));
    assert!(read(fs.as_ref(), &e.path).is_empty());
    assert!(!(0..img.len() / BLOCK).any(|b| tag(&img, b) == b"OLDF"));

    // Unallocated space contains no blocks of the replayed files.
    let free = fs.unallocated().unwrap();
    for (o, l) in &free.ranges {
        for blk in (*o as usize / BLOCK)..((o + l) as usize / BLOCK) {
            let t = tag(&img, blk);
            assert!(
                ![&b"BASE"[..], b"BIGF", b"NEWF"].contains(&t),
                "block {blk} ({}) reported as free",
                String::from_utf8_lossy(t)
            );
        }
    }
}

/// If the checkpoint version in the footer does not match (here: first chain block corrupted), the
/// chain ends there: the reader shows the checkpoint's state, the inode blocks behind it count
/// as left-over versions as before (`[deleted]/node/`).
#[test]
fn chain_stops_at_foreign_checkpoint_version() {
    let mut img = load_fsync();
    let cp_blk = le32(&img, 1024 + 76) as usize;
    let main = le32(&img, 1024 + 92) as usize;
    // Valid checkpoint: the one with the higher version (both packs are intact here).
    let ver =
        |blk: usize| u64::from_le_bytes(img[blk * BLOCK..blk * BLOCK + 8].try_into().unwrap());
    let cp = if ver(cp_blk + 512) > ver(cp_blk) {
        (cp_blk + 512) * BLOCK
    } else {
        cp_blk * BLOCK
    };
    let first = main
        + le32(&img, cp + 40) as usize * 512
        + u16::from_le_bytes(img[cp + 70..cp + 72].try_into().unwrap()) as usize;
    // Footer.cp_ver (lower half) of the first chain block.
    img[first * BLOCK + 4072 + 12] ^= 0x01;
    let fs = open(img);
    let e = |p: &str| fs.entries().iter().find(|e| e.path == p).cloned();
    assert_eq!(e("base.bin").unwrap().size, 20 * BLOCK as u64);
    assert!(read(fs.as_ref(), "base.bin") == blocks(b"BASE", 20));
    assert!(e("d/new.bin").is_none() && e("d/big.bin").is_none() && e("inline.txt").is_none());
    assert!(e("[deleted]/node/d/new.bin").is_some());
}

/// Bit flips in the metadata of the image with roll-forward chain (also in the chain blocks:
/// footer, addresses, node numbers): never a panic or endless loop; all files are read.
#[test]
fn fuzz_f2fs_roll_forward() {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let base = Arc::new(load_fsync());
        let targets: Vec<usize> = (0..base.len() / 512)
            .filter(|&s| {
                let b = &base[s * 512..(s + 1) * 512];
                b.iter().any(|&x| x != b[0]) && b[..8] != b[8..16]
            })
            .collect();
        let mut state = 0xD1B5_4A32_D192_ED03u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut buf = vec![0u8; 64 * 1024];
        for _ in 0..200 {
            let flips = (0..1 + next() % 8)
                .map(|_| {
                    let s = targets[(next() % targets.len() as u64) as usize];
                    (s * 512 + (next() % 512) as usize, 1u8 << (next() % 8))
                })
                .collect();
            let dev: Arc<dyn BlockDevice> = Arc::new(Mutated {
                base: base.clone(),
                len: base.len(),
                flips,
            });
            let Ok(Some(fs)) = probe(dev) else { continue };
            let _ = fs.unallocated();
            for e in fs.entries().iter().take(64) {
                let _ = fs.allocated(&e.path);
                if let Ok(mut r) = fs.open(&e.path) {
                    let mut left = 6usize << 20;
                    while left > 0 {
                        match r.read(&mut buf) {
                            Ok(n) if n > 0 => left -= n.min(left),
                            _ => break,
                        }
                    }
                }
            }
        }
        let _ = tx.send(());
    });
    rx.recv_timeout(Duration::from_secs(600))
        .expect("fuzz run hangs or crashed");
}
