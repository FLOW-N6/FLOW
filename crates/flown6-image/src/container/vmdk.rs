//! VMDK (VMware), own implementation following the public "Virtual Disk Format 5.0"
//! specification: descriptor (text) with extents `FLAT`/`VMFS`/`ZERO`/`SPARSE`, sparse
//! extents with `KDMV` header, grain directory and grain tables, including streamOptimized
//! (deflate-compressed grains with markers, footer at the end of the file).
//!
//! Differencing disks (`parentCID` ≠ `ffffffff`) and ESX `COWD`/`VMFSSPARSE` extents are rejected
//! with a clear message. Extent files must be located relative to the descriptor.

use crate::container::util::{
    Backing, CHUNK_CACHE_SLOTS, ChunkCache, Damage, META_CACHE_SLOTS, Window, inflate_zlib,
    invalid, le16, le32, le64, pread, pread_avail, pread_exact, pread_vec, read_chunked_in,
    resolve_sibling,
};
use crate::{BlockDevice, ImageError, Result};
use std::io;
use std::path::{Path, PathBuf};

const FMT: &str = "vmdk";
pub const MAGIC: &[u8] = b"KDMV";

fn corrupt(d: impl Into<String>) -> ImageError {
    ImageError::corrupt(FMT, d)
}

pub fn is_descriptor(head: &[u8]) -> bool {
    let text = String::from_utf8_lossy(&head[..head.len().min(1024)]);
    text.trim_start().starts_with("# Disk DescriptorFile")
}

struct Sparse {
    file: Backing,
    capacity: u64,
    grain: u64,
    gtes: u64,
    gd: Vec<u32>,
    compressed: bool,
    gt_cache: ChunkCache,
    grain_cache: ChunkCache,
}

