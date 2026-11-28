//! End-to-end tests of the Apple Partition Map and the BSD disklabel via
//! `VolumeSource::open`.
//!
//! - APM: `tests/data/partition/apm.img.gz` (parted `mklabel mac`, HFS via hfsutils, FAT12
//!   via mtools; see `tests/data/fs/scripts/stage_hfs.sh`).
//! - BSD: Linux tools do not write disklabels; the label is built here according to
//!   `sys/disklabel.h` and the FAT partition from the APM image is copied into it.

#![allow(clippy::unwrap_used)]

use flate2::read::GzDecoder;
use flown6_image::partition::{Scheme, read_table};
use flown6_image::{ImageSource, MemDevice, VolumeSource};
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;

const T_HELLO: i64 = 1_614_834_366;
const T_OTHER: i64 = 1_600_000_000;
/// FAT partition in the APM image (sectors).
const FAT_START: usize = 8256;
const FAT_LEN: usize = 16320;

fn apm_image() -> Vec<u8> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/partition/apm.img.gz");
    let mut out = Vec::new();
    GzDecoder::new(std::fs::File::open(p).unwrap())
        .read_to_end(&mut out)
        .unwrap();
    out
}

fn read_all(src: &dyn ImageSource, path: &str) -> Vec<u8> {
    let mut r = src
        .open(path)
        .unwrap_or_else(|e| panic!("open {path}: {e}"));
    let mut v = Vec::new();
    r.read_to_end(&mut v).unwrap();
    v
}

fn paths(src: &dyn ImageSource) -> Vec<&str> {
    src.entries().iter().map(|e| e.path.as_str()).collect()
}

#[test]
fn apm_with_hfs_and_fat() {
    let img = apm_image();
    let (scheme, parts) = read_table(&MemDevice(img.clone())).unwrap().unwrap();
    assert_eq!(scheme, Scheme::Apm);
    let got: Vec<_> = parts
        .iter()
        .map(|p| {
            (
                p.index,
                p.start / 512,
                p.len / 512,
                p.name.as_deref().unwrap(),
                p.type_name.as_deref().unwrap(),
            )
        })
        .collect();
    // Entry 1 (the partition map itself) is missing.
    assert_eq!(
        got,
        vec![
            (2, 64, 8192, "MacHD", "Apple_HFS"),
            (3, 8256, 16320, "DosData", "Apple_UNIX_SVR2"),
        ]
    );
    let src = VolumeSource::open(Arc::new(MemDevice(img)), "raw", vec![]).unwrap();
    assert_eq!(src.kind(), "raw+apm+hfs,fat12");
    assert_eq!(
        paths(&src),
        vec![
            "DosData/hello.txt",
            "DosData/nested.txt",
            "MacHD/hello.txt",
            "MacHD/nested.txt"
        ]
    );
    for pre in ["DosData", "MacHD"] {
        let hello = format!("{pre}/hello.txt");
        assert_eq!(read_all(&src, &hello), b"Hello, Wombyte!\n");
        assert_eq!(src.entry(&hello).unwrap().mtime, Some(T_HELLO));
        let nested = format!("{pre}/nested.txt");
        assert_eq!(read_all(&src, &nested), b"nested file\n");
        assert_eq!(src.entry(&nested).unwrap().mtime, Some(T_OTHER));
    }
}

/// BSD disklabel (little-endian, 8 partitions) with partition `a` = FAT at `a_off` and `c`
/// = slice at `c_off`, length `slice`; checksum set.
fn disklabel(a_off: u32, c_off: u32, slice: u32) -> Vec<u8> {
    let n = 8usize;
    let mut l = vec![0u8; 148 + 16 * n];
    l[0..4].copy_from_slice(&0x8256_4557u32.to_le_bytes());
    l[132..136].copy_from_slice(&0x8256_4557u32.to_le_bytes());
    l[40..44].copy_from_slice(&512u32.to_le_bytes());
    l[60..64].copy_from_slice(&slice.to_le_bytes());
    l[138..140].copy_from_slice(&(n as u16).to_le_bytes());
    l[140..144].copy_from_slice(&8192u32.to_le_bytes());
    let mut put = |i: usize, off: u32, size: u32, t: u8| {
        let o = 148 + 16 * i;
        l[o..o + 4].copy_from_slice(&size.to_le_bytes());
        l[o + 4..o + 8].copy_from_slice(&off.to_le_bytes());
        l[o + 12] = t;
    };
    put(0, a_off, FAT_LEN as u32, 8); // a: MSDOS
    put(2, c_off, slice, 0); // c: whole slice
    let x = l
        .as_chunks::<2>()
        .0
        .iter()
        .fold(0u16, |x, w| x ^ u16::from_ne_bytes(*w));
    l[136..138].copy_from_slice(&x.to_ne_bytes());
    l
}

