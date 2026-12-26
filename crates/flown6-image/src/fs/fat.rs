//! FAT12/FAT16/FAT32 with long file names (VFAT), following the Microsoft specification
//! "FAT: General Overview of On-Disk Format". Short names are read as CP437; the NT
//! lowercase bits (byte 12) are honoured. Timestamps are local time without a zone and are
//! interpreted as UTC.
//!
//! Deleted files (`[deleted]/dirent/…`, ADR 0028): on deletion FAT sets the first byte of the
//! directory entry (and of its LFN entries) to 0xE5 and zeroes the cluster chain in the FAT;
//! start cluster, size and times remain. The full name comes from the LFN entries directly
//! before it, which are also marked deleted (same checksum, consistent sequence); without
//! them the short name remains, whose first character is lost and appears as `_`. Because the
//! chain is missing, the content is read contiguously from the start cluster – and only
//! delivered if all clusters needed for it are free today. Otherwise (overwritten, originally
//! fragmented with allocated clusters in between, invalid start cluster) the file appears with
//! name and times but size 0. A fragmented file whose gaps are free by now cannot be detected
//! this way; its content is then wrong from the first gap on.
//!
//! FAT32, zeroed high word: some drivers (Windows) zero the high word of the start cluster
//! (bytes 20–21) on deletion; the entry then points to a wrong cluster below 65 536. It is
//! only corrected if all of the following hold: the volume has more than 65 536 clusters, the
//! high word is 0 and the start cluster does not fit as is (allocated or invalid; for
//! directories also: does not start with `.`/`..`), and among the high words of the
//! neighbours in the same directory (allocated entries including `.`, deleted entries with a
//! high word ≠ 0) exactly one leads to clusters that are free throughout. For files the first
//! cluster must also not be empty (zeros only); for directories `.` (full start cluster) and
//! `..` (start cluster of the parent directory) must match. Otherwise the size stays 0. If the
//! cluster with high word 0 happens to be free, it is used as is – this cannot be detected
//! without checking the content.
//! Deleted directories are searched if their start cluster is free and begins with the
//! entries `.` and `..`; everything in them counts as deleted. Directories that were larger
//! than one cluster are read as long as the following clusters are free and the
//! "end of directory" entry (0x00) has not yet appeared.

use super::FileSystem;
use super::FreeSpace;
use super::util::{
    ChainSeen, Index, MAX_DEPTH, RunList, RunReader, check_count, escaped, gaps, join, le16, le32,
    mapping_losses, mapping_lost, path_name, read_vec, u8_at, valid_name, with_lost,
};
use crate::{BlockDevice, Entry, ImageError, ReadSeek, Result};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

const FMT: &str = "fat";
const ATTR_VOLUME_ID: u8 = 0x08;
const ATTR_DIRECTORY: u8 = 0x10;
const ATTR_LFN: u8 = 0x0F;
/// Maximum size of a directory (specification: 65536 entries of 32 bytes).
const MAX_DIR_BYTES: u64 = 65536 * 32;
/// State of the deleted files: from directory entries marked as deleted.
const STATE: &str = "dirent";
/// At most this many LFN entries belong to one name (255 characters / 13).
const MAX_LFN_PARTS: usize = 20;

/// Where a file is located.
#[derive(Clone, Copy)]
struct Loc {
    first: u32,
    size: u64,
    /// Deleted: without a FAT chain, contiguous from `first`.
    contiguous: bool,
}

const CP437_HIGH: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}";

/// [`CP437_HIGH`] as a table indexed by `byte - 0x80` (decoded at compile time).
static CP437_TABLE: [char; 128] = {
    let b = CP437_HIGH.as_bytes();
    let mut t = ['?'; 128];
    let (mut i, mut n) = (0, 0);
    while i < b.len() && n < 128 {
        // UTF-8 decoding of at most 3-byte sequences (all CP437 characters are in the BMP).
        let (cp, len) = if b[i] < 0x80 {
            (b[i] as u32, 1)
        } else if b[i] < 0xE0 {
            (((b[i] as u32) & 0x1F) << 6 | ((b[i + 1] as u32) & 0x3F), 2)
        } else {
            (
                ((b[i] as u32) & 0x0F) << 12
                    | ((b[i + 1] as u32) & 0x3F) << 6
                    | ((b[i + 2] as u32) & 0x3F),
                3,
            )
        };
        t[n] = match char::from_u32(cp) {
            Some(c) => c,
            None => '?',
        };
        i += len;
        n += 1;
    }
    assert!(
        n == 128 && i == b.len(),
        "CP437 table must have 128 characters"
    );
    t
};

/// Detects a FAT boot sector (checked after NTFS/exFAT).
pub(crate) fn detect(b: &[u8]) -> bool {
    if b.len() < 512 || le16(b, 510) != 0xAA55 || !matches!(b[0], 0xEB | 0xE9) {
        return false;
    }
    let bps = le16(b, 11);
    let spc = u8_at(b, 13);
    matches!(bps, 512 | 1024 | 2048 | 4096)
        && spc.is_power_of_two()
        && le16(b, 14) > 0
        && matches!(u8_at(b, 16), 1..=4)
        && (le16(b, 19) != 0 || le32(b, 32) != 0)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Fat12,
    Fat16,
    Fat32,
}

