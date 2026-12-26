//! Damaged metadata must not turn into silently wrong content or silently missing files: lost
//! block mappings, folders that no longer exist, unusual names.

#![allow(clippy::unwrap_used)]

use flate2::read::GzDecoder;
use flown6_image::damage::{FileDamage, track};
use flown6_image::fs::{FileSystem, probe, probe_current};
use flown6_image::{BlockDevice, MemDevice};
use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::Arc;

fn load(name: &str) -> Vec<u8> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/fs");
    let gunzip = |v: &[u8]| {
        let mut out = Vec::new();
        GzDecoder::new(v).read_to_end(&mut out).unwrap();
        out
    };
    match std::fs::read(dir.join(format!("{name}.img.gz"))) {
        Ok(v) => gunzip(&v),
        Err(_) => gunzip(&gunzip(
            &std::fs::read(dir.join(format!("{name}.img.gz.gz"))).unwrap(),
        )),
    }
}

/// Device with one unreadable range.
struct BadRange {
    data: Arc<Vec<u8>>,
    bad: std::ops::Range<u64>,
}

impl BlockDevice for BadRange {
    fn size(&self) -> u64 {
        self.data.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let src = self.data.get(offset as usize..).unwrap_or(&[]);
        let n = src.len().min(buf.len());
        if offset < self.bad.end && offset + n as u64 > self.bad.start {
            return Err(io::Error::other("I/O error (test)"));
        }
        buf[..n].copy_from_slice(&src[..n]);
        Ok(n)
    }
}

fn open(img: Vec<u8>) -> Box<dyn FileSystem> {
    probe(Arc::new(MemDevice(img))).unwrap().unwrap()
}

/// Content of a file and the damage reported while reading it.
fn read(fs: &dyn FileSystem, path: &str) -> (io::Result<Vec<u8>>, FileDamage) {
    track(|| {
        let mut v = Vec::new();
        let mut r = fs.open(path).map_err(io::Error::other)?;
        r.read_to_end(&mut v)?;
        Ok(v)
    })
}

/// Allocated files with their content (`None`: not readable) and whether damage was reported.
fn live(fs: &dyn FileSystem) -> BTreeMap<String, (Option<Vec<u8>>, bool)> {
    fs.entries()
        .iter()
        .filter(|e| e.deleted.is_none() && e.size < 8 << 20)
        .map(|e| {
            let (v, d) = read(fs, &e.path);
            (e.path.clone(), (v.ok(), !d.is_empty()))
        })
        .collect()
}

const IMAGES: &[&str] = &[
    "apfs", "btrfs", "exfat", "ext2", "ext4", "f2fs", "fat12", "fat16", "fat32", "hfsplus", "hfsx",
    "ntfs", "xfs", "xfs4",
];

/// Holes, preallocated and uninitialized ranges are not damage.
#[test]
fn healthy_images_report_no_damage() {
    for name in IMAGES
        .iter()
        .chain(&["ntfs-journals", "ext4xj", "f2fs-fsync", "btrfs-log"])
    {
        let fs = open(load(name));
        for (path, (data, damaged)) in live(&*fs) {
            assert!(data.is_some() && !damaged, "{name}: {path}");
            assert!(!path.starts_with("[orphan]"), "{name}: {path}");
        }
        let w = fs.warnings();
        assert!(
            !w.iter().any(|w| w.contains("lost")
                || w.contains("missing")
                || w.contains("not listed")
                || w.contains("Attributes tree")),
            "{name}: {w:?}"
        );
    }
}

