//! `FileSystem::unallocated()` (ADR 0028) of the XFS, UFS, JFS, ReiserFS, btrfs and UDF readers against the
//! existing test images: the ranges reported as free are ordered and non-overlapping,
//! contain no data of allocated files, contain the data of the deleted files and
//! match the superblock's free counter.

#![allow(clippy::unwrap_used)]

use flate2::read::GzDecoder;
use flown6_image::fs::{FileSystem, FreeSpace, probe};
use flown6_image::{BlockDevice, MemDevice};
use std::collections::HashSet;
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;

/// Loads an image; `*.img.gz.gz` (XFS) is packed twice.
fn load(name: &str) -> Vec<u8> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/fs");
    let single = dir.join(format!("{name}.img.gz"));
    let mut out = Vec::new();
    if single.exists() {
        GzDecoder::new(std::fs::File::open(single).unwrap())
            .read_to_end(&mut out)
            .unwrap();
    } else {
        let f = std::fs::File::open(dir.join(format!("{name}.img.gz.gz"))).unwrap();
        GzDecoder::new(GzDecoder::new(f))
            .read_to_end(&mut out)
            .unwrap();
    }
    out
}

struct Case {
    img: Vec<u8>,
    fs: Box<dyn FileSystem>,
    free: FreeSpace,
}

fn open(name: &str) -> Case {
    let img = load(name);
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img.clone()));
    let fs = probe(dev).unwrap().expect("file system recognised");
    let free = fs
        .unallocated()
        .unwrap_or_else(|| panic!("{name}: unallocated() returns None"));
    Case { img, fs, free }
}

/// Device offset of the first 2048-byte block with the content `block`.
fn hole_at(img: &[u8], block: &[u8]) -> u64 {
    let i = img.as_chunks::<2048>().0.iter().position(|b| b == block);
    i.unwrap() as u64 * 2048
}

fn be32(b: &[u8], o: usize) -> u64 {
    u64::from(u32::from_be_bytes(b[o..o + 4].try_into().unwrap()))
}
fn le32(b: &[u8], o: usize) -> u64 {
    u64::from(u32::from_le_bytes(b[o..o + 4].try_into().unwrap()))
}
fn be64(b: &[u8], o: usize) -> u64 {
    u64::from_be_bytes(b[o..o + 8].try_into().unwrap())
}
fn le64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

/// Common checks; returns the number of deleted entries whose data lies in free space.
fn check(name: &str, c: &Case, deleted_states: &[&str], min_live: usize) -> usize {
    let f = &c.free;
    let bs = u64::from(f.block);
    assert!(bs >= 512 && bs.is_power_of_two(), "{name}: Block {bs}");
    assert!(!f.ranges.is_empty(), "{name}: no free range");
    let mut prev_end = 0u64;
    for (i, &(o, l)) in f.ranges.iter().enumerate() {
        assert!(l > 0, "{name}: empty range");
        assert!(i == 0 || o > prev_end, "{name}: not merged/sorted");
        assert!(
            o + l <= c.img.len() as u64,
            "{name}: beyond the end of the device"
        );
        assert_eq!(l % bs, 0, "{name}: length not a multiple of the block size");
        prev_end = o + l;
    }
    assert_eq!(f.bytes(), f.ranges.iter().map(|r| r.1).sum::<u64>());

    // Blocks of big.bin (unique pattern) must not lie in any free range.
    let mut big = Vec::new();
    c.fs.open("big.bin").unwrap().read_to_end(&mut big).unwrap();
    assert_eq!(big.len(), 300_000);
    let blocks: HashSet<&[u8]> = big.chunks_exact(bs as usize).collect();
    for &(o, l) in &f.ranges {
        let area = &c.img[o as usize..(o + l) as usize];
        for (k, b) in area.chunks_exact(bs as usize).enumerate() {
            assert!(
                !blocks.contains(b),
                "{name}: block of big.bin in free range at {}",
                o + k as u64 * bs
            );
        }
    }

    // The first data range of allocated files is not free, that of deleted files is.
    let mut live = 0;
    let mut gone = 0;
    for e in c.fs.entries() {
        if e.size == 0 {
            continue;
        }
        let Some(off) = c.fs.data_offset(&e.path) else {
            continue;
        };
        match e.deleted.as_deref() {
            None => {
                assert!(!f.contains(off, 1), "{name}: {} lies in free space", e.path);
                live += 1;
            }
            Some(state) if deleted_states.iter().any(|s| state.starts_with(s)) => {
                assert!(
                    f.contains(off, 1),
                    "{name}: deleted file {} ({off}) not in free space",
                    e.path
                );
                gone += 1;
            }
            Some(_) => {}
        }
    }
    assert!(
        live >= min_live,
        "{name}: only {live} allocated files checked"
    );
    gone
}

