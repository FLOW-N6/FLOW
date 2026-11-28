//! Deleted files, snapshots and unallocated space on APFS (ADR 0028), against two images
//! from `tests/data/fs/scripts/stage_apfs_deleted.sh` (real driver in User-Mode Linux):
//! `apfs-deleted` (deletion as the last transaction, the checkpoint before it still exists) and
//! `apfs-snapshot` (snapshot before the deletion, further checkpoints afterwards). Plus
//! `apfs-deleted-cmp`: deleted files with decmpfs attribute and resource fork, really written
//! and deleted by the driver; only the UF_COMPRESSED flag is set by the test in the former
//! inode (Linux cannot set it).

#![allow(clippy::unwrap_used)]

use flate2::read::GzDecoder;
use flown6_image::fs::{FileSystem, probe};
use flown6_image::{BlockDevice, MemDevice};
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

const T_KEEP: i64 = 1_600_000_000;
const T_GONE: i64 = 1_614_834_366;
const BS: usize = 4096;

fn load(name: &str) -> Vec<u8> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data/fs")
        .join(format!("{name}.img.gz"));
    let f = std::fs::File::open(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    let mut out = Vec::new();
    GzDecoder::new(f).read_to_end(&mut out).unwrap();
    out
}

fn open_fs(img: Vec<u8>) -> Box<dyn FileSystem> {
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img));
    probe(dev).unwrap().expect("file system recognised")
}

fn read(fs: &dyn FileSystem, path: &str) -> Vec<u8> {
    let mut v = Vec::new();
    fs.open(path).unwrap().read_to_end(&mut v).unwrap();
    v
}

/// Pattern from the generation script: byte i = (i*k + i>>8) & 0xFF.
fn pat(n: usize, k: usize) -> Vec<u8> {
    (0..n).map(|i| ((i * k) + (i >> 8)) as u8).collect()
}

/// The files created before the deletion: (path without state, content, mtime).
fn gone() -> Vec<(&'static str, Vec<u8>, i64)> {
    vec![
        ("keep/snap.bin", pat(150_000, 13), T_KEEP),
        (
            "olddir/sub/inner.txt",
            b"in a deleted directory\n".to_vec(),
            T_GONE,
        ),
        ("trash/gone.bin", pat(200_000, 7), T_GONE),
        ("trash/gone.txt", b"deleted small file\n".to_vec(), T_GONE),
        ("trash/over.bin", pat(100_000, 5), T_GONE),
    ]
}

fn fletcher64(data: &[u8]) -> u64 {
    let m: u64 = 0xFFFF_FFFF;
    let (mut s1, mut s2) = (0u64, 0u64);
    for c in data.as_chunks::<4>().0 {
        s1 = (s1 + u32::from_le_bytes(*c) as u64) % m;
        s2 = (s2 + s1) % m;
    }
    let c1 = m - ((s1 + s2) % m);
    let c2 = m - ((s1 + c1) % m);
    (c2 << 32) | c1
}