/// With one unreadable block anywhere, a file is either intact, fails to read or is reported as
/// damaged; and a file is missing from the list only with a note.
#[test]
fn unreadable_block_never_changes_content_silently() {
    let mut fails = Vec::new();
    for name in IMAGES {
        let img = Arc::new(load(name));
        let orig = live(
            &*probe_current(Arc::new(MemDevice(img.to_vec())))
                .unwrap()
                .unwrap(),
        );
        let used: Vec<u64> = img
            .chunks(4096)
            .enumerate()
            .filter(|(_, c)| c.iter().any(|&b| b != 0))
            .map(|(i, _)| i as u64 * 4096)
            .collect();
        let step = (used.len() / 60).max(1);
        // The first blocks always (boot sector, superblock, trees), then a sample.
        for &at in used.iter().take(40).chain(used.iter().step_by(step)) {
            let dev = BadRange {
                data: img.clone(),
                bad: at..at + 4096,
            };
            let Ok(Some(fs)) = probe_current(Arc::new(dev)) else {
                continue;
            };
            let got = live(&*fs);
            let mut note = |s: String| {
                if fails
                    .last()
                    .is_none_or(|l: &String| !l.starts_with(&s[..s.len().min(24)]))
                {
                    fails.push(s);
                }
            };
            for (path, (data, _)) in &orig {
                match got.get(path) {
                    Some((Some(d), false)) if Some(d) != data.as_ref() => {
                        note(format!("{name}: block {at}: differs silently: {path}"));
                    }
                    None if fs.warnings().is_empty() => {
                        note(format!(
                            "{name}: block {at}: missing without a note: {path}"
                        ));
                    }
                    _ => {}
                }
            }
        }
    }
    assert!(
        fails.is_empty(),
        "{} cases:\n{}",
        fails.len(),
        fails[..fails.len().min(60)].join("\n")
    );
}

fn find(img: &[u8], pat: &[u8]) -> Vec<usize> {
    (0..img.len().saturating_sub(pat.len()))
        .filter(|&i| img[i] == pat[0] && &img[i..i + pat.len()] == pat)
        .collect()
}

fn u16s(s: &str, be: bool) -> Vec<u8> {
    s.encode_utf16()
        .flat_map(|u| if be { u.to_be_bytes() } else { u.to_le_bytes() })
        .collect()
}

/// `\` in a name is legal on Unix file systems: escaped instead of the file vanishing. A name
/// with `/` cannot be listed, but is counted.
#[test]
fn backslash_in_names_is_escaped() {
    for (name, enc) in [
        ("ext2", 0),
        ("ext4", 0),
        ("f2fs", 0),
        ("btrfs", 0),
        ("xfs", 0),
        ("ntfs", 1),
        ("hfsplus", 2),
    ] {
        let img = load(name);
        let encode = |s: &str| match enc {
            0 => s.as_bytes().to_vec(),
            n => u16s(s, n == 2),
        };
        let renamed = |to: &str| {
            let mut d = img.clone();
            for at in find(&img, &encode("hello.txt")) {
                let new = encode(to);
                d[at..at + new.len()].copy_from_slice(&new);
            }
            open(d)
        };
        let want = read(&*open(img.clone()), "hello.txt").0.unwrap();
        let fs = renamed("h%l\\o.txt");
        let got = read(&*fs, "h%25l%5Co.txt").0;
        assert_eq!(got.ok(), Some(want), "{name}: escaped name");
        let rejected = |fs: &dyn FileSystem| {
            fs.warnings()
                .iter()
                .any(|w| w.contains("not listed: the name contains"))
        };
        assert!(!rejected(&*fs), "{name}: {:?}", fs.warnings());
        if enc != 2 {
            // (HFS+ stores `/` as `:`.)
            let fs = renamed("hel/o.txt");
            assert!(rejected(&*fs), "{name}: {:?}", fs.warnings());
        }
    }
}

fn le16(b: &[u8], o: usize) -> usize {
    usize::from(u16::from_le_bytes([b[o], b[o + 1]]))
}

