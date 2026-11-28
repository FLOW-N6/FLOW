//! Unit tests with small, hand-built XFS structures (hostile input).

use super::dir::{DirEnt, data_block, shortform};
use super::*;
use crate::MemDevice;

const BS: usize = 4096;
const ISZ: usize = 512;

fn put16(b: &mut [u8], o: usize, v: u16) {
    b[o..o + 2].copy_from_slice(&v.to_be_bytes());
}
fn put32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_be_bytes());
}
fn put64(b: &mut [u8], o: usize, v: u64) {
    b[o..o + 8].copy_from_slice(&v.to_be_bytes());
}

fn ext_rec(off: u64, start: u64, len: u64, unwritten: bool) -> [u8; 16] {
    let l0 = (u64::from(unwritten) << 63) | (off << 9) | (start >> 43);
    let l1 = (start << 21) | len;
    let mut r = [0u8; 16];
    r[..8].copy_from_slice(&l0.to_be_bytes());
    r[8..].copy_from_slice(&l1.to_be_bytes());
    r
}

/// v5 file system: 1 AG of 64 blocks, 512-byte inodes, root inode 128 (block 16).
fn image() -> Vec<u8> {
    let mut img = vec![0u8; 64 * BS];
    let sb = &mut img[..512];
    put32(sb, 0, SB_MAGIC);
    put32(sb, 4, BS as u32);
    put64(sb, 8, 64);
    put64(sb, 56, 128);
    put32(sb, 84, 64);
    put32(sb, 88, 1);
    put16(sb, 100, 5);
    put16(sb, 102, 512);
    put16(sb, 104, ISZ as u16);
    put16(sb, 106, (BS / ISZ) as u16);
    sb[120] = 12;
    sb[121] = 9;
    sb[122] = 9;
    sb[123] = 3;
    sb[124] = 6;
    put32(sb, 216, INCOMPAT_FTYPE);
    img
}

fn inode(img: &mut [u8], ino: u64, mode: u16, format: u8) -> &mut [u8] {
    let off = 16 * BS + (ino as usize - 128) * ISZ;
    let r = &mut img[off..off + ISZ];
    put16(r, 0, INODE_MAGIC);
    put16(r, 2, mode);
    r[4] = 3;
    r[5] = format;
    put64(r, 152, ino);
    r
}

fn open(img: Vec<u8>) -> Result<Xfs> {
    let head = img[..512].to_vec();
    Xfs::open(Arc::new(MemDevice(img)), &head)
}

#[test]
fn extent_record_roundtrip() {
    let e = parse_ext(&ext_rec(12345, (3 << 40) | 77, 2_000_000, true));
    assert_eq!(
        e,
        Ext {
            off: 12345,
            start: (3 << 40) | 77,
            len: 2_000_000,
            unwritten: true
        }
    );
}

#[test]
fn small_file_system() {
    let mut img = image();
    let root = inode(&mut img, 128, 0o40755, FMT_LOCAL);
    // shortform: 1 entry, 4-byte inodes, parent 128; "a.txt" ftype 1 → 129
    let f = &mut root[176..];
    f[0] = 1;
    put32(f, 2, 128);
    f[6] = 5;
    f[9..14].copy_from_slice(b"a.txt");
    f[14] = 1;
    put32(f, 15, 129);
    let file = inode(&mut img, 129, 0o100644, FMT_EXTENTS);
    put64(file, 56, 10_000);
    put32(file, 76, 2);
    put64(file, 120, DIFLAG2_BIGTIME);
    put64(
        file,
        40,
        (BIGTIME_EPOCH_OFFSET as u64 + 1_600_000_000) * 1_000_000_000,
    );
    file[176..192].copy_from_slice(&ext_rec(0, 40, 1, false));
    file[192..208].copy_from_slice(&ext_rec(2, 41, 1, true));
    img[40 * BS..41 * BS].fill(0xAB);
    img[41 * BS..42 * BS].fill(0xCD);
    let fs = open(img).unwrap();
    let e = &fs.entries()[0];
    assert_eq!(e.path, "a.txt");
    assert_eq!(e.mtime, Some(1_600_000_000));
    let mut data = Vec::new();
    fs.open("a.txt").unwrap().read_to_end(&mut data).unwrap();
    assert_eq!(data.len(), 10_000);
    assert!(data[..BS].iter().all(|&b| b == 0xAB));
    assert!(
        data[BS..].iter().all(|&b| b == 0),
        "hole and unwritten read zeros"
    );
    assert_eq!(
        fs.allocated("a.txt"),
        Some(BS as u64 + (10_000 - 2 * BS as u64))
    );
    assert_eq!(fs.data_offset("a.txt"), Some(40 * BS as u64));
}

