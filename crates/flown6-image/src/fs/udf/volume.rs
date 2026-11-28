//! Volume structure: anchor, volume descriptor sequence, partition maps (type 1, virtual/VAT,
//! sparable, metadata) and the conversion of logical blocks into byte offsets on the device.

use super::FMT;
use super::desc::*;
use crate::fs::util::{Run, le16, le32, read_vec, sub, u8_at};
use crate::{BlockDevice, ImageError, Result};
use std::collections::{HashMap, HashSet};

/// Maximum number of sectors per volume descriptor sequence, or VDP jumps.
const MAX_VDS_SECTORS: u64 = 512;
const MAX_VDP_HOPS: usize = 32;
/// Maximum number of pieces when mapping an extent (protection against memory explosion).
pub(super) const MAX_CHUNKS: usize = 1 << 22;

/// A mapping of bytes of an extent onto the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Chunk {
    pub abs: u64,
    pub len: u64,
}

#[derive(Debug)]
pub(super) enum Map {
    /// Type 1 or sparable: partition start in bytes, length in blocks, sparing table.
    Phys {
        start: u64,
        blocks: u64,
        packet: u32,
        sparing: HashMap<u32, u32>,
        /// Partition header descriptor (ECMA-167 4/14.3): short_ads (length incl. type bits,
        /// block) of the unallocated space table, unallocated space bitmap, freed space table and
        /// freed space bitmap; length 0 = not present.
        space: [(u32, u32); 4],
    },
    /// Virtual partition (VAT): index of the physical map.
    Virtual { under: usize },
    /// Metadata partition (UDF 2.50+): index of the physical map, file and mirror.
    Meta {
        under: usize,
        main: Option<Vec<Run>>,
        mirror: Option<Vec<Run>>,
    },
    /// Partition without a matching partition descriptor, or unknown type.
    Missing,
}

/// Incompletely read metadata map (the files are read after setup).
pub(super) struct MetaLoc {
    pub map: usize,
    pub file: u32,
    pub mirror: u32,
}

pub(super) struct Volume {
    /// Sector size (from the anchor position) and logical block size (LVD).
    pub ss: u64,
    pub lbs: u64,
    pub maps: Vec<Map>,
    /// File set descriptor (long_ad from the LVD).
    pub fsd: Lba,
    pub meta: Vec<MetaLoc>,
}

/// Finds the anchor volume descriptor pointer: (sector size, main VDS, reserve VDS).
/// Extent (length in bytes, sector).
type Extent = (u64, u64);

fn find_anchor(dev: &dyn BlockDevice) -> Option<(u64, Extent, Extent)> {
    let size = dev.size();
    for pass in 0..2 {
        for ss in [2048u64, 512, 4096, 1024] {
            let n = size / ss;
            let locs: Vec<u64> = if pass == 0 {
                vec![256, 512]
            } else {
                vec![n.saturating_sub(256), n.saturating_sub(1)]
            };
            for loc in locs {
                if loc == 0 || loc >= n || loc > u32::MAX as u64 {
                    continue;
                }
                let Ok(d) = read_vec(dev, loc * ss, 512.min(ss as usize), FMT) else {
                    continue;
                };
                if tag_ok(&d, &[TAG_AVDP], loc as u32, false) {
                    let main = (le32(&d, 16) as u64, le32(&d, 20) as u64);
                    let res = (le32(&d, 24) as u64, le32(&d, 28) as u64);
                    return Some((ss, main, res));
                }
            }
        }
    }
    None
}

#[derive(Default)]
struct Vds {
    /// Partition descriptors per partition number: (sequence number, descriptor).
    pds: HashMap<u16, (u32, Vec<u8>)>,
    lvd: Option<(u32, Vec<u8>)>,
}

