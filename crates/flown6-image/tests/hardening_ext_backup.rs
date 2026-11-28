//! Hardening (ADR 0065): ext2/3/4 with a destroyed primary superblock is opened via a copy in a
//! later block group; without a partition table the volume layer finds the
//! lost partition (also via the copy). Devices without ext stay fast.
//!
//! Fixtures: `ext4-backup1k.img.gz` (12 MiB, 1 KiB blocks, copy in group 1 at block 8193)
//! and `ext4-backup4k.img.gz` (40 MiB, 4 KiB blocks, `-g 8192`: copy at 32 MiB, not at the
//! standard location).

#![allow(clippy::unwrap_used)]

use flate2::read::GzDecoder;
use flown6_image::fs::probe;
use flown6_image::{BlockDevice, ImageSource, MemDevice, VolumeSource};
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn load(name: &str) -> Vec<u8> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data/fs")
        .join(format!("{name}.img.gz"));
    let mut out = Vec::new();
    GzDecoder::new(std::fs::File::open(&p).unwrap())
        .read_to_end(&mut out)
        .unwrap();
    out
}

fn expected_data() -> Vec<u8> {
    (0..200_000u32).map(|i| ((i * 7 + 3) % 256) as u8).collect()
}

fn check_fs(img: Vec<u8>) -> Vec<String> {
    let fs = probe(Arc::new(MemDevice(img)))
        .unwrap()
        .expect("ext erkannt");
    let names: Vec<&str> = fs.entries().iter().map(|e| e.path.as_str()).collect();
    for want in ["hello.txt", "docs/data.bin", "docs/sub/note.txt"] {
        assert!(names.contains(&want), "{want} missing: {names:?}");
    }
    let get = |p: &str| {
        let mut v = Vec::new();
        fs.open(p).unwrap().read_to_end(&mut v).unwrap();
        v
    };
    assert_eq!(get("hello.txt"), b"backup superblock test\n");
    assert_eq!(get("docs/data.bin"), expected_data());
    fs.warnings()
}

#[test]
fn ext_1k_primary_superblock_destroyed() {
    let mut img = load("ext4-backup1k");
    img[1024..2048].fill(0);
    let w = check_fs(img);
    assert!(
        w.iter().any(|w| w.contains("backup superblock in group 1")),
        "{w:?}"
    );
}

#[test]
fn ext_1k_superblock_garbage_but_magic_intact() {
    // Magic still there, geometry destroyed: opening fails, the copy steps in.
    let mut img = load("ext4-backup1k");
    img[1024 + 24..1024 + 44].fill(0xFF);
    let w = check_fs(img);
    assert!(w.iter().any(|w| w.contains("backup superblock")), "{w:?}");
}

#[test]
fn ext_4k_nonstandard_group_size() {
    let mut img = load("ext4-backup4k");
    img[..4096].fill(0);
    let w = check_fs(img);
    assert!(
        w.iter().any(|w| w.contains("backup superblock in group 1")),
        "{w:?}"
    );
}

fn disk_with(fs: &[u8], zero_fs_head: usize) -> Vec<u8> {
    let mut d = vec![0u8; 1 << 20];
    d.extend_from_slice(fs);
    d[(1 << 20)..(1 << 20) + zero_fs_head].fill(0);
    d.extend(vec![0u8; 3 << 20]);
    d
}

fn open_disk(d: Vec<u8>) -> VolumeSource {
    VolumeSource::open_with(Arc::new(MemDevice(d)), "raw", vec![], &probe).unwrap()
}

#[test]
fn lost_partition_with_intact_superblock() {
    // Partition table (first MiB) zeroed, file system from 1 MiB intact.
    let src = open_disk(disk_with(&load("ext4-backup4k"), 0));
    let names: Vec<&str> = src.entries().iter().map(|e| e.path.as_str()).collect();
    assert!(
        names.contains(&"unpartitioned-2048/docs/data.bin"),
        "{names:?}"
    );
    let mut v = Vec::new();
    src.open("unpartitioned-2048/docs/data.bin")
        .unwrap()
        .read_to_end(&mut v)
        .unwrap();
    assert_eq!(v, expected_data());
    assert!(
        src.skipped()
            .iter()
            .any(|w| w.contains("no partition table")),
        "{:?}",
        src.skipped()
    );
}

#[test]
fn lost_partition_found_via_backup_superblock() {
    // Table and primary superblock destroyed: the start follows from the copy (group 1).
    let src = open_disk(disk_with(&load("ext4-backup4k"), 4096));
    let names: Vec<&str> = src.entries().iter().map(|e| e.path.as_str()).collect();
    assert!(names.contains(&"unpartitioned-2048/hello.txt"), "{names:?}");
    let sk = src.skipped();
    assert!(sk.iter().any(|w| w.contains("group 1")), "{sk:?}");
    assert!(sk.iter().any(|w| w.contains("superblock copy")), "{sk:?}");
}

/// Large device of zeros (without memory), counts the reads.
struct Zeros {
    size: u64,
    reads: std::sync::atomic::AtomicU64,
}

impl BlockDevice for Zeros {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.reads
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let n = (self.size.saturating_sub(offset)).min(buf.len() as u64) as usize;
        buf[..n].fill(0);
        Ok(n)
    }
}