pub(crate) struct Fat {
    dev: Arc<dyn BlockDevice>,
    kind: Kind,
    fat_off: u64,
    data_off: u64,
    cluster_size: u64,
    clusters: u32,
    /// The whole FAT in memory if it is at most [`FAT_IN_MEMORY`] in size: parallel readers
    /// then need no lock and do not evict each other's cache.
    fat_all: Option<Vec<u8>>,
    /// Otherwise a 64 KiB window.
    fat_cache: Mutex<(u64, Vec<u8>)>,
    index: Index<Loc>,
    /// Notes about skipped damaged areas (grouped and bounded).
    warnings: super::util::Damage,
}

/// Handling of a FAT entry 0 in the middle of a chain (see `Fat::chain_opt`).
#[derive(Clone, Copy)]
enum Gaps {
    File,
    Dir,
}

/// Largest FAT that is loaded completely (FAT32 with 16 million clusters).
const FAT_IN_MEMORY: u64 = 64 << 20;

/// FAT entry `cluster` starting at byte `rel` in `fat`.
fn entry(kind: Kind, fat: &[u8], rel: usize, width: usize, cluster: u32) -> Result<u32> {
    if rel + width > fat.len() {
        return Err(ImageError::corrupt(FMT, "FAT entry out of range"));
    }
    Ok(match kind {
        Kind::Fat12 => {
            let v = le16(fat, rel) as u32;
            if cluster & 1 == 1 { v >> 4 } else { v & 0xFFF }
        }
        Kind::Fat16 => le16(fat, rel) as u32,
        Kind::Fat32 => le32(fat, rel) & 0x0FFF_FFFF,
    })
}

impl Fat {
    pub(crate) fn open(dev: Arc<dyn BlockDevice>) -> Result<Fat> {
        let b = read_vec(dev.as_ref(), 0, 512, FMT)?;
        if !detect(&b) {
            return Err(ImageError::corrupt(FMT, "not a FAT boot sector"));
        }
        let bps = le16(&b, 11) as u64;
        let spc = u8_at(&b, 13) as u64;
        let rsvd = le16(&b, 14) as u64;
        let nfats = u8_at(&b, 16) as u64;
        let root_ents = le16(&b, 17) as u64;
        let tot = if le16(&b, 19) != 0 {
            le16(&b, 19) as u64
        } else {
            le32(&b, 32) as u64
        };
        let fat_sz = if le16(&b, 22) != 0 {
            le16(&b, 22) as u64
        } else {
            le32(&b, 36) as u64
        };
        let root_secs = (root_ents * 32).div_ceil(bps);
        let meta = rsvd + nfats * fat_sz + root_secs;
        if fat_sz == 0 || tot <= meta {
            return Err(ImageError::corrupt(FMT, "invalid BPB values"));
        }
        let count = (tot - meta) / spc;
        // The cluster count decides, except that only FAT32 has neither a 16-bit FAT size nor a
        // fixed root directory: small FAT32 volumes with fewer clusters than the specification
        // allows exist (`mkfs.fat -F 32`, some firmware) and every driver reads them as FAT32.
        let kind = if le16(&b, 22) == 0 && root_ents == 0 {
            Kind::Fat32
        } else if count < 4085 {
            Kind::Fat12
        } else if count < 65525 {
            Kind::Fat16
        } else {
            Kind::Fat32
        };
        // active FAT on FAT32 with mirroring disabled
        let active = if kind == Kind::Fat32 && le16(&b, 40) & 0x80 != 0 {
            (le16(&b, 40) & 0xF) as u64
        } else {
            0
        };
        let fat_off = (rsvd + active.min(nfats - 1) * fat_sz) * bps;
        let need = match kind {
            Kind::Fat12 => (count + 2) * 3 / 2 + 1,
            Kind::Fat16 => (count + 2) * 2,
            Kind::Fat32 => (count + 2) * 4,
        };
        let clusters = if need > fat_sz * bps {
            // FAT smaller than the cluster count: use only addressable clusters
            let max = match kind {
                Kind::Fat12 => fat_sz * bps * 2 / 3,
                Kind::Fat16 => fat_sz * bps / 2,
                Kind::Fat32 => fat_sz * bps / 4,
            };
            max.saturating_sub(2)
        } else {
            count
        };
        let mut fs = Fat {
            dev,
            kind,
            fat_off,
            data_off: meta * bps,
            cluster_size: spc * bps,
            clusters: clusters.min(0x0FFF_FFF0) as u32,
            fat_all: None,
            fat_cache: Mutex::new((u64::MAX, Vec::new())),
            index: Index::new(Vec::new()),
            warnings: super::util::Damage::default(),
        };
        let fat_len = need.min(fat_sz * bps);
        if fat_len <= FAT_IN_MEMORY {
            // + 4 bytes so that FAT12 entries at the end can be read as 16 bits.
            let len = (fat_len + 4).min(fs.dev.size().saturating_sub(fat_off)) as usize;
            // Unreadable in one piece: then window by window (see `next`), errors only where
            // they are.
            fs.fat_all = read_vec(fs.dev.as_ref(), fat_off, len, FMT).ok();
        }
        // An unreadable root directory only costs its entries (and what lies below them).
        let root = if kind == Kind::Fat32 {
            let first = le32(&b, 44);
            if !fs.is_valid(first) || matches!(fs.next(first), Ok(0)) {
                fs.warn(format!(
                    "root directory damaged (root cluster {first} invalid or free in the FAT) – files may be missing"
                ));
            }
            fs.chain_data(first, MAX_DIR_BYTES).unwrap_or_else(|e| {
                fs.warn(format!(
                    "root directory not readable ({e}) – files are missing"
                ));
                Vec::new()
            })
        } else {
            let off = (rsvd + nfats * fat_sz) * bps;
            let len = (root_ents * 32).min(fs.dev.size().saturating_sub(off));
            let mut buf = vec![0u8; len as usize];
            if len < root_ents * 32 || fs.dev.read_exact_at(off, &mut buf).is_err() {
                fs.warn("root directory not (fully) readable".into());
                // sector by sector: what is readable is kept
                for (i, s) in buf.chunks_mut(512).enumerate() {
                    if fs.dev.read_exact_at(off + i as u64 * 512, s).is_err() {
                        s.fill(0);
                    }
                }
            }
            buf
        };
        // A zeroed or overwritten root reads as an empty directory. If the FAT still lists
        // allocated clusters (other than the FAT32 root itself), files exist that cannot be
        // reached: say so instead of an empty volume without a word.
        if root.first().is_none_or(|&b| b == 0) {
            let root_cluster = (kind == Kind::Fat32).then(|| le32(&b, 44));
            let limit = (fs.clusters as u64 + 2).min(1 << 20) as u32;
            let used = (2..limit)
                .filter(|&c| Some(c) != root_cluster)
                .any(|c| matches!(fs.next(c), Ok(n) if n != 0));
            if used {
                fs.warn(
                    "root directory empty although the FAT lists allocated clusters – root directory damaged, files are missing"
                        .into(),
                );
            }
        }
        fs.index = Index::new(fs.walk(root)?);
        Ok(fs)
    }

