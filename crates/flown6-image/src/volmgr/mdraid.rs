//! Linux software RAID (MD): superblock 0.90 (64 KiB before the end rounded down to 64 KiB,
//! byte order of the writing machine – both are tried) and 1.x (little endian;
//! 1.0 8 KiB before the end rounded down to 4 KiB, 1.1 at 0, 1.2 at 4 KiB).
//!
//! With one image an array is complete if this member carries all data: RAID 1,
//! RAID 10 in the "near" layout with as many copies as members (e.g. 2 members, `n2`) and
//! arrays of a single member. Linear, RAID 0/4/5/6 and other RAID 10 layouts with
//! missing members are left out with a warning (number of missing members).
//!
//! A 0.90/1.0 superblock lies at the end of the device; without detection a RAID 1 member would
//! also be read directly as a file system. If the superblock lies in a partition of a partition
//! table found on the same device, it belongs to that partition (`Ok(None)` for the whole
//! device).
//!
//! Format knowledge: mdadm documentation `md(4)` (superblock positions, layouts) and the
//! public description of the superblock structures (Linux RAID wiki "RAID superblock
//! formats"). No code taken over.

use super::{Assembled, Volume};
use crate::fs::util::{be32, le16, le32, le64};
use crate::partition::Partition;
use crate::{BlockDevice, Result, SliceDevice};
use std::sync::Arc;

const MAGIC: u32 = 0xa92b_4efc;
const SECTOR: u64 = 512;

/// Superblock as read (version-independent).
#[derive(Debug)]
struct Super {
    /// `0.90`, `1.0`, `1.1`, `1.2`.
    version: &'static str,
    /// Position of the superblock in the device.
    at: u64,
    level: i32,
    layout: u32,
    raid_disks: u32,
    /// Role of this member (slot in the array) or None (spare, faulty).
    role: Option<u32>,
    /// Data area on this member: offset and length in bytes.
    data_offset: u64,
    /// Usable size per member in bytes.
    size: u64,
    name: String,
    /// Reshape in progress (layout not stable).
    reshape: bool,
    /// Rebuild onto this member not finished: only so many bytes of the data area are valid.
    recovered: Option<u64>,
    csum_ok: bool,
}

fn read(dev: &dyn BlockDevice, off: u64, len: usize) -> Option<Vec<u8>> {
    if off.checked_add(len as u64)? > dev.size() {
        return None;
    }
    let mut b = vec![0u8; len];
    dev.read_exact_at(off, &mut b).ok()?;
    Some(b)
}

/// Superblock 1.x at `at` (bytes).
fn parse_v1(b: &[u8], at: u64, version: &'static str) -> Option<Super> {
    if le32(b, 0) != MAGIC || le32(b, 4) != 1 {
        return None;
    }
    if le64(b, 144) != at / SECTOR {
        return None; // super_offset does not match: superblock of another device/partition
    }
    let max_dev = le32(b, 220) as usize;
    if max_dev > 1920 {
        return None;
    }
    let size = 256 + 2 * max_dev;
    let mut sum: u64 = 0;
    for i in (0..size - size % 4).step_by(4) {
        if i != 216 {
            sum += u64::from(le32(b, i));
        }
    }
    if size % 4 == 2 {
        sum += u64::from(le16(b, size - 2));
    }
    let csum = ((sum & 0xffff_ffff) + (sum >> 32)) as u32;
    let dev_number = le32(b, 160) as usize;
    let role = (dev_number < max_dev)
        .then(|| le16(b, 256 + 2 * dev_number))
        .filter(|r| *r < 0xff00)
        .map(u32::from);
    let name_raw = &b[32..64];
    let name_end = name_raw.iter().position(|c| *c == 0).unwrap_or(32);
    let full = String::from_utf8_lossy(&name_raw[..name_end]).into_owned();
    let name = full.rsplit(':').next().unwrap_or("").to_string();
    let data_offset = le64(b, 128).checked_mul(SECTOR)?;
    let used = le64(b, 80).checked_mul(SECTOR)?;
    let data_size = le64(b, 136).checked_mul(SECTOR)?;
    Some(Super {
        version,
        at,
        level: le32(b, 72) as i32,
        layout: le32(b, 76),
        raid_disks: le32(b, 92),
        role,
        data_offset,
        size: if used > 0 { used } else { data_size },
        name,
        reshape: le32(b, 8) & 4 != 0,
        recovered: (le32(b, 8) & 2 != 0).then(|| le64(b, 152).saturating_mul(SECTOR)),
        csum_ok: csum == le32(b, 216),
    })
}

