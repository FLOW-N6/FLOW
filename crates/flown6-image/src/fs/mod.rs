//! File system layer: turns a [`BlockDevice`] into files.
//!
//! Every file system implements [`FileSystem`]; [`probe`] recognises it by its signature.
//! All implementations are pure Rust, read-only, and never panic on broken input.
//!
//! The file systems return deleted files (ADR 0026) as [`Entry`] with `deleted` under
//! `[deleted]/<state>/…` ([`Entry::deleted`]).

mod apfs;
mod btrfs;
mod decmpfs;
mod erofs;
mod exfat;
pub(crate) mod ext4;
mod f2fs;
mod fat;
mod fat_rebuild;
mod hfs;
mod hfsplus;
mod iso9660;
mod jfs;
pub(crate) mod lzfse;
pub(crate) mod lzo;
pub mod mscomp;
mod ntfs;
mod optical;
mod reiserfs;
mod squashfs;
mod udf;
mod ufs;
pub(crate) mod util;
mod vss;
pub use vss::{SnapshotInfo, Snapshots, VersionDiff};
mod xfs;
mod yaffs2;

/// Number of bytes from the start of the device handed to the file systems' `probe` functions
/// (superblocks lie up to byte 65 536 + 8 KiB: btrfs, ReiserFS, UFS2; ISO/UDF from 32 768).
pub const HEAD_LEN: usize = 128 * 1024;

use crate::{BlockDevice, Entry, ReadSeek, Result};
use std::sync::Arc;

/// Identifiers of a volume (ADR 0057): label, serial number, UUID – as far as the file system
/// records them. Empty if unknown.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VolumeInfo {
    /// Name (volume label, volume name, volume ID on CDs/DVDs).
    pub label: Option<String>,
    /// Serial number as Windows shows it (`XXXX-XXXX`), or for NTFS 64 bits as hex.
    pub serial: Option<String>,
    /// UUID of the file system (ext, XFS, btrfs, APFS …).
    pub uuid: Option<String>,
}

pub trait FileSystem: Send + Sync {
    /// Short name, e.g. `ext4`, `f2fs`, `apfs`, `hfsplus`, `ntfs`, `fat32`, `exfat`.
    fn kind(&self) -> &'static str;
    /// All regular files with paths relative to the root of the file system.
    fn entries(&self) -> &[Entry];
    /// Opens a file from `entries()`.
    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>>;
    /// Allocated bytes without sparse ranges; `None` if unknown.
    fn allocated(&self, _path: &str) -> Option<u64> {
        None
    }
    /// Byte offset of the file's first data extent on the device, if it is stored contiguously
    /// or at least with a known start. Used to match several namespaces on the same
    /// storage medium (ISO 9660/Joliet/Rock Ridge/UDF, ADR 0026).
    fn data_offset(&self, _path: &str) -> Option<u64> {
        None
    }
    /// Unallocated space according to the file system's allocation information (bitmap, FAT,
    /// free-space tree), for carving (ADR 0028). `None` if the file system provides no such
    /// information (read-only formats, not implemented) – then nothing is carved there.
    fn unallocated(&self) -> Option<FreeSpace> {
        None
    }
    /// Label, serial number and UUID of the volume (ADR 0057).
    fn volume_info(&self) -> VolumeInfo {
        VolumeInfo::default()
    }
    /// Notes from reading, e.g. skipped damaged areas (shown in the run report).
    fn warnings(&self) -> Vec<String> {
        Vec::new()
    }
}

/// Text from a fixed-length field (ASCII/Latin-1, padded with spaces or NULs);
/// `None` if empty or a placeholder such as `NO NAME`.
pub(crate) fn fixed_label(b: &[u8]) -> Option<String> {
    let s: String = b
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as char)
        .collect();
    let s = s.trim().to_string();
    (!s.is_empty() && s != "NO NAME" && s.chars().all(|c| !c.is_control())).then_some(s)
}

