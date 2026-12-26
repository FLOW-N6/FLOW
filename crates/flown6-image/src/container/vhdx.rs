//! VHDX (Hyper-V), own implementation following the open specification [MS-VHDX]:
//! signature `vhdxfile`, region table (`regi`, at 192 KiB, copy at 256 KiB) with BAT and
//! metadata region; the metadata provides block size, virtual size and logical
//! sector size. BAT entries (u64): bits 0–2 state (6 = fully, 7 = partially
//! allocated), bits 20–63 offset in MiB; after every `chunk ratio` payload entries follows a
//! sector bitmap entry. Differencing disks are rejected. In an image that was not closed
//! cleanly the log is applied to an overlay in memory ([`log`]); the file is only read. A log that
//! is not valid is not applied, not even in part: single blocks can then be stale. Both is
//! reported.

use crate::container::util::{
    Backing, Damage, le16, le32, le64, pread_avail, pread_exact, pread_vec, read_mapped,
};
use crate::partition::guid_string;
use crate::{BlockDevice, ImageError, Result};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

mod log;

const FMT: &str = "vhdx";
pub const SIGNATURE: &[u8] = b"vhdxfile";
const BAT_GUID: &str = "2DC27766-F623-4200-9D64-115E9BFD4A08";
const META_GUID: &str = "8B7CA206-4790-4B9A-B8FE-575F050F886E";
const FILE_PARAMS: &str = "CAA16737-FA36-4D43-B3B6-33F0AA44E76B";
const DISK_SIZE: &str = "2FA54224-CD1B-4876-B211-5DBED83BF4B8";
const LOGICAL_SECTOR: &str = "8141BF1D-A96F-4709-BA47-F233A8FAAB5F";

fn corrupt(d: impl Into<String>) -> ImageError {
    ImageError::corrupt(FMT, d)
}

pub struct VhdxDevice {
    file: Backing,
    size: u64,
    block: u64,
    chunk_ratio: u64,
    bat: Vec<u64>,
    files: Vec<PathBuf>,
    damage: Damage,
}

/// The log if it holds changes that may not be in the image yet: the current header (of the two
/// copies the valid one with the higher sequence number) names a log.
fn pending_log(file: &Backing) -> Option<log::Location> {
    let mut current: Option<(u64, log::Location)> = None;
    for off in [64 * 1024u64, 128 * 1024] {
        let mut h = vec![0u8; 4096];
        if pread_exact(file, off, &mut h).is_err() || !h.starts_with(b"head") {
            continue;
        }
        let stored = le32(&h, 4);
        h[4..8].fill(0);
        if stored != Some(!crate::fs::ext4::crc32c(!0, &h)) {
            continue;
        }
        let seq = le64(&h, 8).unwrap_or(0);
        if current.as_ref().is_none_or(|c| seq > c.0) {
            let mut guid = [0u8; 16];
            guid.copy_from_slice(&h[48..64]);
            let at = log::Location {
                guid,
                version: le16(&h, 64).unwrap_or(u16::MAX),
                len: le32(&h, 68).unwrap_or(0).into(),
                offset: le64(&h, 72).unwrap_or(0),
            };
            current = Some((seq, at));
        }
    }
    current.map(|c| c.1).filter(|l| l.guid != [0; 16])
}

fn regions(file: &Backing) -> Result<(u64, u64, u64, u64)> {
    for off in [192 * 1024u64, 256 * 1024] {
        let mut r = vec![0u8; 64 * 1024];
        if pread_exact(file, off, &mut r).is_err() || &r[..4] != b"regi" {
            continue;
        }
        let count = le32(&r, 8).unwrap_or(0).min(2047) as usize;
        let (mut bat, mut meta) = (None, None);
        for i in 0..count {
            let e = 16 + i * 32;
            let Some(g) = guid_string(&r[e..e + 16]) else {
                continue;
            };
            let fo = le64(&r, e + 16).unwrap_or(0);
            let len = le32(&r, e + 24).unwrap_or(0) as u64;
            match g.as_str() {
                BAT_GUID => bat = Some((fo, len)),
                META_GUID => meta = Some((fo, len)),
                _ => {}
            }
        }
        if let (Some(b), Some(m)) = (bat, meta) {
            return Ok((b.0, b.1, m.0, m.1));
        }
    }
    Err(corrupt("no valid region table"))
}

impl VhdxDevice {
    pub fn open(path: &Path) -> Result<VhdxDevice> {
        Self::open_dev(
            crate::container::util::backing(path)?,
            vec![path.to_path_buf()],
        )
    }