    /// Reads a FAT entry (with a 64 KiB cache).
    fn next(&self, cluster: u32) -> Result<u32> {
        let (off, width) = match self.kind {
            Kind::Fat12 => (cluster as u64 + cluster as u64 / 2, 2),
            Kind::Fat16 => (cluster as u64 * 2, 2),
            Kind::Fat32 => (cluster as u64 * 4, 4),
        };
        if let Some(all) = &self.fat_all {
            return entry(self.kind, all, off as usize, width, cluster);
        }
        let chunk = off / 65536;
        let mut cache = self
            .fat_cache
            .lock()
            .map_err(|_| ImageError::corrupt(FMT, "lock poisoned"))?;
        if cache.0 != chunk {
            let start = self.fat_off + chunk * 65536;
            let len = (65536 + 4).min(self.dev.size().saturating_sub(start)) as usize;
            cache.1 = read_vec(self.dev.as_ref(), start, len, FMT)?;
            cache.0 = chunk;
        }
        entry(self.kind, &cache.1, (off % 65536) as usize, width, cluster)
    }

    fn is_valid(&self, c: u32) -> bool {
        c >= 2 && (c as u64) < self.clusters as u64 + 2
    }

    /// Cluster chain as runs, at most `max_bytes` long (breaks cycles). A FAT entry 0 ("free")
    /// in the middle of the chain of an allocated file or directory is damage to the FAT
    /// (zeroed sectors, ADR 0065): [`Gaps::File`] continues reading contiguously, as most files
    /// are laid out anyway; [`Gaps::Dir`] only as long as the next cluster looks like directory
    /// entries.
    fn chain_opt(&self, first: u32, max_bytes: u64, gaps: Gaps) -> Result<RunList> {
        let mut rl = RunList::new();
        let mut c = first;
        let mut logical = 0u64;
        let max_clusters = max_bytes
            .div_ceil(self.cluster_size)
            .min(self.clusters as u64);
        let mut n = 0u64;
        // Visited clusters: a chain that loops back on itself ends at the first known cluster
        // instead of repeating the same data up to `max_bytes`.
        let mut seen = ChainSeen::default();
        while self.is_valid(c) && n < max_clusters {
            if !seen.insert(c) {
                mapping_lost();
                break;
            }
            let phys = self.data_off + (c as u64 - 2) * self.cluster_size;
            rl.push(logical, self.cluster_size, Some(phys));
            logical += self.cluster_size;
            n += 1;
            // Unreadable FAT: the chain ends here, the file keeps what is known up to this point.
            let Ok(next) = self.next(c) else {
                mapping_lost();
                break;
            };
            c = match gaps {
                _ if next != 0 => next,
                Gaps::File => c + 1,
                Gaps::Dir if self.dir_continues(c + 1) => c + 1,
                _ => {
                    // Free in the middle of an allocated chain.
                    mapping_lost();
                    next
                }
            };
        }
        Ok(rl)
    }