/// UUID in the usual text format from 16 bytes (big endian as in ext/XFS/btrfs); `None` for zeros.
pub(crate) fn uuid_text(b: &[u8]) -> Option<String> {
    let b = b.get(..16)?;
    if b.iter().all(|&c| c == 0) {
        return None;
    }
    let h: String = b.iter().map(|c| format!("{c:02x}")).collect();
    Some(format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    ))
}

/// Serial number in the Windows format `XXXX-XXXX` from 4 bytes little endian.
pub(crate) fn serial32(b: &[u8]) -> Option<String> {
    let v = u32::from_le_bytes(b.get(..4)?.try_into().ok()?);
    (v != 0).then(|| format!("{:04X}-{:04X}", v >> 16, v & 0xFFFF))
}

/// Unallocated ranges of a file system: byte offsets relative to the file system's device,
/// ascending, non-overlapping, adjacent ranges merged.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FreeSpace {
    /// Allocation unit in bytes (cluster, block). Files start at multiples of it,
    /// counted from the start of the respective range.
    pub block: u32,
    /// `(offset, length)` in bytes.
    pub ranges: Vec<(u64, u64)>,
}

impl FreeSpace {
    /// Builds the ranges from `(offset, length)` pairs in any order: sorts, merges
    /// overlaps and neighbours, drops empty ranges and truncates to `device_size`.
    pub fn new(block: u32, mut ranges: Vec<(u64, u64)>, device_size: u64) -> FreeSpace {
        ranges.retain(|&(o, l)| l > 0 && o < device_size);
        ranges.sort_unstable();
        let mut out: Vec<(u64, u64)> = Vec::with_capacity(ranges.len());
        for (o, l) in ranges {
            let end = o.saturating_add(l).min(device_size);
            match out.last_mut() {
                Some((po, pl)) if *po + *pl >= o => *pl = (*po + *pl).max(end) - *po,
                _ => out.push((o, end - o)),
            }
        }
        FreeSpace {
            block: block.max(1),
            ranges: out,
        }
    }

    /// From an allocation bitmap: `is_free(i)` for the units `0..count`; unit `i` lies
    /// at `base + i * block`.
    pub fn from_units(
        block: u32,
        base: u64,
        count: u64,
        device_size: u64,
        mut is_free: impl FnMut(u64) -> bool,
    ) -> FreeSpace {
        let bs = u64::from(block.max(1));
        // Units beyond the end of the device would be cut off by `new` anyway; bounding the
        // count first keeps a corrupt (huge) unit count from turning into a near-endless loop.
        let count = count.min(device_size.saturating_sub(base).div_ceil(bs));
        let at = |i: u64| base.saturating_add(i.saturating_mul(bs));
        let mut ranges = Vec::new();
        let mut start: Option<u64> = None;
        for i in 0..count {
            match (is_free(i), start) {
                (true, None) => start = Some(i),
                (false, Some(s)) => {
                    ranges.push((at(s), (i - s).saturating_mul(bs)));
                    start = None;
                }
                _ => {}
            }
        }
        if let Some(s) = start {
            ranges.push((at(s), (count - s).saturating_mul(bs)));
        }
        FreeSpace::new(block, ranges, device_size)
    }

    /// Sum of the unallocated bytes.
    pub fn bytes(&self) -> u64 {
        self.ranges.iter().map(|r| r.1).sum()
    }

    /// Does `off..off+len` lie entirely in unallocated space?
    pub fn contains(&self, off: u64, len: u64) -> bool {
        let i = self.ranges.partition_point(|r| r.0 <= off);
        i > 0 && {
            let (o, l) = self.ranges[i - 1];
            off.saturating_add(len) <= o + l
        }
    }
}

/// Does `head` carry an ISO 9660 or UDF volume descriptor at 32 768? Then the device takes
/// precedence over a partition table (hybrid ISO with MBR/GPT/APM).
pub fn is_optical(head: &[u8]) -> bool {
    let vd = head.get(32769..32774);
    matches!(
        vd,
        Some(b"CD001" | b"BEA01" | b"NSR02" | b"NSR03" | b"CDW02")
    )
}

