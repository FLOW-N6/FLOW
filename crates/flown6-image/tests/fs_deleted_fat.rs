//! Deleted files, unallocated space and `data_offset` on FAT12/16/32 and exFAT (ADR 0028),
//! against images from `tests/data/fs/scripts/stage_deleted_fat.sh` (mtools or exfat-fuse).

#![allow(clippy::unwrap_used)]

use flate2::read::GzDecoder;
use flown6_image::fs::{FileSystem, probe};
use flown6_image::{BlockDevice, MemDevice};
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;

const T: i64 = 1_600_000_000;
const LONG: &str = "a_deleted_file_with_a_long_name.txt";
const OVERWRITER: &str = "overwriter_with_a_long_name.bin";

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

fn pat(n: usize, k: usize) -> Vec<u8> {
    (0..n).map(|i| (i * k + (i >> 8)) as u8).collect()
}

fn read(fs: &dyn FileSystem, path: &str) -> Vec<u8> {
    let mut out = Vec::new();
    fs.open(path).unwrap().read_to_end(&mut out).unwrap();
    out
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// `first_char_lost`: on FAT, deleted 8.3 names without LFN lose their first character (`_`); this
/// also affects the directories `gone` and `sub` as well as `deep.txt`.
fn check(image: &str, kind: &str, first_char_lost: bool) {
    let img = load(image);
    let fs = open(img.clone());
    assert_eq!(fs.kind(), kind);
    let name = |n: &str| {
        if first_char_lost {
            n.split('/')
                .map(|c| format!("_{}", &c[1..]))
                .collect::<Vec<_>>()
                .join("/")
        } else {
            n.to_string()
        }
    };
    let del = |p: &str| format!("[deleted]/dirent/{p}");

    // Allocated files unchanged.
    let live: Vec<_> = fs
        .entries()
        .iter()
        .filter(|e| e.deleted.is_none())
        .map(|e| e.path.as_str())
        .collect();
    assert_eq!(live, ["keep.txt", OVERWRITER, "tail.txt"], "{image}");
    assert_eq!(read(fs.as_ref(), "keep.txt"), b"keep\n");
    assert_eq!(read(fs.as_ref(), OVERWRITER), pat(8000, 5));
    assert_eq!(fs.data_offset("keep.txt"), None);

    // Deleted files: path, state, times, content.
    let expect: Vec<(String, Vec<u8>)> = vec![
        (del(LONG), pat(5000, 13)),
        (del(&name("DELSHORT.TXT")), b"short deleted\n".to_vec()),
        (
            del(&format!("{}/inner_deleted_document.txt", name("gone"))),
            pat(3000, 3),
        ),
        (del(&name("gone/sub/deep.txt")), b"deep deleted\n".to_vec()),
        // The clusters of OVERW.BIN now belong to `overwriter_…`: only name and times.
        (del(&name("OVERW.BIN")), Vec::new()),
    ];
    let mut deleted: Vec<_> = fs
        .entries()
        .iter()
        .filter(|e| e.deleted.is_some())
        .map(|e| e.path.clone())
        .collect();
    deleted.sort();
    let mut want: Vec<_> = expect.iter().map(|(p, _)| p.clone()).collect();
    want.sort();
    assert_eq!(deleted, want, "{image}");

    let free = fs.unallocated().expect("allocation information");
    assert!(free.block.is_power_of_two() && free.bytes() > 0);
    assert!(
        free.ranges.windows(2).all(|w| w[0].0 + w[0].1 < w[1].0),
        "{image}: ranges sorted and merged"
    );
    for (path, data) in &expect {
        let e = fs.entries().iter().find(|e| &e.path == path).unwrap();
        assert_eq!(e.deleted.as_deref(), Some("dirent"), "{path}");
        assert_eq!(e.size, data.len() as u64, "{image}: {path}");
        assert_eq!(e.mtime, Some(T), "{image}: {path}");
        if kind.starts_with("fat") {
            // FAT stores local wall-clock time: flagged, never silently UTC.
            assert_ne!(
                e.local_times & flown6_image::LOCAL_MTIME,
                0,
                "{image}: {path}"
            );
        }
        assert!(e.inode.is_some());
        assert_eq!(&read(fs.as_ref(), path), data, "{image}: {path}");
        if data.is_empty() {
            assert_eq!(fs.data_offset(path), None, "{path}");
            continue;
        }
        // data_offset points to the content, and it lies in unallocated space.
        let off = fs.data_offset(path).expect("data_offset");
        assert_eq!(&img[off as usize..off as usize + data.len()], &data[..]);
        assert!(free.contains(off, data.len() as u64), "{image}: {path}");
    }

    // Data of allocated files does not lie in unallocated space.
    for (path, data) in [
        ("keep.txt", b"keep\n".to_vec()),
        ("tail.txt", b"tail\n".to_vec()),
        (OVERWRITER, pat(8000, 5)),
    ] {
        // only the first sector: the file may be fragmented
        let data = &data[..data.len().min(512)];
        let off = find(&img, data).unwrap_or_else(|| panic!("{path} in the image")) as u64;
        assert!(
            !free
                .ranges
                .iter()
                .any(|&(o, l)| o < off + data.len() as u64 && off < o + l),
            "{image}: {path} lies in space reported as free"
        );
    }
    // All ranges lie within the device.
    let (o, l) = *free.ranges.last().unwrap();
    assert!(o + l <= img.len() as u64);
}

#[test]
fn fat12_deleted() {
    check("deleted-fat12", "fat12", true);
}

#[test]
fn fat16_deleted() {
    check("deleted-fat16", "fat16", true);
}

#[test]
fn fat32_deleted() {
    check("deleted-fat32", "fat32", true);
}

#[test]
fn exfat_deleted() {
    check("deleted-exfat", "exfat", false);
}

/// The existing images without deletions still return no deleted entries, and their
/// files do not lie in unallocated space.
#[test]
fn images_without_deletions_stay_clean() {
    for image in ["fat12", "fat16", "fat32", "exfat"] {
        let img = load(image);
        let fs = open(img.clone());
        assert!(fs.entries().iter().all(|e| e.deleted.is_none()), "{image}");
        let free = fs.unallocated().unwrap();
        let off = find(&img, b"Hello, Wombyte!\n").unwrap() as u64;
        assert!(!free.contains(off, 16), "{image}");
        assert!(free.bytes() > 0 && free.bytes() < img.len() as u64);
    }
}

/// Same name deleted twice: both entries remain, the second one with its start cluster in the
/// state (`[deleted]/dirent#<cluster>/…`) and the true name (ADR 0064 addendum 2026-11-27).
#[test]
fn duplicate_deleted_names_are_unique() {
    let mut img = load("deleted-fat16");
    // The allocated entry tail.txt becomes the second deleted `_ELSHORT.TXT`.
    let at = find(&img, b"TAIL    TXT").unwrap();
    img[at..at + 11].copy_from_slice(b"\xE5ELSHORTTXT");
    img[at + 12] = 0; // no NT lowercase bits
    let fs = open(img);
    let paths: Vec<_> = fs
        .entries()
        .iter()
        .filter(|e| e.path.contains("ELSHORT"))
        .map(|e| e.path.clone())
        .collect();
    assert_eq!(paths.len(), 2, "{paths:?}");
    assert!(paths.contains(&"[deleted]/dirent/_ELSHORT.TXT".to_string()));
    // The cluster of tail.txt is still allocated according to the FAT: no content.
    let second = fs
        .entries()
        .iter()
        .find(|e| e.path.starts_with("[deleted]/dirent#"))
        .unwrap();
    assert_eq!(second.size, 0);
    assert!(second.path.ends_with("/_ELSHORT.TXT"), "{}", second.path);
    assert_eq!(second.deleted.as_deref(), Some("dirent"));
}

/// Truncated and bit-flipped images: no panic, no endless loop; whatever can be opened
/// can also be read or returns an error.
#[test]
fn robust_against_damage() {
    for image in [
        "deleted-fat12",
        "deleted-fat16",
        "deleted-fat32",
        "deleted-exfat",
    ] {
        let img = load(image);
        let exercise = |data: Vec<u8>| {
            let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(data));
            if let Ok(Some(fs)) = probe(dev) {
                let _ = fs.unallocated();
                for e in fs.entries().iter().take(50) {
                    let _ = fs.data_offset(&e.path);
                    if let Ok(mut r) = fs.open(&e.path) {
                        let mut buf = Vec::new();
                        let _ = r.by_ref().take(1 << 20).read_to_end(&mut buf);
                    }
                }
            }
        };
        for cut in [600, 4096, 20_000, img.len() / 3, img.len() - 513] {
            exercise(img[..cut.min(img.len())].to_vec());
        }
        // Bit flips in the metadata (first 256 KiB: boot sector, FAT, bitmap, directories).
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        for _ in 0..300 {
            let mut d = img.clone();
            for _ in 0..8 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let pos = (seed % (256 * 1024).min(d.len() as u64)) as usize;
                d[pos] ^= 1 << (seed >> 60 & 7);
            }
            exercise(d);
        }
    }
}

