//! Unit tests with a hand-built mini btrfs (one chunk, one leaf each for the chunk,
//! root and FS tree) and hostile input.

#![allow(clippy::unwrap_used)]

use super::*;
use crate::MemDevice;
use std::io::{Read, Seek, SeekFrom};

const NS: usize = 4096;
const L: u64 = 0x10_0000;
const FSID: [u8; 16] = [0x42; 16];

fn put(b: &mut [u8], o: usize, v: &[u8]) {
    b[o..o + v.len()].copy_from_slice(v);
}

fn key(obj: u64, ty: u8, off: u64) -> Vec<u8> {
    let mut k = obj.to_le_bytes().to_vec();
    k.push(ty);
    k.extend_from_slice(&off.to_le_bytes());
    k
}

fn header(n: &mut [u8], bytenr: u64, level: u8, nritems: usize) {
    put(n, 0x20, &FSID);
    put(n, 0x30, &bytenr.to_le_bytes());
    put(n, 0x50, &1u64.to_le_bytes());
    put(n, 0x60, &(nritems as u32).to_le_bytes());
    n[0x64] = level;
}

fn leaf(bytenr: u64, items: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
    let mut n = vec![0u8; NS];
    header(&mut n, bytenr, 0, items.len());
    let mut end = NS - tree::HDR;
    for (i, (k, d)) in items.iter().enumerate() {
        end -= d.len();
        let o = tree::HDR + i * 25;
        put(&mut n, o, k);
        put(&mut n, o + 17, &(end as u32).to_le_bytes());
        put(&mut n, o + 21, &(d.len() as u32).to_le_bytes());
        put(&mut n, tree::HDR + end, d);
    }
    n
}

fn chunk_item() -> Vec<u8> {
    let mut c = vec![0u8; 48 + 32];
    put(&mut c, 0, &(1u64 << 20).to_le_bytes()); // length
    put(&mut c, 16, &65536u64.to_le_bytes()); // stripe_len
    put(&mut c, 24, &7u64.to_le_bytes()); // DATA|SYSTEM|METADATA, SINGLE
    put(&mut c, 44, &1u16.to_le_bytes());
    put(&mut c, 48, &1u64.to_le_bytes()); // devid
    put(&mut c, 56, &L.to_le_bytes()); // physical = logical
    c
}

fn inode(mode: u32, size: u64) -> Vec<u8> {
    let mut i = vec![0u8; 160];
    put(&mut i, 0, &1u64.to_le_bytes());
    put(&mut i, 16, &size.to_le_bytes());
    put(&mut i, 52, &mode.to_le_bytes());
    put(&mut i, 136, &1_600_000_000i64.to_le_bytes());
    i
}

fn dir_index(target: u64, name: &str) -> Vec<u8> {
    let mut d = key(target, INODE_ITEM, 0);
    d.extend_from_slice(&1u64.to_le_bytes());
    d.extend_from_slice(&0u16.to_le_bytes());
    d.extend_from_slice(&(name.len() as u16).to_le_bytes());
    d.push(1);
    d.extend_from_slice(name.as_bytes());
    d
}

fn extent(ty: u8, comp: u8, ram: u64, tail: &[u8]) -> Vec<u8> {
    let mut e = 1u64.to_le_bytes().to_vec();
    e.extend_from_slice(&ram.to_le_bytes());
    e.extend_from_slice(&[comp, 0, 0, 0, ty]);
    e.extend_from_slice(tail);
    e
}

fn regular(disk: u64, disk_len: u64, off: u64, num: u64) -> Vec<u8> {
    let mut t = Vec::new();
    for v in [disk, disk_len, off, num] {
        t.extend_from_slice(&v.to_le_bytes());
    }
    extent(1, 0, disk_len, &t)
}