#[test]
fn bmbt_shared_block_is_rejected() {
    let mut img = image();
    let root = inode(&mut img, 128, 0o40755, FMT_BTREE);
    put64(root, 56, 4096);
    // Root level 2 → block 20 (level 1) → block 21 twice (leaf)
    let f = &mut root[176..];
    put16(f, 0, 2);
    put16(f, 2, 1);
    let maxrecs = (ISZ - 176 - 4) / 16;
    put64(f, 4 + maxrecs * 8, 20);
    let n = &mut img[20 * BS..21 * BS];
    put32(n, 0, BMA3_MAGIC);
    put16(n, 4, 1);
    put16(n, 6, 2);
    let maxrecs = (BS - 72) / 16;
    put64(n, 72 + maxrecs * 8, 21);
    put64(n, 72 + maxrecs * 8 + 8, 21);
    let l = &mut img[21 * BS..22 * BS];
    put32(l, 0, BMA3_MAGIC);
    put16(l, 6, 1);
    l[72..88].copy_from_slice(&ext_rec(0, 30, 1, false));
    // The root directory is rejected; the file system still opens (deleted and orphaned files
    // stay reachable) and says why the live tree is missing.
    let fs = open(img).unwrap();
    assert!(fs.entries().is_empty());
    let w = fs.warnings();
    assert!(w.iter().any(|w| w.contains("root directory")), "{w:?}");
}

/// An unreadable root inode costs only the live tree, as in ext4: no error, but a warning.
#[test]
fn unreadable_root_inode_warns_and_continues() {
    let mut img = image();
    // No inode magic at the root inode; a regular file as root is not a directory either.
    let fs = open(img.clone()).unwrap();
    assert!(fs.warnings().iter().any(|w| w.contains("root inode")));
    inode(&mut img, 128, 0o100644, FMT_EXTENTS);
    let fs = open(img).unwrap();
    let w = fs.warnings();
    assert!(w.iter().any(|w| w.contains("not a directory")), "{w:?}");
}

#[test]
fn hostile_superblocks() {
    let mut rng = 0x1234_5678_9abc_def0u64;
    for i in 0..2000 {
        let mut img = image();
        for _ in 0..1 + i % 8 {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            let p = (rng % 512) as usize;
            img[p] ^= 1 << (rng >> 60 & 7);
        }
        img.truncate(if i % 3 == 0 {
            64 * BS
        } else {
            512 * (i % 200) + 512
        });
        let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img.clone()));
        let _ = probe(&dev, &img);
    }
    // Without magic: not recognised
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(vec![0u8; 4096]));
    assert!(probe(&dev, &[0u8; 4096]).unwrap().is_none());
}

#[test]
fn directory_parsers_survive_garbage() {
    let mut rng = 0xdead_beef_u64;
    let mut out = Vec::new();
    for i in 0..3000 {
        let mut b = vec![0u8; 4096];
        for x in b.iter_mut() {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            *x = rng as u8;
        }
        let magic = [0x5844_3242u32, 0x5844_3244, 0x5844_4233, 0x5844_4433][i % 4];
        put32(&mut b, 0, magic);
        out.clear();
        data_block(&b, i % 2 == 0, &mut out, &mut |_, _| {});
        shortform(&b[..(i % 400)], i % 2 == 0, &mut out);
    }
}

#[test]
fn deleted_name_survives_in_free_region() {
    // Data block v3 with two entries; the second is "deleted".
    let mut b = vec![0u8; 4096];
    put32(&mut b, 0, 0x5844_4433);
    let mut p = 64;
    for (name, ino) in [("keep.txt", 0x1_0000_0131u64), ("gone.txt", 0x1_0000_0132)] {
        put64(&mut b, p, ino);
        b[p + 8] = name.len() as u8;
        b[p + 9..p + 9 + name.len()].copy_from_slice(name.as_bytes());
        b[p + 9 + name.len()] = 1;
        let size = (8 + 1 + name.len() + 1 + 2).div_ceil(8) * 8;
        put16(&mut b, p + size - 2, p as u16);
        p += size;
    }
    // Rest of the block free, then merge the second entry with the free rest.
    let gone_at = 64 + 24;
    put16(&mut b, gone_at, 0xFFFF);
    put16(&mut b, gone_at + 2, (4096 - gone_at) as u16);
    put16(&mut b, 4094, gone_at as u16);
    let mut out = Vec::new();
    let mut names = Vec::new();
    data_block(&b, true, &mut out, &mut |lo, n| names.push((lo, n)));
    assert_eq!(
        out,
        vec![DirEnt {
            name: "keep.txt".into(),
            ino: 0x1_0000_0131,
            ftype: 1
        }]
    );
    assert_eq!(names, vec![(0x132, "gone.txt".to_string())]);
}

/// A broken `sb_agcount` (2^32 − 1) must not lead to billions of AG reads or a per-AG list of
/// that length: AGs beyond the end of the device are dropped.
#[test]
fn huge_agcount_is_bounded_by_the_device() {
    let mut img = image();
    put32(&mut img, 88, u32::MAX);
    let root = inode(&mut img, 128, 0o40755, FMT_LOCAL);
    root[176] = 0;
    let fs = open(img).unwrap();
    assert_eq!(fs.g.agcount, 1);
}
