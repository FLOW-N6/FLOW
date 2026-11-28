//! QCOW2 (QEMU), own implementation following the open specification (`docs/interop/
//! qcow2.txt` in the QEMU repository): header (big endian), L1/L2 tables, clusters plain or
//! deflate-compressed (raw deflate stream), zero clusters (v3) and backing files (overlays,
//! e.g. Android emulator `userdata-qemu.img.qcow2` over `userdata-qemu.img`): unallocated clusters
//! come from the base disk (raw or again QCOW2, at most eight levels). The base is searched in the same
//! folder (emulators store the creator's absolute paths). Rejected are:
//! encryption (`Encrypted`), external data files, extended L2 and zstd compression
//! (`Unsupported`).

use crate::container::util::{
    Backing, CHUNK_CACHE_SLOTS, ChunkCache, Damage, META_CACHE_SLOTS, be32, be64, inflate_raw,
    invalid, pread, pread_avail, pread_exact, pread_vec, read_chunked,
};
use crate::{BlockDevice, ImageError, Result};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const FMT: &str = "qcow2";
pub const MAGIC: &[u8] = b"QFI\xfb";
const OFFSET_MASK: u64 = 0x00ff_ffff_ffff_fe00;

fn corrupt(d: impl Into<String>) -> ImageError {
    ImageError::corrupt(FMT, d)
}

pub struct Qcow2Device {
    file: Backing,
    size: u64,
    cluster_bits: u32,
    l1: Vec<u64>,
    l2_cache: ChunkCache,
    cluster_cache: ChunkCache,
    files: Vec<PathBuf>,
    /// Base disk of an overlay (backing file).
    backing: Option<Arc<dyn BlockDevice>>,
    damage: Damage,
}

/// Maximum number of levels in a backing chain.
const MAX_CHAIN: u32 = 8;

impl Qcow2Device {
    pub fn open(path: &Path) -> Result<Qcow2Device> {
        // Only files in the image's folder (no absolute path, no `..`): the name comes from the
        // image and could otherwise pull arbitrary files of the machine into the analysis.
        let resolve = |name: &str| -> Result<(Backing, Option<PathBuf>)> {
            let p = crate::container::util::resolve_sibling(path, name, "QCOW2")?;
            Ok((crate::container::util::backing(&p)?, Some(p)))
        };
        Self::open_dev_with(
            crate::container::util::backing(path)?,
            vec![path.to_path_buf()],
            Some(&resolve),
            0,
        )
    }

    /// Opens from a block device; `files` are the host files (for `image_hash`). `resolve`
    /// opens the base disk of an overlay by its file name (in the same folder); without a
    /// resolver an overlay is rejected. `depth` counts the levels of the backing chain.
    pub(crate) fn open_dev_with(
        file: Backing,
        mut files: Vec<PathBuf>,
        resolve: Option<crate::container::util::Siblings<'_>>,
        depth: u32,
    ) -> Result<Qcow2Device> {
        let mut h = [0u8; 112];
        let n = pread(&file, 0, &mut h)?;
        if n < 72 || &h[..4] != MAGIC {
            return Err(corrupt("no QCOW2 header"));
        }
        let version = be32(&h, 4).unwrap_or(0);
        if !(2..=3).contains(&version) {
            return Err(ImageError::Unsupported(format!("QCOW version {version}")));
        }
        let backing = be64(&h, 8).unwrap_or(0);
        let cluster_bits = be32(&h, 20).unwrap_or(0);
        let size = be64(&h, 24).unwrap_or(0);
        let crypt = be32(&h, 32).unwrap_or(0);
        let l1_size = be32(&h, 36).unwrap_or(0) as u64;
        let l1_off = be64(&h, 40).unwrap_or(0);
        if crypt != 0 {
            return Err(ImageError::Encrypted(format!(
                "QCOW2 with encryption (method {crypt})"
            )));
        }
        let backing_dev = if backing != 0 {
            let name_len = be32(&h, 16).unwrap_or(0) as usize;
            if name_len == 0 || name_len > 4096 {
                return Err(corrupt("implausible name of the base disk"));
            }
            let mut nb = vec![0u8; name_len];
            pread_exact(&file, backing, &mut nb).map_err(|_| corrupt("name of the base disk"))?;
            let name = String::from_utf8_lossy(&nb)
                .trim_end_matches('\0')
                .to_string();
            let Some(resolve) = resolve else {
                return Err(ImageError::Unsupported(format!(
                    "QCOW2 with backing file {name:?} – base disk cannot be found here"
                )));
            };
            if depth >= MAX_CHAIN {
                return Err(corrupt("backing chain too long"));
            }
            // Emulators and hypervisors often store the creator's absolute path: first try the
            // file name in the same folder, then the name as given.
            let base = name.rsplit(['/', '\\']).next().unwrap_or(&name).to_string();
            let (dev, host) = resolve(&base)
                .or_else(|e| if base != name { resolve(&name) } else { Err(e) })
                .map_err(|e| {
                    ImageError::Unsupported(format!("QCOW2 base disk {name:?} not found: {e}"))
                })?;
            if let Some(h) = host {
                files.push(h);
            }
            let mut magic = [0u8; 4];
            let n = pread(&dev, 0, &mut magic)?;
            let base_dev: Arc<dyn BlockDevice> = if n == 4 && magic == *MAGIC {
                let inner = Qcow2Device::open_dev_with(dev, Vec::new(), Some(resolve), depth + 1)?;
                files.extend(inner.files());
                Arc::new(inner)
            } else {
                dev
            };
            Some(base_dev)
        } else {
            None
        };
        if !(9..=21).contains(&cluster_bits) {
            return Err(corrupt("implausible cluster size"));
        }
        if version >= 3 && n >= 104 {
            let incompat = be64(&h, 72).unwrap_or(0);
            if incompat & 0b100 != 0 {
                return Err(ImageError::Unsupported(
                    "QCOW2 with external data file".into(),
                ));
            }
            if incompat & 0b1_0000 != 0 {
                return Err(ImageError::Unsupported(
                    "QCOW2 with extended L2 entries".into(),
                ));
            }
            let hlen = be32(&h, 100).unwrap_or(0);
            if incompat & 0b1000 != 0 && hlen > 104 && h[104] != 0 {
                return Err(ImageError::Unsupported(
                    "QCOW2 with zstd compression".into(),
                ));
            }
        }
        let cluster = 1u64 << cluster_bits;
        let l2_entries = cluster / 8;
        if l1_size < size.div_ceil(cluster * l2_entries) {
            return Err(corrupt("L1 table smaller than the disk"));
        }
        let damage = Damage::new("QCOW2");
        if l1_size * 8 > 256 << 20 {
            return Err(corrupt("L1 table implausibly large"));
        }
        let raw = pread_avail(&file, l1_off, l1_size * 8, 256 << 20)?;
        if (raw.len() as u64) < l1_size * 8 {
            damage.note("L1 table truncated, missing clusters read as zeros");
        }
        let l1 = raw
            .as_chunks::<8>()
            .0
            .iter()
            .map(|c| u64::from_be_bytes(*c))
            .collect();
        Ok(Qcow2Device {
            file,
            size,
            cluster_bits,
            l1,
            l2_cache: ChunkCache::new(META_CACHE_SLOTS),
            cluster_cache: ChunkCache::new(CHUNK_CACHE_SLOTS),
            files,
            backing: backing_dev,
            damage,
        })
    }