/// A cluster chain that ends too early: the rest is zeros, reported with its position.
#[test]
fn fat_short_chain_is_reported() {
    let img = load("fat16");
    let cs = le16(&img, 11) * usize::from(img[13]);
    let fat = le16(&img, 14) * le16(&img, 11);
    let fs = open(img.clone());
    let want = read(&*fs, "big.bin").0.unwrap();
    let first: usize = fs
        .entries()
        .iter()
        .find(|e| e.path == "big.bin")
        .and_then(|e| e.inode.as_ref()?.parse().ok())
        .unwrap();
    let mut d = img;
    d[fat + first * 2..][..2].copy_from_slice(&[0xFF, 0xFF]);
    let (got, damage) = read(&*open(d), "big.bin");
    let got = got.unwrap();
    assert_eq!(got.len(), want.len());
    assert_eq!(got[..cs], want[..cs]);
    assert_eq!(damage.zeroed_bytes, (want.len() - cs) as u64);
    assert_eq!(damage.ranges[0].offset, cs as u64);
    assert!(damage.message().contains("block mapping lost"));
}

/// NTFS: run list shorter than the initialized size (a lost extension record looks the same).
#[test]
fn ntfs_short_run_list_is_reported() {
    let img = load("ntfs");
    let size = 300_000u64.to_le_bytes();
    let mut d = img.clone();
    let mut hits = 0;
    for at in find(&img, b"FILE") {
        let end = (at + 1024).min(img.len());
        let mut p = at + le16(&img, at + 0x14);
        while p + 0x48 < end && img[p..p + 4] != [0xFF; 4] {
            let len = le16(&img, p + 4);
            if img[p..p + 4] == [0x80, 0, 0, 0] && img[p + 8] == 1 && img[p + 0x30..][..8] == size {
                // First run: header, length (low byte), start.
                let run = p + le16(&img, p + 0x20);
                assert!(d[run + 1] > 1);
                d[run + 1] -= 1;
                hits += 1;
            }
            if len == 0 {
                break;
            }
            p += len;
        }
    }
    assert!(hits > 0);
    let (got, damage) = read(&*open(d), "big.bin");
    assert_eq!(got.unwrap().len(), 300_000);
    assert!(damage.zeroed_bytes > 0 && damage.zeroed_bytes <= 4096);
}

/// HFS+: extents that do not cover the fork (HFS+ knows no holes).
#[test]
fn hfsplus_missing_extents_are_reported() {
    let img = load("hfsplus");
    let mut d = img.clone();
    let mut hits = 0;
    for at in find(&img, &300_000u64.to_be_bytes()) {
        let count = u32::from_be_bytes(img[at + 20..at + 24].try_into().unwrap());
        let total = u32::from_be_bytes(img[at + 12..at + 16].try_into().unwrap());
        if count > 1 && count <= total {
            d[at + 20..at + 24].copy_from_slice(&(count - 1).to_be_bytes());
            hits += 1;
        }
    }
    assert!(hits > 0);
    let (got, damage) = read(&*open(d), "big.bin");
    assert_eq!(got.unwrap().len(), 300_000);
    assert!(damage.zeroed_bytes > 0);
}

/// Folder record destroyed: the files in it stay allocated and stay listed.
#[test]
fn files_of_lost_folders_are_orphans() {
    // NTFS: MFT record of `dir2` overwritten.
    let img = load("ntfs");
    let mut d = img.clone();
    let name = u16s("dir2", false);
    for at in find(&img, b"FILE") {
        let rec = &img[at..(at + 1024).min(img.len())];
        if le16(rec, 0x16) == 3 && !find(rec, &name).is_empty() {
            d[at..at + 1024].fill(0xA5);
        }
    }
    let ntfs = open(d);
    // HFS+: type of the folder record of `dir2` destroyed.
    let img = load("hfsplus");
    let mut d = img.clone();
    let mut key = vec![0, 4];
    key.extend(u16s("dir2", true));
    let at = key.len();
    key.extend([0, 1]);
    for p in find(&img, &key) {
        d[p + at] = 0x77;
    }
    let hfs = open(d);
    for fs in [&*ntfs, &*hfs] {
        let path = fs
            .entries()
            .iter()
            .map(|e| &e.path)
            .find(|p| p.starts_with("[orphan]/inode-") && p.ends_with("/nested.txt"))
            .unwrap_or_else(|| panic!("{}: not listed", fs.kind()));
        assert_eq!(read(fs, path).0.unwrap(), b"nested file\n");
        let w = fs.warnings();
        assert!(w.iter().any(|w| w.contains("folder is lost")), "{w:?}");
    }
}