fn fat_partition() -> Vec<u8> {
    apm_image()[FAT_START * 512..(FAT_START + FAT_LEN) * 512].to_vec()
}

/// MBR with a FreeBSD slice (0xA5) from sector 63; in it the label in sector 1 and `a` from
/// slice sector 16. `absolute`: offsets absolute to the disk (older FreeBSD), otherwise relative.
fn mbr_bsd_image(absolute: bool) -> Vec<u8> {
    let slice_start = 63usize;
    let slice = 16 + FAT_LEN;
    let mut img = vec![0u8; (slice_start + slice) * 512];
    let e = 446;
    img[e + 4] = 0xA5;
    img[e + 8..e + 12].copy_from_slice(&(slice_start as u32).to_le_bytes());
    img[e + 12..e + 16].copy_from_slice(&(slice as u32).to_le_bytes());
    img[510] = 0x55;
    img[511] = 0xAA;
    let base = if absolute { slice_start as u32 } else { 0 };
    let l = disklabel(base + 16, base, slice as u32);
    let at = (slice_start + 1) * 512;
    img[at..at + l.len()].copy_from_slice(&l);
    let at = (slice_start + 16) * 512;
    img[at..at + FAT_LEN * 512].copy_from_slice(&fat_partition());
    img
}

#[test]
fn bsd_disklabel_in_mbr_slice() {
    for absolute in [false, true] {
        let img = mbr_bsd_image(absolute);
        let src = VolumeSource::open(Arc::new(MemDevice(img)), "raw", vec![]).unwrap();
        assert_eq!(src.kind(), "raw+mbr+bsd+fat12", "absolut {absolute}");
        assert_eq!(paths(&src), vec!["p1/a/hello.txt", "p1/a/nested.txt"]);
        assert_eq!(read_all(&src, "p1/a/hello.txt"), b"Hello, Wombyte!\n");
        assert_eq!(src.entry("p1/a/hello.txt").unwrap().mtime, Some(T_HELLO));
    }
}

/// "Dangerously dedicated": label without MBR directly on the disk.
#[test]
fn bsd_disklabel_whole_disk() {
    let total = 16 + FAT_LEN;
    let mut img = vec![0u8; total * 512];
    let l = disklabel(16, 0, total as u32);
    img[512..512 + l.len()].copy_from_slice(&l);
    img[16 * 512..].copy_from_slice(&fat_partition());
    let (scheme, parts) = read_table(&MemDevice(img.clone())).unwrap().unwrap();
    assert_eq!(scheme, Scheme::Bsd);
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0].type_name.as_deref(), Some("MSDOS"));
    let src = VolumeSource::open(Arc::new(MemDevice(img)), "raw", vec![]).unwrap();
    assert_eq!(paths(&src), vec!["a/hello.txt", "a/nested.txt"]);
    assert_eq!(read_all(&src, "a/nested.txt"), b"nested file\n");
}

/// Truncated and bit-flipped tables: only errors, never a panic.
#[test]
fn corrupt_tables_never_panic() {
    let apm = apm_image()[..64 * 512].to_vec();
    let bsd = mbr_bsd_image(false)[..80 * 512].to_vec();
    for base in [apm, bsd] {
        for cut in (0..base.len()).step_by(97) {
            let _ = read_table(&MemDevice(base[..cut].to_vec()));
        }
        let mut seed = 0x1357_9BDFu32;
        for _ in 0..500 {
            let mut img = base.clone();
            for _ in 0..8 {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                let pos = (seed as usize >> 4) % (img.len().min(70 * 512));
                img[pos] ^= 1 << (seed % 8);
            }
            let _ = read_table(&MemDevice(img.clone()));
            let _ = VolumeSource::open(Arc::new(MemDevice(img)), "raw", vec![]);
        }
    }
}
