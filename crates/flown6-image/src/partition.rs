//! Partition tables (MBR incl. extended partitions, GPT, Apple Partition Map,
//! BSD disklabel) and detection of volumes that FLOW does not read as a file system (LUKS,
//! BitLocker, CoreStorage/FileVault). LVM2, MD-RAID and LDM are assembled by [`crate::volmgr`].
//! LUKS and BitLocker are unlocked by `crypt` with a key (ADR 0023); the detection here is
//! the fallback for locked and unsupported volumes.
//!
//! All values from the image are untrusted: partition boundaries are clipped to the
//! device size, chains of extended partitions are limited in length.

mod apm;
mod bsd;

use crate::container::util::{le16, le32, le64};
use crate::{BlockDevice, ImageError, Result};

/// Kind of partition table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scheme {
    Mbr,
    Gpt,
    /// Apple Partition Map (older Macs, Mac CDs, DMGs).
    Apm,
    /// BSD disklabel (FreeBSD/NetBSD/OpenBSD), also inside an MBR partition.
    Bsd,
}

impl Scheme {
    pub fn name(self) -> &'static str {
        match self {
            Scheme::Mbr => "mbr",
            Scheme::Gpt => "gpt",
            Scheme::Apm => "apm",
            Scheme::Bsd => "bsd",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Partition {
    /// 1-based: GPT entry number, or MBR 1–4 primary, from 5 logical (as in Linux).
    pub index: u32,
    /// Start and length in bytes.
    pub start: u64,
    pub len: u64,
    /// GPT partition name (decoded from UTF-16), otherwise None.
    pub name: Option<String>,
    /// GPT type GUID in text form (upper case), otherwise None.
    pub type_guid: Option<String>,
    /// MBR partition type, otherwise None.
    pub mbr_type: Option<u8>,
    /// Type name for APM (`Apple_HFS`, …) or BSD disklabel (`4.2BSD`, `swap`, …), otherwise None.
    pub type_name: Option<String>,
}

#[allow(dead_code)] // for volmgr::lvm2
pub(crate) const GUID_LVM: &str = "E6D6D379-F507-44C2-A23C-238F2A3DF928";
pub(crate) const GUID_CORESTORAGE: &str = "53746F72-6167-11AA-AA11-00306543ECAC";
/// Windows Storage Spaces, not supported (ADR 0026).
const GUID_STORAGE_SPACES: &str = "E75CAF8F-F680-4CEE-AFA3-B001E56EFC2D";
pub(crate) const GUID_LUKS: &str = "CA7D7CCB-63ED-4C53-861C-1742536059CC";
const MAX_GPT_ENTRIES: u32 = 4096;
const MAX_LOGICAL: usize = 256;

fn read(dev: &dyn BlockDevice, off: u64, len: usize) -> Option<Vec<u8>> {
    if off.checked_add(len as u64)? > dev.size() {
        return None;
    }
    let mut v = vec![0u8; len];
    dev.read_exact_at(off, &mut v).ok()?;
    Some(v)
}

pub(crate) fn guid_string(b: &[u8]) -> Option<String> {
    let d1 = le32(b, 0)?;
    let d2 = le16(b, 4)?;
    let d3 = le16(b, 6)?;
    let r = b.get(8..16)?;
    Some(format!(
        "{d1:08X}-{d2:04X}-{d3:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        r[0], r[1], r[2], r[3], r[4], r[5], r[6], r[7]
    ))
}

/// Reads the partition table; `Ok(None)` if none is detected.
pub fn read_table(dev: &dyn BlockDevice) -> Result<Option<(Scheme, Vec<Partition>)>> {
    Ok(read_table_warn(dev, &mut Vec::new()))
}

/// Like [`read_table`]; anomalies (GPT checksums, fallback to the backup copy,
/// partitions past the end of the device, loops in the chain of extended partitions) end up in
/// `warnings`. A damaged table yields what is readable.
///
/// A GPT only counts if the MBR points to it (entry 0xEE, also in a hybrid MBR), or if the MBR
/// is empty or invalid and no file system starts in sector 0. Otherwise it is left over from an
/// earlier use of the medium (the copy in the last sector survives writing a smaller MBR image
/// or formatting the whole device): the current MBR or file system is read and the ignored GPT
/// is named in a note.
pub fn read_table_warn(
    dev: &dyn BlockDevice,
    warnings: &mut Vec<String>,
) -> Option<(Scheme, Vec<Partition>)> {
    for sector in [512u64, 4096] {
        let mut notes = Vec::new();
        let Some(parts) = read_gpt(dev, sector, &mut notes) else {
            warnings.append(&mut notes);
            continue;
        };
        let Some(instead) = stale_gpt(dev) else {
            warnings.append(&mut notes);
            return Some((Scheme::Gpt, parts));
        };
        let list: Vec<String> = parts
            .iter()
            .take(8)
            .map(|p| {
                let name = p.name.as_deref().unwrap_or("-");
                format!("{} \"{name}\" from sector {}", p.index, p.start / sector)
            })
            .collect();
        warnings.push(format!(
            "GPT ignored: the MBR has no protective entry (0xEE) and {instead}; the GPT is left over from an earlier layout with {} partition(s): {}{}",
            parts.len(),
            list.join(", "),
            if parts.len() > list.len() { ", …" } else { "" }
        ));
        break;
    }
    if let Some(p) = read_mbr(dev, warnings) {
        return Some((Scheme::Mbr, p));
    }
    if let Some(p) = apm::read(dev) {
        return Some((Scheme::Apm, p));
    }
    read_bsd(dev).map(|p| (Scheme::Bsd, p))
}

/// Only the BSD disklabel (for nested volumes, e.g. in an MBR partition of type
/// 0xA5/0xA6/0xA9).
pub fn read_bsd(dev: &dyn BlockDevice) -> Option<Vec<Partition>> {
    bsd::read(dev)
}

/// Is a GPT found on `dev` out of date? Then what describes the medium instead (for the note).
/// `None`: the GPT applies.
fn stale_gpt(dev: &dyn BlockDevice) -> Option<&'static str> {
    let s = read(dev, 0, 512)?;
    let mbr = s[510] == 0x55 && s[511] == 0xAA && !looks_like_vbr(&s);
    if mbr && (0..4).any(|i| s[446 + i * 16 + 4] == 0xEE) {
        return None;
    }
    if read_mbr(dev, &mut Vec::new()).is_some() {
        return Some("lists its own partitions");
    }
    crate::fs::has_signature(dev).then_some("a file system starts in sector 0")
}

/// GPT header at `at` (bytes) if signature and checksum match.
fn gpt_header(dev: &dyn BlockDevice, at: u64) -> Option<Vec<u8>> {
    let h = read(dev, at, 512)?;
    (h.starts_with(b"EFI PART") && gpt_header_ok(&h)).then_some(h)
}

/// Partition entries of a GPT header: (table, count, entry size, checksum matches).
fn gpt_entries(
    dev: &dyn BlockDevice,
    hdr: &[u8],
    sector: u64,
) -> Option<(Vec<u8>, u32, u32, bool)> {
    let entries_lba = le64(hdr, 72)?;
    let count = le32(hdr, 80)?;
    let esize = le32(hdr, 84)?;
    if count == 0 || count > MAX_GPT_ENTRIES || !(128..=4096).contains(&esize) {
        return None;
    }
    let table = read(
        dev,
        entries_lba.checked_mul(sector)?,
        (count as usize).checked_mul(esize as usize)?,
    )?;
    let mut c = flate2::Crc::new();
    c.update(&table);
    let crc_ok = le32(hdr, 88) == Some(c.sum());
    Some((table, count, esize, crc_ok))
}

fn read_gpt(
    dev: &dyn BlockDevice,
    sector: u64,
    warnings: &mut Vec<String>,
) -> Option<Vec<Partition>> {
    let primary = gpt_header(dev, sector);
    // Backup header in the last sector; a truncated image has none.
    let backup_at = dev
        .size()
        .checked_div(sector)?
        .checked_sub(1)?
        .checked_mul(sector)?;
    let backup = || gpt_header(dev, backup_at);
    let primary_entries = primary.as_ref().and_then(|h| gpt_entries(dev, h, sector));
    let (table, count, esize) = match primary_entries {
        Some((t, c, e, true)) => (t, c, e),
        primary_bad => {
            // Primary header or its entries broken: try the backup copy.
            let from_backup = backup().and_then(|h| gpt_entries(dev, &h, sector));
            match (primary_bad, from_backup) {
                (_, Some((t, c, e, true))) => {
                    if primary.is_none() && read(dev, sector, 8).is_some_and(|s| s == b"EFI PART") {
                        warnings.push(
                            "GPT: primary header damaged, backup copy at the end used".into(),
                        );
                    } else if primary.is_none() {
                        warnings.push(
                            "GPT: primary header missing, backup copy at the end used".into(),
                        );
                    } else if primary.is_some() {
                        warnings.push(
                            "GPT: primary partition entries damaged, backup copy used".into(),
                        );
                    }
                    (t, c, e)
                }
                (Some((t, c, e, _)), _) => {
                    warnings.push("GPT: checksum of the partition entries does not match (no valid backup copy); entries read anyway".into());
                    (t, c, e)
                }
                (None, Some((t, c, e, false))) => {
                    warnings.push("GPT: only the backup copy is readable, its checksum does not match; entries read anyway".into());
                    (t, c, e)
                }
                (None, None) => {
                    if primary.is_some() {
                        warnings.push("GPT: header valid, partition entries unreadable".into());
                    }
                    return None;
                }
            }
        }
    };
    let total_sectors = dev.size() / sector;
    let mut out = Vec::new();
    for i in 0..count as usize {
        let Some(e) = table.get(i * esize as usize..(i + 1) * esize as usize) else {
            break;
        };
        if e[..16].iter().all(|b| *b == 0) {
            continue;
        }
        let (Some(first), Some(last)) = (le64(e, 32), le64(e, 40)) else {
            continue;
        };
        if last < first {
            warnings.push(format!(
                "GPT: entry {} with end before start skipped",
                i + 1
            ));
            continue;
        }
        if first >= total_sectors {
            warnings.push(format!(
                "GPT: Partition {} starts past the end of the image (sector {first}) – truncated image?",
                i + 1
            ));
            continue;
        }
        if last >= total_sectors {
            warnings.push(format!(
                "GPT: Partition {} extends past the end of the image and is truncated",
                i + 1
            ));
        }
        let last = last.min(total_sectors.saturating_sub(1));
        let units: Vec<u16> = (0..36)
            .filter_map(|k| le16(e, 56 + 2 * k))
            .take_while(|c| *c != 0)
            .collect();
        let name = String::from_utf16_lossy(&units);
        out.push(Partition {
            index: i as u32 + 1,
            start: first * sector,
            len: (last - first + 1) * sector,
            name: (!name.is_empty()).then_some(name),
            type_guid: guid_string(&e[..16]),
            mbr_type: None,
            type_name: None,
        });
    }
    Some(out)
}

fn gpt_header_ok(h: &[u8]) -> bool {
    let Some(size) = le32(h, 12) else {
        return false;
    };
    let Some(crc) = le32(h, 16) else { return false };
    if !(92..=512).contains(&size) {
        return false;
    }
    let mut copy = h[..size as usize].to_vec();
    copy[16..20].fill(0);
    let mut c = flate2::Crc::new();
    c.update(&copy);
    c.sum() == crc
}

fn is_extended(t: u8) -> bool {
    matches!(t, 0x05 | 0x0F | 0x85)
}

/// A file system boot sector also carries 0x55AA; do not read it as an MBR.
fn looks_like_vbr(s: &[u8]) -> bool {
    let oem = &s[3..11];
    oem == b"NTFS    "
        || oem == b"EXFAT   "
        || oem == b"-FVE-FS-"
        || s.get(0x36..0x39) == Some(b"FAT")
        || s.get(0x52..0x57) == Some(b"FAT32")
}

/// MBR with its logical partitions. The table counts in logical sectors but does not say how
/// large they are: 512 bytes, unless no partition starts with a known signature that way and the
/// table fits a medium with 4096-byte sectors (4Kn disks, some USB bridges, VHDX), where one
/// does.
fn read_mbr(dev: &dyn BlockDevice, warnings: &mut Vec<String>) -> Option<Vec<Partition>> {
    let mut notes = Vec::new();
    let small = read_mbr_sectors(dev, 512, &mut notes);
    let known = |parts: &[Partition]| {
        parts.iter().any(|p| {
            let slice = Region {
                dev,
                start: p.start,
                len: p.len,
            };
            crate::fs::has_signature(&slice)
        })
    };
    if small.as_ref().is_some_and(|p| !known(p)) {
        let mut large_notes = Vec::new();
        // Notes mean here: partitions reach past the end, so the sector size does not fit.
        if let Some(large) = read_mbr_sectors(dev, 4096, &mut large_notes)
            && large_notes.is_empty()
            && known(&large)
        {
            warnings.push("MBR: the table counts in sectors of 4096 bytes".into());
            return Some(large);
        }
    }
    warnings.append(&mut notes);
    small
}

/// Range of a borrowed device (signature check of a partition).
struct Region<'a> {
    dev: &'a dyn BlockDevice,
    start: u64,
    len: u64,
}