/// Does `dev` start with the signature of a file system, an encrypted volume or an LVM physical
/// volume? Only looks at the head, nothing is opened.
pub(crate) fn has_signature(dev: &dyn BlockDevice) -> bool {
    let len = HEAD_LEN.min(usize::try_from(dev.size()).unwrap_or(HEAD_LEN));
    let mut head = vec![0u8; len];
    // A signature behind an unreadable spot is not needed for this decision.
    if dev.read_exact_at(0, &mut head).is_err() {
        head.truncate(4096);
        if dev.read_exact_at(0, &mut head).is_err() {
            return false;
        }
    }
    let first = head.first_chunk::<4096>();
    first.is_some_and(crate::container::volume::looks_like_volume)
        || is_optical(&head)
        || fat::detect(&head)
        || btrfs::detect(&head)
}

/// Recognises and opens a file system on `dev`; `Ok(None)` if none is recognised.
pub fn probe(dev: Arc<dyn BlockDevice>) -> Result<Option<Box<dyn FileSystem>>> {
    probe_opts(dev, true, true)
}

/// Like [`probe`], but without shadow copies and NTFS journals: only the current state.
pub fn probe_current(dev: Arc<dyn BlockDevice>) -> Result<Option<Box<dyn FileSystem>>> {
    probe_opts(dev, false, true)
}

/// Like [`probe`] (`snapshots`) or [`probe_current`], but only a file system at its known place:
/// no search for copies of destroyed boot sectors or superblocks (which scans the device in a
/// grid). For devices that are only guessed to be disk images (`.bin` files inside an image,
/// [`crate::OpenOptions::no_volume_search`]).
pub fn probe_in_place(
    dev: Arc<dyn BlockDevice>,
    snapshots: bool,
) -> Result<Option<Box<dyn FileSystem>>> {
    probe_opts(dev, snapshots, false)
}

fn probe_opts(
    dev: Arc<dyn BlockDevice>,
    snapshots: bool,
    recover: bool,
) -> Result<Option<Box<dyn FileSystem>>> {
    // Entries with a path that occurs more than once are dropped by the shared index
    // (`util::Index`); report them per file system instead of losing them silently.
    // The same applies to names that cannot be part of a path.
    let _ = util::take_dropped_duplicates();
    let _ = util::take_rejected_names();
    let found = if recover {
        probe_recover(dev, snapshots)
    } else {
        probe_head(dev, snapshots)
    };
    let dropped = util::take_dropped_duplicates();
    let rejected = util::take_rejected_names();
    let Some(mut fs) = found? else {
        return Ok(None);
    };
    if let Some((n, first)) = rejected {
        fs = Box::new(Noted {
            note: format!(
                "{}: {n} directory entr{} not listed: the name contains '/' or NUL (damaged or \
                 crafted directory); first: {first}",
                fs.kind(),
                if n == 1 { "y" } else { "ies" }
            ),
            inner: fs,
        });
    }
    if let Some((n, first)) = dropped {
        fs = Box::new(Noted {
            note: format!(
                "{}: {n} entr{} with a path that occurs more than once in the file system not \
                 listed (damaged or crafted directory; the first one is listed); first: {first}",
                fs.kind(),
                if n == 1 { "y" } else { "ies" }
            ),
            inner: fs,
        });
    }
    Ok(Some(fs))
}

