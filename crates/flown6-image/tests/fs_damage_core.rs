//! Hardening against damaged images: NTFS, FAT, exFAT, ext2/3/4, APFS, HFS+ and HFS.
//!
//! Every fixture is truncated, bit-flipped (fixed seed), zeroed or overwritten with 0xFF
//! sector by sector, has length fields set to 0/`u32::MAX`, or gets unreadable sectors
//! (I/O errors). Expectation: no panic, finished within a few seconds; whatever opens returns
//! entries and can be read or reports an error. Plus targeted damage (destroyed
//! MFT entry 0, fixup errors, cyclic cluster chain, broken leaf chain …), where the
//! undamaged parts must stay complete.

#![allow(clippy::unwrap_used)]

use flate2::read::GzDecoder;
use flown6_image::BlockDevice;
use flown6_image::fs::{FileSystem, probe};
use std::collections::BTreeSet;
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::Duration;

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

/// Device with unreadable ranges `(offset, length)`: every read that touches one of them
/// fails like a defective sector.
struct BadDevice {
    data: Vec<u8>,
    bad: Vec<(u64, u64)>,
}

impl BlockDevice for BadDevice {
    fn size(&self) -> u64 {
        self.data.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let end = offset + buf.len() as u64;
        if self.bad.iter().any(|&(o, l)| offset < o + l && o < end) {
            return Err(io::Error::other("I/O error (test)"));
        }
        let Some(src) = self.data.get(offset as usize..) else {
            return Ok(0);
        };
        let n = src.len().min(buf.len());
        buf[..n].copy_from_slice(&src[..n]);
        Ok(n)
    }
}

fn open_bad(data: Vec<u8>, bad: Vec<(u64, u64)>) -> Box<dyn FileSystem> {
    probe(Arc::new(BadDevice { data, bad }))
        .unwrap()
        .expect("file system recognised")
}

fn open_mem(data: Vec<u8>) -> Box<dyn FileSystem> {
    open_bad(data, Vec::new())
}

/// Paths of the allocated (not deleted) files.
fn live_paths(fs: &dyn FileSystem) -> BTreeSet<String> {
    fs.entries()
        .iter()
        .filter(|e| e.deleted.is_none())
        .map(|e| e.path.clone())
        .collect()
}

fn read_all(fs: &dyn FileSystem, path: &str) -> Vec<u8> {
    let mut v = Vec::new();
    fs.open(path).unwrap().read_to_end(&mut v).unwrap();
    v
}

/// Open, list all entries, read the first files (at most 1 MiB each).
fn exercise(data: Vec<u8>, bad: Vec<(u64, u64)>) {
    let dev: Arc<dyn BlockDevice> = Arc::new(BadDevice { data, bad });
    if let Ok(Some(fs)) = probe(dev) {
        let _ = fs.unallocated();
        let _ = fs.volume_info();
        let _ = fs.warnings();
        for e in fs.entries().iter().take(200) {
            let _ = fs.data_offset(&e.path);
            let _ = fs.allocated(&e.path);
            if let Ok(mut r) = fs.open(&e.path) {
                let mut buf = Vec::new();
                let _ = r.by_ref().take(1 << 20).read_to_end(&mut buf);
            }
        }
    }
}

/// Runs `exercise` in its own thread; panic or timeout → error text.
fn run(label: String, data: Vec<u8>, bad: Vec<(u64, u64)>) -> Option<String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let r = std::panic::catch_unwind(move || exercise(data, bad));
        let _ = tx.send(r.is_ok());
    });
    match rx.recv_timeout(Duration::from_secs(20)) {
        Ok(true) => None,
        Ok(false) => Some(format!("{label}: Panic")),
        Err(_) => Some(format!("{label}: hangs")),
    }
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// Sectors (512 B) that are not empty in the original – metadata and data lie there.
fn busy_sectors(img: &[u8]) -> Vec<usize> {
    img.chunks(512)
        .enumerate()
        .filter(|(_, s)| s.iter().any(|&b| b != 0))
        .map(|(i, _)| i)
        .collect()
}