// --- FAT32: zeroed high word of the start cluster -------------------------------------------
//
// `fat32-highword.img.gz` (`scripts/stage_fat32_highword.sh`, mkfs.fat + mtools): 72 MiB with
// 512-byte clusters, `dir/` from cluster 70 000; `blocker.bin` occupies the clusters with the same
// lower 16 bits. Zeroing the high words on deletion (Windows) is simulated here.

const HW_GONE: &str = "[deleted]/dirent/dir/_ONE.BIN";
const HW_LONG: &str = "[deleted]/dirent/dir/a_deleted_file_with_a_long_name.txt";
const HW_EMPTY: &str = "[deleted]/dirent/dir/_MPTY.BIN";
const HW_DEEP: &str = "[deleted]/dirent/dir/_ub/_eep.txt";

/// Zeroes the high word of the start cluster in all deleted short entries of `dir/` and
/// `dir/sub/` (the entries `.`/`..` in the cluster of `sub` stay as they are).
fn zero_high_words(img: &mut [u8]) {
    let dir = find(img, b"NEAR    TXT").unwrap() / 512 * 512;
    let sub = find(img, b"\xE5EEP    TXT").unwrap() / 512 * 512;
    let mut n = 0;
    for base in [dir, sub] {
        for e in (base..base + 512).step_by(32) {
            if img[e] == 0xE5 && img[e + 11] != 0x0F {
                assert_eq!(&img[e + 20..e + 22], [1, 0]);
                img[e + 20..e + 22].fill(0);
                n += 1;
            }
        }
    }
    assert_eq!(n, 5, "GONE, long name, EMPTY, sub, deep");
}