impl Sparse {
    fn open(file: Backing, damage: &Damage) -> Result<Sparse> {
        let flen = file.size();
        let mut h = [0u8; 512];
        pread_exact(&file, 0, &mut h).map_err(|_| corrupt("header truncated"))?;
        if &h[..4] != MAGIC {
            return Err(corrupt("no KDMV signature"));
        }
        let flags = le32(&h, 8).unwrap_or(0);
        let capacity = le64(&h, 12).unwrap_or(0);
        let grain = le64(&h, 20).unwrap_or(0);
        let gtes = le32(&h, 44).unwrap_or(0) as u64;
        let mut gd_off = le64(&h, 56).unwrap_or(0);
        let calg = le16(&h, 77).unwrap_or(0);
        if flags & (1 << 17) != 0 && flen >= 1536 {
            // streamOptimized: the footer (copy of the header) contains the valid gdOffset.
            let mut f = [0u8; 512];
            if pread_exact(&file, flen - 1024, &mut f).is_ok() && &f[..4] == MAGIC {
                gd_off = le64(&f, 56).unwrap_or(gd_off);
            }
        }
        if !(1..=1 << 16).contains(&grain)
            || !grain.is_power_of_two()
            || !(1..=1 << 16).contains(&gtes)
        {
            return Err(corrupt("implausible grain parameters"));
        }
        if gd_off == u64::MAX || gd_off == 0 {
            return Err(corrupt("grain directory not found"));
        }
        let compressed = flags & (1 << 16) != 0;
        if compressed && calg != 1 {
            return Err(ImageError::Unsupported(format!(
                "VMDK compression method {calg}"
            )));
        }
        // Check the capacity first: otherwise `n_gd * 4` overflows with a falsified capacity.
        let capacity_bytes = capacity
            .checked_mul(512)
            .ok_or_else(|| corrupt("capacity"))?;
        let span = grain * gtes;
        let n_gd = capacity.div_ceil(span);
        if n_gd.saturating_mul(4) > 256 << 20 {
            return Err(corrupt("grain directory implausibly large"));
        }
        let gd_raw = pread_avail(
            &file,
            gd_off.checked_mul(512).ok_or_else(|| corrupt("gdOffset"))?,
            n_gd * 4,
            256 << 20,
        )?;
        if (gd_raw.len() as u64) < n_gd * 4 {
            damage.note("grain directory truncated, missing grains read as zeros");
        }
        let gd = gd_raw
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c))
            .collect();
        Ok(Sparse {
            file,
            capacity: capacity_bytes,
            grain: grain * 512,
            gtes,
            gd,
            compressed,
            gt_cache: ChunkCache::new(META_CACHE_SLOTS),
            grain_cache: ChunkCache::new(CHUNK_CACHE_SLOTS),
        })
    }

    fn load_grain(&self, idx: u64) -> io::Result<Vec<u8>> {
        let gdi = usize::try_from(idx / self.gtes).unwrap_or(usize::MAX);
        let gti = idx % self.gtes;
        // Missing entry (truncated grain directory): not allocated.
        let gt_sec = self.gd.get(gdi).copied().unwrap_or(0);
        if gt_sec == 0 {
            return Ok(Vec::new());
        }
        let gt = self.gt_cache.get_or(gdi as u64, || {
            pread_vec(&self.file, gt_sec as u64 * 512, self.gtes * 4, 1 << 20)
        })?;
        let sec = le32(&gt, (gti * 4) as usize).ok_or_else(|| invalid("grain table too short"))?;
        if sec <= 1 {
            return Ok(Vec::new()); // 0: not allocated, 1: zero grain
        }
        let off = sec as u64 * 512;
        // Bytes of this grain inside the disk; less data is reported (`read_chunked_in` records the
        // grain as damaged) instead of being padded with zeros unnoticed.
        let want = self
            .grain
            .min(self.capacity.saturating_sub(idx.saturating_mul(self.grain)));
        let short = |got: usize| {
            io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("grain {idx}: {got} of {want} bytes (file at {off})"),
            )
        };
        if self.compressed {
            let mut m = [0u8; 12];
            pread_exact(&self.file, off, &mut m)?;
            let len = le32(&m, 8).unwrap_or(0) as u64;
            let data = pread_vec(&self.file, off + 12, len, self.grain * 2 + 4096)?;
            let out = inflate_zlib(&data, self.grain as usize)?;
            if (out.len() as u64) < want {
                return Err(short(out.len()));
            }
            Ok(out)
        } else {
            let mut v = vec![0u8; self.grain as usize];
            let n = pread(&self.file, off, &mut v)?;
            if (n as u64) < want {
                return Err(short(n));
            }
            v.truncate(n);
            Ok(v)
        }
    }

    /// `extent`: start and length of the extent in the device (for the damage offsets).
    fn read_at(
        &self,
        offset: u64,
        buf: &mut [u8],
        damage: &Damage,
        extent: (u64, u64),
    ) -> io::Result<usize> {
        let window = Window {
            device: extent.0,
            source: 0,
            len: extent.1,
        };
        read_chunked_in(
            self.capacity,
            self.grain,
            offset,
            buf,
            Some((damage, window)),
            |i| self.grain_cache.get_or(i, || self.load_grain(i)),
        )
    }
}

enum Extent {
    Flat {
        file: Backing,
        offset: u64,
    },
    Zero,
    Sparse(Box<Sparse>),
    /// Extent file missing or unreadable: reads zeros (reported).
    Missing,
}

pub struct VmdkDevice {
    /// (start in the device, length, extent)
    extents: Vec<(u64, u64, Extent)>,
    size: u64,
    files: Vec<PathBuf>,
    damage: Damage,
}

fn check_parent(desc: &str) -> Result<()> {
    for line in desc.lines() {
        if let Some(v) = line.trim().strip_prefix("parentCID=")
            && !v.trim().eq_ignore_ascii_case("ffffffff")
        {
            return Err(ImageError::Unsupported(
                "VMDK differencing disk (snapshot) – please merge it into a standalone disk with `qemu-img convert` or `vmware-vdiskmanager`".into(),
            ));
        }
    }
    Ok(())
}

