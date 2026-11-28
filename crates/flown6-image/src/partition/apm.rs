//! Apple Partition Map, after Apple "Inside Macintosh: Devices" (1994), chapter 3 "SCSI
//! Manager", section "Disk Partitioning" (Driver Descriptor Record, Partition Map Entry).
//!
//! Block 0 carries the Driver Descriptor Record (`sbSig` = `ER`, `sbBlkSize`); from block 1 on,
//! each block holds one entry (`pmSig` = `PM`) with the number of entries (`pmMapBlkCnt`), start and
//! length in blocks, name and type. Blocks have the size `sbBlkSize` (512, 2048 on CDs);
//! some CD images nevertheless store the entries in a 512-byte grid – this is checked as a
//! fallback. Only data partitions are returned: partition map, free areas,
//! drivers and patches are dropped.

use super::Partition;
use crate::BlockDevice;
use crate::fs::util::{be16, be32};

const SIG_DDR: u16 = 0x4552; // "ER"
const SIG_PM: u16 = 0x504D; // "PM"
const MAX_ENTRIES: u32 = 256;

/// Reads the table; `None` if none is detected. Boundaries are clipped to the device size,
/// indices are 1-based (entry number in the map).
pub(crate) fn read(dev: &dyn BlockDevice) -> Option<Vec<Partition>> {
    let ddr = super::read(dev, 0, 512)?;
    if be16(&ddr, 0) != SIG_DDR {
        return None;
    }
    let bs = be16(&ddr, 2) as u64;
    let mut sizes = vec![];
    if matches!(bs, 512 | 1024 | 2048 | 4096) {
        sizes.push(bs);
    }
    if bs != 512 {
        sizes.push(512);
    }
    // First a grid in which all `pmMapBlkCnt` entries are present, otherwise the
    // declared one with the entries up to the first missing one.
    sizes
        .iter()
        .find_map(|&bs| read_entries(dev, bs, true))
        .or_else(|| read_entries(dev, *sizes.first()?, false))
}

/// Entries in grid `bs` (start and length also in `bs` blocks). `strict`: all
/// announced entries must be present.
fn read_entries(dev: &dyn BlockDevice, bs: u64, strict: bool) -> Option<Vec<Partition>> {
    let first = super::read(dev, bs, 512)?;
    if be16(&first, 0) != SIG_PM {
        return None;
    }
    let count = be32(&first, 4);
    if count == 0 {
        return None;
    }
    let total = dev.size() / bs;
    let mut out = Vec::new();
    for i in 1..=count.min(MAX_ENTRIES) as u64 {
        let e = match super::read(dev, i * bs, 512) {
            Some(e) if be16(&e, 0) == SIG_PM => e,
            _ if strict => return None,
            _ => break,
        };
        let start = be32(&e, 8) as u64;
        let len = be32(&e, 12) as u64;
        let name = c_string(&e[16..48]);
        let ptype = c_string(&e[48..80]);
        if len == 0 || start >= total || !is_data(&ptype) {
            continue;
        }
        out.push(Partition {
            index: i as u32,
            start: start * bs,
            len: len.min(total - start) * bs,
            name: (!name.is_empty()).then_some(name),
            type_guid: None,
            mbr_type: None,
            type_name: Some(ptype),
        });
    }
    Some(out)
}

/// Text up to the first NUL (ASCII; anything else is replaced).
fn c_string(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).trim().to_string()
}

/// Does the partition carry data? Not map, free/void areas, drivers and patches.
fn is_data(ptype: &str) -> bool {
    let t = ptype.to_ascii_lowercase();
    !(t == "apple_partition_map"
        || t == "apple_free"
        || t == "apple_void"
        || t == "apple_scratch"
        || t == "apple_patches"
        || t.starts_with("apple_driver")
        || t.starts_with("apple_fwdriver"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::MemDevice;

    fn entry(img: &mut [u8], off: usize, count: u32, start: u32, len: u32, name: &str, t: &str) {
        let e = &mut img[off..off + 512];
        e[0..2].copy_from_slice(b"PM");
        e[4..8].copy_from_slice(&count.to_be_bytes());
        e[8..12].copy_from_slice(&start.to_be_bytes());
        e[12..16].copy_from_slice(&len.to_be_bytes());
        e[16..16 + name.len()].copy_from_slice(name.as_bytes());
        e[48..48 + t.len()].copy_from_slice(t.as_bytes());
    }

    fn image(bs: usize, spacing: usize) -> Vec<u8> {
        let mut img = vec![0u8; 2048 * 64];
        img[0..2].copy_from_slice(b"ER");
        img[2..4].copy_from_slice(&(bs as u16).to_be_bytes());
        let n = 5;
        entry(&mut img, spacing, n, 1, 4, "Apple", "Apple_partition_map");
        entry(
            &mut img,
            2 * spacing,
            n,
            8,
            4,
            "Macintosh",
            "Apple_Driver43",
        );
        entry(&mut img, 3 * spacing, n, 16, 8, "Daten", "Apple_HFS");
        entry(
            &mut img,
            4 * spacing,
            n,
            24,
            1000,
            "Rest",
            "Apple_UNIX_SVR2",
        );
        entry(&mut img, 5 * spacing, n, 30, 2, "", "Apple_Free");
        img
    }

    #[test]
    fn reads_data_partitions() {
        for (bs, spacing, unit) in [(512, 512, 512u64), (2048, 2048, 2048), (2048, 512, 512)] {
            let img = image(bs, spacing);
            let size = img.len() as u64;
            let parts = read(&MemDevice(img)).unwrap();
            let got: Vec<_> = parts
                .iter()
                .map(|p| (p.index, p.start, p.len, p.name.clone().unwrap_or_default()))
                .collect();
            assert_eq!(
                got,
                vec![
                    (3, 16 * unit, 8 * unit, "Daten".to_string()),
                    (4, 24 * unit, size - 24 * unit, "Rest".to_string()),
                ],
                "bs {bs} spacing {spacing}"
            );
            assert_eq!(parts[0].type_name.as_deref(), Some("Apple_HFS"));
        }
    }

    #[test]
    fn not_apm() {
        assert!(read(&MemDevice(vec![0u8; 4096])).is_none());
        let mut img = vec![0u8; 4096];
        img[0..2].copy_from_slice(b"ER");
        img[2..4].copy_from_slice(&512u16.to_be_bytes());
        assert!(read(&MemDevice(img)).is_none());
        assert!(read(&MemDevice(b"ER".to_vec())).is_none());
    }

    #[test]
    fn garbage_never_panics() {
        let mut seed = 0x0BAD_5EEDu32;
        for _ in 0..300 {
            let mut img = vec![0u8; 8192];
            for b in img.iter_mut() {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                *b = (seed >> 16) as u8;
            }
            img[0..2].copy_from_slice(b"ER");
            img[512..514].copy_from_slice(b"PM");
            let _ = read(&MemDevice(img));
        }
    }
}
