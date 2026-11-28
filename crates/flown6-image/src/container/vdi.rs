//! VDI (VirtualBox), own implementation following the format description in the VirtualBox
//! source code (`VDICore.h`), ADR 0038: header with text `<<< … >>>` (64 bytes), signature
//! `0xBEDA107F` at 0x40, version 1.1. Header 1.1 from 0x48: image type (1 dynamic, 2 fixed,
//! 3 undo, 4 differencing), offsets of block table (0x154) and data (0x158), disk size (0x170),
//! block size (0x178), extra bytes per block (0x17C), block count (0x180), UUIDs from 0x188.
//!
//! Block table: one `u32` (little endian) per block: block number in the file, `0xFFFFFFFF`
//! not allocated, `0xFFFFFFFE` zero block. Data of a block at
//! `offData + nr × (block size + extra) + extra`. Differencing and undo images are rejected.

use crate::container::util::{
    Backing, Damage, invalid, le32, le64, pread_avail, pread_exact, read_mapped,
};
use crate::{BlockDevice, ImageError, Result};
use std::io;
use std::path::{Path, PathBuf};

const FMT: &str = "vdi";
pub const SIGNATURE: u32 = 0xBEDA_107F;
const FREE: u32 = 0xFFFF_FFFF;
const ZERO: u32 = 0xFFFF_FFFE;

fn corrupt(d: impl Into<String>) -> ImageError {
    ImageError::corrupt(FMT, d)
}

/// Detects the VDI header (signature at 0x40).
pub fn is_vdi(head: &[u8]) -> bool {
    le32(head, 0x40) == Some(SIGNATURE)
}

pub struct VdiDevice {
    file: Backing,
    size: u64,
    block: u64,
    /// Offset of the first data block (incl. extra bytes) and stride per block.
    data: u64,
    stride: u64,
    extra: u64,
    map: Vec<u32>,
    uuid: String,
    files: Vec<PathBuf>,
    damage: Damage,
}

impl VdiDevice {
    pub fn open(path: &Path) -> Result<VdiDevice> {
        Self::open_dev(
            crate::container::util::backing(path)?,
            vec![path.to_path_buf()],
        )
    }

    /// Opens from a block device; `files` are the host files (for `image_hash`).
    pub(crate) fn open_dev(file: Backing, files: Vec<PathBuf>) -> Result<VdiDevice> {
        let mut h = [0u8; 0x1C8];
        pread_exact(&file, 0, &mut h).map_err(|_| corrupt("header truncated"))?;
        if !is_vdi(&h) {
            return Err(corrupt("no VDI signature"));
        }
        let version = le32(&h, 0x44).unwrap_or(0);
        if version >> 16 != 1 {
            return Err(ImageError::Unsupported(format!(
                "VDI version {}.{}",
                version >> 16,
                version & 0xFFFF
            )));
        }
        let ty = le32(&h, 0x4C).unwrap_or(0);
        match ty {
            1 | 2 => {}
            3 | 4 => {
                return Err(ImageError::Unsupported(
                    "VDI differencing image (snapshot) – please merge it into a standalone disk with `VBoxManage clonemedium`".into(),
                ));
            }
            t => return Err(corrupt(format!("unknown VDI type {t}"))),
        }
        let off_blocks = u64::from(le32(&h, 0x154).unwrap_or(0));
        let data = u64::from(le32(&h, 0x158).unwrap_or(0));
        let size = le64(&h, 0x170).unwrap_or(0);
        let block = u64::from(le32(&h, 0x178).unwrap_or(0));
        let extra = u64::from(le32(&h, 0x17C).unwrap_or(0));
        let blocks = u64::from(le32(&h, 0x180).unwrap_or(0));
        if !(4096..=256 << 20).contains(&block) || !block.is_power_of_two() {
            return Err(corrupt("implausible block size"));
        }
        if extra > 1 << 20 {
            return Err(corrupt("implausible extra bytes per block"));
        }
        let damage = Damage::new("VDI");
        // Header contradicts itself (not merely truncated): do not guess.
        if blocks < size.div_ceil(block) {
            return Err(corrupt("block table smaller than the disk"));
        }
        let raw = pread_avail(&file, off_blocks, blocks * 4, 256 << 20)?;
        if (raw.len() as u64) < blocks * 4 {
            damage.note("block table truncated, missing blocks read as zeros");
        }
        let map = raw
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c))
            .collect();
        let uuid = uuid_string(&h[0x188..0x198]);
        Ok(VdiDevice {
            file,
            size,
            block,
            data,
            stride: block + extra,
            extra,
            map,
            uuid,
            files,
            damage,
        })
    }

    pub fn files(&self) -> Vec<PathBuf> {
        self.files.clone()
    }

    /// UUID of the disk (as in `VirtualBox.xml` or the `.vbox` file).
    pub fn uuid(&self) -> &str {
        &self.uuid
    }
}