fn probe_recover(
    dev: Arc<dyn BlockDevice>,
    snapshots: bool,
) -> Result<Option<Box<dyn FileSystem>>> {
    let found = match probe_head(dev.clone(), snapshots) {
        Ok(Some(fs)) => return Ok(Some(fs)),
        Ok(None) => None,
        Err(e) => Some(e),
    };
    if let Some(e) = found {
        // Recognised but not readable: only for ext (magic still there, fields destroyed) does a
        // copy of the superblock help.
        let mut sb = [0u8; 2048];
        if dev.read_exact_at(0, &mut sb).is_ok()
            && ext4::detect(&sb)
            && let Some(fs) = ext_from_backup(&dev)
        {
            return Ok(Some(fs));
        }
        return Err(e);
    }
    // Destroyed boot sector (ADR 0065): NTFS keeps a copy in the last sector of the volume,
    // FAT32 in sector 6. Found → recognise again with the copy as sector 0.
    let size = dev.size();
    let mut cands: Vec<(u64, &str)> = Vec::new();
    if size >= 1024 {
        cands.push((
            size - 512,
            "NTFS boot sector destroyed, used the copy at the end of the volume",
        ));
    }
    cands.push((
        6 * 512,
        "FAT32 boot sector destroyed, used the copy in sector 6",
    ));
    for (off, note) in cands {
        let mut b = vec![0u8; 512];
        if dev.read_exact_at(off, &mut b).is_err() || b[510..512] != [0x55, 0xAA] {
            continue;
        }
        let is_ntfs = ntfs::detect(&b);
        let is_fat32 = b.get(82..87) == Some(b"FAT32".as_slice());
        if (off == 6 * 512 && !is_fat32) || (off != 6 * 512 && !is_ntfs) {
            continue;
        }
        let patched: Arc<dyn BlockDevice> = Arc::new(crate::block::PatchedHead {
            inner: dev.clone(),
            patch: b,
            note: note.to_string(),
        });
        if let Ok(Some(fs)) = probe_head(patched, snapshots) {
            return Ok(Some(Box::new(Noted {
                inner: fs,
                note: note.to_string(),
            })));
        }
    }
    // Destroyed primary ext superblock: copy in a later block group (bounded search).
    if let Some(fs) = ext_from_backup(&dev) {
        return Ok(Some(fs));
    }
    // FAT32 without boot sector and copy: reconstruct the geometry from directories and FAT.
    if let Some(r) = fat_rebuild::rebuild(dev.as_ref()) {
        let patched: Arc<dyn BlockDevice> = Arc::new(crate::block::PatchedHead {
            inner: dev.clone(),
            patch: r.boot,
            note: r.note.clone(),
        });
        if let Ok(fs) = fat::Fat::open(patched) {
            return Ok(Some(Box::new(Noted {
                inner: Box::new(fs),
                note: r.note,
            })));
        }
    }
    Ok(None)
}

/// Opens ext2/3/4 with a backup superblock plus descriptor table from the same group.
fn ext_from_backup(dev: &Arc<dyn BlockDevice>) -> Option<Box<dyn FileSystem>> {
    let b = ext4::backup::find(dev.as_ref())?;
    let patch = ext4::backup::patch(dev.as_ref(), &b)?;
    let note = format!(
        "primary superblock damaged, used backup superblock in group {} \
         (group descriptors from the copy, allocation possibly outdated)",
        b.group
    );
    let patched: Arc<dyn BlockDevice> = Arc::new(crate::block::PatchedHead {
        inner: dev.clone(),
        patch,
        note: note.clone(),
    });
    let fs = ext4::Ext4::open(patched).ok()?;
    Some(Box::new(Noted {
        inner: Box::new(fs),
        note,
    }))
}

/// File system opened via a substitute structure (copy of the boot sector/superblock):
/// passes everything through and reports the detour as the first note.
struct Noted {
    inner: Box<dyn FileSystem>,
    note: String,
}

impl FileSystem for Noted {
    fn kind(&self) -> &'static str {
        self.inner.kind()
    }
    fn entries(&self) -> &[Entry] {
        self.inner.entries()
    }
    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        self.inner.open(path)
    }
    fn allocated(&self, path: &str) -> Option<u64> {
        self.inner.allocated(path)
    }
    fn data_offset(&self, path: &str) -> Option<u64> {
        self.inner.data_offset(path)
    }
    fn unallocated(&self) -> Option<FreeSpace> {
        self.inner.unallocated()
    }
    fn volume_info(&self) -> VolumeInfo {
        self.inner.volume_info()
    }
    fn warnings(&self) -> Vec<String> {
        let mut w = vec![self.note.clone()];
        w.extend(self.inner.warnings());
        w
    }
}