    /// Does cluster `c` look like the continuation of a directory? At least one entry, all up
    /// to the end (name 0x00) plausible: long names, deleted entries or 8.3 names without
    /// control characters and with a valid attribute.
    fn dir_continues(&self, c: u32) -> bool {
        if !self.is_valid(c) {
            return false;
        }
        let Ok(b) = read_vec(
            self.dev.as_ref(),
            self.cluster_off(c),
            self.cluster_size as usize,
            FMT,
        ) else {
            return false;
        };
        // The start of another directory is not a continuation.
        if b.get(..11) == Some(b".          ") {
            return false;
        }
        let mut n = 0;
        for e in b.as_chunks::<32>().0 {
            if e[0] == 0 {
                break;
            }
            let attr = e[11];
            let ok = if attr & 0x3F == ATTR_LFN {
                le16(e, 26) == 0 && (e[0] == 0xE5 || matches!(e[0] & 0x3F, 1..=20))
            } else {
                attr & 0xC0 == 0
                    && (e[0] == 0xE5 || e[0] > 0x20)
                    && e[1..11].iter().all(|&c| c >= 0x20 && c != 0x7F)
            };
            if !ok {
                return false;
            }
            n += 1;
        }
        n > 0
    }

    fn chain_data(&self, first: u32, max_bytes: u64) -> Result<Vec<u8>> {
        let before = mapping_losses();
        let runs = self
            .chain_opt(first, max_bytes, Gaps::Dir)?
            .finish(max_bytes);
        if mapping_losses() != before {
            self.warnings.note(
                "directories with a damaged cluster chain, files may be missing",
                || format!("cluster {first}"),
            );
        }
        let size = runs.last().map_or(0, |r| r.logical + r.len);
        let r = RunReader::new(self.dev.clone(), runs, size);
        let mut buf = vec![0u8; size as usize];
        // Unreadable clusters of a directory stay zeros (= end of directory in this cluster);
        // the remaining entries are kept.
        if r.read_lossy(0, &mut buf) > 0 {
            self.warnings.note("directories partly unreadable", || {
                format!("cluster {first}")
            });
        }
        Ok(buf)
    }

    fn warn(&self, msg: String) {
        self.warnings.plain(msg);
    }

    fn note_dir(&self, path: &str, why: &str) {
        self.warnings.note(
            "directory not readable, the files in it are missing",
            || format!("/{path}: {why}"),
        );
    }

    /// Is cluster `c` valid and free according to the FAT?
    fn is_free(&self, c: u32) -> bool {
        self.is_valid(c) && matches!(self.next(c), Ok(0))
    }

    /// Are `n` clusters from `first` valid and free?
    fn free_run(&self, first: u32, n: u64) -> bool {
        n <= self.clusters as u64
            && (0..n).all(|i| u32::try_from(first as u64 + i).is_ok_and(|c| self.is_free(c)))
    }

    fn cluster_off(&self, c: u32) -> u64 {
        self.data_off + (c as u64 - 2) * self.cluster_size
    }

    /// Content of a deleted directory: contiguous from `first` as long as the clusters are
    /// free and the end of directory (0x00) has not been reached. `None` if the first cluster
    /// does not start with `.` and `..` (the space has been reused otherwise).
    fn deleted_dir_data(&self, first: u32) -> Option<Vec<u8>> {
        let mut data = Vec::new();
        let mut c = first;
        while self.is_free(c) && (data.len() as u64) < MAX_DIR_BYTES {
            let at = data.len();
            let chunk = read_vec(
                self.dev.as_ref(),
                self.cluster_off(c),
                self.cluster_size as usize,
                FMT,
            )
            .ok()?;
            data.extend_from_slice(&chunk);
            if at == 0 {
                let dot = |e: &[u8], name: &[u8; 11]| {
                    e.get(..11) == Some(&name[..]) && u8_at(e, 11) & ATTR_DIRECTORY != 0
                };
                if !dot(&data, b".          ")
                    || !dot(data.get(32..).unwrap_or(&[]), b"..         ")
                    || le16(&data, 26) != first as u16
                {
                    return None;
                }
            }
            if data[at..].as_chunks::<32>().0.iter().any(|e| e[0] == 0) {
                break;
            }
            c = c.checked_add(1)?;
        }
        (!data.is_empty()).then_some(data)
    }

    /// Candidates for a high word of the start cluster zeroed on deletion (see module docs):
    /// the high words of the entries of `data`, without `..`. Empty if the volume is not
    /// FAT32 with more than 65 536 clusters.
    fn neighbour_highs(&self, data: &[u8]) -> Vec<u16> {
        let mut out = Vec::new();
        if self.kind != Kind::Fat32 || self.clusters <= 0x1_0000 {
            return out;
        }
        for e in data.as_chunks::<32>().0 {
            if e[0] == 0 {
                break;
            }
            let attr = e[11];
            let high = le16(e, 20);
            if high == 0
                || attr & 0x3F == ATTR_LFN
                || attr & (ATTR_VOLUME_ID | 0xC0) != 0
                || e[1..11].iter().any(|&c| c < 0x20 || c == 0x7F)
                || e[..11] == *b"..         "
                || !self.is_valid((u32::from(high) << 16) | u32::from(le16(e, 26)))
            {
                continue;
            }
            if !out.contains(&high) {
                out.push(high);
            }
        }
        out
    }