#[test]
fn xfs_free_space_from_bnobt() {
    for name in ["xfs", "xfs4"] {
        let c = open(name);
        assert_eq!(c.free.block, 4096);
        let gone = check(name, &c, &["unalloc"], 100);
        assert!(gone >= 1, "{name}: deleted files in free space");
        // sb_fdblocks also counts the blocks of the AG free lists (AGFL), which are not in the bnobt,
        // and subtracts reserves: the sums are close to each other.
        let fd = be64(&c.img, 144) * 4096;
        let got = c.free.bytes();
        assert!(got.abs_diff(fd) < 1 << 20, "{name}: {got} vs fdblocks {fd}");
    }
}

#[test]
fn ufs_free_space_from_cg_bitmaps() {
    for (name, sb, be, ufs2) in [
        // makefs also creates the UFS2 superblock at 8 KiB.
        ("ufs1", 8192usize, false, false),
        ("ufs2", 8192, false, true),
        ("ufs2-be", 8192, true, true),
    ] {
        let c = open(name);
        let gone = check(name, &c, &["unalloc"], 100);
        assert!(gone >= 1, "{name}: deleted files in free space");
        let b = &c.img[sb..];
        let r32 = |o| if be { be32(b, o) } else { le32(b, o) };
        let r64 = |o| if be { be64(b, o) } else { le64(b, o) };
        let (fsize, frag) = (r32(52), r32(56));
        assert_eq!(u64::from(c.free.block), fsize, "{name}");
        // fs_cstotal: free blocks × fragments per block + free fragments.
        let (nbfree, nffree) = if ufs2 {
            (r64(1016), r64(1032))
        } else {
            (r32(196), r32(204))
        };
        let counted = (nbfree * frag + nffree) * fsize;
        let got = c.free.bytes();
        // The deletion state is simulated by a script (README): the bitmap is adjusted, the
        // sums in the superblock not necessarily – the deviation stays small.
        assert!(
            got.abs_diff(counted) <= 64 * 1024,
            "{name}: frei {got}, Superblock {counted}"
        );
    }
}

#[test]
fn jfs_free_space_from_block_map() {
    let c = open("jfs");
    assert_eq!(c.free.block, 4096);
    let gone = check("jfs", &c, &["unalloc"], 100);
    assert!(gone >= 1);
    assert!(c.free.bytes() > c.img.len() as u64 / 2);
}