/// Mini image: `a.txt` (inline "hello"), `b.bin` (8 KiB 0xAB, regular), `c.bin` (hole +
/// 4 KiB 0xCD from 4096, size 12 KiB).
fn image() -> Vec<u8> {
    let mut img = vec![0u8; 2 << 20];
    let sb = 0x10000;
    put(&mut img, sb + 0x20, &FSID);
    put(&mut img, sb + 0x30, &0x10000u64.to_le_bytes());
    put(&mut img, sb + 0x40, MAGIC);
    put(&mut img, sb + 0x48, &1u64.to_le_bytes());
    put(&mut img, sb + 0x50, &(L + 0x1000).to_le_bytes());
    put(&mut img, sb + 0x58, &L.to_le_bytes());
    put(&mut img, sb + 0x88, &1u64.to_le_bytes());
    put(&mut img, sb + 0x90, &4096u32.to_le_bytes());
    put(&mut img, sb + 0x94, &(NS as u32).to_le_bytes());
    put(&mut img, sb + 0xa4, &1u64.to_le_bytes());
    put(&mut img, sb + 0xc9, &1u64.to_le_bytes());
    let mut sys = key(256, tree::CHUNK_ITEM, L);
    sys.extend_from_slice(&chunk_item());
    put(&mut img, sb + 0xa0, &(sys.len() as u32).to_le_bytes());
    put(&mut img, sb + 0x32b, &sys);
    let chunk = leaf(L, &[(key(256, tree::CHUNK_ITEM, L), chunk_item())]);
    put(&mut img, L as usize, &chunk);
    let mut ri = vec![0u8; 439];
    put(&mut ri, 160, &1u64.to_le_bytes());
    put(&mut ri, 168, &256u64.to_le_bytes());
    put(&mut ri, 176, &(L + 0x2000).to_le_bytes());
    put(&mut ri, 216, &1u32.to_le_bytes());
    let root = leaf(L + 0x1000, &[(key(FS_TREE, ROOT_ITEM, 0), ri)]);
    put(&mut img, L as usize + 0x1000, &root);
    let mut inline = extent(0, 0, 5, b"hello");
    inline.truncate(21 + 5);
    let fs = leaf(
        L + 0x2000,
        &[
            (key(256, INODE_ITEM, 0), inode(S_IFDIR | 0o755, 0)),
            (key(256, DIR_INDEX, 2), dir_index(257, "a.txt")),
            (key(256, DIR_INDEX, 3), dir_index(258, "b.bin")),
            (key(256, DIR_INDEX, 4), dir_index(259, "c.bin")),
            (key(257, INODE_ITEM, 0), inode(S_IFREG | 0o644, 5)),
            (key(257, EXTENT_DATA, 0), inline),
            (key(258, INODE_ITEM, 0), inode(S_IFREG | 0o644, 8192)),
            (
                key(258, EXTENT_DATA, 0),
                regular(L + 0x10000, 8192, 0, 8192),
            ),
            (key(259, INODE_ITEM, 0), inode(S_IFREG | 0o644, 12288)),
            (
                key(259, EXTENT_DATA, 4096),
                regular(L + 0x12000, 8192, 4096, 4096),
            ),
        ],
    );
    put(&mut img, L as usize + 0x2000, &fs);
    img[L as usize + 0x10000..L as usize + 0x12000].fill(0xAB);
    img[L as usize + 0x13000..L as usize + 0x14000].fill(0xCD);
    img
}

fn open(img: Vec<u8>) -> Result<Option<Box<dyn FileSystem>>> {
    let head = img[..super::super::HEAD_LEN.min(img.len())].to_vec();
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img));
    probe(&dev, &head)
}

fn read(fs: &dyn FileSystem, p: &str) -> Vec<u8> {
    let mut v = Vec::new();
    fs.open(p).unwrap().read_to_end(&mut v).unwrap();
    v
}

#[test]
fn mini_image_reads() {
    let fs = open(image()).unwrap().unwrap();
    let paths: Vec<_> = fs.entries().iter().map(|e| e.path.as_str()).collect();
    assert_eq!(paths, ["a.txt", "b.bin", "c.bin"]);
    assert_eq!(read(fs.as_ref(), "a.txt"), b"hello");
    assert_eq!(read(fs.as_ref(), "b.bin"), vec![0xAB; 8192]);
    let c = read(fs.as_ref(), "c.bin");
    assert!(c[..4096].iter().all(|&b| b == 0) && c[4096..8192].iter().all(|&b| b == 0xCD));
    assert!(c[8192..].iter().all(|&b| b == 0));
    let mut r = fs.open("c.bin").unwrap();
    r.seek(SeekFrom::Start(8191)).unwrap();
    let mut b = [0u8; 2];
    r.read_exact(&mut b).unwrap();
    assert_eq!(b, [0xCD, 0]);
    assert_eq!(fs.allocated("c.bin"), Some(4096));
    assert_eq!(fs.data_offset("c.bin"), Some(L + 0x13000));
    assert_eq!(fs.entries()[0].inode.as_deref(), Some("5:257"));
}

/// A subvolume no directory entry points to appears under `[subvol-<id>]/`.
#[test]
fn unlinked_subvolume_gets_prefix() {
    let mut img = image();
    let mut ri = vec![0u8; 439];
    put(&mut ri, 160, &1u64.to_le_bytes());
    put(&mut ri, 168, &256u64.to_le_bytes());
    put(&mut ri, 176, &(L + 0x2000).to_le_bytes());
    put(&mut ri, 216, &1u32.to_le_bytes());
    let root = leaf(
        L + 0x1000,
        &[
            (key(FS_TREE, ROOT_ITEM, 0), ri.clone()),
            (key(300, ROOT_ITEM, 0), ri),
        ],
    );
    put(&mut img, L as usize + 0x1000, &root);
    let fs = open(img).unwrap().unwrap();
    let e = fs
        .entries()
        .iter()
        .find(|e| e.path == "[subvol-300]/b.bin")
        .unwrap();
    assert_eq!(e.inode.as_deref(), Some("300:258"));
    assert_eq!(read(fs.as_ref(), "[subvol-300]/b.bin"), vec![0xAB; 8192]);
    assert_eq!(fs.entries().len(), 6);
}

