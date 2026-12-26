//! Lost data in the smaller file systems (HFS, ReiserFS, YAFFS2, UDF, ISO 9660, …; ADR 0065):
//! missing content is reported as damage, missing files leave a note – and undamaged images
//! report nothing, in particular no hole of a sparse file.

#![allow(clippy::unwrap_used)]

use flate2::read::GzDecoder;
use flown6_image::damage::{FileDamage, track};
use flown6_image::fs::{FileSystem, probe};
use flown6_image::{Entry, MemDevice};
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;

fn data_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/fs")
}

fn load(name: &str) -> Vec<u8> {
    let p = data_dir().join(format!("{name}.img.gz"));
    let f = std::fs::File::open(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    let mut out = Vec::new();
    GzDecoder::new(f).read_to_end(&mut out).unwrap();
    out
}

fn open(img: Vec<u8>) -> Box<dyn FileSystem> {
    probe(Arc::new(MemDevice(img))).unwrap().unwrap()
}

/// Content of a file and the damage reported while reading it.
fn read(fs: &dyn FileSystem, path: &str) -> (Vec<u8>, FileDamage) {
    track(|| {
        let mut v = Vec::new();
        let mut r = fs.open(path).unwrap_or_else(|e| panic!("{path}: {e}"));
        r.read_to_end(&mut v)
            .unwrap_or_else(|e| panic!("{path}: {e}"));
        v
    })
}

fn has(fs: &dyn FileSystem, path: &str) -> bool {
    fs.entries().iter().any(|e| e.path == path)
}

fn find_all(hay: &[u8], needle: &[u8]) -> Vec<usize> {
    let hits: Vec<usize> = hay
        .windows(needle.len())
        .enumerate()
        .filter(|(_, w)| *w == needle)
        .map(|(i, _)| i)
        .collect();
    assert!(!hits.is_empty(), "{needle:?} not found");
    hits
}

/// Undamaged images: every file reads without damage, holes included, and nothing is noted.
#[test]
fn undamaged_images_report_nothing() {
    let mut names: Vec<String> = std::fs::read_dir(data_dir())
        .unwrap()
        .filter_map(|e| e.unwrap().file_name().into_string().ok())
        .filter_map(|n| n.strip_suffix(".img.gz").map(str::to_string))
        .filter(|n| {
            [
                "erofs", "hfs.", "iso_", "jfs", "reiserfs", "squashfs", "udf", "ufs", "yaffs2",
            ]
            .iter()
            .any(|k| format!("{n}.").starts_with(k))
        })
        .collect();
    names.sort();
    assert!(names.len() > 30, "{names:?}");
    let mut fails = Vec::new();
    for name in &names {
        let fs = open(load(name));
        if !fs.warnings().is_empty() {
            fails.push(format!("{name}: {:?}", fs.warnings()));
        }
        for Entry { path, .. } in fs.entries() {
            let (_, damage) = read(&*fs, path);
            if !damage.is_empty() {
                fails.push(format!("{name}: {path}: {}", damage.message()));
            }
        }
    }
    assert!(fails.is_empty(), "{}", fails.join("\n"));
}

/// Offset of the data part of the HFS catalog records with the name `name`.
fn hfs_records(img: &[u8], name: &str) -> Vec<usize> {
    let mut needle = vec![name.len() as u8];
    needle.extend_from_slice(name.as_bytes());
    find_all(img, &needle)
        .into_iter()
        .map(|at| {
            let rec = at - 6;
            rec + (1 + usize::from(img[rec])).next_multiple_of(2)
        })
        .collect()
}

#[test]
fn hfs_extent_outside_the_volume_is_damage() {
    let mut img = load("hfs");
    let (whole, _) = read(&*open(img.clone()), "big.bin");
    for d in hfs_records(&img, "big.bin") {
        // First extent of the data fork.
        img[d + 74..d + 76].copy_from_slice(&0xFFF0u16.to_be_bytes());
    }
    let fs = open(img);
    let (got, damage) = read(&*fs, "big.bin");
    assert_eq!(got.len(), whole.len());
    assert_ne!(got, whole);
    assert!(
        damage.message().contains("hfs file"),
        "{}",
        damage.message()
    );
    assert!(read(&*fs, "hello.txt").1.is_empty());
}

#[test]
fn hfs_lost_folder_and_leaf() {
    let clean = load("hfs");
    let mut img = clean.clone();
    for d in hfs_records(&img, "dir2") {
        img[d] = 9; // no longer a folder record
    }
    let fs = open(img);
    let path = fs
        .entries()
        .iter()
        .map(|e| e.path.clone())
        .find(|p| p.ends_with("nested.txt"))
        .expect("orphan listed");
    assert!(path.starts_with("[orphan]/inode-"), "{path}");
    assert_eq!(read(&*fs, &path).0, b"nested file\n");
    assert_eq!(
        fs.warnings(),
        [format!(
            "Catalog: 1 allocated file(s) whose folder is lost, listed under [orphan]/ (e.g. {path})"
        )]
    );
    // Leaf with a broken record table: its files are missing, but with a note.
    let mut img = clean;
    for d in hfs_records(&img, "nested.txt") {
        let end = d.next_multiple_of(512);
        img[end - 2..end].fill(0xFF);
    }
    let fs = open(img);
    assert!(!has(&*fs, "dir1/dir2/nested.txt"));
    assert!(
        fs.warnings()[0].starts_with("Catalog: records of 1 leaf node(s) not readable"),
        "{:?}",
        fs.warnings()
    );
}

/// UDF bridge disc: if one of the two file systems is broken, the other is shown with a note.
#[test]
fn bridge_disc_with_one_broken_file_system() {
    let clean = load("udf-bridge");
    assert_eq!(open(clean.clone()).kind(), "udf,iso9660");
    // UDF: all anchors gone.
    let mut img = clean.clone();
    for (i, s) in img.as_chunks_mut::<2048>().0.iter_mut().enumerate() {
        if s[..2] == [2, 0] && s[12..16] == (i as u32).to_le_bytes() {
            s.fill(0);
        }
    }
    let fs = open(img);
    assert_eq!(fs.kind(), "iso9660");
    let w = &fs.warnings()[0];
    assert!(
        w.starts_with("UDF of this disc is not readable, only ISO 9660 shown: "),
        "{w}"
    );
    // ISO 9660: volume descriptors without a valid block size.
    let mut img = clean;
    for s in img.as_chunks_mut::<2048>().0.iter_mut().skip(16).take(8) {
        if s[1..6] == *b"CD001" {
            s[128..132].fill(0);
        }
    }
    let fs = open(img);
    assert_eq!(fs.kind(), "udf");
    let w = &fs.warnings()[0];
    assert!(
        w.starts_with("ISO 9660 of this disc is not readable, only UDF shown: "),
        "{w}"
    );
}

#[test]
fn reiserfs_pointer_outside_is_damage() {
    let mut img = load("reiserfs");
    let fs = open(img.clone());
    let (whole, _) = read(&*fs, "big.bin");
    let first = (fs.data_offset("big.bin").unwrap() / 4096) as u32;
    let pair = [first.to_le_bytes(), (first + 1).to_le_bytes()].concat();
    for at in find_all(&img, &pair) {
        img[at + 4..at + 8].copy_from_slice(&0xFFFF_FFF0u32.to_le_bytes());
    }
    let fs = open(img);
    let (got, damage) = read(&*fs, "big.bin");
    let mut want = whole;
    want[4096..8192].fill(0);
    assert_eq!(got, want);
    assert!(
        damage.message().contains("reiserfs file"),
        "{}",
        damage.message()
    );
    assert!(
        fs.warnings()
            .iter()
            .any(|w| w.contains("block pointer outside the file system")),
        "{:?}",
        fs.warnings()
    );
    assert!(read(&*fs, "sparse.bin").1.is_empty(), "holes are no damage");
}