impl BlockDevice for Region<'_> {
    fn size(&self) -> u64 {
        self.len
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.len.saturating_sub(offset);
        let n = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        self.dev
            .read_at(self.start.saturating_add(offset), &mut buf[..n])
    }
}

/// [`read_mbr`] with logical sectors of `sector` bytes.
fn read_mbr_sectors(
    dev: &dyn BlockDevice,
    sector: u64,
    warnings: &mut Vec<String>,
) -> Option<Vec<Partition>> {
    let s = read(dev, 0, 512)?;
    if s[510] != 0x55 || s[511] != 0xAA || looks_like_vbr(&s) {
        return None;
    }
    let total = dev.size() / sector;
    let mut out = Vec::new();
    let mut ext = None;
    let mut any = false;
    let mut beyond = Vec::new();
    for i in 0..4 {
        let e = &s[446 + i * 16..462 + i * 16];
        let (status, ptype) = (e[0], e[4]);
        let start = le32(e, 8)? as u64;
        let len = le32(e, 12)? as u64;
        if ptype == 0 || len == 0 {
            continue;
        }
        if status != 0 && status != 0x80 || start == 0 {
            return None; // no valid table
        }
        if start >= total {
            // Truncated image: this partition is missing, the others stay readable.
            beyond.push(i + 1);
            continue;
        }
        any = true;
        if ptype == 0xEE {
            continue; // protective MBR without readable GPT
        }
        if is_extended(ptype) {
            ext.get_or_insert(start);
            continue;
        }
        if len > total - start {
            warnings.push(format!(
                "MBR: Partition {} extends past the end of the image and is truncated",
                i + 1
            ));
        }
        out.push(Partition {
            index: i as u32 + 1,
            start: start * sector,
            len: len.min(total - start) * sector,
            name: None,
            type_guid: None,
            mbr_type: Some(ptype),
            type_name: None,
        });
    }
    if !any {
        return None;
    }
    for i in beyond {
        warnings.push(format!(
            "MBR: Partition {i} starts past the end of the image – truncated image?"
        ));
    }
    if let Some(ext_start) = ext {
        let mut ebr = ext_start;
        let mut seen = std::collections::HashSet::new();
        let mut index = 5;
        loop {
            if !seen.insert(ebr) {
                warnings.push(format!(
                    "MBR: chain of extended partitions points back to sector {ebr} (loop), aborted"
                ));
                break;
            }
            if seen.len() > MAX_LOGICAL {
                warnings.push(format!(
                    "MBR: more than {MAX_LOGICAL} logical partitions, rest skipped"
                ));
                break;
            }
            let Some(b) = read(dev, ebr.saturating_mul(sector), 512) else {
                if ebr >= total {
                    warnings.push(format!(
                        "MBR: extended partition at sector {ebr} lies past the end of the image"
                    ));
                } else {
                    warnings.push(format!(
                        "MBR: extended partition at sector {ebr} unreadable"
                    ));
                }
                break;
            };
            if b[510] != 0x55 || b[511] != 0xAA {
                break;
            }
            let (t1, s1, l1) = (
                b[446 + 4],
                le32(&b, 446 + 8)? as u64,
                le32(&b, 446 + 12)? as u64,
            );
            if t1 != 0 && l1 != 0 {
                let start = ebr + s1;
                if start < total {
                    out.push(Partition {
                        index,
                        start: start * sector,
                        len: l1.min(total - start) * sector,
                        name: None,
                        type_guid: None,
                        mbr_type: Some(t1),
                        type_name: None,
                    });
                    index += 1;
                } else {
                    warnings.push(format!(
                        "MBR: logical partition at sector {start} lies past the end of the image"
                    ));
                }
            }
            let (t2, s2) = (b[462 + 4], le32(&b, 462 + 8)? as u64);
            if !is_extended(t2) || s2 == 0 {
                break;
            }
            ebr = ext_start + s2;
        }
    }
    Some(out)
}