    /// Start cluster of a deleted file with a zeroed high word: exactly one candidate leads to
    /// `n` free clusters, and the first of them is not empty.
    fn repair_file(&self, low: u32, n: u64, highs: &[u16]) -> Option<u32> {
        if low >> 16 != 0 {
            return None;
        }
        let mut fit = highs
            .iter()
            .map(|&h| (u32::from(h) << 16) | low)
            .filter(|&c| self.free_run(c, n));
        let c = fit.next()?;
        if fit.next().is_some() {
            return None;
        }
        let first = read_vec(
            self.dev.as_ref(),
            self.cluster_off(c),
            self.cluster_size as usize,
            FMT,
        )
        .ok()?;
        first.iter().any(|&b| b != 0).then_some(c)
    }

    /// Start cluster of a deleted directory with a zeroed high word: exactly one candidate is
    /// free and starts with `.` (its own cluster including the high word) and `..` (cluster of
    /// the parent directory `parent`, 0 for the root).
    fn repair_dir(&self, low: u32, parent: u32, highs: &[u16]) -> Option<u32> {
        if low >> 16 != 0 {
            return None;
        }
        let cluster = |e: &[u8]| (u32::from(le16(e, 20)) << 16) | u32::from(le16(e, 26));
        let mut fit = highs
            .iter()
            .map(|&h| (u32::from(h) << 16) | low)
            .filter(|&c| {
                self.deleted_dir_data(c).is_some_and(|d| {
                    cluster(&d) == c && cluster(d.get(32..).unwrap_or(&[])) == parent
                })
            });
        let c = fit.next()?;
        fit.next().is_none().then_some(c)
    }

    fn walk(&self, root: Vec<u8>) -> Result<Vec<(Entry, Loc)>> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        // Paths of deleted files (several deleted versions of the same name are common).
        let mut taken: HashSet<String> = HashSet::new();
        // For [`drop_move_remnants`]: deleted entries (index in `out`, start cluster, size)
        // and allocated files by (low 16 bits of the start cluster, size).
        let mut moved: Vec<(usize, u32, u32)> = Vec::new();
        let mut live: HashMap<(u32, u32), u32> = HashMap::new();
        // Subdirectories are only read when they are processed (start cluster on the stack),
        // otherwise the data of all siblings would be in memory at the same time.
        // (start cluster, path, depth, deleted)
        let mut stack: Vec<(u32, String, usize, bool)> = Vec::new();
        // Start cluster of the directory as it appears in `..` of the subdirectories (root: 0).
        let mut next = Some((root, String::new(), 0usize, false, 0u32));
        loop {
            let (data, path, depth, gone, dir_cluster) = match next.take() {
                Some(n) => n,
                None => {
                    let Some((cluster, path, depth, gone)) = stack.pop() else {
                        break;
                    };
                    let data = if gone {
                        self.deleted_dir_data(cluster)
                    } else {
                        self.chain_data(cluster, MAX_DIR_BYTES)
                            .map_err(|e| self.note_dir(&path, &e.to_string()))
                            .ok()
                    };
                    let Some(data) = data else {
                        continue;
                    };
                    (data, path, depth, gone, cluster)
                }
            };
            let highs = if self.kind == Kind::Fat32 {
                self.neighbour_highs(&data)
            } else {
                Default::default()
            };
            // In a deleted directory an unmarked entry also counts as deleted.
            for (d, deleted) in parse_dir(&data)
                .into_iter()
                .map(|d| (d, gone))
                .chain(parse_deleted(&data).into_iter().map(|d| (d, true)))
            {
                let mut d = d;
                // FAT12/16: no cluster bits there, OS/2 and others use the field themselves.
                if self.kind != Kind::Fat32 {
                    d.cluster &= 0xFFFF;
                }
                let p = join(&path, &d.name);
                if d.attr & ATTR_DIRECTORY != 0 {
                    let cluster = if !deleted {
                        let ok = self.is_valid(d.cluster);
                        if !ok {
                            self.note_dir(&p, &format!("invalid start cluster {}", d.cluster));
                        }
                        ok.then_some(d.cluster)
                    } else if highs.is_empty() || d.cluster >> 16 != 0 {
                        self.is_free(d.cluster).then_some(d.cluster)
                    } else if self.is_free(d.cluster) && self.deleted_dir_data(d.cluster).is_some()
                    {
                        Some(d.cluster)
                    } else {
                        self.repair_dir(d.cluster, dir_cluster, &highs)
                    };
                    if let Some(c) = cluster
                        && depth < MAX_DEPTH
                        && seen.insert(c)
                    {
                        stack.push((c, p, depth + 1, deleted));
                    }
                    continue;
                }
                if deleted {
                    moved.push((out.len(), d.cluster, d.size));
                } else {
                    live.insert((d.cluster & 0xFFFF, d.size), d.cluster);
                }
                let (mut e, loc) = if deleted {
                    let size = d.size as u64;
                    let n = size.div_ceil(self.cluster_size);
                    let mut ok = size == 0 || self.free_run(d.cluster, n);
                    if !ok && let Some(c) = self.repair_file(d.cluster, n, &highs) {
                        d.cluster = c;
                        ok = true;
                    }
                    let recorded = size;
                    let size = if ok { size } else { 0 };
                    let mut e = Entry::deleted(STATE, &p, size);
                    if !taken.insert(e.path.clone()) {
                        // Same name deleted several times: the start cluster (then a counter)
                        // goes into the state (`[deleted]/dirent#<cluster>/…`), the path stays.
                        let base = d.cluster.to_string();
                        let mut k = 1usize;
                        e = Entry::deleted_in(STATE, Some(&base), &p, size);
                        while !taken.insert(e.path.clone()) {
                            k += 1;
                            e = Entry::deleted_in(STATE, Some(&format!("{base}.{k}")), &p, size);
                        }
                    }
                    // Content not recoverable: keep the size from the directory entry.
                    e.recorded_size = (!ok && recorded > 0).then_some(recorded);
                    let loc = Loc {
                        first: d.cluster,
                        size,
                        contiguous: true,
                    };
                    (e, loc)
                } else {
                    let loc = Loc {
                        first: d.cluster,
                        size: d.size as u64,
                        contiguous: false,
                    };
                    (Entry::new(p, d.size as u64), loc)
                };
                e.mtime = dos_time(d.wdate, d.wtime, 0);
                // The creation time has a 10 ms increment (0–199) on top of its 2 seconds.
                e.set_unix_ms(
                    crate::T_B,
                    dos_time(d.cdate, d.ctime, 0)
                        .map(|s| s * 1000 + i64::from(d.ctenth.min(199)) * 10),
                );
                e.atime = dos_time(d.adate, 0, 0);
                // FAT stores local wall-clock time without a zone.
                e.local_times = e.present_times();
                e.inode = Some(d.cluster.to_string());
                // FAT attribute byte: the same bits as FILE_ATTRIBUTE_* (without directory/volume).
                e.attributes = Some(u32::from(d.attr & 0x27));
                out.push((e, loc));
                check_count(out.len(), FMT)?;
            }
        }
        Ok(drop_move_remnants(out, &moved, &live))
    }
}

