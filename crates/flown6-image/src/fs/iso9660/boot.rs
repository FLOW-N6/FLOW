//! El Torito (Bootable CD-ROM Format Specification 1.0): boot catalog with validation entry,
//! initial/default entry, section headers and section entries.

use super::{FMT, SECTOR};
use crate::BlockDevice;
use crate::fs::util::{le16, le32, read_vec, sub, u8_at};

/// At most this many catalog sectors are read.
const MAX_CATALOG_SECTORS: usize = 4;

/// A boot image from the catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BootImage {
    pub platform: u8,
    /// Load RBA (2048-byte sectors).
    pub rba: u64,
    /// Size according to the catalog or emulation type; `None` if unknown (sector count 0).
    pub size: Option<u64>,
}

/// Name of the platform for the file name.
pub(super) fn platform_name(p: u8) -> String {
    match p {
        0 => "x86".into(),
        1 => "ppc".into(),
        2 => "mac".into(),
        0xEF => "efi".into(),
        _ => format!("p{p:02x}"),
    }
}

/// Reads the boot catalog from `lba`; broken catalogs yield an empty list.
pub(super) fn catalog(dev: &dyn BlockDevice, lba: u64) -> Vec<BootImage> {
    let Some(off) = lba.checked_mul(SECTOR) else {
        return Vec::new();
    };
    let avail = dev.size().saturating_sub(off) / SECTOR;
    let n = (avail as usize).min(MAX_CATALOG_SECTORS);
    let Ok(cat) = read_vec(dev, off, n * SECTOR as usize, FMT) else {
        return Vec::new();
    };
    parse(dev, &cat)
}

fn parse(dev: &dyn BlockDevice, cat: &[u8]) -> Vec<BootImage> {
    let val = sub(cat, 0, 32);
    if val.len() < 32 || val[0] != 1 || val[30..32] != [0x55, 0xAA] {
        return Vec::new();
    }
    let sum = (0..16).fold(0u16, |s, i| s.wrapping_add(le16(val, i * 2)));
    if sum != 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut platform = val[1];
    let mut p = 32;
    let mut last_section = false;
    let mut section_left = 1usize; // Initial/Default Entry
    while p + 32 <= cat.len() {
        let e = &cat[p..p + 32];
        p += 32;
        match e[0] {
            // bootable (0x88) or not (0x00): both are images
            0x88 | 0x00 if section_left > 0 => {
                section_left -= 1;
                out.extend(entry(dev, e, platform));
            }
            0x44 => {} // Extension Entry
            0x90 | 0x91 if !last_section => {
                platform = e[1];
                section_left = le16(e, 2) as usize;
                last_section = e[0] == 0x91;
            }
            _ => break,
        }
        if section_left == 0 && last_section {
            break;
        }
    }
    out
}

fn entry(dev: &dyn BlockDevice, e: &[u8], platform: u8) -> Option<BootImage> {
    let media = u8_at(e, 1) & 0x0F;
    let count = le16(e, 6) as u64;
    let rba = le32(e, 8) as u64;
    if rba == 0 {
        return None;
    }
    let size = match media {
        1 => Some(1_228_800),
        2 => Some(1_474_560),
        3 => Some(2_949_120),
        4 => hdd_size(dev, rba).or((count > 1).then_some(count * 512)),
        _ => (count > 0).then_some(count * 512),
    };
    Some(BootImage {
        platform,
        rba,
        size,
    })
}

/// Hard disk emulation: size from the image's MBR (end of the last partition).
fn hdd_size(dev: &dyn BlockDevice, rba: u64) -> Option<u64> {
    let mbr = read_vec(dev, rba.checked_mul(SECTOR)?, 512, FMT).ok()?;
    if mbr[510..512] != [0x55, 0xAA] {
        return None;
    }
    (0..4)
        .map(|i| {
            let p = 446 + i * 16;
            (le32(&mbr, p + 8) as u64 + le32(&mbr, p + 12) as u64) * 512
        })
        .max()
        .filter(|&s| s > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MemDevice;

    fn validation(platform: u8) -> [u8; 32] {
        let mut v = [0u8; 32];
        v[0] = 1;
        v[1] = platform;
        v[30] = 0x55;
        v[31] = 0xAA;
        let sum = (0..16).fold(0u16, |s, i| s.wrapping_add(le16(&v, i * 2)));
        v[28..30].copy_from_slice(&0u16.wrapping_sub(sum).to_le_bytes());
        v
    }

    fn ent(media: u8, count: u16, rba: u32) -> [u8; 32] {
        let mut e = [0u8; 32];
        e[0] = 0x88;
        e[1] = media;
        e[6..8].copy_from_slice(&count.to_le_bytes());
        e[8..12].copy_from_slice(&rba.to_le_bytes());
        e
    }

    #[test]
    fn sections() {
        let dev = MemDevice(vec![0u8; 4096]);
        let mut cat = Vec::new();
        cat.extend_from_slice(&validation(0));
        cat.extend_from_slice(&ent(0, 4, 20));
        let mut h = [0u8; 32];
        h[0] = 0x91;
        h[1] = 0xEF;
        h[2] = 2;
        cat.extend_from_slice(&h);
        cat.extend_from_slice(&ent(2, 1, 30));
        cat.extend_from_slice(&ent(0, 0, 40));
        cat.extend_from_slice(&[0xFF; 32]);
        let got = parse(&dev, &cat);
        assert_eq!(got.len(), 3);
        assert_eq!(got[0].size, Some(2048));
        assert_eq!(got[1].platform, 0xEF);
        assert_eq!(got[1].size, Some(1_474_560));
        assert_eq!(got[2].size, None);
        // wrong checksum: nothing
        cat[28] ^= 1;
        assert!(parse(&dev, &cat).is_empty());
    }
}