/// Rejects encrypted and unsupported volume formats at the start of `dev`.
/// `what` describes the location for the error message (e.g. `Partition 3`).
pub fn check_volume(dev: &dyn BlockDevice, what: &str) -> Result<()> {
    let Some(head) = read(dev, 0, 1024).or_else(|| read(dev, 0, dev.size().min(1024) as usize))
    else {
        return Ok(());
    };
    if head.starts_with(b"LUKS\xba\xbe") || head.starts_with(b"SKUL\xba\xbe") {
        return Err(ImageError::Encrypted(format!(
            "LUKS in {what}{}",
            crate::UNLOCK_HINT
        )));
    }
    if head.get(3..11) == Some(b"-FVE-FS-") {
        return Err(ImageError::Encrypted(format!(
            "BitLocker in {what}{}",
            crate::UNLOCK_HINT
        )));
    }
    // CoreStorage volume header: signature "CS" at 88, version 1 at 0x10.
    if head.get(88..90) == Some(b"CS") && le16(&head, 0x10) == Some(1) {
        return Err(ImageError::Encrypted(format!(
            "Apple CoreStorage (FileVault) in {what}"
        )));
    }
    Ok(())
}

/// Checks a partition by its type (GPT/MBR) for rejected formats.
pub fn check_partition_type(p: &Partition) -> Result<()> {
    let what = format!("Partition {}", p.index);
    match p.type_guid.as_deref() {
        Some(GUID_CORESTORAGE) => {
            return Err(ImageError::Encrypted(format!(
                "Apple CoreStorage (FileVault) in {what}; use a decrypted image"
            )));
        }
        Some(GUID_LUKS) => {
            return Err(ImageError::Encrypted(format!(
                "LUKS in {what}{}",
                crate::UNLOCK_HINT
            )));
        }
        Some(GUID_STORAGE_SPACES) => {
            return Err(ImageError::Unsupported(format!(
                "Windows Storage Spaces in {what}: not read (ADR 0026); please acquire virtual disks individually under Windows"
            )));
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::MemDevice;

    fn mbr_entry(img: &mut [u8], slot: usize, ptype: u8, start: u32, len: u32) {
        let o = 446 + slot * 16;
        img[o + 4] = ptype;
        img[o + 8..o + 12].copy_from_slice(&start.to_le_bytes());
        img[o + 12..o + 16].copy_from_slice(&len.to_le_bytes());
    }

    #[test]
    fn mbr_with_extended() {
        let mut img = vec![0u8; 512 * 200];
        img[510] = 0x55;
        img[511] = 0xAA;
        mbr_entry(&mut img, 0, 0x0C, 10, 20);
        mbr_entry(&mut img, 1, 0x05, 50, 100);
        // EBR 1 at 50: logical 50+2, length 10; next EBR at ext+30
        let e = 50 * 512;
        img[e + 510] = 0x55;
        img[e + 511] = 0xAA;
        mbr_entry(&mut img[e..], 0, 0x83, 2, 10);
        mbr_entry(&mut img[e..], 1, 0x05, 30, 20);
        let e = 80 * 512;
        img[e + 510] = 0x55;
        img[e + 511] = 0xAA;
        mbr_entry(&mut img[e..], 0, 0x07, 2, 5);
        let dev = MemDevice(img);
        let (scheme, parts) = read_table(&dev).unwrap().unwrap();
        assert_eq!(scheme, Scheme::Mbr);
        let got: Vec<_> = parts
            .iter()
            .map(|p| (p.index, p.start / 512, p.len / 512))
            .collect();
        assert_eq!(got, vec![(1, 10, 20), (5, 52, 10), (6, 82, 5)]);
    }

    #[test]
    fn ebr_loop_terminates() {
        let mut img = vec![0u8; 512 * 100];
        img[510] = 0x55;
        img[511] = 0xAA;
        mbr_entry(&mut img, 0, 0x05, 10, 50);
        let e = 10 * 512;
        img[e + 510] = 0x55;
        img[e + 511] = 0xAA;
        mbr_entry(&mut img[e..], 0, 0x83, 1, 2);
        mbr_entry(&mut img[e..], 1, 0x05, 0x7fff_ffff, 1); // outside
        let dev = MemDevice(img);
        let (_, parts) = read_table(&dev).unwrap().unwrap();
        assert_eq!(parts.len(), 1);
    }

    /// Table in sectors of 4096 bytes: recognised by the file systems at the scaled starts,
    /// also for a logical partition; with 512-byte sectors nothing changes.
    #[test]
    fn mbr_with_4096_byte_sectors() {
        let table = |scale: usize| {
            let mut img = vec![0u8; 4096 * 100];
            img[510] = 0x55;
            img[511] = 0xAA;
            mbr_entry(&mut img, 0, 0x83, 10, 20);
            mbr_entry(&mut img, 1, 0x05, 40, 50);
            let e = 40 * scale;
            img[e + 510] = 0x55;
            img[e + 511] = 0xAA;
            mbr_entry(&mut img[e..], 0, 0x83, 5, 10);
            for at in [10 * scale, 45 * scale] {
                img[at..at + 4].copy_from_slice(b"XFSB");
            }
            img
        };
        for scale in [4096usize, 512] {
            let mut w = Vec::new();
            let (s, parts) = read_table_warn(&MemDevice(table(scale)), &mut w).unwrap();
            assert_eq!(s, Scheme::Mbr);
            let got: Vec<_> = parts.iter().map(|p| (p.index, p.start, p.len)).collect();
            let sc = scale as u64;
            assert_eq!(got, vec![(1, 10 * sc, 20 * sc), (5, 45 * sc, 10 * sc)]);
            assert_eq!(w.len(), usize::from(scale == 4096), "{w:?}");
        }
    }

    #[test]
    fn vbr_is_not_mbr() {
        let mut img = vec![0u8; 4096];
        img[3..11].copy_from_slice(b"NTFS    ");
        img[510] = 0x55;
        img[511] = 0xAA;
        assert!(read_table(&MemDevice(img)).unwrap().is_none());
    }

    #[test]
    fn rejects_encrypted() {
        let mut img = vec![0u8; 4096];
        img[..6].copy_from_slice(b"LUKS\xba\xbe");
        assert!(matches!(
            check_volume(&MemDevice(img), "x"),
            Err(ImageError::Encrypted(_))
        ));
        let mut img = vec![0u8; 4096];
        img[3..11].copy_from_slice(b"-FVE-FS-");
        assert!(matches!(
            check_volume(&MemDevice(img), "x"),
            Err(ImageError::Encrypted(_))
        ));
        // LVM is no longer rejected here since ADR 0026 but read by `volmgr`.
        let mut img = vec![0u8; 4096];
        img[512..520].copy_from_slice(b"LABELONE");
        img[536..544].copy_from_slice(b"LVM2 001");
        assert!(check_volume(&MemDevice(img), "x").is_ok());
    }

    #[test]
    fn storage_spaces_is_unsupported() {
        let p = Partition {
            index: 2,
            start: 0,
            len: 512,
            name: None,
            type_guid: Some(GUID_STORAGE_SPACES.into()),
            mbr_type: None,
            type_name: None,
        };
        assert!(matches!(
            check_partition_type(&p),
            Err(ImageError::Unsupported(m)) if m.contains("Storage Spaces")
        ));
    }

    #[test]
    fn garbage_never_panics() {
        let mut seed = 0x1234_5678u32;
        for _ in 0..200 {
            let mut img = vec![0u8; 8192];
            for b in img.iter_mut() {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                *b = (seed >> 16) as u8;
            }
            img[510] = 0x55;
            img[511] = 0xAA;
            img[512..520].copy_from_slice(b"EFI PART");
            let _ = read_table(&MemDevice(img));
        }
    }
}
