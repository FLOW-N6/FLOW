//! Headers of virtual disks in unallocated space (ADR 0038): VDI, VMDK (sparse), VHDX, QCOW2 and
//! dynamic VHD (copy of the footer at the start). Deleted VM disks are large and almost always
//! fragmented; but their header shows where the disk lay, what size it had and (VDI) which
//! UUID. Every header is reported as a [`DiskHeader`], even without fragment mode.
//!
//! Only a VDI is complete whose length from the header (data start + allocated blocks ×
//! stride) fits into the free area; it appears as `vdi` and is opened as an image in the image.
//! Otherwise fragment mode yields the checked management data at the start.

use super::{Outcome, Src};
use serde::{Deserialize, Serialize};

/// A found header of a virtual disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskHeader {
    /// Format: `vdi`, `vmdk`, `vhdx`, `qcow2`, `vhd`.
    pub format: String,
    /// Where: partition or volume (as in the carving report) and byte offset in it.
    pub location: String,
    pub offset: u64,
    /// Size of the virtual disk according to the header (0 = unknown).
    pub disk_size: u64,
    /// Length of the container file according to the header (VDI only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_size: Option<u64>,
    /// Does the whole file lie contiguously in the free area?
    pub complete: bool,
    /// UUID of the disk (VDI).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uuid: Option<String>,
}

/// Pre-check: signature at the block start (`h` at least 16 bytes, usually 32).
pub(super) fn sniff(h: &[u8]) -> bool {
    let le32 = |o: usize| {
        h.get(o..o + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let be32 = |o: usize| {
        h.get(o..o + 4)
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    };
    // VDI: text `<<< Oracle VM VirtualBox Disk Image >>>` or similar (qemu: `<<< QEMU VM Virtual
    // Disk Image >>>`); the signature at 0x40 is checked afterwards.
    (h.starts_with(b"<<< ") && h[4].is_ascii_alphabetic())
        || (h.starts_with(b"KDMV") && matches!(le32(4), Some(1..=3)))
        || h.starts_with(b"vhdxfile")
        || (h.starts_with(b"QFI\xfb") && matches!(be32(4), Some(2 | 3)))
        || (h.starts_with(b"conectix") && be32(12) == Some(0x0001_0000))
}

/// Checks the header from `s.base`; returns the find, the result for carving and the extension.
pub(super) fn probe(s: &mut Src<'_>) -> Option<(DiskHeader, Outcome, &'static str)> {
    let base = s.base;
    let header = |format: &str, disk_size: u64| DiskHeader {
        format: format.to_string(),
        location: String::new(),
        offset: base,
        disk_size,
        file_size: None,
        complete: false,
        uuid: None,
    };
    if s.starts(0, b"<<< ") {
        if s.le32(0x40)? != 0xBEDA_107F || s.le32(0x44)? >> 16 != 1 {
            return None;
        }
        let data = s.le32(0x158)?;
        let size = s.le64(0x170)?;
        let block = s.le32(0x178)?;
        let extra = s.le32(0x17C)?;
        let allocated = s.le32(0x184)?;
        if !(4096..=256 << 20).contains(&block) || !block.is_power_of_two() || size == 0 {
            return None;
        }
        let total = data.checked_add(allocated.checked_mul(block + extra)?)?;
        let uuid = s.get(0x188, 16).map(uuid_string);
        let mut h = header("vdi", size);
        h.file_size = Some(total);
        h.uuid = uuid;
        h.complete = total <= s.limit;
        let out = if h.complete {
            Outcome::Complete(total)
        } else {
            Outcome::Checked(data.min(s.limit))
        };
        return Some((h, out, "vdi"));
    }
    if s.starts(0, b"KDMV") {
        let capacity = s.le64(12)?.checked_mul(512)?;
        let overhead = s.le64(0x48)?.checked_mul(512)?;
        return Some((
            header("vmdk", capacity),
            Outcome::Checked(overhead.clamp(512, 64 << 20)),
            "vmdk",
        ));
    }
    if s.starts(0, b"vhdxfile") {
        // The first 1 MiB: identifier, two headers, two region tables.
        return s
            .starts(192 << 10, b"regi")
            .then(|| (header("vhdx", 0), Outcome::Checked(1 << 20), "vhdx"));
    }
    if s.starts(0, b"QFI\xfb") {
        let bits = s.be32(20)?;
        if !(9..=21).contains(&bits) {
            return None;
        }
        return Some((
            header("qcow2", s.be64(24)?),
            Outcome::Checked(1 << bits),
            "qcow2",
        ));
    }
    if s.starts(0, b"conectix") {
        // Dynamic VHD: footer copy, followed by the dynamic header `cxsparse`.
        let dyn_off = s.be64(16)?;
        if dyn_off > 1 << 20 || !s.starts(dyn_off, b"cxsparse") {
            return None;
        }
        return Some((
            header("vhd", s.be64(48)?),
            Outcome::Checked(dyn_off + 1024),
            "vhd",
        ));
    }
    None
}

/// UUID in VirtualBox notation (the first three fields little-endian).
fn uuid_string(b: &[u8]) -> String {
    let hex = |r: &[u8]| r.iter().map(|x| format!("{x:02x}")).collect::<String>();
    let rev = |r: &[u8]| {
        let mut v = r.to_vec();
        v.reverse();
        hex(&v)
    };
    format!(
        "{}-{}-{}-{}-{}",
        rev(&b[0..4]),
        rev(&b[4..6]),
        rev(&b[6..8]),
        hex(&b[8..10]),
        hex(&b[10..16])
    )
}