fn damage(name: &str, rounds: usize) {
    let img = load(name);
    let busy = busy_sectors(&img);
    let seed = std::env::var("FLOWN6_DAMAGE_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0x9E37_79B9_7F4A_7C15u64);
    let mut rng = Rng(seed ^ name.len() as u64);
    let mut fails = Vec::new();
    let mut check = |label: String, d: Vec<u8>, bad: Vec<(u64, u64)>| {
        if let Some(f) = run(label, d, bad) {
            fails.push(f);
        }
    };
    // Truncation.
    for k in 1..24 {
        let cut = img.len() * k / 24;
        check(format!("{name} cut {cut}"), img[..cut].to_vec(), Vec::new());
    }
    let pick = |rng: &mut Rng| busy[(rng.next() % busy.len() as u64) as usize];
    for round in 0..rounds {
        let mut d = img.clone();
        let mut bad = Vec::new();
        match round % 5 {
            // Bit flips in used sectors.
            0 => {
                for _ in 0..16 {
                    let s = pick(&mut rng);
                    let pos = s * 512 + (rng.next() % 512) as usize;
                    if pos < d.len() {
                        d[pos] ^= 1 << (rng.next() % 8);
                    }
                }
            }
            // One used sector zeroed or set to 0xFF.
            1 => {
                let s = pick(&mut rng);
                let v = if rng.next() & 1 == 0 { 0 } else { 0xFF };
                let end = (s * 512 + 512).min(d.len());
                d[s * 512..end].fill(v);
            }
            // Aligned u32/u64 fields set to 0, u32::MAX or u64::MAX.
            2 => {
                for _ in 0..4 {
                    let s = pick(&mut rng);
                    let w = if rng.next() & 1 == 0 { 4 } else { 8 };
                    let pos = s * 512 + (rng.next() % 512) as usize / w * w;
                    let v: u8 = match rng.next() % 3 {
                        0 => 0,
                        1 => 0xFF,
                        _ => 0x7F,
                    };
                    if pos + w <= d.len() {
                        d[pos..pos + w].fill(v);
                    }
                }
            }
            // One to four unreadable used sectors (I/O errors).
            3 => {
                for _ in 0..1 + rng.next() % 4 {
                    bad.push((pick(&mut rng) as u64 * 512, 512));
                }
            }
            // Random bytes in a sector (e.g. B-tree node, MFT entry).
            _ => {
                let s = pick(&mut rng);
                for i in 0..512 {
                    if let Some(b) = d.get_mut(s * 512 + i)
                        && rng.next().is_multiple_of(4)
                    {
                        *b = rng.next() as u8;
                    }
                }
            }
        }
        check(format!("{name} round {round}"), d, bad);
    }
    assert!(
        fails.is_empty(),
        "{} errors:\n{}",
        fails.len(),
        fails.join("\n")
    );
}

/// Rounds per fixture; set `FLOWN6_DAMAGE_ROUNDS` for longer runs.
fn rounds() -> usize {
    std::env::var("FLOWN6_DAMAGE_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(400)
}

#[test]
fn ntfs_damage() {
    damage("ntfs", rounds());
    damage("ntfs-deleted", rounds());
}

#[test]
fn ntfs_journals_damage() {
    damage("ntfs-journals", rounds());
}

#[test]
fn fat_damage() {
    for n in ["fat12", "fat16", "fat32", "deleted-fat32", "fat32-highword"] {
        damage(n, rounds() / 2);
    }
}

#[test]
fn exfat_damage() {
    damage("exfat", rounds());
    damage("deleted-exfat", rounds() / 2);
}

#[test]
fn ext_damage() {
    for n in ["ext2", "ext4", "ext3del", "ext4del", "ext4fc", "ext4rev"] {
        damage(n, rounds() / 2);
    }
}

#[test]
fn apfs_damage() {
    for n in ["apfs", "apfs-deleted", "apfs-deleted-cmp", "apfs-snapshot"] {
        damage(n, rounds() / 2);
    }
}

#[test]
fn hfs_damage() {
    for n in ["hfsplus", "hfsx", "hfsplus-del2", "hfs"] {
        damage(n, rounds() / 2);
    }
}

// --- Targeted damage: the undamaged parts stay complete ------------------------------------

fn le16(b: &[u8], o: usize) -> u64 {
    u64::from(u16::from_le_bytes([b[o], b[o + 1]]))
}
fn le32(b: &[u8], o: usize) -> u64 {
    u64::from(u32::from_le_bytes(b[o..o + 4].try_into().unwrap()))
}
fn be16(b: &[u8], o: usize) -> u64 {
    u64::from(u16::from_be_bytes([b[o], b[o + 1]]))
}
fn be32(b: &[u8], o: usize) -> u64 {
    u64::from(u32::from_be_bytes(b[o..o + 4].try_into().unwrap()))
}

/// NTFS: (byte offset of `$MFT`, entry size) from the boot sector.
fn ntfs_mft(img: &[u8]) -> (usize, usize) {
    let cluster = le16(img, 0x0B) * u64::from(img[0x0D]);
    let raw = img[0x40] as i8;
    let rs = if raw < 0 {
        1u64 << -i32::from(raw)
    } else {
        raw as u64 * cluster
    };
    let lcn = u64::from_le_bytes(img[0x30..0x38].try_into().unwrap());
    ((lcn * cluster) as usize, rs as usize)
}

/// An ordinary file (main stream, no system entry) and its MFT entry.
fn ntfs_victim(fs: &dyn FileSystem) -> (String, u64) {
    fs.entries()
        .iter()
        .filter(|e| e.deleted.is_none() && e.stream.is_none() && !e.path.starts_with('$'))
        .find_map(|e| {
            let n: u64 = e.inode.as_ref()?.parse().ok()?;
            (n >= 24).then(|| (e.path.clone(), n))
        })
        .expect("ordinary file")
}

/// Paths without the entries of MFT entry `rec`.
fn without_rec(fs: &dyn FileSystem, rec: u64) -> BTreeSet<String> {
    let r = rec.to_string();
    fs.entries()
        .iter()
        .filter(|e| e.deleted.is_none() && e.inode.as_deref() != Some(&r))
        .map(|e| e.path.clone())
        .collect()
}

#[test]
fn ntfs_record0_broken_uses_mftmirr() {
    let img = load("ntfs");
    let want = without_rec(&*open_mem(img.clone()), 0);
    let (mft, rs) = ntfs_mft(&img);
    let mut d = img.clone();
    d[mft..mft + rs].fill(0);
    let fs = open_mem(d);
    assert_eq!(without_rec(&*fs, 0), want);
    assert!(
        fs.warnings().iter().any(|w| w.contains("$MFTMirr")),
        "{:?}",
        fs.warnings()
    );
}

#[test]
fn ntfs_torn_record_costs_only_its_file() {
    let img = load("ntfs");
    let orig = open_mem(img.clone());
    let (victim, n) = ntfs_victim(&*orig);
    let want = without_rec(&*orig, n);
    let (mft, rs) = ntfs_mft(&img);
    let at = mft + n as usize * rs;
    assert_eq!(&img[at..at + 4], b"FILE");
    // Fixup value at the end of the first sector no longer matches the update sequence number.
    let mut d = img.clone();
    d[at + 510] ^= 0xFF;
    let fs = open_mem(d);
    assert!(!live_paths(&*fs).contains(&victim));
    assert_eq!(without_rec(&*fs, n), want);
    assert!(fs.warnings().iter().any(|w| w.contains("fixups")));
}

/// A data size larger than the allocated size (bit flip in the first extent) is damage: the
/// entry is not reported as a gigantic file whose hashing would read zeros for hours.
#[test]
fn ntfs_data_size_beyond_allocation_is_clamped() {
    let img = load("ntfs");
    let (mft, rs) = ntfs_mft(&img);
    let mut d = img.clone();
    let mut patched = 0;
    for n in 24..(img.len() - mft) / rs {
        let at = mft + n * rs;
        if &img[at..at + 4] != b"FILE" {
            continue;
        }
        let mut p = at + le16(&img, at + 0x14) as usize;
        while p + 0x40 <= at + rs && le32(&img, p) != 0xFFFF_FFFF {
            let len = le32(&img, p + 4) as usize;
            if len == 0 {
                break;
            }
            let field = p + 0x30;
            // Non-resident $DATA, first extent, field not on a fixup position.
            if le32(&img, p) == 0x80
                && img[p + 8] == 1
                && img[p + 0x10..p + 0x18] == [0; 8]
                && (field % 512) <= 504
            {
                d[field..field + 8].copy_from_slice(&(1u64 << 58).to_le_bytes());
                patched += 1;
            }
            p += len;
        }
    }
    assert!(patched > 0, "no non-resident file in the fixture");
    let fs = open_mem(d);
    for e in fs.entries() {
        assert!(e.size < 1 << 40, "{} has size {}", e.path, e.size);
    }
}

#[test]
fn ntfs_unreadable_mft_record_costs_only_its_file() {
    let img = load("ntfs");
    let orig = open_mem(img.clone());
    let (victim, n) = ntfs_victim(&*orig);
    let want = without_rec(&*orig, n);
    let (mft, rs) = ntfs_mft(&img);
    let at = (mft + n as usize * rs) as u64;
    let fs = open_bad(img, vec![(at, rs as u64)]);
    assert!(!live_paths(&*fs).contains(&victim));
    assert_eq!(without_rec(&*fs, n), want);
    assert!(fs.warnings().iter().any(|w| w.contains("$MFT")));
}

/// FAT16: (offset of the first FAT, offset of the root, length of the root, cluster size).
fn fat16_layout(img: &[u8]) -> (usize, usize, usize, usize) {
    let bps = le16(img, 11) as usize;
    let spc = img[13] as usize;
    let rsvd = le16(img, 14) as usize;
    let nfats = img[16] as usize;
    let root_ents = le16(img, 17) as usize;
    let fat_sz = le16(img, 22) as usize;
    (
        rsvd * bps,
        (rsvd + nfats * fat_sz) * bps,
        root_ents * 32,
        spc * bps,
    )
}

#[test]
fn fat_chain_loop_ends_at_known_cluster() {
    let img = load("fat16");
    let orig = open_mem(img.clone());
    let (fat, _, _, cs) = fat16_layout(&img);
    let (path, first) = orig
        .entries()
        .iter()
        .filter(|e| e.deleted.is_none() && e.size > 3 * cs as u64)
        .find_map(|e| Some((e.path.clone(), e.inode.as_ref()?.parse::<usize>().ok()?)))
        .expect("file spanning several clusters");
    let want = read_all(&*orig, &path);
    // The first cluster points to itself.
    let mut d = img.clone();
    d[fat + first * 2..fat + first * 2 + 2].copy_from_slice(&(first as u16).to_le_bytes());
    let fs = open_mem(d);
    let got = read_all(&*fs, &path);
    assert_eq!(got.len(), want.len());
    assert_eq!(got[..cs], want[..cs]);
    assert!(got[cs..].iter().all(|&b| b == 0), "cluster repeated");
}

#[test]
fn fat_unreadable_root_sector_keeps_the_rest() {
    let img = load("fat16");
    let want = live_paths(&*open_mem(img.clone()));
    let (_, root, len, _) = fat16_layout(&img);
    assert!(len > 1024);
    let fs = open_bad(img, vec![(root as u64 + 512, 512)]);
    let got = live_paths(&*fs);
    assert!(!got.is_empty() && got.is_subset(&want));
    assert!(!fs.warnings().is_empty());
}

// ------------------------------------------------------- destroyed roots are reported

/// A zeroed exFAT root reads as an empty directory; without a note all files would vanish
/// silently.
#[test]
fn exfat_zeroed_root_is_reported() {
    let img = load("exfat");
    assert!(open_mem(img.clone()).warnings().is_empty());
    let bps = 1usize << img[108];
    let cluster = bps << img[109];
    let heap = le32(&img, 88) as usize * bps;
    let root = le32(&img, 96) as usize;
    let at = heap + (root - 2) * cluster;
    let mut d = img;
    d[at..at + cluster].fill(0);
    let fs = open_mem(d);
    let w = fs.warnings();
    assert!(
        w.iter().any(|w| w.contains("root directory damaged")),
        "{w:?}"
    );
}

#[test]
fn fat16_zeroed_root_is_reported() {
    let img = load("fat16");
    let (_, root, len, _) = fat16_layout(&img);
    let mut d = img;
    d[root..root + len].fill(0);
    let fs = open_mem(d);
    let w = fs.warnings();
    assert!(
        w.iter()
            .any(|w| w.contains("root directory empty although")),
        "{w:?}"
    );
}

/// An MFT record overwritten with other data (no `FILE` signature) costs its file and says so.
#[test]
fn ntfs_overwritten_record_is_reported() {
    let img = load("ntfs");
    let orig = open_mem(img.clone());
    assert!(
        !orig
            .warnings()
            .iter()
            .any(|w| w.contains("no FILE signature")),
        "{:?}",
        orig.warnings()
    );
    let (victim, n) = ntfs_victim(&*orig);
    let (mft, rs) = ntfs_mft(&img);
    let at = mft + n as usize * rs;
    let mut d = img;
    d[at..at + rs].fill(0xA5);
    let fs = open_mem(d);
    assert!(!live_paths(&*fs).contains(&victim));
    let w = fs.warnings();
    assert!(w.iter().any(|w| w.contains("no FILE signature")), "{w:?}");
}

#[test]
fn exfat_unreadable_fat_still_opens() {
    let img = load("exfat");
    let want = live_paths(&*open_mem(img.clone()));
    let bps = 1u64 << img[108];
    let fat = le32(&img, 80) * bps;
    let len = le32(&img, 84) * bps;
    let fs = open_bad(img, vec![(fat, len)]);
    let got = live_paths(&*fs);
    assert!(!got.is_empty() && got.is_subset(&want));
}

#[test]
fn ext_unreadable_group_descriptors_still_open() {
    let img = load("ext4");
    let sb = &img[1024..2048];
    let bs = 1024u64 << le32(sb, 24);
    let gdt = (le32(sb, 20) + 1) * bs;
    let fs = open_bad(img, vec![(gdt, bs)]);
    assert!(fs.kind().starts_with("ext"));
    assert!(
        fs.warnings().iter().any(|w| w.contains("group descriptor")),
        "{:?}",
        fs.warnings()
    );
}

#[test]
fn hfsplus_broken_leaf_chain_keeps_all_leaves() {
    let img = load("hfsplus");
    let want = live_paths(&*open_mem(img.clone()));
    let vh = 1024;
    let bs = be32(&img, vh + 40);
    let cat = (be32(&img, vh + 272 + 16) * bs) as usize;
    // Header node: first leaf points into nowhere.
    let mut d = img.clone();
    d[cat + 14 + 10..cat + 14 + 14].copy_from_slice(&0x00FF_FFFFu32.to_be_bytes());
    let fs = open_mem(d);
    assert_eq!(live_paths(&*fs), want);
    assert!(fs.warnings().iter().any(|w| w.contains("Catalog")));
}

#[test]
fn hfs_broken_leaf_chain_keeps_all_leaves() {
    let img = load("hfs");
    let want = live_paths(&*open_mem(img.clone()));
    let mdb = 1024;
    let blk = be32(&img, mdb + 0x14);
    let first = be16(&img, mdb + 0x1C) * 512;
    let cat = (first + be16(&img, mdb + 0x96) * blk) as usize;
    let mut d = img.clone();
    d[cat + 14 + 10..cat + 14 + 14].copy_from_slice(&0x00FF_FFFFu32.to_be_bytes());
    let fs = open_mem(d);
    assert_eq!(live_paths(&*fs), want);
    assert!(fs.warnings().iter().any(|w| w.contains("Catalog")));
}
