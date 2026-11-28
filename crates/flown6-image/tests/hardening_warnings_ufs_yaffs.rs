//! ADR 0065: UFS and YAFFS2 skip specifically damaged parts (directory entry, inode,
//! object header), return the rest and report what was skipped via `FileSystem::warnings()`.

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

fn has(fs: &dyn FileSystem, path: &str) -> bool {
    fs.entries().iter().any(|e| e.path == path)
}

/// All occurrences of `needle` in `hay`.
fn find_all(hay: &[u8], needle: &[u8]) -> Vec<usize> {
    hay.windows(needle.len())
        .enumerate()
        .filter(|(_, w)| *w == needle)
        .map(|(i, _)| i)
        .collect()
}

/// Live UFS directory entry (little-endian, new format) named `name`: offset of the start of
/// the entry. Recognised by `d_namlen` right before the name and a valid `d_reclen`.
fn ufs_dirent(img: &[u8], name: &[u8]) -> usize {
    let mut pat = name.to_vec();
    pat.push(0);
    let hits: Vec<usize> = find_all(img, &pat)
        .into_iter()
        .filter(|&p| p >= 8 && usize::from(img[p - 1]) == name.len())
        .map(|p| p - 8)
        .filter(|&e| {
            let ino = u32::from_le_bytes(img[e..e + 4].try_into().unwrap());
            let reclen = u16::from_le_bytes(img[e + 4..e + 6].try_into().unwrap());
            ino != 0 && reclen >= 12 && reclen % 4 == 0 && e % 4 == 0
        })
        .collect();
    assert_eq!(hits.len(), 1, "{name:?}: {hits:?}");
    hits[0]
}

fn ufs_damaged(name: &str) {
    let clean = load(name);
    let w0 = open(clean.clone()).warnings();
    assert!(w0.is_empty(), "{name}: intakt: {w0:?}");
    let mut img = clean;
    // `nested.txt` in dir1/dir2: invalid d_reclen → rest of the directory block skipped.
    let nested = ufs_dirent(&img, b"nested.txt");
    img[nested + 4..nested + 6].copy_from_slice(&3u16.to_le_bytes());
    // `hello.txt` in the root: inode number far outside the inode tables.
    let hello = ufs_dirent(&img, b"hello.txt");
    img[hello..hello + 4].copy_from_slice(&0x7FFF_FFF0u32.to_le_bytes());

    let fs = open(img);
    let fs = fs.as_ref();
    assert!(!has(fs, "dir1/dir2/nested.txt"));
    assert!(!has(fs, "hello.txt"));
    for p in [
        "empty.txt",
        "big.bin",
        "sparse.bin",
        "far.bin",
        "gone/keep.txt",
        "many/entry_with_a_fairly_long_name_0149.txt",
    ] {
        assert!(has(fs, p), "{name}: {p} missing");
    }
    let w = fs.warnings();
    assert!(
        w.iter()
            .any(|s| s.contains("directory block damaged") && s.contains("directory inode")),
        "{name}: {w:?}"
    );
    assert!(
        w.iter()
            .any(|s| s.contains("inode unreadable") && s.contains("/hello.txt")),
        "{name}: {w:?}"
    );
}

#[test]
fn ufs1_damaged_directory_and_inode_reported() {
    ufs_damaged("ufs1");
}

#[test]
fn ufs2_damaged_directory_and_inode_reported() {
    ufs_damaged("ufs2");
}

#[test]
fn yaffs2_damaged_object_header_reported() {
    let clean = load("yaffs2");
    assert!(open(clean.clone()).warnings().is_empty(), "intakt");
    let mut img = clean;
    // Object header of the directory `dir2`: name from byte 10, type (3 = directory) at 0.
    let hits: Vec<usize> = find_all(&img, b"dir2\0")
        .into_iter()
        .filter(|&p| p >= 10 && img[p - 10..p - 6] == 3u32.to_le_bytes())
        .map(|p| p - 10)
        .collect();
    assert_eq!(hits.len(), 1, "{hits:?}");
    img[hits[0]..hits[0] + 4].copy_from_slice(&99u32.to_le_bytes());

    let fs = open(img);
    let fs = fs.as_ref();
    assert_eq!(fs.kind(), "yaffs2");
    for p in ["hello.txt", "empty.txt", "big.bin", "sparse.bin"] {
        assert!(has(fs, p), "{p} missing");
    }
    assert!(!has(fs, "dir1/dir2/nested.txt"));
    // The file is not lost: path with the missing parent object as inode-<n>.
    let orphan = fs
        .entries()
        .iter()
        .find(|e| e.path.ends_with("/nested.txt") && e.path.contains("inode-"))
        .unwrap_or_else(|| panic!("{:?}", fs.entries()));
    let mut s = String::new();
    fs.open(&orphan.path)
        .unwrap()
        .read_to_string(&mut s)
        .unwrap();
    assert_eq!(s, "nested file\n");
    let w = fs.warnings();
    assert!(
        w.iter().any(|s| s.contains("object header invalid")),
        "{w:?}"
    );
    assert!(
        w.iter().any(|s| s.contains("parent directory missing")),
        "{w:?}"
    );
}