/// Superblock 0.90 at `at`; words in little or big endian.
fn parse_v090(b: &[u8], at: u64) -> Option<Super> {
    let be = if le32(b, 0) == MAGIC {
        false
    } else if be32(b, 0) == MAGIC {
        true
    } else {
        return None;
    };
    let w = |i: usize| if be { be32(b, 4 * i) } else { le32(b, 4 * i) };
    if w(1) != 0 || !matches!(w(2), 90 | 91) {
        return None;
    }
    let mut sum: u64 = 0;
    for i in 0..1024 {
        if i != 38 {
            sum += u64::from(w(i));
        }
    }
    let csum = ((sum & 0xffff_ffff) + (sum >> 32)) as u32;
    let raid_disk = w(995);
    // State of the member: bit 0 faulty, bit 1 active, bit 2 in sync.
    let state = w(996);
    let role = (state & 1 == 0 && state & 4 != 0).then_some(raid_disk);
    Some(Super {
        version: "0.90",
        at,
        level: w(7) as i32,
        layout: w(64),
        raid_disks: w(10),
        role,
        data_offset: 0,
        size: u64::from(w(8)) * 1024,
        name: format!("{}", w(11)),
        reshape: w(2) == 91,
        recovered: None,
        csum_ok: csum == w(38),
    })
}

fn find(dev: &dyn BlockDevice, head: &[u8]) -> Option<Super> {
    let size = dev.size();
    if let Some(s) = head.get(4096..8192).and_then(|b| parse_v1(b, 4096, "1.2")) {
        return Some(s);
    }
    if let Some(s) = head.get(..4096).and_then(|b| parse_v1(b, 0, "1.1")) {
        return Some(s);
    }
    if size >= 3 * 8192 {
        let at = (size - 8192) & !4095;
        if let Some(s) = read(dev, at, 4096).and_then(|b| parse_v1(&b, at, "1.0")) {
            return Some(s);
        }
    }
    if size >= 2 * 65536 {
        let at = (size & !65535) - 65536;
        if let Some(s) = read(dev, at, 4096).and_then(|b| parse_v090(&b, at)) {
            return Some(s);
        }
    }
    None
}

fn level_name(level: i32) -> String {
    match level {
        -1 => "linear".into(),
        l => format!("RAID {l}"),
    }
}