fn hw_entry(fs: &dyn FileSystem, path: &str) -> (u64, u32) {
    let e = fs
        .entries()
        .iter()
        .find(|e| e.path == path)
        .unwrap_or_else(|| panic!("{path} missing"));
    assert_eq!(e.deleted.as_deref(), Some("dirent"));
    assert_eq!(e.mtime, Some(T));
    (e.size, e.inode.as_deref().unwrap().parse().unwrap())
}

fn hw_check_full(fs: &dyn FileSystem) {
    assert_eq!(fs.kind(), "fat32");
    let paths: Vec<&str> = fs.entries().iter().map(|e| e.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            HW_EMPTY,
            HW_GONE,
            HW_DEEP,
            HW_LONG,
            "blocker.bin",
            "dir/near.txt",
            "keep.txt"
        ]
    );
    for (p, content) in [
        (HW_GONE, pat(3000, 7)),
        (HW_LONG, pat(5000, 13)),
        (HW_DEEP, b"deep deleted\n".to_vec()),
    ] {
        let (size, cluster) = hw_entry(fs, p);
        assert_eq!(size, content.len() as u64, "{p}");
        assert!(cluster > 70_000, "{p}: Cluster {cluster}");
        assert_eq!(read(fs, p), content, "{p}");
        assert!(fs.data_offset(p).is_some());
    }
    assert_eq!(read(fs, "blocker.bin"), pat(40 * 512, 11));
    assert_eq!(read(fs, "dir/near.txt"), b"near\n");
}