#[test]
fn reiserfs_free_space_from_bitmap() {
    for name in ["reiserfs", "reiserfs35"] {
        let c = open(name);
        // Superblock at 64 KiB (new layout) or 8 KiB (old), recognisable by the magic.
        let sb = [65536usize, 8192]
            .into_iter()
            .find(|&o| c.img[o + 52..].starts_with(b"ReIsEr"))
            .unwrap();
        // Files recovered from the journal: the blocks behind an indirect item are
        // free; a tail in the leaf copy in the journal lies in allocated blocks and therefore has
        // no `data_offset`.
        let gone = check(name, &c, &["journal"], 5);
        assert_eq!(gone, 1, "{name}: deleted_big.bin");
        let journal = le32(&c.img, sb + 12) * u64::from(c.free.block);
        for e in c.fs.entries().iter().filter(|e| e.deleted.is_some()) {
            let off = c.fs.data_offset(&e.path);
            assert_eq!(
                off.is_none(),
                e.path.ends_with("deleted_tail.txt"),
                "{name}: {}",
                e.path
            );
            // The content of the tail really is in the journal.
            if off.is_none() {
                let mut data = Vec::new();
                c.fs.open(&e.path).unwrap().read_to_end(&mut data).unwrap();
                let at = c.img.windows(data.len()).position(|w| w == data).unwrap() as u64;
                let len = (le32(&c.img, sb + 20) + 1) * u64::from(c.free.block);
                assert!(at >= journal && at < journal + len, "{name}: tail at {at}");
                assert!(!c.free.contains(at, 1));
            }
        }
        let free_blocks = le32(&c.img, sb + 4);
        assert_eq!(
            c.free.bytes(),
            free_blocks * u64::from(c.free.block),
            "{name}: free counter of the superblock"
        );
    }
}

#[test]
fn btrfs_free_space_from_extent_tree() {
    let c = open("btrfs");
    assert_eq!(c.free.block, 4096);
    // Small files lie inline in the tree (no `data_offset`).
    // The extents of the deleted file (older state `gen-N`) are free today.
    let gone = check("btrfs", &c, &["gen-"], 5);
    assert!(gone >= 1);
    let sb = &c.img[0x10000..];
    let (total, used) = (le64(sb, 0x70), le64(sb, 0x78));
    let got = c.free.bytes();
    // Metadata is stored twice (DUP): at least `bytes_used` is physically allocated.
    assert!(got > 0 && got <= total - used, "{got} vs {total} - {used}");
    // Most of an almost empty 128 MiB image is free.
    assert!(got > total / 2, "{got} of {total}");
    // The superblock and its copy at 64 MiB are never free.
    assert!(!c.free.contains(0x10000, 4096));
    assert!(!c.free.contains(0x400_0000, 4096));
}

#[test]
fn read_only_formats_report_none() {
    for name in [
        "squashfs-gzip",
        "erofs-plain",
        "iso_plain",
        "udf-bridge",
        "udfvat150",
        "udfvat201",
        "udfvat260",
    ] {
        let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(load(name)));
        let fs = probe(dev).unwrap().unwrap();
        assert!(fs.unallocated().is_none(), "{name}");
    }
}

/// UDF: unallocated space bitmap of the partition (mkudffs + kernel driver). The sum of the
/// free blocks equals the free space table in the logical volume integrity descriptor.
#[test]
fn udf_free_space_from_space_bitmap() {
    for (name, lbs) in [
        ("udf102", 512u64),
        // Sparable partition (sparing table).
        ("udf150", 2048),
        ("udf201", 2048),
        // Metadata partition: the bitmap of the physical partition applies.
        ("udf250", 2048),
        ("udf260", 4096),
        // Unallocated space table instead of bitmap (`scripts/stage_udf_table.sh`).
        ("udf-table", 2048),
    ] {
        let c = open(name);
        if name == "udf-table" {
            // Several extents: the gap of the deleted hole.bin and the rest of the partition.
            assert!(c.free.ranges.len() >= 2, "{:?}", c.free.ranges);
            let hole: Vec<u8> = (0..=255u8).cycle().take(2048).collect();
            let at = hole_at(&c.img, &hole);
            assert!(c.free.contains(at, 2048), "hole.bin at {at} is free");
        }
        assert_eq!(u64::from(c.free.block), lbs, "{name}");
        // The deleted file in udf201 was still open when the image was copied: its file entry
        // (data in the ICB) is still allocated and does not count here.
        check(name, &c, &[], 100);
        // Search the LVID (tag 9) with a valid tag checksum; free space table from byte 80.
        let lvid = (0..c.img.len() - 512)
            .step_by(512)
            .map(|o| &c.img[o..o + 512])
            .find(|d| {
                let sum = (0..16)
                    .filter(|i| *i != 4)
                    .fold(0u8, |s, i| s.wrapping_add(d[i]));
                d[..2] == [9, 0] && d[2] != 0 && sum == d[4]
            })
            .unwrap_or_else(|| panic!("{name}: no LVID"));
        assert_eq!(
            c.free.bytes(),
            le32(lvid, 80) * lbs,
            "{name}: Free Space Table"
        );
    }
}