fn read_vds(dev: &dyn BlockDevice, ss: u64, ext: (u64, u64)) -> Vds {
    let mut vds = Vds::default();
    let (mut len, mut loc) = ext;
    let mut seen = HashSet::new();
    'hops: for _ in 0..MAX_VDP_HOPS {
        if !seen.insert(loc) {
            break;
        }
        let n = (len / ss).min(MAX_VDS_SECTORS);
        for i in 0..n {
            let sec = loc + i;
            let Ok(d) = read_vec(dev, sec * ss, ss as usize, FMT) else {
                break 'hops;
            };
            if !tag_checksum_ok(&d) || tag_location(&d) != sec as u32 {
                // an unknown or broken descriptor ends the sequence
                break 'hops;
            }
            let seq = le32(&d, 16);
            match tag_id(&d) {
                TAG_TD => break 'hops,
                TAG_VDP => {
                    len = le32(&d, 20) as u64;
                    loc = le32(&d, 24) as u64;
                    continue 'hops;
                }
                TAG_PD => {
                    let num = le16(&d, 22);
                    if vds.pds.get(&num).is_none_or(|(s, _)| seq >= *s) {
                        vds.pds.insert(num, (seq, d));
                    }
                }
                TAG_LVD => {
                    // Partition maps may extend beyond the sector.
                    let mtl = le32(&d, 264) as usize;
                    let need = 440usize.saturating_add(mtl).min(64 * 1024);
                    let full = if need > d.len() {
                        match read_vec(dev, sec * ss, need, FMT) {
                            Ok(f) => f,
                            Err(_) => d,
                        }
                    } else {
                        d
                    };
                    if vds.lvd.as_ref().is_none_or(|(s, _)| seq >= *s) {
                        vds.lvd = Some((seq, full));
                    }
                }
                _ => {}
            }
        }
        break;
    }
    vds
}

impl Volume {
    /// Reads the anchor and volume descriptor sequence (main, reserve if needed).
    pub(super) fn open(dev: &dyn BlockDevice) -> Result<Volume> {
        let (ss, main, reserve) = find_anchor(dev)
            .ok_or_else(|| ImageError::corrupt(FMT, "no anchor volume descriptor pointer"))?;
        let mut vds = read_vds(dev, ss, main);
        if vds.lvd.is_none() || vds.pds.is_empty() {
            let r = read_vds(dev, ss, reserve);
            if r.lvd.is_some() && !r.pds.is_empty() {
                vds = r;
            }
        }
        let Some((_, lvd)) = vds.lvd else {
            return Err(ImageError::corrupt(
                FMT,
                "no logical volume descriptor found",
            ));
        };
        let lbs = le32(&lvd, 212) as u64;
        if !lbs.is_power_of_two() || !(512..=65_536).contains(&lbs) || !lbs.is_multiple_of(ss) {
            return Err(ImageError::Unsupported(format!(
                "UDF: logical block size {lbs} with sector size {ss}"
            )));
        }
        let (_, fsd) = long_ad(&lvd, 248);
        let nmaps = le32(&lvd, 268) as usize;
        if nmaps == 0 || nmaps > 64 {
            return Err(ImageError::corrupt(FMT, format!("{nmaps} partition maps")));
        }
        let mtl = (le32(&lvd, 264) as usize).min(lvd.len().saturating_sub(440));
        let table = sub(&lvd, 440, mtl);
        let mut maps = Vec::with_capacity(nmaps);
        // (map index, partition number, type) for the second pass
        let mut pending = Vec::new();
        let mut meta = Vec::new();
        let mut off = 0usize;
        for _ in 0..nmaps {
            let typ = u8_at(table, off);
            let len = u8_at(table, off + 1) as usize;
            if len < 6 || off + len > table.len() {
                return Err(ImageError::corrupt(FMT, "partition map outside the table"));
            }
            let pm = &table[off..off + len];
            off += len;
            let phys = |num: u16| -> Map {
                match vds.pds.get(&num) {
                    Some((_, pd)) => Map::Phys {
                        start: (le32(pd, 188) as u64) * ss,
                        blocks: le32(pd, 192) as u64 * ss / lbs,
                        packet: 0,
                        sparing: HashMap::new(),
                        space: partition_space(pd),
                    },
                    None => Map::Missing,
                }
            };
            match typ {
                1 => maps.push(phys(le16(pm, 4))),
                2 if len >= 40 => {
                    let ident = sub(pm, 5, 23);
                    let num = le16(pm, 38);
                    let ident = &ident[..ident.iter().position(|&b| b == 0).unwrap_or(ident.len())];
                    match ident {
                        b"*UDF Sparable Partition" => {
                            let mut m = phys(num);
                            if let Map::Phys {
                                packet, sparing, ..
                            } = &mut m
                            {
                                *packet = le16(pm, 40) as u32;
                                *sparing = read_sparing(dev, ss, pm);
                            }
                            maps.push(m);
                        }
                        b"*UDF Virtual Partition" => {
                            pending.push((maps.len(), num));
                            maps.push(Map::Missing);
                        }
                        b"*UDF Metadata Partition" => {
                            pending.push((maps.len(), num));
                            meta.push(MetaLoc {
                                map: maps.len(),
                                file: le32(pm, 40),
                                mirror: le32(pm, 44),
                            });
                            maps.push(Map::Missing);
                        }
                        _ => maps.push(Map::Missing),
                    }
                }
                _ => maps.push(Map::Missing),
            }
        }
        // Virtual and metadata maps point to the physical map with the same partition number.
        for (i, num) in pending {
            let under = (0..maps.len())
                .find(|&j| matches!(maps[j], Map::Phys { .. }) && pm_number(table, j) == Some(num));
            let Some(under) = under else {
                continue;
            };
            maps[i] = if meta.iter().any(|m| m.map == i) {
                Map::Meta {
                    under,
                    main: None,
                    mirror: None,
                }
            } else {
                Map::Virtual { under }
            };
        }
        Ok(Volume {
            ss,
            lbs,
            maps,
            fsd,
            meta,
        })
    }