    /// Cluster `idx` from the base disk (zeros without a base or beyond its end).
    fn backing_cluster(&self, idx: u64) -> io::Result<Vec<u8>> {
        let Some(b) = &self.backing else {
            return Ok(Vec::new());
        };
        let cluster = 1u64 << self.cluster_bits;
        let start = idx.saturating_mul(cluster);
        if start >= b.size() {
            return Ok(Vec::new());
        }
        let len = cluster.min(b.size() - start);
        let mut v = vec![0u8; len as usize];
        pread_exact(b, start, &mut v)?;
        Ok(v)
    }

    pub fn files(&self) -> Vec<PathBuf> {
        self.files.clone()
    }

    fn load(&self, idx: u64) -> io::Result<Vec<u8>> {
        let cluster = 1u64 << self.cluster_bits;
        let l2_entries = cluster / 8;
        let l1i = idx / l2_entries;
        let l2i = idx % l2_entries;
        // Missing L1 entry (truncated table): treated as not allocated.
        let l1e = self
            .l1
            .get(usize::try_from(l1i).unwrap_or(usize::MAX))
            .copied()
            .unwrap_or(0);
        let l2_off = l1e & OFFSET_MASK;
        if l2_off == 0 {
            return self.backing_cluster(idx);
        }
        let l2 = self
            .l2_cache
            .get_or(l1i, || pread_vec(&self.file, l2_off, cluster, 1 << 22))?;
        let e = be64(&l2, (l2i * 8) as usize).ok_or_else(|| invalid("L2 table too short"))?;
        if e & (1 << 62) != 0 {
            let x = 62 - (self.cluster_bits - 8);
            let off = e & ((1u64 << x) - 1);
            let sectors = ((e >> x) & ((1u64 << (self.cluster_bits - 8)) - 1)) + 1;
            let len = (sectors * 512).saturating_sub(off & 511);
            let mut data = vec![0u8; len as usize];
            let n = pread(&self.file, off, &mut data)?; // last cluster may end at the end of the file
            data.truncate(n);
            let out = inflate_raw(&data, cluster as usize)?;
            // A cluster that decompresses short would otherwise be padded with zeros unnoticed.
            let want = cluster.min(self.size.saturating_sub(idx.saturating_mul(cluster)));
            if (out.len() as u64) < want {
                return Err(invalid(format!(
                    "compressed cluster {idx} decompressed to {} of {want} bytes",
                    out.len()
                )));
            }
            return Ok(out);
        }
        if e & 1 != 0 {
            return Ok(Vec::new()); // zero cluster (v3): reads zeros, even over a base disk
        }
        let off = e & OFFSET_MASK;
        if off == 0 {
            return self.backing_cluster(idx); // not allocated: content of the base disk
        }
        let mut v = vec![0u8; cluster as usize];
        pread_exact(&self.file, off, &mut v)?;
        Ok(v)
    }
}

impl BlockDevice for Qcow2Device {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        read_chunked(
            self.size,
            1 << self.cluster_bits,
            offset,
            buf,
            Some(&self.damage),
            |i| self.cluster_cache.get_or(i, || self.load(i)),
        )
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
        w.extend(self.file.warnings());
        if let Some(b) = &self.backing {
            w.extend(b.warnings());
        }
        w
    }
}