// --- btrfs: block group tree, open log tree, extent tree v2 ---------------------------------

const BTRFS_SB: usize = 0x10000;

fn free_of(img: &[u8]) -> Option<FreeSpace> {
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img.to_vec()));
    probe(dev).unwrap().expect("btrfs recognised").unallocated()
}

/// Device offsets of the 4 KiB blocks with the pattern of the generation script (block k = k as u32 LE
/// + tag, 512 times).
fn tagged(img: &[u8], tag: &[u8; 4]) -> Vec<u64> {
    img.as_chunks::<4096>()
        .0
        .iter()
        .enumerate()
        .filter(|(_, b)| &b[4..8] == tag && b[..8] == b[4088..])
        .map(|(i, _)| i as u64 * 4096)
        .collect()
}

/// `btrfs-log.img.gz` (`scripts/stage_btrfs_log.sh`): block group tree and open log tree.
/// The file written via fsync is only in the log tree; its extents and the log nodes
/// count as allocated.
#[test]
fn btrfs_block_group_tree_and_open_log_tree() {
    let img = load("btrfs-log");
    let sb = &img[BTRFS_SB..];
    assert_eq!(le64(sb, 0xb4) & 0xb, 0xb, "FST valid + block group tree");
    assert_ne!(le64(sb, 0x60), 0, "log_root set");
    let nodesize = le32(sb, 0x94);
    let free = free_of(&img).expect("free space despite open log tree");
    let (keep, sync, gone) = (
        tagged(&img, b"KEEP"),
        tagged(&img, b"SYNC"),
        tagged(&img, b"GONE"),
    );
    assert_eq!((keep.len(), sync.len(), gone.len()), (40, 50, 30));
    for &o in keep.iter().chain(&sync) {
        assert!(
            !free.contains(o, 4096),
            "allocated block {o} reported as free"
        );
    }
    // gone.bin was deleted before the last commit.
    for &o in &gone {
        assert!(
            free.contains(o, 4096),
            "block {o} of the deleted file not free"
        );
    }

    // Cross-check: without `log_root` only the extent tree counts – then exactly the extents of the
    // file from the log and the two log nodes (log root, log tree of the subvolume) are free.
    let mut no_log = img.clone();
    no_log[BTRFS_SB + 0x60..BTRFS_SB + 0x68].fill(0);
    let committed = free_of(&no_log).unwrap();
    for &o in &sync {
        assert!(committed.contains(o, 4096));
    }
    assert_eq!(
        committed.bytes() - free.bytes(),
        sync.len() as u64 * 4096 + 2 * nodesize
    );

    // Log root not readable → no information.
    let mut broken = img.clone();
    broken[BTRFS_SB + 0x60] ^= 0x10;
    assert!(free_of(&broken).is_none());
}

/// Extent tree v2 (simulated: incompat bit set in the superblock; no tool writes the
/// format outside experimental builds): the allocation then comes from the free space tree
/// and must equal the result from the extent tree – on both real images, with
/// FREE_SPACE_EXTENT entries of the kernel driver.
#[test]
fn btrfs_free_space_tree_matches_extent_tree() {
    for name in ["btrfs", "btrfs-log"] {
        let img = load(name);
        let from_extents = free_of(&img).unwrap();
        let mut v2 = img.clone();
        v2[BTRFS_SB + 0xbc + 1] |= 0x20; // INCOMPAT_EXTENT_TREE_V2 = 0x2000
        let from_fst = free_of(&v2).unwrap_or_else(|| panic!("{name}: FST not readable"));
        assert_eq!(from_fst, from_extents, "{name}");
        // Without a valid free space tree there is no information for v2.
        v2[BTRFS_SB + 0xb4] &= !0x2;
        assert!(free_of(&v2).is_none(), "{name}");
    }
}