fn sealed(blk: &[u8]) -> bool {
    blk[..8] != [0; 8] && fletcher64(&blk[8..]) == u64::from_le_bytes(blk[..8].try_into().unwrap())
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

/// Checks the deleted entries of an image: state, content, times, inode, former name.
fn check_deleted(fs: &dyn FileSystem, state: &str, in_free_space: bool) {
    let free = fs.unallocated().expect("space manager readable");
    let deleted: Vec<_> = fs
        .entries()
        .iter()
        .filter(|e| e.deleted.is_some())
        .collect();
    assert_eq!(deleted.len(), gone().len() + 1, "{deleted:#?}");
    for (path, data, mtime) in gone() {
        let p = format!("[deleted]/{state}/{path}");
        let e = deleted
            .iter()
            .find(|e| e.path == p)
            .unwrap_or_else(|| panic!("{p} missing"));
        assert_eq!(e.deleted.as_deref(), Some(state));
        assert_eq!(e.size, data.len() as u64, "{p}");
        assert_eq!(e.mtime, Some(mtime), "{p}");
        assert!(e.btime.is_some() && e.ctime.is_some() && e.atime.is_some());
        assert!(e.inode.as_deref().is_some_and(|i| i.parse::<u64>().is_ok()));
        assert_eq!(read(fs, &p), data, "{p}");
        assert_eq!(fs.allocated(&p), Some(data.len() as u64));
        let off = fs.data_offset(&p).expect("data offset");
        assert_eq!(off % 4096, 0);
        let len = (data.len() as u64).div_ceil(4096) * 4096;
        assert_eq!(free.contains(off, len), in_free_space, "{p} at {off}");
    }
    // Renamed: former name without content, the file itself is under the new name.
    let old = format!("[deleted]/{state}/keep/old-name.txt");
    let e = deleted.iter().find(|e| e.path == old).expect("old name");
    assert_eq!((e.size, e.mtime), (0, Some(T_KEEP)));
    assert!(read(fs, &old).is_empty());
    assert_eq!(fs.data_offset(&old), None);
    // An earlier name, not a deleted empty file: no recorded size, name only, no hash.
    assert_eq!(e.recorded_size, None);
    assert_eq!(
        flown6_image::versions::locate(e).0,
        flown6_image::versions::StateKind::NameOnly
    );
    assert!(flown6_image::versions::entry_content_unknown(e));
    assert_eq!(read(fs, "keep/new-name.txt"), b"renamed later\n");
}

/// Free ranges: sorted, non-overlapping, block-wise, within the device – and without the blocks
/// of allocated files and valid objects of the current state.
fn check_free(img: &[u8], fs: &dyn FileSystem, live: &[(&str, &[u8])]) {
    let free = fs.unallocated().expect("space manager readable");
    assert_eq!(free.block, 4096);
    assert!(!free.ranges.is_empty());
    let mut end = 0;
    for &(o, l) in &free.ranges {
        assert!(o >= end && l > 0 && o % 4096 == 0 && l % 4096 == 0);
        assert!(end == 0 || o > end, "neighbours merged");
        end = o + l;
    }
    assert!(end <= img.len() as u64);
    assert!(free.bytes() > (img.len() as u64) / 2, "almost empty volume");
    for (path, data) in live {
        assert_eq!(read(fs, path), *data, "{path}");
        assert!(fs.data_offset(path).is_none());
        let at = img
            .windows(data.len())
            .position(|w| w == *data)
            .unwrap_or_else(|| panic!("{path} not in the image"));
        assert!(!free.contains((at / BS * BS) as u64, 4096), "{path}");
    }
    // The newest container superblock and everything with its transaction is allocated.
    let xid = (0..img.len() / BS)
        .map(|b| &img[b * BS..(b + 1) * BS])
        .filter(|b| sealed(b) && u32_at(b, 32) == 0x4253_584E)
        .map(|b| u64_at(b, 16))
        .max()
        .unwrap();
    let mut current = 0;
    for b in 0..img.len() / BS {
        let blk = &img[b * BS..(b + 1) * BS];
        if sealed(blk) && u64_at(blk, 16) == xid {
            current += 1;
            assert!(
                !free.contains((b * BS) as u64, 4096),
                "block {b} counts as free"
            );
        }
    }
    assert!(current >= 5);
}

#[test]
fn apfs_deleted_from_older_checkpoint() {
    let img = load("apfs-deleted");
    let fs = open_fs(img.clone());
    let live: Vec<_> = fs
        .entries()
        .iter()
        .filter(|e| e.deleted.is_none())
        .map(|e| (e.path.as_str(), e.size, e.mtime))
        .collect();
    assert_eq!(
        live,
        [
            ("keep/keep.txt", 10, Some(T_KEEP)),
            ("keep/new-name.txt", 14, Some(T_KEEP)),
        ]
    );
    let state = fs
        .entries()
        .iter()
        .find_map(|e| e.deleted.clone())
        .expect("deleted entries");
    assert!(state.starts_with("xid-") && state[4..].parse::<u64>().is_ok());
    check_deleted(fs.as_ref(), &state, true);
    check_free(
        &img,
        fs.as_ref(),
        &[
            ("keep/keep.txt", b"kept file\n"),
            ("keep/new-name.txt", b"renamed later\n"),
        ],
    );
    // No duplicates, sorted.
    let paths: Vec<_> = fs.entries().iter().map(|e| &e.path).collect();
    assert!(paths.windows(2).all(|w| w[0] < w[1]));
}

/// Shortens the free queue entry containing `block` so that it ends before `block`: the block
/// and everything behind it in the entry counts as allocated again. Returns the number of changes.
/// (The root nodes of earlier states are changed as well; they do not count.)
fn cut_free_queue(img: &mut [u8], block: u64) -> usize {
    let mut patched = 0;
    for b in 0..img.len() / BS {
        let blk = &mut img[b * BS..(b + 1) * BS];
        // Root node (leaf, fixed keys/values) of a free queue tree: subtype 9
        if !(sealed(blk) && u32_at(blk, 24) & 0xFFFF == 2 && u32_at(blk, 28) == 9) {
            continue;
        }
        let nkeys = u32_at(blk, 36) as usize;
        let toc = 56 + u16::from_le_bytes([blk[40], blk[41]]) as usize;
        let keys = toc + u16::from_le_bytes([blk[42], blk[43]]) as usize;
        let vals_end = BS - 40;
        for i in 0..nkeys {
            let k = keys + u16::from_le_bytes([blk[toc + i * 4], blk[toc + i * 4 + 1]]) as usize;
            let v = u16::from_le_bytes([blk[toc + i * 4 + 2], blk[toc + i * 4 + 3]]) as usize;
            let start = u64_at(blk, k + 8);
            if v == 0xFFFF {
                // Entry without value: a single block. If it is the one searched for, the
                // key afterwards points to the start of the entry before it (which is free anyway).
                if start == block && i > 0 {
                    let prev = keys
                        + u16::from_le_bytes([blk[toc + (i - 1) * 4], blk[toc + (i - 1) * 4 + 1]])
                            as usize;
                    let other = u64_at(blk, prev + 8);
                    blk[k + 8..k + 16].copy_from_slice(&other.to_le_bytes());
                    patched += 1;
                }
                continue;
            }
            let count = u64_at(blk, vals_end - v);
            if (start..start + count).contains(&block) {
                assert!(block > start);
                blk[vals_end - v..vals_end - v + 8].copy_from_slice(&(block - start).to_le_bytes());
                patched += 1;
            }
        }
        let c = fletcher64(&blk[8..]);
        blk[..8].copy_from_slice(&c.to_le_bytes());
    }
    patched
}

/// If a block of a deleted file is allocated again, only name and time remain. The driver
/// keeps freshly freed blocks in the free queue (in the bitmap they are still allocated);
/// the test shortens the free queue entry so that the file counts as allocated from the third block.
#[test]
fn apfs_deleted_overwritten_has_no_content() {
    let mut img = load("apfs-deleted");
    let off = {
        let fs = open_fs(img.clone());
        let state = fs.entries().iter().find_map(|e| e.deleted.clone()).unwrap();
        fs.data_offset(&format!("[deleted]/{state}/trash/over.bin"))
            .unwrap() as usize
    };
    let block = (off / BS + 2) as u64;
    let patched = cut_free_queue(&mut img, block);
    assert!(patched > 0, "free queue entry found");
    let fs = open_fs(img);
    let state = fs.entries().iter().find_map(|e| e.deleted.clone()).unwrap();
    let p = format!("[deleted]/{state}/trash/over.bin");
    let e = fs.entries().iter().find(|e| e.path == p).unwrap();
    assert_eq!((e.size, e.mtime), (0, Some(T_GONE)));
    assert!(read(fs.as_ref(), &p).is_empty());
    assert_eq!(fs.data_offset(&p), None);
    // The size the inode named stays: "content overwritten", not an empty file.
    assert_eq!(e.recorded_size, Some(100_000));
    assert_eq!(
        flown6_image::versions::locate(e).0,
        flown6_image::versions::StateKind::Deleted
    );
    assert!(flown6_image::versions::entry_content_unknown(e));
    let free = fs.unallocated().unwrap();
    assert!(!free.contains(block * BS as u64, 4096));
    assert!(free.contains((block - 1) * BS as u64, 4096));
    // The other files stay complete.
    let g = format!("[deleted]/{state}/trash/gone.bin");
    assert_eq!(read(fs.as_ref(), &g), pat(200_000, 7));
}

/// A snapshot keeps the earlier tree and the data: content without resorting to free blocks.
#[test]
fn apfs_deleted_held_by_snapshot() {
    let img = load("apfs-snapshot");
    let fs = open_fs(img.clone());
    let state = fs
        .entries()
        .iter()
        .find_map(|e| e.deleted.clone())
        .expect("deleted entries");
    check_deleted(fs.as_ref(), &state, false);
    check_free(
        &img,
        fs.as_ref(),
        &[
            ("keep/keep.txt", b"kept file\n"),
            ("keep/later.txt", b"later file\n"),
        ],
    );
}

/// Without earlier checkpoints (all superblocks except the newest invalid) there are no
/// deleted entries, the volume stays readable.
#[test]
fn apfs_deleted_needs_older_checkpoint() {
    let mut img = load("apfs-deleted");
    let sbs: Vec<(usize, u64)> = (1..img.len() / BS)
        .filter(|&b| {
            let blk = &img[b * BS..(b + 1) * BS];
            sealed(blk) && u32_at(blk, 32) == 0x4253_584E
        })
        .map(|b| (b, u64_at(&img, b * BS + 16)))
        .collect();
    let newest = sbs.iter().map(|s| s.1).max().unwrap();
    assert!(sbs.len() >= 2);
    for (b, xid) in sbs {
        if xid != newest {
            img[b * BS + 40] ^= 0xFF; // checksum breaks
        }
    }
    let fs = open_fs(img);
    assert!(fs.entries().iter().all(|e| e.deleted.is_none()));
    assert_eq!(read(fs.as_ref(), "keep/keep.txt"), b"kept file\n");
    assert!(fs.unallocated().is_some());
}

// --- transparently compressed deleted files ---------------------------------------------------

const INLINE: &[u8] = b"compressed inline data\n";

/// Content of `cmp/rsrc.bin` (`extras.py decmpfs`).
fn rsrc_content() -> Vec<u8> {
    (0..150_000u32)
        .map(|i| ((i * 7) + (i / 300)) as u8)
        .collect()
}

fn trash_path(fs: &dyn FileSystem, file: &str) -> String {
    let tail = format!("/trash/cmp/{file}");
    fs.entries()
        .iter()
        .find(|e| e.deleted.is_some() && e.path.ends_with(&tail))
        .unwrap_or_else(|| panic!("{tail} missing"))
        .path
        .clone()
}

fn trash_inode(img: &[u8], file: &str) -> u64 {
    let fs = open_fs(img.to_vec());
    let p = trash_path(fs.as_ref(), file);
    let e = fs.entries().iter().find(|e| e.path == p).unwrap();
    e.inode.as_deref().unwrap().parse().unwrap()
}

/// Calls `f` for every record (key offset, value offset) of all valid leaves of the
/// file system tree, also of the earlier states; recomputes the checksum of changed blocks.
fn patch_fs_leaves(img: &mut [u8], mut f: impl FnMut(&mut [u8], usize, usize) -> bool) -> usize {
    let mut patched = 0;
    for b in 0..img.len() / BS {
        let blk = &mut img[b * BS..(b + 1) * BS];
        let ty = u32_at(blk, 24) & 0xFFFF;
        let flags = u16::from_le_bytes([blk[32], blk[33]]);
        // Leaf node with variable keys, subtype file system tree
        if !sealed(blk) || !(ty == 2 || ty == 3) || flags & 2 == 0 || flags & 4 != 0 {
            continue;
        }
        if u32_at(blk, 28) != 0xE {
            continue;
        }
        let nkeys = u32_at(blk, 36) as usize;
        let toc = 56 + u16::from_le_bytes([blk[40], blk[41]]) as usize;
        let keys = toc + u16::from_le_bytes([blk[42], blk[43]]) as usize;
        let vals_end = if flags & 1 != 0 { BS - 40 } else { BS };
        let mut changed = false;
        for i in 0..nkeys {
            let t = toc + i * 8;
            let k = keys + u16::from_le_bytes([blk[t], blk[t + 1]]) as usize;
            let v = vals_end - u16::from_le_bytes([blk[t + 4], blk[t + 5]]) as usize;
            if f(blk, k, v) {
                changed = true;
                patched += 1;
            }
        }
        if changed {
            let c = fletcher64(&blk[8..]);
            blk[..8].copy_from_slice(&c.to_le_bytes());
        }
    }
    patched
}

/// Sets UF_COMPRESSED (`bsd_flags`) in all versions of the inode.
fn set_compressed(img: &mut [u8], ino: u64) {
    let n = patch_fs_leaves(img, |blk, k, v| {
        if u64_at(blk, k) != (3 << 60) | ino {
            return false;
        }
        blk[v + 68] |= 0x20;
        true
    });
    assert!(n > 0, "inode {ino} not found");
}

fn compressed_image() -> Vec<u8> {
    let mut img = load("apfs-deleted-cmp");
    for file in ["inline.txt", "rsrc.bin", "lzfse.bin"] {
        let ino = trash_inode(&img, file);
        set_compressed(&mut img, ino);
    }
    img
}

/// Deleted compressed files are read from the earlier state like allocated ones: data in the
/// attribute (type 3), in the resource fork as a data stream attribute (type 4), unsupported (11).
#[test]
fn apfs_deleted_decmpfs() {
    // Without UF_COMPRESSED they are empty files with attributes.
    let plain = open_fs(load("apfs-deleted-cmp"));
    let del: Vec<_> = plain
        .entries()
        .iter()
        .filter(|e| e.deleted.is_some())
        .map(|e| e.size)
        .collect();
    assert_eq!(del, [0, 0, 0]);

    let img = compressed_image();
    let fs = open_fs(img.clone());
    let live: Vec<_> = fs
        .entries()
        .iter()
        .filter(|e| e.deleted.is_none())
        .map(|e| (e.path.as_str(), e.size))
        .collect();
    assert_eq!(
        live,
        [
            ("keep/cmp/inline.txt", 0),
            ("keep/cmp/lzfse.bin", 0),
            ("keep/cmp/rsrc.bin", 0),
            ("keep/keep.txt", 10),
        ]
    );
    assert_eq!(
        fs.entries().iter().filter(|e| e.deleted.is_some()).count(),
        3
    );
    let entry = |p: &str| fs.entries().iter().find(|e| e.path == p).unwrap();

    let inline = trash_path(fs.as_ref(), "inline.txt");
    assert!(inline.starts_with("[deleted]/xid-"));
    let e = entry(&inline);
    assert_eq!((e.size, e.mtime), (INLINE.len() as u64 * 20, Some(T_KEEP)));
    assert_eq!(read(fs.as_ref(), &inline), INLINE.repeat(20));
    assert_eq!(fs.data_offset(&inline), None);
    assert_eq!(fs.allocated(&inline), None);

    let rsrc = trash_path(fs.as_ref(), "rsrc.bin");
    assert_eq!(entry(&rsrc).size, 150_000);
    assert_eq!(read(fs.as_ref(), &rsrc), rsrc_content());
    let mut r = fs.open(&rsrc).unwrap();
    std::io::Seek::seek(&mut r, std::io::SeekFrom::Start(131_070)).unwrap();
    let mut b = [0u8; 4];
    r.read_exact(&mut b).unwrap();
    assert_eq!(b, rsrc_content()[131_070..131_074]);

    // LZFSE with a damaged stream (`bvx2junk`): a deleted compressed file counts as recovered
    // only if it unpacks, so the content is lost (empty data fork, size 0).
    let lzfse = trash_path(fs.as_ref(), "lzfse.bin");
    assert_eq!(entry(&lzfse).size, 0);
    check_free(&img, fs.as_ref(), &[("keep/keep.txt", b"kept file\n")]);
}

/// The resource fork lies as a data stream in freed blocks. If one of them counts as
/// allocated again, there is no content; the file with data in the attribute is not affected.
#[test]
fn apfs_deleted_decmpfs_fork_overwritten() {
    let mut img = compressed_image();
    // The last block of the fork is stored raw: 0xFF, then the content from 131 072.
    let content = rsrc_content();
    let needle = [&[0xFF][..], &content[131_072..131_072 + 256]].concat();
    let hits: Vec<usize> = (0..img.len() - needle.len())
        .filter(|&p| img[p..p + needle.len()] == needle[..])
        .collect();
    assert_eq!(
        hits.len(),
        2,
        "fork of the allocated and of the deleted file"
    );
    let free = open_fs(img.clone()).unallocated().unwrap();
    let at = *hits
        .iter()
        .find(|&&p| free.contains((p / BS * BS) as u64, BS as u64))
        .expect("fork of the deleted file lies in free space");
    assert!(cut_free_queue(&mut img, (at / BS) as u64) > 0);
    let fs = open_fs(img);
    let rsrc = trash_path(fs.as_ref(), "rsrc.bin");
    let e = fs.entries().iter().find(|e| e.path == rsrc).unwrap();
    assert_eq!((e.size, e.mtime), (0, Some(T_KEEP)));
    assert!(read(fs.as_ref(), &rsrc).is_empty());
    let inline = trash_path(fs.as_ref(), "inline.txt");
    assert_eq!(read(fs.as_ref(), &inline), INLINE.repeat(20));
}

/// If the attribute cannot be unpacked (zlib data damaged), there is no content.
#[test]
fn apfs_deleted_decmpfs_damaged_attribute() {
    let mut img = compressed_image();
    let ino = trash_inode(&img, "inline.txt");
    let n = patch_fs_leaves(&mut img, |blk, k, v| {
        // xattr record of the inode with a decmpfs header in the value: flags(2) len(2) "fpmc" …
        if u64_at(blk, k) != (4 << 60) | ino || &blk[v + 4..v + 8] != b"fpmc" {
            return false;
        }
        blk[v + 4 + 18] ^= 0x55;
        true
    });
    assert!(n > 0);
    let fs = open_fs(img);
    let inline = trash_path(fs.as_ref(), "inline.txt");
    let e = fs.entries().iter().find(|e| e.path == inline).unwrap();
    assert_eq!((e.size, e.mtime), (0, Some(T_KEEP)));
    let rsrc = trash_path(fs.as_ref(), "rsrc.bin");
    assert_eq!(read(fs.as_ref(), &rsrc), rsrc_content());
}

// --- Robustness ------------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// Opens, reads all files (bounded) and queries free ranges; errors are allowed.
fn exercise(img: Vec<u8>) {
    let size = img.len() as u64;
    let Ok(Some(fs)) = probe(Arc::new(MemDevice(img))) else {
        return;
    };
    let mut buf = vec![0u8; 65536];
    for e in fs.entries().iter().take(500) {
        let _ = fs.data_offset(&e.path);
        let _ = fs.allocated(&e.path);
        let Ok(mut r) = fs.open(&e.path) else {
            continue;
        };
        let mut budget = 1usize << 20;
        while budget > 0 {
            match r.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => budget = budget.saturating_sub(n),
            }
        }
    }
    if let Some(f) = fs.unallocated() {
        let mut end = 0;
        for (o, l) in f.ranges {
            assert!(o >= end && l > 0 && o + l <= size);
            end = o + l;
        }
    }
}