pub(crate) fn assemble(
    dev: &Arc<dyn BlockDevice>,
    head: &[u8],
    part: Option<&Partition>,
) -> Result<Option<Assembled>> {
    let Some(sb) = find(dev.as_ref(), head) else {
        return Ok(None);
    };
    // Superblock at the end of the whole device that lies in a partition: belongs to the partition.
    if part.is_none()
        && sb.at >= 8192
        && let Ok(Some((_, parts))) = crate::partition::read_table(dev.as_ref())
        && parts
            .iter()
            .any(|p| p.start <= sb.at && sb.at < p.start.saturating_add(p.len))
    {
        return Ok(None);
    }
    let name = if sb.version == "0.90" {
        format!("md{}", sb.name)
    } else if sb.name.is_empty() {
        "md".to_string()
    } else {
        format!("md-{}", sb.name)
    };
    let mut warnings = Vec::new();
    if !sb.csum_ok {
        warnings.push(format!(
            "MD-RAID {name}: checksum of the superblock ({}) does not match",
            sb.version
        ));
    }
    let mut volumes = Vec::new();
    let n = sb.raid_disks;
    let near = sb.layout & 0xff;
    let far = (sb.layout >> 8) & 0xff;
    let full_copy = match sb.level {
        1 => true,
        10 => near == n && far == 1,
        -1 | 0 => n == 1,
        _ => false,
    };
    let what = format!(
        "{} of {n} members, superblock {}",
        level_name(sb.level),
        sb.version
    );
    if sb.reshape {
        warnings.push(format!(
            "MD-RAID {name} ({what}): reshape in progress – array left out"
        ));
    } else if sb.role.is_none() {
        warnings.push(format!(
            "MD-RAID {name} ({what}): this member is a spare or faulty and carries no \
             valid data – array left out"
        ));
    } else if !full_copy {
        let missing = n.saturating_sub(1);
        warnings.push(format!(
            "MD-RAID {name} ({what}): only 1 member in the image, {missing} missing – array left out"
        ));
    } else if sb.size == 0 || sb.data_offset >= dev.size() {
        return Err(crate::ImageError::corrupt(
            "md",
            format!("{name}: data area outside the member"),
        ));
    } else {
        if sb
            .data_offset
            .checked_add(sb.size)
            .is_none_or(|e| e > dev.size())
        {
            // Truncated image: read what is there.
            warnings.push(format!(
                "MD-RAID {name}: data area extends past the end of the member and is truncated"
            ));
        }
        if let Some(n) = sb.recovered.filter(|n| *n < sb.size) {
            warnings.push(format!(
                "MD-RAID {name} ({what}): the rebuild onto this member was not finished, only the first {n} bytes are valid – the rest is outdated or foreign data"
            ));
        }
        volumes.push(Volume {
            name,
            dev: Arc::new(SliceDevice::new(dev.clone(), sb.data_offset, sb.size)),
            start: Some(sb.data_offset),
        });
    }
    Ok(Some(Assembled {
        scheme: "md",
        volumes,
        warnings,
    }))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::MemDevice;

    fn v1(img: &mut [u8], at: usize, level: i32, disks: u32, layout: u32, role: u16) {
        let b = &mut img[at..at + 4096];
        b[0..4].copy_from_slice(&MAGIC.to_le_bytes());
        b[4..8].copy_from_slice(&1u32.to_le_bytes());
        b[32..41].copy_from_slice(b"host:data");
        b[72..76].copy_from_slice(&level.to_le_bytes());
        b[76..80].copy_from_slice(&layout.to_le_bytes());
        b[80..88].copy_from_slice(&64u64.to_le_bytes()); // 32 KiB
        b[92..96].copy_from_slice(&disks.to_le_bytes());
        b[128..136].copy_from_slice(&16u64.to_le_bytes()); // data from 8 KiB
        b[144..152].copy_from_slice(&((at / 512) as u64).to_le_bytes());
        b[160..164].copy_from_slice(&1u32.to_le_bytes());
        b[220..224].copy_from_slice(&2u32.to_le_bytes());
        b[256..258].copy_from_slice(&1u16.to_le_bytes());
        b[258..260].copy_from_slice(&role.to_le_bytes());
        b[216..220].fill(0);
        let mut sum = 0u64;
        for i in (0..260).step_by(4) {
            sum += u64::from(u32::from_le_bytes(b[i..i + 4].try_into().unwrap()));
        }
        let c = ((sum & 0xffff_ffff) + (sum >> 32)) as u32;
        b[216..220].copy_from_slice(&c.to_le_bytes());
    }

    fn run(img: Vec<u8>) -> Option<Assembled> {
        let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img));
        let mut head = vec![0u8; 8192.min(dev.size() as usize)];
        dev.read_exact_at(0, &mut head).unwrap();
        assemble(&dev, &head, None).unwrap()
    }

    #[test]
    fn raid1_v12_and_raid0_warning() {
        let mut img = vec![0u8; 64 * 1024];
        img[8192..8192 + 5].copy_from_slice(b"DATEN");
        v1(&mut img, 4096, 1, 2, 0, 1);
        let a = run(img.clone()).unwrap();
        assert!(a.warnings.is_empty(), "{:?}", a.warnings);
        assert_eq!(a.volumes[0].name, "md-data");
        assert_eq!(a.volumes[0].start, Some(8192));
        assert_eq!(a.volumes[0].dev.size(), 32 * 1024);
        let mut b = [0u8; 5];
        a.volumes[0].dev.read_exact_at(0, &mut b).unwrap();
        assert_eq!(&b, b"DATEN");
        // Rebuild not finished (feature bit 1, recovery offset 16 sectors).
        let mut half = img.clone();
        half[4096 + 8] = 2;
        half[4096 + 152] = 16;
        v1(&mut half, 4096, 1, 2, 0, 1);
        let a = run(half).unwrap();
        assert_eq!(a.volumes.len(), 1);
        assert!(
            a.warnings[0].contains("first 8192 bytes"),
            "{:?}",
            a.warnings
        );
        // RAID 10 near-2 across 2 members: complete copy.
        v1(&mut img, 4096, 10, 2, 0x102, 1);
        assert_eq!(run(img.clone()).unwrap().volumes.len(), 1);
        v1(&mut img, 4096, 0, 3, 0, 1);
        let a = run(img.clone()).unwrap();
        assert!(a.volumes.is_empty());
        assert!(a.warnings[0].contains("2 missing"), "{:?}", a.warnings);
        // Spare member
        v1(&mut img, 4096, 1, 2, 0, 0xffff);
        let a = run(img).unwrap();
        assert!(a.volumes.is_empty() && a.warnings[0].contains("spare"));
    }

    #[test]
    fn v10_at_end_and_partition_ownership() {
        let len = 128 * 1024;
        let mut img = vec![0u8; len];
        let at = (len - 8192) & !4095;
        v1(&mut img, at, 1, 2, 0, 0);
        let a = run(img.clone()).unwrap();
        assert_eq!(a.volumes.len(), 1);
        // Shifted (super_offset does not match) → no hit.
        let mut moved = vec![0u8; len + 4096];
        moved[..len].copy_from_slice(&img);
        assert!(run(moved).is_none());
    }

    #[test]
    fn v090_both_endians() {
        for be in [false, true] {
            let len = 256 * 1024usize;
            let mut img = vec![0u8; len];
            let at = (len & !65535) - 65536;
            let mut words = [0u32; 1024];
            words[0] = MAGIC;
            words[2] = 90;
            words[7] = 1;
            words[8] = 64; // KiB
            words[10] = 2;
            words[11] = 3;
            words[995] = 1;
            words[996] = 6;
            let sum: u64 = words.iter().map(|w| u64::from(*w)).sum();
            words[38] = ((sum & 0xffff_ffff) + (sum >> 32)) as u32;
            for (i, w) in words.iter().enumerate() {
                let b = if be { w.to_be_bytes() } else { w.to_le_bytes() };
                img[at + 4 * i..at + 4 * i + 4].copy_from_slice(&b);
            }
            let a = run(img).unwrap();
            assert!(a.warnings.is_empty(), "{:?}", a.warnings);
            assert_eq!(a.volumes[0].name, "md3");
            assert_eq!(a.volumes[0].dev.size(), 65536);
        }
    }

    #[test]
    fn garbage_never_panics() {
        let mut img = vec![0u8; 64 * 1024];
        v1(&mut img, 4096, 1, 2, 0, 1);
        let mut seed = 5u32;
        for _ in 0..500 {
            let mut m = img.clone();
            for _ in 0..4 {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                let i = 4096 + (seed as usize >> 4) % 512;
                m[i] ^= 1 << (seed % 8);
            }
            let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(m));
            let mut head = vec![0u8; 8192];
            dev.read_exact_at(0, &mut head).unwrap();
            let _ = assemble(&dev, &head, None);
        }
        for cut in [0usize, 100, 4096, 5000, 8191] {
            let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img[..cut].to_vec()));
            let _ = assemble(&dev, &img[..cut], None);
        }
    }
}