#[test]
fn search_is_bounded_on_large_devices_without_ext() {
    let dev = Arc::new(Zeros {
        size: 2 << 40,
        reads: Default::default(),
    });
    let t0 = Instant::now();
    assert!(probe(dev.clone()).unwrap().is_none());
    let r = VolumeSource::open_with(dev.clone(), "raw", vec![], &probe);
    assert!(r.is_err(), "no file system");
    assert!(t0.elapsed() < Duration::from_secs(30), "{:?}", t0.elapsed());
    // Grid up to 2 GiB (file system) or 64 GiB (lost partitions), not the whole device.
    let n = dev.reads.load(std::sync::atomic::Ordering::Relaxed);
    assert!(n < 200_000, "{n} Lesezugriffe");
}

/// A device that is only guessed to be a disk image (`.bin` inside an image, ADR 0038) is not
/// searched for lost partitions or superblock copies: a few reads at its start, not a grid
/// over the whole device (that read every such file completely, through the outer image).
#[test]
fn guessed_disk_images_are_not_searched() {
    let opts = flown6_image::OpenOptions {
        no_volume_search: true,
        ..Default::default()
    };
    let dev = Arc::new(Zeros {
        size: 2 << 30,
        reads: Default::default(),
    });
    let r = VolumeSource::open_opts(dev.clone(), "raw", vec![], &opts, &mut |_| {});
    assert!(r.is_err(), "no file system");
    let n = dev.reads.load(std::sync::atomic::Ordering::Relaxed);
    assert!(n < 200, "{n} reads");
    // A lost partition is not looked for either …
    let d = disk_with(&load("ext4-backup4k"), 0);
    let r = VolumeSource::open_opts(
        Arc::new(MemDevice(d.clone())),
        "raw",
        vec![],
        &opts,
        &mut |_| {},
    );
    assert!(r.is_err(), "no file system at a known place");
    // … while the evidence itself is still searched.
    assert!(
        open_disk(d)
            .entries()
            .iter()
            .any(|e| e.path.starts_with("unpartitioned-2048/"))
    );
    // A file system at the start is found as before.
    let r = VolumeSource::open_opts(
        Arc::new(MemDevice(load("ext4-backup4k"))),
        "raw",
        vec![],
        &opts,
        &mut |_| {},
    );
    assert!(r.unwrap().entries().iter().any(|e| e.path == "hello.txt"));
}

// ------------------------------------------------------------------ FAT32 without boot sector

fn all_files(fs: &dyn flown6_image::fs::FileSystem) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    for e in fs.entries() {
        if e.path.starts_with('[') {
            continue;
        }
        let mut v = Vec::new();
        fs.open(&e.path).unwrap().read_to_end(&mut v).unwrap();
        out.push((e.path.clone(), v));
    }
    out.sort();
    out
}

#[test]
fn fat32_without_boot_sector_and_first_fat() {
    // Boot sector, reserved area (with copy in sector 6) and the whole first FAT zeroed: geometry
    // from directories, FAT size from the second FAT.
    let img = flown6_image_fixture("fat32");
    let orig = probe(Arc::new(MemDevice(img.clone()))).unwrap().unwrap();
    let want = all_files(orig.as_ref());
    assert!(want.len() >= 3, "{want:?}");
    let mut bad = img;
    bad[..(32 + 630) * 512].fill(0);
    let fs = probe(Arc::new(MemDevice(bad)))
        .unwrap()
        .expect("FAT32 rekonstruiert");
    assert_eq!(fs.kind(), "fat32");
    assert_eq!(all_files(fs.as_ref()), want);
    let w = fs.warnings();
    assert!(w.iter().any(|w| w.contains("reconstructed")), "{w:?}");
    assert!(w.iter().any(|w| w.contains("second FAT")), "{w:?}");
}

#[test]
fn fat32_rebuild_with_damaged_second_fat() {
    // Additionally the start of the second FAT zeroed (entries of the first 512 clusters): chains
    // there count as contiguous, directories only continue via directory clusters.
    let img = flown6_image_fixture("fat32");
    let orig = probe(Arc::new(MemDevice(img.clone()))).unwrap().unwrap();
    let want = all_files(orig.as_ref());
    let mut bad = img;
    bad[..(32 + 630 + 4) * 512].fill(0);
    let fs = probe(Arc::new(MemDevice(bad)))
        .unwrap()
        .expect("FAT32 rekonstruiert");
    let got = all_files(fs.as_ref());
    // Nothing wrong: every returned file exists like that in the original.
    for g in &got {
        assert!(want.contains(g), "{} read incorrectly", g.0);
    }
    assert!(!got.is_empty());
}

#[test]
fn fat32_rebuild_needs_zeroed_head_and_directories() {
    // Without directories (only zeros) or with content in sector 0: no substitute boot sector.
    assert!(
        probe(Arc::new(MemDevice(vec![0u8; 48 << 20])))
            .unwrap()
            .is_none()
    );
    let mut img = flown6_image_fixture("fat32");
    img[..(32 + 630) * 512].fill(0);
    img[..16].copy_from_slice(b"kein Bootsektor!");
    assert!(probe(Arc::new(MemDevice(img))).unwrap().is_none());
}

fn flown6_image_fixture(name: &str) -> Vec<u8> {
    load(name)
}