    /// Opens from a block device; `files` are the host files (for `image_hash`).
    pub(crate) fn open_dev(file: Backing, files: Vec<PathBuf>) -> Result<VhdxDevice> {
        let mut sig = [0u8; 8];
        pread_exact(&file, 0, &mut sig).map_err(|_| corrupt("file too short"))?;
        if sig != SIGNATURE {
            return Err(corrupt("no VHDX signature"));
        }
        let damage = Damage::new("VHDX");
        // Before anything else is read: the log can hold parts of the BAT and the metadata.
        let file = match pending_log(&file).map(|at| log::replay(&file, at)) {
            None => file,
            Some(Ok((overlay, applied))) => {
                damage.note(format!(
                    "not closed cleanly: the log ({} entries) was applied for reading, the content therefore differs from the raw image file; the file itself is unchanged",
                    applied.entries
                ));
                if applied.torn {
                    damage.note(
                        "the last entry of the log is incomplete and is left out, as the VHDX specification provides",
                    );
                }
                Arc::new(overlay)
            }
            Some(Err(why)) => {
                damage.note(
                    "not closed cleanly: the log holds changes that are not applied, single blocks may be outdated",
                );
                damage.note(format!("the log is not usable: {why}"));
                file
            }
        };
        let (bat_off, bat_len, meta_off, meta_len) = regions(&file)?;
        let meta = pread_vec(&file, meta_off, meta_len.min(1 << 20), 1 << 20)
            .map_err(|_| corrupt("metadata region truncated"))?;
        if meta.get(..8) != Some(b"metadata") {
            return Err(corrupt("metadata without signature"));
        }
        let count = le16(&meta, 10).unwrap_or(0).min(2047) as usize;
        let (mut block, mut size, mut lss, mut parent) = (0u64, 0u64, 512u64, false);
        for i in 0..count {
            let e = 32 + i * 32;
            let Some(g) = meta.get(e..e + 16).and_then(guid_string) else {
                break;
            };
            let off = le32(&meta, e + 16).unwrap_or(0) as usize;
            match g.as_str() {
                FILE_PARAMS => {
                    block = le32(&meta, off).unwrap_or(0) as u64;
                    parent = le32(&meta, off + 4).unwrap_or(0) & 2 != 0;
                }
                DISK_SIZE => size = le64(&meta, off).unwrap_or(0),
                LOGICAL_SECTOR => lss = le32(&meta, off).unwrap_or(512) as u64,
                _ => {}
            }
        }
        if parent {
            return Err(ImageError::Unsupported(
                "VHDX differencing disk – please merge it into a standalone disk with `qemu-img convert` or `Convert-VHD`".into(),
            ));
        }
        if !(1 << 20..=256 << 20).contains(&block)
            || !block.is_power_of_two()
            || !matches!(lss, 512 | 4096)
        {
            return Err(corrupt("implausible block or sector size"));
        }
        let chunk_ratio = ((1u64 << 23) * lss) / block;
        let blocks = size.div_ceil(block);
        let needed = blocks + blocks.saturating_sub(1) / chunk_ratio.max(1) + 1;
        // Region smaller than needed for the disk: header contradicts itself, do not guess.
        let required = blocks + blocks.saturating_sub(1) / chunk_ratio.max(1);
        if bat_len / 8 < required {
            return Err(corrupt("BAT smaller than the disk"));
        }
        let raw = pread_avail(
            &file,
            bat_off,
            bat_len.min(needed.saturating_mul(8)),
            1 << 30,
        )?;
        let bat: Vec<u64> = raw
            .as_chunks::<8>()
            .0
            .iter()
            .map(|c| u64::from_le_bytes(*c))
            .collect();
        if (bat.len() as u64) < required {
            damage.note("BAT truncated, missing blocks read as zeros");
        }
        Ok(VhdxDevice {
            file,
            size,
            block,
            chunk_ratio: chunk_ratio.max(1),
            bat,
            files,
            damage,
        })
    }

    pub fn files(&self) -> Vec<PathBuf> {
        self.files.clone()
    }

    fn locate(&self, i: u64) -> io::Result<Option<u64>> {
        let bi = i.saturating_add(i / self.chunk_ratio);
        // Missing entry (truncated BAT): not allocated.
        let Some(&e) = self.bat.get(usize::try_from(bi).unwrap_or(usize::MAX)) else {
            return Ok(None);
        };
        match e & 7 {
            6 | 7 => Ok(Some((e >> 20) << 20)),
            _ => Ok(None),
        }
    }
}

impl BlockDevice for VhdxDevice {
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
            |i| self.locate(i),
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