/// Extent file missing: zeros instead of aborting (reported). Invalid references remain errors.
fn missing(
    r: Result<(Backing, Option<PathBuf>)>,
    name: &str,
    damage: &Damage,
) -> Result<Option<(Backing, Option<PathBuf>)>> {
    match r {
        Ok(x) => Ok(Some(x)),
        Err(ImageError::NotFound(p)) => {
            damage.note(format!("Extent {name} missing ({p}), reads as zeros"));
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// Device offset for messages.
fn offset_dev(start: u64, rel: u64, got: usize) -> u64 {
    start.saturating_add(rel).saturating_add(got as u64)
}

impl VmdkDevice {
    pub fn open(path: &Path) -> Result<VmdkDevice> {
        let siblings = |name: &str| -> Result<(Backing, Option<PathBuf>)> {
            let p = resolve_sibling(path, name, FMT)?;
            Ok((crate::container::util::backing(&p)?, Some(p)))
        };
        Self::open_dev(
            crate::container::util::backing(path)?,
            Some(path.to_path_buf()),
            &siblings,
        )
    }

    /// Opens from a block device. `path` is the host file (for `image_hash`), `siblings`
    /// opens the extent files named in the descriptor (name only, relative to the descriptor) and
    /// returns the host file for each, if it is one.
    pub(crate) fn open_dev(
        file: Backing,
        path: Option<PathBuf>,
        siblings: crate::container::util::Siblings<'_>,
    ) -> Result<VmdkDevice> {
        let damage = Damage::new("VMDK");
        let mut magic = [0u8; 4];
        pread_exact(&file, 0, &mut magic).map_err(|_| corrupt("file too short"))?;
        if magic.as_slice() == MAGIC {
            // Monolithic sparse: check the embedded descriptor only for a parent.
            let mut h = [0u8; 512];
            pread_exact(&file, 0, &mut h)?;
            let (doff, dsize) = (le64(&h, 28).unwrap_or(0), le64(&h, 36).unwrap_or(0));
            if doff > 0 && dsize > 0 && dsize < 2048 {
                let doff = doff
                    .checked_mul(512)
                    .ok_or_else(|| corrupt("descriptor offset overflows"))?;
                let d = pread_vec(&file, doff, dsize * 512, 1 << 20).unwrap_or_default();
                check_parent(&String::from_utf8_lossy(&d))?;
            }
            let s = Sparse::open(file, &damage)?;
            let size = s.capacity;
            return Ok(VmdkDevice {
                extents: vec![(0, size, Extent::Sparse(Box::new(s)))],
                size,
                files: path.into_iter().collect(),
                damage,
            });
        }
        let len = file.size();
        if len > 1 << 20 {
            return Err(corrupt("descriptor too large"));
        }
        let raw = pread_vec(&file, 0, len, 1 << 20)?;
        let desc = String::from_utf8_lossy(&raw).replace('\0', "");
        check_parent(&desc)?;
        let mut extents = Vec::new();
        let mut files: Vec<PathBuf> = path.into_iter().collect();
        let mut pos = 0u64;
        for line in desc.lines() {
            let line = line.trim();
            let mut parts = line.splitn(3, ' ');
            let (Some(access), Some(sectors), Some(rest)) =
                (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            if !matches!(access, "RW" | "RDONLY" | "NOACCESS") {
                continue;
            }
            let sectors: u64 = sectors
                .parse()
                .map_err(|_| corrupt(format!("extent line {line:?}")))?;
            let bytes = sectors
                .checked_mul(512)
                .ok_or_else(|| corrupt("extent size"))?;
            let (kind, rest) = rest.split_once(' ').unwrap_or((rest, ""));
            let (name, tail) = match rest.find('"').zip(rest.rfind('"')) {
                Some((a, b)) if b > a => (Some(&rest[a + 1..b]), rest[b + 1..].trim()),
                _ => (None, rest.trim()),
            };
            let ext = match kind {
                "ZERO" => Extent::Zero,
                "FLAT" | "VMFS" | "VMFSRAW" | "VMFSRDM" => {
                    let name = name.ok_or_else(|| corrupt("extent without file name"))?;
                    match missing(siblings(name), name, &damage)? {
                        None => Extent::Missing,
                        Some((f, p)) => {
                            let off: u64 = tail
                                .split_whitespace()
                                .next()
                                .and_then(|v| v.parse().ok())
                                .unwrap_or(0);
                            if f.size() < off.saturating_mul(512).saturating_add(bytes) {
                                damage.note(format!(
                                    "Extent {name} shorter than described, the rest reads as zeros"
                                ));
                            }
                            files.extend(p);
                            Extent::Flat {
                                file: f,
                                offset: off.saturating_mul(512),
                            }
                        }
                    }
                }
                "SPARSE" => {
                    let name = name.ok_or_else(|| corrupt("extent without file name"))?;
                    match missing(siblings(name), name, &damage)? {
                        None => Extent::Missing,
                        Some((f, p)) => match Sparse::open(f, &damage) {
                            Ok(s) => {
                                files.extend(p);
                                Extent::Sparse(Box::new(s))
                            }
                            Err(e @ ImageError::Corrupt { .. }) => {
                                damage.note(format!(
                                    "Extent {name} unreadable ({e}), reads as zeros"
                                ));
                                files.extend(p);
                                Extent::Missing
                            }
                            Err(e) => return Err(e),
                        },
                    }
                }
                other => return Err(ImageError::Unsupported(format!("VMDK extent type {other}"))),
            };
            extents.push((pos, bytes, ext));
            pos = pos
                .checked_add(bytes)
                .ok_or_else(|| corrupt("total size"))?;
        }
        if extents.is_empty() {
            return Err(corrupt("descriptor without extents"));
        }
        Ok(VmdkDevice {
            extents,
            size: pos,
            files,
            damage,
        })
    }

    pub fn files(&self) -> Vec<PathBuf> {
        self.files.clone()
    }
}

impl BlockDevice for VmdkDevice {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if offset >= self.size || buf.is_empty() {
            return Ok(0);
        }
        let i = self
            .extents
            .partition_point(|(s, _, _)| *s <= offset)
            .saturating_sub(1);
        let (start, len, ext) = &self.extents[i];
        let rel = offset - start;
        let n = (buf.len() as u64).min(len - rel) as usize;
        let dst = &mut buf[..n];
        match ext {
            Extent::Zero => {
                dst.fill(0);
                Ok(n)
            }
            Extent::Missing => {
                dst.fill(0);
                self.damage.bad(*start, *len, &"extent file missing");
                Ok(n)
            }
            Extent::Flat { file, offset } => {
                let at = offset.saturating_add(rel);
                match pread(file, at, dst) {
                    Ok(got) if got == n => {}
                    Ok(got) => {
                        dst[got..].fill(0);
                        self.damage.bad(
                            offset_dev(*start, rel, got),
                            (n - got) as u64,
                            &"extent file too short",
                        );
                    }
                    Err(e) => {
                        dst.fill(0);
                        self.damage.bad(offset_dev(*start, rel, 0), n as u64, &e);
                    }
                }
                Ok(n)
            }
            Extent::Sparse(s) => {
                let got = s.read_at(rel, dst, &self.damage, (*start, *len))?;
                dst[got..].fill(0); // extent larger than the sparse capacity: the rest is empty
                Ok(n)
            }
        }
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

    fn warnings(&self) -> Vec<String> {
        let mut w = self.damage.warnings();
        for (_, _, e) in &self.extents {
            match e {
                Extent::Flat { file, .. } => w.extend(file.warnings()),
                Extent::Sparse(s) => w.extend(s.file.warnings()),
                _ => {}
            }
        }
        w
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Falsified capacity: early overflow in `n_gd * 4` (panic in a debug build).
    #[test]
    fn huge_capacity_is_error() {
        let dir = tempfile::tempdir().expect("ok");
        let path = dir.path().join("x.vmdk");
        let mut h = vec![0u8; 4096];
        h[..4].copy_from_slice(MAGIC);
        h[4..8].copy_from_slice(&1u32.to_le_bytes());
        h[20..28].copy_from_slice(&1u64.to_le_bytes()); // grain: 1 sector
        h[44..48].copy_from_slice(&1u32.to_le_bytes()); // 1 entry per grain table
        h[56..64].copy_from_slice(&1u64.to_le_bytes()); // gdOffset
        for capacity in [u64::MAX, 1 << 62, (1 << 62) + 1, 1 << 55] {
            h[12..20].copy_from_slice(&capacity.to_le_bytes());
            std::fs::write(&path, &h).expect("ok");
            assert!(VmdkDevice::open(&path).is_err(), "{capacity}");
        }
    }
}