    /// Maps `len` bytes from logical block `a` to device offsets. `vat` = current
    /// virtual allocation table, `alt` = use the mirror of the metadata file.
    pub(super) fn map(
        &self,
        a: Lba,
        len: u64,
        vat: Option<&[u32]>,
        alt: bool,
        out: &mut Vec<Chunk>,
    ) -> Result<()> {
        self.map_in(a.part as usize, a.lbn as u64, len, vat, alt, out, 0)
    }

    #[allow(clippy::too_many_arguments)]
    fn map_in(
        &self,
        part: usize,
        lbn: u64,
        len: u64,
        vat: Option<&[u32]>,
        alt: bool,
        out: &mut Vec<Chunk>,
        depth: usize,
    ) -> Result<()> {
        if len == 0 {
            return Ok(());
        }
        if depth > 2 {
            return Err(ImageError::corrupt(FMT, "nested partition maps"));
        }
        let lbs = self.lbs;
        let nblocks = len.div_ceil(lbs);
        match self.maps.get(part) {
            Some(Map::Phys {
                start,
                blocks,
                packet,
                sparing,
                ..
            }) => {
                if lbn.checked_add(nblocks).is_none_or(|e| e > *blocks) {
                    return Err(ImageError::corrupt(
                        FMT,
                        format!("block {lbn}+{nblocks} outside the partition"),
                    ));
                }
                if sparing.is_empty() || *packet == 0 {
                    push(out, start + lbn * lbs, len)?;
                    return Ok(());
                }
                let pk = *packet as u64;
                let mut done = 0u64;
                while done < len {
                    let blk = lbn + done / lbs;
                    let in_pk = blk % pk;
                    let n = ((pk - in_pk) * lbs).min(len - done);
                    let abs = match u32::try_from(blk - in_pk)
                        .ok()
                        .and_then(|p| sparing.get(&p))
                    {
                        Some(&m) => (m as u64)
                            .checked_mul(self.ss)
                            .and_then(|x| x.checked_add(in_pk * lbs)),
                        None => Some(start + blk * lbs),
                    }
                    .ok_or_else(|| ImageError::corrupt(FMT, "sparing address"))?;
                    push(out, abs, n)?;
                    done += n;
                }
                Ok(())
            }
            Some(Map::Virtual { under }) => {
                let vat = vat.ok_or_else(|| ImageError::corrupt(FMT, "no VAT"))?;
                let mut done = 0u64;
                while done < len {
                    let v = lbn + done / lbs;
                    let p = usize::try_from(v)
                        .ok()
                        .and_then(|v| vat.get(v))
                        .copied()
                        .filter(|&p| p != u32::MAX)
                        .ok_or_else(|| {
                            ImageError::corrupt(FMT, format!("virtual block {v} not in the VAT"))
                        })?;
                    let n = lbs.min(len - done);
                    self.map_in(*under, p as u64, n, Some(vat), alt, out, depth + 1)?;
                    done += n;
                }
                Ok(())
            }
            Some(Map::Meta { main, mirror, .. }) => {
                let runs = match (alt, main, mirror) {
                    (true, _, Some(m)) | (_, None, Some(m)) => m,
                    (_, Some(m), _) => m,
                    _ => return Err(ImageError::corrupt(FMT, "metadata file missing")),
                };
                let mut off = lbn
                    .checked_mul(lbs)
                    .ok_or_else(|| ImageError::corrupt(FMT, "metadata offset"))?;
                let end = off
                    .checked_add(len)
                    .ok_or_else(|| ImageError::corrupt(FMT, "metadata offset"))?;
                while off < end {
                    let i = runs.partition_point(|r| r.logical <= off);
                    let r = i
                        .checked_sub(1)
                        .and_then(|i| runs.get(i))
                        .filter(|r| off < r.logical + r.len)
                        .ok_or_else(|| {
                            ImageError::corrupt(FMT, "block outside the metadata file")
                        })?;
                    let rel = off - r.logical;
                    let n = (r.len - rel).min(end - off);
                    let base = r
                        .phys
                        .ok_or_else(|| ImageError::corrupt(FMT, "hole in the metadata file"))?;
                    push(out, base + rel, n)?;
                    off += n;
                }
                Ok(())
            }
            Some(Map::Missing) | None => Err(ImageError::corrupt(
                FMT,
                format!("partition reference {part} unknown"),
            )),
        }
    }

