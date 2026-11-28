//! ADR 0065 section 4: JFS and ReiserFS do not skip damaged parts silently. One specifically
//! damaged directory, inode, dtree page, B-tree node or item each: opens without
//! panic, undamaged files remain, `warnings()` names the damage.

#![allow(clippy::unwrap_used)]

use flate2::read::GzDecoder;
use flown6_image::MemDevice;
use flown6_image::fs::{FileSystem, probe};
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;

fn load(name: &str) -> Vec<u8> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data/fs")
        .join(format!("{name}.img.gz"));
    let f = std::fs::File::open(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    let mut out = Vec::new();
    GzDecoder::new(f).read_to_end(&mut out).unwrap();
    out
}

fn open(img: Vec<u8>) -> Box<dyn FileSystem> {
    probe(Arc::new(MemDevice(img)))
        .unwrap()
        .expect("file system recognised")
}

fn has(fs: &dyn FileSystem, path: &str) -> bool {
    fs.entries().iter().any(|e| e.path == path)
}

fn read_all(fs: &dyn FileSystem, path: &str) -> Vec<u8> {
    let mut out = Vec::new();
    fs.open(path).unwrap().read_to_end(&mut out).unwrap();
    out
}

fn le16(b: &[u8], o: usize) -> usize {
    usize::from(u16::from_le_bytes([b[o], b[o + 1]]))
}

fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

fn find_all(hay: &[u8], needle: &[u8]) -> Vec<usize> {
    hay.windows(needle.len())
        .enumerate()
        .filter(|(_, w)| *w == needle)
        .map(|(i, _)| i)
        .collect()
}

fn mentions(fs: &dyn FileSystem, what: &[&str]) -> bool {
    let w = fs.warnings();
    w.iter().any(|l| what.iter().all(|s| l.contains(s)))
}

#[test]
fn clean_images_have_no_warnings() {
    for name in ["jfs", "reiserfs", "reiserfs35"] {
        let fs = open(load(name));
        assert!(fs.warnings().is_empty(), "{name}: {:?}", fs.warnings());
    }
}

/// JFS: the dtree entry of `dir1/dir2/nested.txt` points to an inode number outside
/// the inode map.
#[test]
fn jfs_unreadable_inode_is_reported() {
    let img = load("jfs");
    let ino: u32 = {
        let fs = open(img.clone());
        let e = fs
            .entries()
            .iter()
            .find(|e| e.path == "dir1/dir2/nested.txt");
        e.unwrap().inode.as_deref().unwrap().parse().unwrap()
    };
    let mut img = img;
    // Leaf slot: inode (4 bytes), next, namlen, then the name from byte 6.
    let hits: Vec<usize> = find_all(&img, &utf16("nested.txt"))
        .into_iter()
        .filter(|&p| p >= 6 && le32(&img, p - 6) == ino && usize::from(img[p - 1]) == 10)
        .collect();
    assert!(!hits.is_empty(), "dtree entry not found");
    for p in hits {
        img[p - 6..p - 2].copy_from_slice(&0x7FFF_FFF0u32.to_le_bytes());
    }
    let fs = open(img);
    let fs = fs.as_ref();
    assert!(!has(fs, "dir1/dir2/nested.txt"));
    assert_eq!(read_all(fs, "hello.txt"), b"Hello, Wombyte!\n");
    assert!(
        mentions(fs, &["inode unreadable", "dir1/dir2/nested.txt"]),
        "{:?}",
        fs.warnings()
    );
}

/// JFS: header of an external dtree leaf page of `many/` destroyed; only its entries are missing.
#[test]
fn jfs_broken_dtree_page_costs_only_its_entries() {
    let mut img = load("jfs");
    // Last continuation slot of the name: "ame_0100.txt".
    let page = find_all(&img, &utf16("ame_0100.txt"))
        .into_iter()
        .map(|p| p & !4095)
        .find(|&pg| img[pg + 16] & 0x02 != 0 && img[pg + 20] == 128)
        .expect("dtree page found");
    img[page + 20] = 0;
    let fs = open(img);
    let fs = fs.as_ref();
    assert!(!has(fs, "many/entry_with_a_fairly_long_name_0100.txt"));
    let many = fs
        .entries()
        .iter()
        .filter(|e| e.path.starts_with("many/") && e.deleted.is_none())
        .count();
    assert!(many > 0 && many < 150, "{many}");
    assert_eq!(read_all(fs, "hello.txt"), b"Hello, Wombyte!\n");
    assert!(has(fs, "dir1/dir2/nested.txt"));
    assert!(
        mentions(fs, &["dtree page unreadable", "invalid dtree page header"]),
        "{:?}",
        fs.warnings()
    );
}

/// ReiserFS 3.6: a leaf node (with entries of `many/`) has a wrong level.
#[test]
fn reiserfs_broken_leaf_is_reported() {
    let mut img = load("reiserfs");
    let bs = 4096;
    let sb = 65536;
    let root = le32(&img, sb + 8) as usize;
    assert_eq!(le16(&img, root * bs), 2, "tree height 2 expected");
    let nr = le16(&img, root * bs + 2);
    let dc0 = root * bs + 24 + nr * 16;
    let needle = b"entry_with_a_fairly_long_name_0100";
    let leaf = (0..=nr)
        .map(|k| le32(&img, dc0 + k * 8) as usize)
        .find(|&b| {
            let blk = &img[b * bs..(b + 1) * bs];
            le16(blk, 0) == 1 && blk.windows(needle.len()).any(|w| w == needle)
        })
        .expect("leaf found");
    img[leaf * bs..leaf * bs + 2].copy_from_slice(&7u16.to_le_bytes());
    let fs = open(img);
    let fs = fs.as_ref();
    assert!(!has(fs, "many/entry_with_a_fairly_long_name_0100.txt"));
    assert_eq!(read_all(fs, "hello.txt"), b"Hello, Wombyte!\n");
    assert!(has(fs, "dir1/dir2/nested.txt"));
    let block = format!("Block {leaf}");
    assert!(
        mentions(fs, &["B-tree node unreadable", &block]),
        "{:?}",
        fs.warnings()
    );
}

/// ReiserFS 3.5 (tree of a single leaf): the direct item of `small.txt` gets an
/// unknown type; only its data is missing.
#[test]
fn reiserfs35_broken_item_is_reported() {
    let mut img = load("reiserfs35");
    let bs = 4096;
    let root = le32(&img, 65536 + 8) as usize;
    let b0 = root * bs;
    assert_eq!(le16(&img, b0), 1, "root is a leaf");
    let nr = le16(&img, b0 + 2);
    let ih = (0..nr)
        .map(|i| b0 + 24 + i * 24)
        .find(|&ih| {
            let (len, loc) = (le16(&img, ih + 18), le16(&img, ih + 20));
            img[b0 + loc..b0 + loc + len].starts_with(b"small tail")
        })
        .expect("direct item found");
    assert_eq!(le16(&img, ih + 22), 0, "key format v1");
    img[ih + 12..ih + 16].copy_from_slice(&7u32.to_le_bytes());
    let fs = open(img);
    let fs = fs.as_ref();
    assert_eq!(read_all(fs, "hello.txt"), b"Hello, Wombyte!\n");
    assert_eq!(read_all(fs, "keep.txt"), b"kept\n");
    assert!(
        mentions(fs, &["item skipped", "unknown item type"]),
        "{:?}",
        fs.warnings()
    );
}
