//! VHD (Virtual PC / Hyper-V Gen1), own implementation following the open
//! "Virtual Hard Disk Image Format Specification": 512-byte footer `conectix` at the end of the file;
//! *fixed* = raw data + footer, *dynamic* = dynamic header `cxsparse`, Block Allocation
//! Table (big endian, sector offsets) and blocks made of sector bitmap + data.
//! Differencing disks are rejected.

use crate::container::util::{
    Backing, Damage, be32, be64, pread, pread_avail, pread_exact, read_mapped,
};
use crate::{BlockDevice, ImageError, Result};
use std::io;
use std::path::{Path, PathBuf};

const FMT: &str = "vhd";
pub const COOKIE: &[u8] = b"conectix";

fn corrupt(d: impl Into<String>) -> ImageError {
    ImageError::corrupt(FMT, d)
}

/// Checks the end of the file (last 512, or 511 bytes for old images) for the footer.
pub fn is_vhd(path: &Path) -> bool {
    crate::container::util::backing(path).is_ok_and(|d| is_vhd_dev(&d))
}

/// Like [`is_vhd`] for a block device (e.g. a file inside an image).
pub(crate) fn is_vhd_dev(dev: &Backing) -> bool {
    let len = dev.size();
    let mut b = [0u8; 8];
    for back in [512u64, 511] {
        if len >= back && pread(dev, len - back, &mut b).ok() == Some(8) && b == COOKIE {
            return true;
        }
    }
    head_footer(dev).is_some()
}

/// Copy of the footer at the start of the file (only dynamic VHDs have it, followed by the
/// dynamic header). Fallback for truncated files whose footer at the end is missing.
fn head_footer(dev: &Backing) -> Option<[u8; 512]> {
    let mut f = [0u8; 512];
    let mut sparse = [0u8; 8];
    if pread(dev, 0, &mut f).ok()? != 512 || &f[..8] != COOKIE || be32(&f, 60) != Some(3) {
        return None;
    }
    let at = be64(&f, 16)?;
    (pread(dev, at, &mut sparse).ok()? == 8 && &sparse == b"cxsparse").then_some(f)
}

enum Kind {
    Fixed,
    Dynamic {
        bat: Vec<u32>,
        block: u64,
        bitmap: u64,
    },
}

pub struct VhdDevice {
    file: Backing,
    size: u64,
    kind: Kind,
    files: Vec<PathBuf>,
    /// End of the payload data in the file (fixed VHD: before the footer).
    data_end: u64,
    damage: Damage,
}

impl VhdDevice {
    pub fn open(path: &Path) -> Result<VhdDevice> {
        Self::open_dev(
            crate::container::util::backing(path)?,
            vec![path.to_path_buf()],
        )
    }

    /// Opens the VHD from a block device; `files` are the host files (for `image_hash`).
    pub(crate) fn open_dev(file: Backing, files: Vec<PathBuf>) -> Result<VhdDevice> {
        let damage = Damage::new("VHD");
        let flen = file.size();
        let mut foot = [0u8; 512];
        let fpos = if flen >= 512 {
            flen - 512
        } else {
            return Err(corrupt("file too short"));
        };
        pread_exact(&file, fpos, &mut foot)?;
        if &foot[..8] != COOKIE {
            // Old images with a 511-byte footer
            pread_exact(&file, flen - 511, &mut foot[..511])?;
            if &foot[..8] != COOKIE {
                foot = head_footer(&file).ok_or_else(|| corrupt("no VHD footer"))?;
                damage.note(
                    "Footer at the end of the file is missing (truncated file?), using the copy at the start",
                );
            }
        }
        let size = be64(&foot, 48).unwrap_or(0);
        let dtype = be32(&foot, 60).unwrap_or(0);
        let data_off = be64(&foot, 16).unwrap_or(u64::MAX);
        let mut size = size;
        let kind = match dtype {
            2 => {
                if size > fpos {
                    damage.note(format!(
                        "File shorter than the stated disk size ({size} bytes), reading {fpos} bytes"
                    ));
                    size = fpos;
                }
                Kind::Fixed
            }
            3 => {
                let mut h = [0u8; 1024];
                pread_exact(&file, data_off, &mut h)
                    .map_err(|_| corrupt("dynamic header missing"))?;
                if &h[..8] != b"cxsparse" {
                    return Err(corrupt("dynamic header without signature"));
                }
                let table = be64(&h, 16).unwrap_or(0);
                let entries = be32(&h, 28).unwrap_or(0) as u64;
                let block = be32(&h, 32).unwrap_or(0) as u64;
                if !(512..=1 << 30).contains(&block) || !block.is_power_of_two() {
                    return Err(corrupt("implausible block size"));
                }
                // Header contradicts itself (not merely truncated): do not guess.
                if entries < size.div_ceil(block) {
                    return Err(corrupt("BAT smaller than the disk"));
                }
                let raw = pread_avail(&file, table, entries * 4, 256 << 20)?;
                if (raw.len() as u64) < entries * 4 {
                    damage.note("BAT truncated, missing blocks read as zeros");
                }
                let bat = raw
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| u32::from_be_bytes(*c))
                    .collect();
                let bitmap = (block / 512).div_ceil(8).div_ceil(512) * 512;
                Kind::Dynamic { bat, block, bitmap }
            }
            4 => {
                return Err(ImageError::Unsupported(
                    "VHD differencing disk – please merge it into a standalone disk with `qemu-img convert`".into(),
                ));
            }
            t => return Err(corrupt(format!("unknown VHD type {t}"))),
        };
        Ok(VhdDevice {
            file,
            size,
            kind,
            files,
            data_end: fpos,
            damage,
        })
    }

    pub fn files(&self) -> Vec<PathBuf> {
        self.files.clone()
    }
}

impl BlockDevice for VhdDevice {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        match &self.kind {
            Kind::Fixed => {
                if offset >= self.size || buf.is_empty() {
                    return Ok(0);
                }
                let n = (buf.len() as u64).min(self.size - offset) as usize;
                let dst = &mut buf[..n];
                // Data beyond the end of the file (before the footer) is missing: zeros.
                let have = usize::try_from(self.data_end.saturating_sub(offset))
                    .unwrap_or(usize::MAX)
                    .min(n);
                let got = match pread(&self.file, offset, &mut dst[..have]) {
                    Ok(g) => g,
                    Err(e) => {
                        self.damage.bad(offset, have as u64, &e);
                        0
                    }
                };
                dst[got..].fill(0);
                Ok(n)
            }
            Kind::Dynamic { bat, block, bitmap } => {
                read_mapped(
                    &self.file,
                    self.size,
                    *block,
                    offset,
                    buf,
                    &self.damage,
                    |i| {
                        // Missing BAT entry (truncated BAT): not allocated.
                        let e = bat.get(usize::try_from(i).unwrap_or(usize::MAX)).copied();
                        Ok(e.filter(|e| *e != u32::MAX)
                            .map(|e| e as u64 * 512 + bitmap))
                    },
                )
            }
        }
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