/// Baseline (mtools leaves the high word in place): everything recoverable, including the empty file.
#[test]
fn fat32_high_clusters_intact() {
    let fs = open(load("fat32-highword"));
    hw_check_full(fs.as_ref());
    assert_eq!(hw_entry(fs.as_ref(), HW_EMPTY).0, 2000);
    assert_eq!(read(fs.as_ref(), HW_EMPTY), vec![0u8; 2000]);
}

/// High words zeroed: the entries point to allocated clusters of `blocker.bin`. The high
/// word follows from the neighbours (`.` and `near.txt`: 1); the deleted directory `sub` is
/// confirmed via `.`/`..`. `EMPTY.BIN` stays at size 0: its first cluster is empty, which
/// confirms nothing.
#[test]
fn fat32_zeroed_high_word_is_repaired() {
    let mut img = load("fat32-highword");
    let before: Vec<u32> = {
        let fs = open(img.clone());
        [HW_GONE, HW_LONG, HW_DEEP]
            .iter()
            .map(|p| hw_entry(fs.as_ref(), p).1)
            .collect()
    };
    zero_high_words(&mut img);
    let fs = open(img);
    hw_check_full(fs.as_ref());
    let after: Vec<u32> = [HW_GONE, HW_LONG, HW_DEEP]
        .iter()
        .map(|p| hw_entry(fs.as_ref(), p).1)
        .collect();
    assert_eq!(before, after);
    assert_eq!(hw_entry(fs.as_ref(), HW_EMPTY).0, 0);
    assert!(read(fs.as_ref(), HW_EMPTY).is_empty());
    assert_eq!(fs.data_offset(HW_EMPTY), None);
}

/// Two candidates lead to free clusters (a neighbour carries high word 2, everything is
/// free there): nothing is guessed, the files stay at size 0. The directory `sub`
/// is still unambiguous (only one candidate starts with `.`/`..`).
#[test]
fn fat32_ambiguous_high_word_is_not_guessed() {
    let mut img = load("fat32-highword");
    zero_high_words(&mut img);
    let near = find(&img, b"NEAR    TXT").unwrap();
    img[near + 20] = 2;
    let fs = open(img);
    for p in [HW_GONE, HW_LONG, HW_EMPTY] {
        assert_eq!(hw_entry(fs.as_ref(), p).0, 0, "{p}");
        assert!(read(fs.as_ref(), p).is_empty());
        assert_eq!(fs.data_offset(p), None);
    }
    assert_eq!(read(fs.as_ref(), HW_DEEP), b"deep deleted\n");
}

/// The only candidate leads into allocated clusters (FAT entry of the third cluster of
/// GONE.BIN set in both FATs): size 0; the neighbouring file stays recoverable.
#[test]
fn fat32_repair_needs_free_clusters() {
    let mut img = load("fat32-highword");
    let cluster = hw_entry(open(img.clone()).as_ref(), HW_GONE).1 as usize + 2;
    zero_high_words(&mut img);
    let rsvd = u16::from_le_bytes([img[14], img[15]]) as usize * 512;
    let fat_sz = u32::from_le_bytes(img[36..40].try_into().unwrap()) as usize * 512;
    for fat in [rsvd, rsvd + fat_sz] {
        let at = fat + cluster * 4;
        assert_eq!(&img[at..at + 4], [0; 4]);
        img[at..at + 4].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes());
    }
    let fs = open(img);
    assert_eq!(hw_entry(fs.as_ref(), HW_GONE).0, 0);
    assert!(read(fs.as_ref(), HW_GONE).is_empty());
    assert_eq!(read(fs.as_ref(), HW_LONG), pat(5000, 13));
}