/// Moving (also to the recycle bin) creates a new entry with the same start cluster and marks
/// the old one as deleted. Such a remnant is not a deleted file: the content belongs to the
/// allocated file. It is dropped if an allocated file has the same start cluster and the same
/// size (if the remnant's high word is zeroed, the low 16 bits suffice).
fn drop_move_remnants(
    out: Vec<(Entry, Loc)>,
    moved: &[(usize, u32, u32)],
    live: &HashMap<(u32, u32), u32>,
) -> Vec<(Entry, Loc)> {
    let gone: HashSet<usize> = moved
        .iter()
        .filter(|&&(_, cluster, size)| {
            cluster >= 2
                && size > 0
                && live
                    .get(&(cluster & 0xFFFF, size))
                    .is_some_and(|&c| c == cluster || cluster >> 16 == 0)
        })
        .map(|m| m.0)
        .collect();
    out.into_iter()
        .enumerate()
        .filter(|(i, _)| !gone.contains(i))
        .map(|(_, x)| x)
        .collect()
}

struct DirEnt {
    name: String,
    attr: u8,
    cluster: u32,
    size: u32,
    wdate: u16,
    wtime: u16,
    cdate: u16,
    ctime: u16,
    ctenth: u8,
    adate: u16,
}

/// Reads 32-byte directory entries including LFN sequences.
fn parse_dir(data: &[u8]) -> Vec<DirEnt> {
    let mut out = Vec::new();
    let mut lfn: Vec<(u8, [u16; 13])> = Vec::new();
    let mut lfn_sum = 0u8;
    for e in data.as_chunks::<32>().0 {
        match e[0] {
            0x00 => break,
            0xE5 => {
                lfn.clear();
                continue;
            }
            _ => {}
        }
        let attr = e[11];
        if attr & 0x3F == ATTR_LFN {
            let ord = e[0];
            if ord & 0x40 != 0 {
                lfn.clear();
                lfn_sum = e[13];
            }
            let units = lfn_units(e);
            if e[13] == lfn_sum {
                lfn.push((ord & 0x1F, units));
            } else {
                lfn.clear();
            }
            continue;
        }
        if attr & ATTR_VOLUME_ID != 0 {
            lfn.clear();
            continue;
        }
        let short = &e[0..11];
        let sum = short
            .iter()
            .fold(0u8, |s, &c| s.rotate_right(1).wrapping_add(c));
        let long = if !lfn.is_empty() && lfn_sum == sum && lfn_ok(&lfn) {
            let mut units = Vec::new();
            for (_, u) in lfn.iter().rev() {
                units.extend_from_slice(u);
            }
            let end = units
                .iter()
                .position(|&u| u == 0 || u == 0xFFFF)
                .unwrap_or(units.len());
            Some(String::from_utf16_lossy(&units[..end]))
        } else {
            None
        };
        lfn.clear();
        let name = long.unwrap_or_else(|| short_name(short, e[12]));
        let Some(name) = path_name(name) else {
            continue;
        };
        out.push(dirent(e, name));
    }
    out
}

fn dirent(e: &[u8; 32], name: String) -> DirEnt {
    let mut cluster = le16(e, 26) as u32;
    cluster |= (le16(e, 20) as u32) << 16;
    DirEnt {
        name,
        attr: e[11],
        cluster,
        size: le32(e, 28),
        wdate: le16(e, 24),
        wtime: le16(e, 22),
        cdate: le16(e, 16),
        ctime: le16(e, 14),
        ctenth: e[13],
        adate: le16(e, 18),
    }
}