    /// Index of the first virtual map and its physical map.
    pub(super) fn virtual_map(&self) -> Option<(usize, usize)> {
        self.maps.iter().enumerate().find_map(|(i, m)| match m {
            Map::Virtual { under } => Some((i, *under)),
            _ => None,
        })
    }

    /// Partition size in blocks of a physical map.
    pub(super) fn phys_blocks(&self, map: usize) -> Option<(u64, u64)> {
        match self.maps.get(map) {
            Some(Map::Phys { start, blocks, .. }) => Some((*start, *blocks)),
            _ => None,
        }
    }

    pub(super) fn under(&self, map: usize) -> Option<usize> {
        match self.maps.get(map) {
            Some(Map::Meta { under, .. }) | Some(Map::Virtual { under }) => Some(*under),
            _ => None,
        }
    }

    pub(super) fn has_mirror(&self, part: u16) -> bool {
        matches!(
            self.maps.get(part as usize),
            Some(Map::Meta {
                main: Some(_),
                mirror: Some(_),
                ..
            })
        )
    }

    pub(super) fn set_meta(
        &mut self,
        map: usize,
        main: Option<Vec<Run>>,
        mirror: Option<Vec<Run>>,
    ) {
        if let Some(m) = self.maps.get_mut(map)
            && let Map::Meta { under, .. } = *m
        {
            *m = Map::Meta {
                under,
                main,
                mirror,
            };
        }
    }
}

/// Reads the free space references from the partition header descriptor (partition contents
/// use from byte 56 of the partition descriptor) if the content is `+NSR02`/`+NSR03`.
fn partition_space(pd: &[u8]) -> [(u32, u32); 4] {
    let mut out = [(0, 0); 4];
    if !sub(pd, 25, 4).starts_with(b"+NSR") {
        return out;
    }
    for (slot, off) in out.iter_mut().zip([56usize, 64, 80, 88]) {
        *slot = (le32(pd, off), le32(pd, off + 4));
    }
    out
}

/// Partition number of the `idx`-th map in the table.
fn pm_number(table: &[u8], idx: usize) -> Option<u16> {
    let mut off = 0usize;
    for i in 0..=idx {
        let typ = u8_at(table, off);
        let len = u8_at(table, off + 1) as usize;
        if len < 6 {
            return None;
        }
        if i == idx {
            return Some(if typ == 1 {
                le16(table, off + 4)
            } else {
                le16(table, off + 38)
            });
        }
        off += len;
    }
    None
}

fn push(out: &mut Vec<Chunk>, abs: u64, len: u64) -> Result<()> {
    if let Some(last) = out.last_mut()
        && last.abs.checked_add(last.len) == Some(abs)
    {
        last.len += len;
        return Ok(());
    }
    if out.len() >= MAX_CHUNKS {
        return Err(ImageError::corrupt(FMT, "too many extents"));
    }
    out.push(Chunk { abs, len });
    Ok(())
}

/// Reads the first valid sparing table (UDF 2.2.12) of a sparable partition map.
fn read_sparing(dev: &dyn BlockDevice, ss: u64, pm: &[u8]) -> HashMap<u32, u32> {
    let ntables = (u8_at(pm, 42) as usize).min(4);
    let size = (le32(pm, 44) as usize).clamp(64, 1 << 20);
    for i in 0..ntables {
        let loc = le32(pm, 48 + 4 * i) as u64;
        let Ok(d) = read_vec(dev, loc * ss, size, FMT) else {
            continue;
        };
        if !tag_checksum_ok(&d)
            || tag_location(&d) != loc as u32
            || sub(&d, 17, 18) != b"*UDF Sparing Table"
        {
            continue;
        }
        let n = le16(&d, 48) as usize;
        let mut map = HashMap::new();
        for k in 0..n {
            let o = 56 + 8 * k;
            if o + 8 > d.len() {
                break;
            }
            let orig = le32(&d, o);
            if orig < 0xFFFF_FFF0 {
                map.insert(orig, le32(&d, o + 4));
            }
        }
        return map;
    }
    HashMap::new()
}
