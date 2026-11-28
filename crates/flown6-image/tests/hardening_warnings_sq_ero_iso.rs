//! Hardening (ADR 0065): SquashFS, EROFS and ISO 9660 skip specifically damaged parts
//! (inode, directory, directory block), keep listing the rest and report what was skipped
//! via `FileSystem::warnings()`.

#![allow(clippy::unwrap_used)]

use flate2::read::GzDecoder;
use flown6_image::fs::{FileSystem, probe};
use flown6_image::{BlockDevice, MemDevice};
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
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img));
    probe(dev).unwrap().expect("file system recognised")
}

fn find(hay: &[u8], needle: &[u8], from: usize) -> usize {
    from + hay[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .unwrap_or_else(|| panic!("{} missing", String::from_utf8_lossy(needle)))
}

fn le16(b: &[u8], o: usize) -> usize {
    u16::from_le_bytes([b[o], b[o + 1]]) as usize
}

fn le64(b: &[u8], o: usize) -> usize {
    usize::try_from(u64::from_le_bytes(b[o..o + 8].try_into().unwrap())).unwrap()
}

fn paths(fs: &dyn FileSystem) -> Vec<&str> {
    fs.entries().iter().map(|e| e.path.as_str()).collect()
}

fn has_warning(fs: &dyn FileSystem, kind: &str, what: &str) -> bool {
    fs.warnings()
        .iter()
        .any(|w| w.contains(kind) && w.contains(what))
}

/// SquashFS (uncompressed metadata): inode of `hello.txt` with an unknown type and
/// directory header of `dir1/dir2` with an impossible count.
#[test]
fn squashfs_damaged_inode_and_directory() {
    let mut img = load("squashfs-plain");
    let inode_start = le64(&img, 64);
    let dir_start = le64(&img, 72);
    // Tables consist of uncompressed metadata blocks (bit 15).
    assert_ne!(le16(&img, inode_start) & 0x8000, 0);
    assert_ne!(le16(&img, dir_start) & 0x8000, 0);

    // Entry: offset (u16), inode delta (i16), type (u16), name length-1 (u16), name.
    let hello = find(&img, b"hello.txt", dir_start) - 8;
    let ioff = le16(&img, hello);
    let ino = inode_start + 2 + ioff;
    img[ino..ino + 2].copy_from_slice(&0x00FFu16.to_le_bytes());

    // `nested.txt` is the only entry in dir2: header (12 bytes) right before it.
    let nested = find(&img, b"nested.txt", dir_start) - 8 - 12;
    img[nested..nested + 4].copy_from_slice(&1000u32.to_le_bytes());

    let fs = open(img);
    let p = paths(fs.as_ref());
    assert!(p.contains(&"big.bin"), "{p:?}");
    assert!(p.contains(&"many/entry_with_a_fairly_long_name_0000.txt"));
    assert!(!p.contains(&"hello.txt"));
    assert!(!p.contains(&"dir1/dir2/nested.txt"));
    assert!(
        has_warning(fs.as_ref(), "inode unreadable", "/hello.txt"),
        "{:?}",
        fs.warnings()
    );
    assert!(
        has_warning(fs.as_ref(), "directory skipped", "/dir1/dir2"),
        "{:?}",
        fs.warnings()
    );
}

/// EROFS: first directory block of `many` with an invalid name start.
#[test]
fn erofs_damaged_directory_block() {
    let mut img = load("erofs-plain");
    let bs = 1usize << img[1024 + 12];
    let name = find(&img, b"entry_with_a_fairly_long_name_0000.txt", 0);
    let blk = name - name % bs;
    // Name start of the first entry: not a multiple of 12 → block invalid.
    img[blk + 8..blk + 10].copy_from_slice(&13u16.to_le_bytes());

    let fs = open(img);
    let p = paths(fs.as_ref());
    assert!(p.contains(&"hello.txt"), "{p:?}");
    assert!(p.contains(&"dir1/dir2/nested.txt"));
    assert!(!p.contains(&"many/entry_with_a_fairly_long_name_0000.txt"));
    // The other blocks of the directory stay readable.
    assert!(p.iter().any(|x| x.starts_with("many/")), "{p:?}");
    assert!(
        has_warning(fs.as_ref(), "directory block invalid", "/many"),
        "{:?}",
        fs.warnings()
    );
}

/// ISO 9660 with Rock Ridge: directory record of `dir1/dir2` with data length 0.
#[test]
fn iso9660_damaged_directory_record() {
    let mut img = load("iso_rr");
    // Record: length (1), ..., flags (+25), name length (+32), name (+33).
    let mut from = 0;
    let rec = loop {
        let i = find(&img, b"DIR2", from);
        if img[i - 1] == 4 && img[i - 8] & 0x02 != 0 && img[i - 33] >= 34 {
            break i - 33;
        }
        from = i + 1;
    };
    // Data length on both sides (LE +10, BE +14) set to 0.
    img[rec + 10..rec + 18].fill(0);

    let fs = open(img);
    let p = paths(fs.as_ref());
    assert!(p.contains(&"hello.txt"), "{p:?}");
    assert!(p.contains(&"big.bin"));
    assert!(!p.contains(&"dir1/dir2/nested.txt"));
    assert!(
        has_warning(fs.as_ref(), "directory skipped", "/dir1/dir2"),
        "{:?}",
        fs.warnings()
    );
}

/// Undamaged images report nothing.
#[test]
fn intact_images_have_no_warnings() {
    for name in ["squashfs-plain", "squashfs-gzip", "erofs-plain", "iso_rr"] {
        let fs = open(load(name));
        assert!(fs.warnings().is_empty(), "{name}: {:?}", fs.warnings());
    }
}