fn probe_head(dev: Arc<dyn BlockDevice>, snapshots: bool) -> Result<Option<Box<dyn FileSystem>>> {
    let mut head = vec![0u8; HEAD_LEN.min(usize::try_from(dev.size()).unwrap_or(HEAD_LEN))];
    // An unreadable sector in the head (I/O error) must not prevent recognition: it
    // stays zeros, the file systems then read their structures themselves (and report errors).
    if dev.read_exact_at(0, &mut head).is_err() {
        for (i, s) in head.chunks_mut(512).enumerate() {
            if dev.read_exact_at(i as u64 * 512, s).is_err() {
                s.fill(0);
            }
        }
    }
    // Optical media first: ISO 9660 and UDF start at 32 768 and coexist with
    // a boot sector (hybrid ISO with MBR/GPT) or a second file system in front of them.
    if let Some(fs) = optical::probe(&dev, &head)? {
        return Ok(Some(fs));
    }
    if apfs::detect(&head) {
        return Ok(Some(Box::new(apfs::Apfs::open(dev)?)));
    }
    if ntfs::detect(&head) {
        if !snapshots {
            // Without journals ($UsnJrnl, $LogFile, $I30 slack): the allocated files and those
            // marked deleted in the MFT are enough for browsing.
            return Ok(Some(Box::new(ntfs::Ntfs::open_with(dev, false)?)));
        }
        // With shadow copies (VSS) if the volume has any.
        return Ok(Some(vss::open_ntfs(dev, &head)?));
    }
    if exfat::detect(&head) {
        return Ok(Some(Box::new(exfat::ExFat::open(dev)?)));
    }
    if ext4::detect(&head) {
        return Ok(Some(Box::new(ext4::Ext4::open(dev)?)));
    }
    if f2fs::detect(&head) {
        return Ok(Some(Box::new(f2fs::F2fs::open(dev)?)));
    }
    if hfsplus::detect(&head) {
        return Ok(Some(Box::new(hfsplus::HfsPlus::open(dev)?)));
    }
    // New readers (ADR 0026): every `probe` checks its own signature and returns `Ok(None)`
    // if it does not match.
    type P = fn(&Arc<dyn BlockDevice>, &[u8]) -> Result<Option<Box<dyn FileSystem>>>;
    const PROBES: &[P] = &[
        hfs::probe,
        btrfs::probe,
        xfs::probe,
        squashfs::probe,
        erofs::probe,
        ufs::probe,
        jfs::probe,
        reiserfs::probe,
    ];
    for p in PROBES {
        if let Some(fs) = p(&dev, &head)? {
            return Ok(Some(fs));
        }
    }
    if fat::detect(&head) {
        return Ok(Some(Box::new(fat::Fat::open(dev)?)));
    }
    // YAFFS2 has no superblock; only heuristic and last.
    if let Some(fs) = yaffs2::probe(&dev, &head)? {
        return Ok(Some(fs));
    }
    reject_unsupported(&head)?;
    Ok(None)
}

/// Is `sb` (1024 bytes, read at byte `off`) the copy of an ext superblock from a
/// group > 0? Then `(start of the file system, group, size in bytes)` (ADR 0065).
pub(crate) fn ext_backup_origin(sb: &[u8], off: u64) -> Option<(u64, u64, u64)> {
    ext4::backup::origin(sb, off)
}

/// UUID if `head` is the start of an external ext journal device (feature `journal_dev`).
pub fn ext_journal_device(head: &[u8]) -> Option<[u8; 16]> {
    ext4::journal_device_uuid(head)
}