/// XFS: a damaged directory block costs its entries, but not without a note.
#[test]
fn xfs_damaged_directory_block_is_reported() {
    let img = load("xfs");
    let mut d = img.clone();
    let mut hits = 0;
    for magic in [b"XDD3", b"XDB3"] {
        for at in find(&img, magic).into_iter().filter(|a| a % 4096 == 0) {
            d[at] = 0;
            hits += 1;
        }
    }
    assert!(hits > 0);
    let w = open(d).warnings();
    assert!(w.iter().any(|w| w.contains("partly unreadable")), "{w:?}");
}

/// FAT32 with fewer clusters than the specification allows (as `mkfs.fat -F 32` creates on small
/// media) is not read as FAT12/16.
#[test]
fn small_fat32_is_fat32() {
    let mut img = vec![0u8; (32 + 8 + 1000) * 512];
    img[..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
    img[11..13].copy_from_slice(&512u16.to_le_bytes());
    img[13] = 1;
    img[14..16].copy_from_slice(&32u16.to_le_bytes());
    img[16] = 1;
    img[32..36].copy_from_slice(&1040u32.to_le_bytes());
    img[36..40].copy_from_slice(&8u32.to_le_bytes());
    img[44..48].copy_from_slice(&2u32.to_le_bytes());
    img[82..87].copy_from_slice(b"FAT32");
    img[510..512].copy_from_slice(&[0x55, 0xAA]);
    let fat = 32 * 512;
    for (c, v) in [(2usize, 0x0FFF_FFFFu32), (3, 4), (4, 0x0FFF_FFFF)] {
        img[fat + c * 4..][..4].copy_from_slice(&v.to_le_bytes());
    }
    let data = 40 * 512;
    img[data..data + 12].copy_from_slice(b"A       TXT\x20");
    img[data + 26] = 3;
    img[data + 28..data + 32].copy_from_slice(&700u32.to_le_bytes());
    img[data + 512..data + 512 + 700].fill(b'x');
    let fs = open(img);
    assert_eq!(fs.kind(), "fat32");
    let (got, damage) = read(&*fs, "A.TXT");
    assert_eq!(got.unwrap(), vec![b'x'; 700]);
    assert!(damage.is_empty());
}

/// Bytes 20–21 of a directory entry are only the high half of the cluster number on FAT32; FAT12
/// and FAT16 keep other data there (OS/2: extended attributes).
#[test]
fn fat16_ignores_the_high_cluster_word() {
    let img = load("fat16");
    let want = live(&*open(img.clone()));
    let mut x = img.clone();
    let root = (le16(&img, 14) + usize::from(img[16]) * le16(&img, 22)) * le16(&img, 11);
    for e in x[root..root + le16(&img, 17) * 32].as_chunks_mut::<32>().0 {
        if !matches!(e[0], 0 | 0xE5) && e[11] & 0x08 == 0 {
            e[20..22].copy_from_slice(&7u16.to_le_bytes());
        }
    }
    assert!(x != img);
    assert_eq!(live(&*open(x)), want);
}

/// A damaged attributes tree is named: compressed files keep their size and content there.
#[test]
fn hfsplus_damaged_attributes_tree_is_reported() {
    let mut img = load("hfsplus");
    let be32 = |b: &[u8], o: usize| u32::from_be_bytes(b[o..o + 4].try_into().unwrap()) as usize;
    let block = be32(&img, 1024 + 40);
    let fork = 1024 + 352;
    assert_ne!(be32(&img, fork + 12), 0, "the image has an attributes tree");
    let warned = |img: Vec<u8>| {
        let w = open(img).warnings();
        w.iter().any(|w| w.starts_with("Attributes tree"))
    };
    assert!(!warned(img.clone()));
    let at = be32(&img, fork + 16) * block;
    img[at..at + block].fill(0xFF);
    assert!(warned(img));
}