/// UUID in VirtualBox notation (the first three fields little endian).
fn uuid_string(b: &[u8]) -> String {
    let h = |r: std::ops::Range<usize>, rev: bool| {
        let mut v: Vec<u8> = b[r].to_vec();
        if rev {
            v.reverse();
        }
        v.iter().map(|x| format!("{x:02x}")).collect::<String>()
    };
    format!(
        "{}-{}-{}-{}-{}",
        h(0..4, true),
        h(4..6, true),
        h(6..8, true),
        h(8..10, false),
        h(10..16, false)
    )
}

impl BlockDevice for VdiDevice {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        read_mapped(
            &self.file,
            self.size,
            self.block,
            offset,
            buf,
            &self.damage,
            |i| {
                // Missing entry (truncated table): not allocated.
                let Some(&e) = self.map.get(usize::try_from(i).unwrap_or(usize::MAX)) else {
                    return Ok(None);
                };
                if e == FREE || e == ZERO {
                    return Ok(None);
                }
                u64::from(e)
                    .checked_mul(self.stride)
                    .and_then(|o| o.checked_add(self.data + self.extra))
                    .map(Some)
                    .ok_or_else(|| invalid("block offset overflows"))
            },
        )
    }

    fn warnings(&self) -> Vec<String> {
        let mut w = self.damage.warnings();
        w.extend(self.file.warnings());
        w
    }

    fn damaged_ranges(&self) -> Vec<(u64, u64)> {
        self.damage.ranges()
    }

    fn damage_in(
        &self,
        offset: u64,
        len: u64,
        out: &mut dyn FnMut(u64, u64, crate::damage::DamageKind),
    ) {
        self.damage.overlap(offset, len, out)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::MemDevice;
    use std::sync::Arc;

    /// Dynamic VDI with 4 blocks of 4 KiB, blocks 0 and 2 allocated (in reverse order).
    fn sample() -> Vec<u8> {
        let mut v = vec![0u8; 0x1000];
        v[..40].copy_from_slice(b"<<< Oracle VM VirtualBox Disk Image >>>\n");
        v[0x40..0x44].copy_from_slice(&SIGNATURE.to_le_bytes());
        v[0x44..0x48].copy_from_slice(&0x0001_0001u32.to_le_bytes());
        v[0x48..0x4C].copy_from_slice(&400u32.to_le_bytes());
        v[0x4C..0x50].copy_from_slice(&1u32.to_le_bytes());
        v[0x154..0x158].copy_from_slice(&0x200u32.to_le_bytes());
        v[0x158..0x15C].copy_from_slice(&0x1000u32.to_le_bytes());
        v[0x170..0x178].copy_from_slice(&(4u64 * 4096).to_le_bytes());
        v[0x178..0x17C].copy_from_slice(&4096u32.to_le_bytes());
        v[0x180..0x184].copy_from_slice(&4u32.to_le_bytes());
        v[0x184..0x188].copy_from_slice(&2u32.to_le_bytes());
        v[0x188..0x198].copy_from_slice(&[
            0x60, 0x22, 0xe1, 0x22, 0x83, 0x0b, 0x74, 0x4b, 0xac, 0x12, 0x67, 0xa5, 0x61, 0x99,
            0xbd, 0x0e,
        ]);
        for (i, e) in [1u32, FREE, 0, ZERO].iter().enumerate() {
            v[0x200 + 4 * i..0x204 + 4 * i].copy_from_slice(&e.to_le_bytes());
        }
        v.extend(std::iter::repeat_n(b'C', 4096)); // file block 0 = disk block 2
        v.extend(std::iter::repeat_n(b'A', 4096)); // file block 1 = disk block 0
        v
    }

    #[test]
    fn dynamic_blocks() {
        let d = VdiDevice::open_dev(Arc::new(MemDevice(sample())), Vec::new()).unwrap();
        assert_eq!(d.size(), 16384);
        assert_eq!(d.uuid(), "22e12260-0b83-4b74-ac12-67a56199bd0e");
        let mut b = vec![0u8; 16384];
        d.read_exact_at(0, &mut b).unwrap();
        assert!(b[..4096].iter().all(|&x| x == b'A'));
        assert!(b[4096..8192].iter().all(|&x| x == 0));
        assert!(b[8192..12288].iter().all(|&x| x == b'C'));
        assert!(b[12288..].iter().all(|&x| x == 0));
    }

    #[test]
    fn rejects_differencing() {
        let mut s = sample();
        s[0x4C..0x50].copy_from_slice(&4u32.to_le_bytes());
        assert!(matches!(
            VdiDevice::open_dev(Arc::new(MemDevice(s)), Vec::new()),
            Err(ImageError::Unsupported(_))
        ));
    }
}