/// 13 UTF-16 units of an LFN entry.
fn lfn_units(e: &[u8; 32]) -> [u16; 13] {
    let mut units = [0u16; 13];
    for (i, u) in units.iter_mut().enumerate() {
        let off = match i {
            0..=4 => 1 + i * 2,
            5..=10 => 14 + (i - 5) * 2,
            _ => 28 + (i - 11) * 2,
        };
        *u = le16(e, off);
    }
    units
}

/// Entries of a directory marked as deleted (first byte 0xE5), without `.`/`..`.
fn parse_deleted(data: &[u8]) -> Vec<DirEnt> {
    let ents = data.as_chunks::<32>().0;
    let mut out = Vec::new();
    for (i, e) in ents.iter().enumerate() {
        match e[0] {
            0x00 => break,
            0xE5 => {}
            _ => continue,
        }
        let attr = e[11];
        // LFN parts, volume label and entries with reserved attribute bits (not an entry).
        if attr & 0x3F == ATTR_LFN || attr & ATTR_VOLUME_ID != 0 || attr & 0xC0 != 0 {
            continue;
        }
        // The rest of the short name must look like a short name, otherwise it is garbage.
        if e[1..11].iter().any(|&c| c < 0x20 || c == 0x7F) {
            continue;
        }
        let name = deleted_long_name(&ents[..i]).unwrap_or_else(|| {
            let mut short = [0u8; 11];
            short.copy_from_slice(&e[0..11]);
            short[0] = b'_';
            short_name(&short, e[12])
        });
        if !valid_name(&name) {
            continue;
        }
        out.push(dirent(e, escaped(name)));
    }
    out
}

/// Long name from the deleted LFN entries directly before a deleted short entry (`before`
/// ends before the short entry). The ordinal is lost with the first byte, and the checksum
/// cannot be recomputed without the first character of the short name; therefore it is
/// required that all parts carry the same checksum, the sequence ends at the part with the
/// end of the name (0x0000) or where no matching part precedes it, and only this last part is
/// shorter than 13 characters.
fn deleted_long_name(before: &[[u8; 32]]) -> Option<String> {
    let mut units: Vec<u16> = Vec::new();
    let mut sum = None;
    for e in before.iter().rev().take(MAX_LFN_PARTS) {
        if e[0] != 0xE5 || e[11] & 0x3F != ATTR_LFN || le16(e, 26) != 0 {
            break;
        }
        if *sum.get_or_insert(e[13]) != e[13] {
            break;
        }
        let part = lfn_units(e);
        match part.iter().position(|&u| u == 0) {
            Some(end) => {
                // After the end of the name there is only padding (0xFFFF).
                if part[end + 1..].iter().any(|&u| u != 0xFFFF) {
                    return None;
                }
                units.extend_from_slice(&part[..end]);
                break;
            }
            None => units.extend_from_slice(&part),
        }
    }
    if units.is_empty() || units.contains(&0xFFFF) {
        return None;
    }
    Some(String::from_utf16_lossy(&units))
}

/// LFN sequence complete: ordinals n, n-1, …, 1.
fn lfn_ok(lfn: &[(u8, [u16; 13])]) -> bool {
    let n = lfn.len();
    lfn.iter()
        .enumerate()
        .all(|(i, (ord, _))| *ord as usize == n - i)
}

fn short_name(raw: &[u8], nt: u8) -> String {
    let dec = |b: &[u8], lower: bool| -> String {
        let mut s = String::new();
        for (i, &c) in b.iter().enumerate() {
            let c = if i == 0 && c == 0x05 { 0xE5 } else { c };
            let ch = if c < 0x80 {
                let ch = c as char;
                if lower { ch.to_ascii_lowercase() } else { ch }
            } else {
                CP437_TABLE[usize::from(c - 0x80)]
            };
            s.push(ch);
        }
        s.trim_end_matches(' ').to_string()
    };
    let base = dec(&raw[0..8], nt & 0x08 != 0);
    let ext = dec(&raw[8..11], nt & 0x10 != 0);
    if ext.is_empty() {
        base
    } else {
        format!("{base}.{ext}")
    }
}

/// DOS date/time (local, no zone) to Unix seconds; `tenth` in 10 ms units.
pub(crate) fn dos_time(date: u16, time: u16, tenth: u8) -> Option<i64> {
    if date == 0 {
        return None;
    }
    let year = 1980 + (date >> 9) as i64;
    let month = ((date >> 5) & 0xF) as i64;
    let day = (date & 0x1F) as i64;
    if !(1..=12).contains(&month) || day == 0 {
        return None;
    }
    let secs = ((time >> 11) as i64) * 3600
        + (((time >> 5) & 0x3F) as i64) * 60
        + ((time & 0x1F) as i64) * 2;
    Some(crate::fs::util::days_from_civil(year, month, day) * 86400 + secs + (tenth as i64 / 100))
}

impl FileSystem for Fat {
    fn warnings(&self) -> Vec<String> {
        self.warnings.list()
    }