#[test]
fn apfs_deleted_truncated_and_bitflips() {
    let n = std::env::var("FLOWN6_FUZZ_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(150usize);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for name in ["apfs-deleted", "apfs-snapshot", "apfs-deleted-cmp"] {
            let mut base = load(name);
            if name == "apfs-deleted-cmp" {
                for file in ["inline.txt", "rsrc.bin", "lzfse.bin"] {
                    let ino = trash_inode(&base, file);
                    set_compressed(&mut base, ino);
                }
            }
            for frac in [0usize, 1, 2, 3, 5, 8, 13, 21, 34, 55, 89] {
                exercise(base[..base.len() * frac / 100].to_vec());
            }
            let objects: Vec<usize> = (0..base.len() / BS)
                .filter(|&b| sealed(&base[b * BS..(b + 1) * BS]))
                .collect();
            let mut rng = Rng(0xA9F5_0123_4567_89AB ^ name.len() as u64);
            for i in 0..n {
                let mut img = base.clone();
                for _ in 0..1 + rng.next() % 4 {
                    let b = objects[(rng.next() % objects.len() as u64) as usize];
                    let off = b * BS + 8 + (rng.next() % 4088) as usize;
                    img[off] ^= 1 << (rng.next() % 8);
                    // every second round with recomputed checksum: the error reaches
                    // the parsers instead of only the checksum check
                    if i % 2 == 0 {
                        let c = fletcher64(&img[b * BS + 8..(b + 1) * BS]);
                        img[b * BS..b * BS + 8].copy_from_slice(&c.to_le_bytes());
                    }
                }
                exercise(img);
            }
        }
        let _ = tx.send(());
    });
    rx.recv_timeout(Duration::from_secs(600))
        .expect("fuzz run hangs or crashed");
}