#[test]
fn no_magic_is_none() {
    let mut img = image();
    img[0x10040] = b'x';
    assert!(open(img).unwrap().is_none());
    assert!(open(vec![0u8; 1000]).unwrap().is_none());
}

/// Root tree as an inner node that points to itself: error instead of an endless loop.
#[test]
fn self_referencing_node_is_error() {
    let mut img = image();
    let o = L as usize + 0x1000;
    let mut n = vec![0u8; NS];
    header(&mut n, L + 0x1000, 1, 1);
    put(&mut n, tree::HDR, &key(0, 0, 0));
    put(&mut n, tree::HDR + 17, &(L + 0x1000).to_le_bytes());
    put(&mut n, tree::HDR + 25, &1u64.to_le_bytes());
    put(&mut img, o, &n);
    img[0x10000 + 0xc6] = 1;
    assert!(open(img).is_err());
}

/// Directory that contains itself, and two names for the same file.
#[test]
fn directory_cycle_terminates() {
    let mut img = image();
    let fs = leaf(
        L + 0x2000,
        &[
            (key(256, INODE_ITEM, 0), inode(S_IFDIR | 0o755, 0)),
            (key(256, DIR_INDEX, 2), dir_index(256, "self")),
            (key(256, DIR_INDEX, 3), dir_index(257, "x")),
            (key(256, DIR_INDEX, 4), dir_index(257, "x")),
            (key(257, INODE_ITEM, 0), inode(S_IFREG | 0o644, 3)),
        ],
    );
    put(&mut img, L as usize + 0x2000, &fs);
    let fs = open(img).unwrap().unwrap();
    assert_eq!(fs.entries().len(), 1);
    assert_eq!(read(fs.as_ref(), "x"), [0, 0, 0]);
}

#[test]
fn truncated_and_random_input_never_panics() {
    let img = image();
    for cut in (0..img.len()).step_by(4096) {
        let _ = open(img[..cut].to_vec()).map(|fs| fs.map(|fs| fs.entries().len()));
    }
    let mut x = 0x1234_5678_9abc_def0u64;
    for round in 0..300 {
        let mut m = img.clone();
        for _ in 0..1 + round % 24 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let region = [
                0x10000usize,
                L as usize,
                L as usize + 0x1000,
                L as usize + 0x2000,
            ][(x % 4) as usize];
            m[region + (x >> 8) as usize % 4096] ^= 1 << ((x >> 40) % 8);
        }
        if let Ok(Some(fs)) = open(m) {
            for e in fs.entries() {
                let _ = fs.allocated(&e.path);
                if let Ok(mut r) = fs.open(&e.path) {
                    let mut buf = vec![0u8; 1 << 16];
                    while matches!(r.read(&mut buf), Ok(n) if n > 0) {}
                }
            }
        }
    }
}

/// btrfs LZO: a segment header that no longer fits into the sector starts in the next sector.
#[test]
fn lzo_segments_skip_sector_tail() {
    let n = 4066usize;
    let mut seg1 = vec![0u8];
    seg1.extend_from_slice(&[0u8; 15]);
    seg1.push(223);
    seg1.extend(std::iter::repeat_n(b'a', n));
    seg1.extend_from_slice(&[0x11, 0, 0]);
    assert_eq!(seg1.len(), 4086);
    let seg2 = [17 + 3, b'x', b'y', b'z', 0x11, 0, 0];
    let mut s = vec![0u8; 4];
    s.extend_from_slice(&(seg1.len() as u32).to_le_bytes());
    s.extend_from_slice(&seg1);
    assert_eq!(s.len(), 4094);
    s.extend_from_slice(&[0, 0]);
    s.extend_from_slice(&(seg2.len() as u32).to_le_bytes());
    s.extend_from_slice(&seg2);
    let total = s.len() as u32;
    s[..4].copy_from_slice(&total.to_le_bytes());
    let out = file::decompress(2, &s, n as u64 + 3, 4096).unwrap();
    assert_eq!(&out[..n], vec![b'a'; n].as_slice());
    assert_eq!(&out[n..], b"xyz");
    // Broken segment length: error, no panic.
    s[4] = 0xFF;
    s[5] = 0xFF;
    assert!(file::decompress(2, &s, 8192, 4096).is_err());
    assert!(file::decompress(1, b"garbage", 100, 4096).is_err());
    assert!(file::decompress(3, b"garbage", 100, 4096).is_err());
}