    fn volume_info(&self) -> super::VolumeInfo {
        // Windows shows the label from the root directory (entry with attribute 0x08); the
        // boot sector (FAT12/16 at 0x2B, FAT32 at 0x47) serves as a fallback.
        // Serial number 0x27/0x43.
        let mut b = [0u8; 512];
        if self.dev.read_exact_at(0, &mut b).is_err() {
            return super::VolumeInfo::default();
        }
        let (lab_off, ser_off) = if self.kind == Kind::Fat32 {
            (0x47, 0x43)
        } else {
            (0x2B, 0x27)
        };
        let ext_sig = b[if self.kind == Kind::Fat32 { 0x42 } else { 0x26 }];
        let boot_label = matches!(ext_sig, 0x28 | 0x29)
            .then(|| super::fixed_label(&b[lab_off..lab_off + 11]))
            .flatten();
        let serial = matches!(ext_sig, 0x28 | 0x29)
            .then(|| super::serial32(&b[ser_off..ser_off + 4]))
            .flatten();
        let bps = u64::from(u16::from_le_bytes([b[11], b[12]]));
        let root = if self.kind == Kind::Fat32 {
            let c = u64::from(u32::from_le_bytes([b[44], b[45], b[46], b[47]]));
            (c >= 2).then(|| {
                (
                    self.data_off + (c - 2) * self.cluster_size,
                    self.cluster_size,
                )
            })
        } else {
            let rsvd = u64::from(u16::from_le_bytes([b[14], b[15]]));
            let nfats = u64::from(b[16]);
            let fat_sz = u64::from(u16::from_le_bytes([b[22], b[23]]));
            let ents = u64::from(u16::from_le_bytes([b[17], b[18]]));
            Some(((rsvd + nfats * fat_sz) * bps, ents * 32))
        };
        let dir_label = root.and_then(|(off, len)| {
            let mut d = vec![0u8; len.min(64 << 10) as usize];
            self.dev.read_exact_at(off, &mut d).ok()?;
            d.as_chunks::<32>()
                .0
                .iter()
                .take_while(|e| e[0] != 0)
                .find(|e| e[0] != 0xE5 && e[11] & 0x3F == 0x08)
                .and_then(|e| super::fixed_label(&e[..11]))
        });
        super::VolumeInfo {
            label: dir_label.or(boot_label),
            serial,
            uuid: None,
        }
    }

    fn kind(&self) -> &'static str {
        match self.kind {
            Kind::Fat12 => "fat12",
            Kind::Fat16 => "fat16",
            Kind::Fat32 => "fat32",
        }
    }

    fn entries(&self) -> &[Entry] {
        &self.index.entries
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        let &Loc {
            first,
            size,
            contiguous,
        } = self.index.get(path)?;
        let runs = if size == 0 {
            Vec::new()
        } else if contiguous {
            let mut rl = RunList::new();
            let len = size.div_ceil(self.cluster_size) * self.cluster_size;
            rl.push(0, len, Some(self.cluster_off(first)));
            rl.finish(size)
        } else {
            self.chain_opt(first, size, Gaps::File)?.finish(size)
        };
        // FAT has no sparse files: a chain that is too short means a damaged FAT.
        let lost = gaps(&runs, size);
        let r = RunReader::new(self.dev.clone(), runs, size);
        Ok(with_lost(Box::new(r), self.kind(), lost))
    }

    /// Only for deleted files with recoverable content (ADR 0028).
    fn data_offset(&self, path: &str) -> Option<u64> {
        let l = self.index.get(path).ok()?;
        (l.contiguous && l.size > 0).then(|| self.cluster_off(l.first))
    }

    /// Clusters with FAT entry 0. If the FAT is unreadable, the list ends there.
    fn unallocated(&self) -> Option<FreeSpace> {
        let block = u32::try_from(self.cluster_size).ok()?;
        Some(FreeSpace::from_units(
            block,
            self.data_off,
            self.clusters as u64,
            self.dev.size(),
            |i| matches!(self.next(i as u32 + 2), Ok(0)),
        ))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn dos_times() {
        // 2021-03-04 05:06:06
        let date = ((2021 - 1980) << 9) | (3 << 5) | 4;
        let time = (5 << 11) | (6 << 5) | 3;
        assert_eq!(dos_time(date, time, 0), Some(1_614_834_366));
        assert_eq!(dos_time(0, 0, 0), None);
        // Creation time with 10 ms increments: 157 = +1.57 s.
        let mut e = Entry::new("x", 0);
        e.set_unix_ms(
            crate::T_B,
            dos_time(date, time, 0).map(|s| s * 1000 + 157 * 10),
        );
        assert_eq!(e.btime, Some(1_614_834_367));
        assert_eq!(e.ms(crate::T_B), Some(570));
    }

    #[test]
    fn cp437_table_is_complete() {
        assert_eq!(CP437_HIGH.chars().count(), 128);
        assert!(CP437_HIGH.chars().eq(CP437_TABLE.iter().copied()));
        assert_eq!(
            short_name(b"\x80\xE1\xFF     \xFD  ", 0),
            "\u{c7}\u{df}\u{a0}.\u{b2}"
        );
    }

    #[test]
    fn short_names() {
        assert_eq!(short_name(b"HELLO   TXT", 0x18), "hello.txt");
        assert_eq!(short_name(b"README     ", 0), "README");
        assert_eq!(short_name(b"\x05BC     TXT", 0), "\u{3c3}BC.TXT");
    }
}