/// UUID of the external journal an ext3/ext4 file system requires (`has_journal`, no
/// journal inode, `s_journal_uuid` set). `head` starts at the start of the device.
pub fn ext_wants_journal(head: &[u8]) -> Option<[u8; 16]> {
    use util::le32;
    let sb = head.get(1024..2048)?;
    let uuid: [u8; 16] = sb.get(0xD0..0xE0)?.try_into().ok()?;
    let ext = sb.get(56..58) == Some(&[0x53, 0xEF]) && ext_journal_device(head).is_none();
    // s_feature_compat has_journal (0x4), s_journal_inum 0, s_journal_uuid set.
    (ext && le32(sb, 0x5C) & 0x4 != 0 && le32(sb, 0xE0) == 0 && uuid != [0; 16]).then_some(uuid)
}

/// Opens an ext3/ext4 file system together with the device of its external journal (ADR 0028).
pub fn open_ext_with_journal(
    dev: Arc<dyn BlockDevice>,
    journal: Arc<dyn BlockDevice>,
) -> Result<Box<dyn FileSystem>> {
    Ok(Box::new(ext4::Ext4::open_with_journal(dev, Some(journal))?))
}

/// Recognised but deliberately unread file systems (ADR 0026): a clear message instead of
/// "no file system found".
fn reject_unsupported(head: &[u8]) -> Result<()> {
    use crate::ImageError;
    // ReFS: boot sector with OEM ID "ReFS\0\0\0\0" and signature "FSRS" at 16.
    if head.get(3..11) == Some(b"ReFS\0\0\0\0") || head.get(16..20) == Some(b"FSRS") {
        return Err(ImageError::Unsupported(
            "ReFS is not read (ADR 0026); please acquire the files logically under Windows".into(),
        ));
    }
    // ZFS: vdev label 0 with uberblock ring from 128 KiB (magic 0x00bab10c) – the head only
    // reaches 128 KiB, so additionally the NV list in the label (bytes 16 KiB..128 KiB) with
    // the key "pool_guid"/"vdev_tree".
    let label = head.get(16 * 1024..).unwrap_or_default();
    if contains(label, b"vdev_tree") && contains(label, b"pool_guid") {
        return Err(ImageError::Unsupported(
            "ZFS is not read (ADR 0026); please import the pool and acquire the files logically"
                .into(),
        ));
    }
    Ok(())
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::{ImageError, MemDevice};

    #[test]
    fn free_space_from_units_is_bounded_by_the_device() {
        // A corrupt unit count far beyond the device must neither loop for ages nor overflow.
        let fs = FreeSpace::from_units(4096, 8192, u64::MAX, 8192 + 3 * 4096 + 100, |i| i != 1);
        assert_eq!(fs.ranges, vec![(8192, 4096), (8192 + 2 * 4096, 4096 + 100)]);
        let fs = FreeSpace::from_units(4096, u64::MAX - 10, 5, u64::MAX, |_| true);
        assert_eq!(fs.ranges, vec![(u64::MAX - 10, 10)]);
    }

    #[test]
    fn refs_and_zfs_are_rejected_clearly() {
        let mut refs = vec![0u8; 256 * 1024];
        refs[3..11].copy_from_slice(b"ReFS\0\0\0\0");
        refs[16..20].copy_from_slice(b"FSRS");
        let r = probe(Arc::new(MemDevice(refs)));
        assert!(matches!(r, Err(ImageError::Unsupported(m)) if m.contains("ReFS")));

        let mut zfs = vec![0u8; 256 * 1024];
        let at = 16 * 1024 + 100;
        zfs[at..at + 9].copy_from_slice(b"vdev_tree");
        zfs[at + 40..at + 49].copy_from_slice(b"pool_guid");
        let r = probe(Arc::new(MemDevice(zfs)));
        assert!(matches!(r, Err(ImageError::Unsupported(m)) if m.contains("ZFS")));

        assert!(
            probe(Arc::new(MemDevice(vec![0u8; 256 * 1024])))
                .unwrap()
                .is_none()
        );
    }
}
