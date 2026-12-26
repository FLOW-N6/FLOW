//! UDF 1.02–2.60 (DVD, Blu-ray, packet writing, hard disks) read-only, following ECMA-167
//! 3rd edition (volume and file structure) and the OSTA UDF specifications 1.02, 1.50, 2.01,
//! 2.50 and 2.60 (partition maps, VAT, sparing, metadata partition, CS0 names).
//!
//! Supported: volume recognition sequence (NSR02/NSR03), anchor at sector 256/512 or
//! N-256/N-1 with sector size 512/1024/2048/4096, main and reserve VDS, partition maps type 1,
//! sparable (sparing table), virtual (VAT 1.50 and 2.0x) and metadata (file, on errors the
//! mirror), ICB strategies 4 and 4096, file entry and extended file entry, short/long/extended
//! allocation descriptors, data in the ICB, allocation extent descriptors, unrecorded
//! extents as zeros. Named streams (stream directory of the EFE) are not returned.
//!
//! Deleted files (ADR 0026): FIDs with the "deleted" characteristic whose ICB still points to a
//! valid file entry (tag checksum and CRC, matching unique ID, not allocated by a live file)
//! appear as `[deleted]/deleted/<path>`; contents of deleted directories
//! likewise. On VAT media (CD-R/DVD-R, packet writing) earlier VATs are read via the
//! reference chain "Previous VAT ICB"; files that only occur there or had different
//! content there appear as `[deleted]/vat-<block of the VAT>/<path>`.
//!
//! Unallocated space ([`FileSystem::unallocated`], ADR 0028): from the partition header
//! descriptor of every physical partition (ECMA-167 4/14.3) the unallocated space bitmap and
//! the freed space bitmap (space bitmap descriptor 4/14.12, bit 1 = free) or the unallocated/
//! freed space table (unallocated space entry 4/14.11, extents including allocation extent
//! descriptors). Freed blocks count like unallocated ones. Sparable partitions are
//! mapped via the sparing table. With a metadata partition (UDF 2.50+) the bitmap of the
//! physical partition applies: the metadata file is allocated there as a whole, free blocks in it
//! (metadata bitmap file) are not reported. `None` if the volume has a virtual
//! partition (VAT, write-once media: there is no allocation information, everything
//! written stays), if no partition carries free space information
//! (mastered, read-only volumes), or if a referenced descriptor is not valid.

mod desc;
#[cfg(test)]
mod tests;
mod volume;

use super::util::{
    Damage, Index, MAX_DEPTH, MAX_META_READ, Run, RunList, RunReader, allocated_bytes, check_count,
    check_size, component, gaps, join, le16, le32, le64, path_name, sub, u8_at, with_lost,
};
use super::{FileSystem, FreeSpace};
use crate::{BlockDevice, Entry, ImageError, ReadSeek, Result};
use desc::*;
use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::sync::Arc;
use volume::{Chunk, Map, Volume};

const FMT: &str = "udf";

/// File types in the ICB tag (ECMA-167 4/14.6.6, UDF 2.3.5.2).
const FT_DIR: u8 = 4;
const FT_FILE: u8 = 5;
const FT_REALTIME: u8 = 249;
const FT_VAT20: u8 = 248;
const FT_META: u8 = 250;
const FT_META_MIRROR: u8 = 251;

/// FID characteristics (ECMA-167 4/14.4.3).
const FID_DELETED: u8 = 0x04;
const FID_PARENT: u8 = 0x08;

/// Limits against broken or hostile structures.
const MAX_ICB_CHAIN: usize = 1024;
const MAX_AEDS: usize = 1 << 20;
const MAX_ADS: usize = 1 << 24;
/// The VAT is searched for this many sectors before the end.
const MAX_VAT_SEARCH: u64 = 256;
/// Maximum number of earlier VATs that are read.
const MAX_VAT_HISTORY: usize = 16;
/// Maximum number of candidates (deleted FIDs incl. contents of deleted directories).
const MAX_DELETED: usize = 200_000;

/// Recognises UDF by the volume recognition sequence and opens it. On a bridge disc with a broken
/// UDF the ISO 9660 reader takes over ([`super::optical`]).
pub(crate) fn probe(
    dev: &Arc<dyn BlockDevice>,
    head: &[u8],
) -> Result<Option<Box<dyn FileSystem>>> {
    if !scan_vrs(head) {
        return Ok(None);
    }
    Ok(Some(Box::new(Udf::open(dev.clone())?)))
}

/// Location of a file: state (0 = current, otherwise an earlier VAT) and block of the file entry.
#[derive(Debug, Clone, Copy)]
struct Loc {
    view: u16,
    fe: Lba,
}

pub(crate) struct Udf {
    dev: Arc<dyn BlockDevice>,
    vol: Volume,
    /// Virtual allocation tables: index 0 current, then earlier ones (with the block of the VAT ICB).
    vats: Vec<(u32, Vec<u32>)>,
    index: Index<Loc>,
    /// Unreadable directories skipped during the walk (for `warnings()`).
    skipped_dirs: usize,
    /// Directory entries skipped because their file entry is unreadable (for `warnings()`).
    skipped_entries: usize,
    /// Damaged parts of directories (ADR 0065).
    damage: Damage,
}

/// A (extended) file entry that was read.
struct Fe {
    raw: Vec<u8>,
    at: Lba,
    /// Device offset of the block of the file entry.
    abs: u64,
    efe: bool,
}

impl Fe {
    fn file_type(&self) -> u8 {
        u8_at(&self.raw, 27)
    }
    fn strategy(&self) -> u16 {
        le16(&self.raw, 20)
    }
    fn ad_type(&self) -> u16 {
        le16(&self.raw, 34) & 7
    }
    fn size(&self) -> u64 {
        le64(&self.raw, 56)
    }
    fn unique_id(&self) -> u64 {
        le64(&self.raw, if self.efe { 200 } else { 160 })
    }
    /// (start, length) of the area of the allocation descriptors.
    fn ad_area(&self) -> Result<(usize, usize)> {
        let (hdr, lea, lad) = if self.efe {
            (216, 208, 212)
        } else {
            (176, 168, 172)
        };
        let start = hdr + le32(&self.raw, lea) as usize;
        let len = le32(&self.raw, lad) as usize;
        match start.checked_add(len) {
            Some(end) if end <= self.raw.len() => Ok((start, len)),
            _ => Err(ImageError::corrupt(
                FMT,
                format!(
                    "allocation descriptors outside the file entry {}",
                    self.at.lbn
                ),
            )),
        }
    }
    fn entry(&self, path: String) -> Entry {
        let mut e = Entry::new(path, self.size());
        self.fill(&mut e);
        e
    }
    fn fill(&self, e: &mut Entry) {
        let r = &self.raw;
        let (a, m, c) = if self.efe {
            (80, 92, 116)
        } else {
            (72, 84, 96)
        };
        e.atime = timestamp(r, a);
        e.mtime = timestamp(r, m);
        e.ctime = timestamp(r, c);
        if self.efe {
            e.btime = timestamp(r, 104);
        }
        // Time zone "not specified": local time (ADR 0088).
        let local = [
            (a, crate::LOCAL_ATIME),
            (m, crate::LOCAL_MTIME),
            (c, crate::LOCAL_CTIME),
            (104, crate::LOCAL_BTIME),
        ]
        .iter()
        .filter(|(off, _)| zone_unknown(r, *off))
        .fold(0, |all, (_, bit)| all | bit);
        e.local_times = local & e.present_times();
        e.inode = Some(if self.at.part == 0 {
            self.at.lbn.to_string()
        } else {
            format!("{}:{}", self.at.part, self.at.lbn)
        });
    }
}

/// Content of a file: data in the ICB or runs on the device.
enum Content {
    Embedded { data: Vec<u8>, abs: u64 },
    Runs(Vec<Run>),
}

/// File identifier descriptor (ECMA-167 4/14.4).
struct Fid {
    chars: u8,
    icb: Lba,
    icb_len: u32,
    /// UDF unique ID from the implementation use of the ICB (UDF 2.3.4.3), 0 = unknown.
    uid: u32,
    name: Option<String>,
}

/// The entries of a directory and the offsets at which broken areas start.
fn parse_fids(buf: &[u8]) -> (Vec<Fid>, Vec<usize>) {
    let mut out = Vec::new();
    let mut broken = Vec::new();
    let mut ok = true;
    let mut off = 0usize;
    while off + 38 <= buf.len() {
        let d = &buf[off..];
        if tag_id(d) != TAG_FID || !tag_checksum_ok(d) {
            // broken entry: resume at the next 4-byte boundary
            if std::mem::take(&mut ok) {
                broken.push(off);
            }
            off += 4;
            continue;
        }
        ok = true;
        let l_fi = u8_at(d, 19) as usize;
        let l_iu = le16(d, 36) as usize;
        let body = 38 + l_iu + l_fi;
        if body > d.len() {
            broken.push(off);
            break;
        }
        let (icb_len, icb) = long_ad(d, 20);
        out.push(Fid {
            chars: u8_at(d, 18),
            icb,
            icb_len,
            uid: le32(d, 32),
            name: file_name(sub(d, 38 + l_iu, l_fi)),
        });
        off += (body + 3) & !3;
    }
    (out, broken)
}

/// Result of a tree walk.
#[derive(Default)]
struct WalkOut {
    files: Vec<(Entry, Loc)>,
    /// Blocks of all live file entries (files and directories).
    live: HashSet<Lba>,
    /// Deleted FIDs: (path, ICB, unique ID).
    deleted: Vec<(String, Lba, u32)>,
    /// Skipped, unreadable directories.
    skipped: usize,
    /// Skipped directory entries whose file entry is unreadable.
    skipped_entries: usize,
}

impl Udf {
    pub(crate) fn open(dev: Arc<dyn BlockDevice>) -> Result<Udf> {
        let vol = Volume::open(dev.as_ref())?;
        let mut udf = Udf {
            dev,
            vol,
            vats: Vec::new(),
            index: Index::new(Vec::new()),
            skipped_dirs: 0,
            skipped_entries: 0,
            damage: Damage::default(),
        };
        udf.load_meta()?;
        udf.load_vats()?;
        let fsd = udf.read_desc(udf.vat(0), udf.vol.fsd, &[TAG_FSD], false)?;
        let (_, root) = long_ad(&fsd, 400);
        let mut cur = udf.walk(0, root, true)?;
        udf.skipped_dirs = cur.skipped;
        udf.skipped_entries = cur.skipped_entries;
        let mut items = std::mem::take(&mut cur.files);
        let deleted = udf.deleted_files(&cur)?;
        if udf.vats.len() > 1 {
            let current: HashMap<String, (u64, Option<u64>)> = items
                .iter()
                .map(|(e, l)| (e.path.clone(), (e.size, udf.first_offset(l))))
                .collect();
            items.extend(udf.vat_history(root, &current)?);
        }
        items.extend(deleted);
        check_count(items.len(), FMT)?;
        udf.index = Index::new(items);
        Ok(udf)
    }

    fn vat(&self, view: usize) -> Option<&[u32]> {
        self.vats.get(view).map(|(_, v)| v.as_slice())
    }

    /// Reads a logical block; also returns the device offset of its start.
    fn read_block(&self, v: Option<&[u32]>, a: Lba, alt: bool) -> Result<(Vec<u8>, u64)> {
        let mut chunks = Vec::new();
        self.vol.map(a, self.vol.lbs, v, alt, &mut chunks)?;
        let mut buf = vec![0u8; self.vol.lbs as usize];
        let mut pos = 0usize;
        for c in &chunks {
            let n = c.len as usize;
            let dst = buf
                .get_mut(pos..pos + n)
                .ok_or_else(|| ImageError::corrupt(FMT, "block length"))?;
            self.dev.read_exact_at(c.abs, dst)?;
            pos += n;
        }
        let abs = chunks.first().map_or(0, |c| c.abs);
        Ok((buf, abs))
    }

    /// Reads and checks a descriptor; in the metadata partition from the mirror if needed.
    fn read_desc_at(
        &self,
        v: Option<&[u32]>,
        a: Lba,
        ids: &[u16],
        strict: bool,
    ) -> Result<(Vec<u8>, u64)> {
        let mut err = None;
        for alt in [false, true] {
            if alt && !self.vol.has_mirror(a.part) {
                break;
            }
            match self.read_block(v, a, alt) {
                Ok((d, abs)) if tag_ok(&d, ids, a.lbn, strict) => return Ok((d, abs)),
                Ok(_) => {
                    err = Some(ImageError::corrupt(
                        FMT,
                        format!(
                            "no valid descriptor {ids:?} at block {} (partition {})",
                            a.lbn, a.part
                        ),
                    ))
                }
                Err(e) => err = Some(e),
            }
        }
        Err(err.unwrap_or_else(|| ImageError::corrupt(FMT, "descriptor not readable")))
    }

    fn read_desc(&self, v: Option<&[u32]>, a: Lba, ids: &[u16], strict: bool) -> Result<Vec<u8>> {
        Ok(self.read_desc_at(v, a, ids, strict)?.0)
    }

    /// Reads exactly the file entry at `a` (without the ICB chain).
    fn read_fe_direct(&self, v: Option<&[u32]>, a: Lba, strict: bool) -> Result<Fe> {
        let (raw, abs) = self.read_desc_at(v, a, &[TAG_FE, TAG_EFE], strict)?;
        let efe = tag_id(&raw) == TAG_EFE;
        Ok(Fe {
            raw,
            at: a,
            abs,
            efe,
        })
    }

    /// Reads the current file entry of an ICB; with strategy 4096 the chain of
    /// indirect entries is followed (UDF 2.3.5.1).
    fn read_fe(&self, v: Option<&[u32]>, icb: Lba, strict: bool) -> Result<Fe> {
        let mut cur = icb;
        let mut best: Option<Fe> = None;
        let mut seen = HashSet::new();
        for _ in 0..MAX_ICB_CHAIN {
            if !seen.insert(cur) {
                break;
            }
            let (d, abs) =
                match self.read_desc_at(v, cur, &[TAG_FE, TAG_EFE, TAG_IE, TAG_TE], strict) {
                    Ok(x) => x,
                    Err(e) if best.is_none() => return Err(e),
                    Err(_) => break,
                };
            match tag_id(&d) {
                TAG_FE | TAG_EFE => {
                    let fe = Fe {
                        efe: tag_id(&d) == TAG_EFE,
                        raw: d,
                        at: cur,
                        abs,
                    };
                    let chained = fe.strategy() == 4096;
                    best = Some(fe);
                    if !chained {
                        break;
                    }
                    let Some(lbn) = cur.lbn.checked_add(1) else {
                        break;
                    };
                    let next = Lba { lbn, ..cur };
                    match self.read_desc(v, next, &[TAG_IE], strict) {
                        Ok(ie) => cur = long_ad(&ie, 36).1,
                        Err(_) => break,
                    }
                }
                TAG_IE => cur = long_ad(&d, 36).1,
                _ => break,
            }
        }
        best.ok_or_else(|| ImageError::corrupt(FMT, format!("ICB {} without file entry", icb.lbn)))
    }

    /// Content of a file from the allocation descriptors of the file entry.
    fn content(&self, v: Option<&[u32]>, fe: &Fe) -> Result<Content> {
        let size = fe.size();
        check_size(size, FMT)?;
        let (start, len) = fe.ad_area()?;
        let area = &fe.raw[start..start + len];
        let t = fe.ad_type();
        if t == 3 {
            if size > len as u64 {
                return Err(ImageError::corrupt(
                    FMT,
                    "data in the ICB shorter than the file",
                ));
            }
            return Ok(Content::Embedded {
                data: area[..size as usize].to_vec(),
                abs: fe.abs + start as u64,
            });
        }
        let adsz = ad_size(t).ok_or_else(|| {
            ImageError::Unsupported(format!("UDF: allocation descriptor type {t}"))
        })?;
        let mut rl = RunList::new();
        let mut logical = 0u64;
        let mut buf = area.to_vec();
        let mut chunks: Vec<Chunk> = Vec::new();
        let mut seen = HashSet::new();
        let mut count = 0usize;
        loop {
            let mut off = 0usize;
            let mut next = None;
            while off + adsz <= buf.len() {
                let (lr, a) = read_ad(&buf, off, t, fe.at.part);
                off += adsz;
                let len = (lr & 0x3FFF_FFFF) as u64;
                if len == 0 {
                    break;
                }
                count += 1;
                if count > MAX_ADS {
                    return Err(ImageError::corrupt(FMT, "too many allocation descriptors"));
                }
                match lr >> 30 {
                    0 => {
                        chunks.clear();
                        self.vol.map(a, len, v, false, &mut chunks)?;
                        for c in &chunks {
                            rl.push(logical, c.len, Some(c.abs));
                            logical = logical.saturating_add(c.len);
                        }
                    }
                    1 | 2 => {
                        rl.push(logical, len, None);
                        logical = logical.saturating_add(len);
                    }
                    _ => {
                        next = Some(a);
                        break;
                    }
                }
                if logical > size.saturating_add(1 << 32) {
                    // Extents far beyond the end of the file: ignore the rest
                    break;
                }
            }
            let Some(a) = next else { break };
            if seen.len() >= MAX_AEDS || !seen.insert(a) {
                return Err(ImageError::corrupt(FMT, "chain of allocation extents"));
            }
            let d = self.read_desc(v, a, &[TAG_AED], false)?;
            let l = le32(&d, 20) as usize;
            buf = sub(&d, 24, l.min(d.len().saturating_sub(24))).to_vec();
        }
        Ok(Content::Runs(rl.finish(size)))
    }

    /// Reads the whole content of a metadata file (directory, VAT) into memory.
    fn read_all(&self, v: Option<&[u32]>, fe: &Fe) -> Result<Vec<u8>> {
        match self.content(v, fe)? {
            Content::Embedded { data, .. } => Ok(data),
            Content::Runs(runs) => {
                // Holes at the end are not read.
                let end = runs
                    .iter()
                    .rev()
                    .find(|r| r.phys.is_some())
                    .map_or(0, |r| r.logical.saturating_add(r.len));
                if end > MAX_META_READ as u64 || end > self.dev.size() {
                    return Err(ImageError::corrupt(FMT, "metadata file too large"));
                }
                let r = RunReader::new(self.dev.clone(), runs, end);
                let mut buf = vec![0u8; end as usize];
                r.read_exact_at(0, &mut buf)?;
                Ok(buf)
            }
        }
    }

    /// Metadata partition (UDF 2.50+): read the metadata file and mirror.
    fn load_meta(&mut self) -> Result<()> {
        let locs: Vec<(usize, u32, u32)> = self
            .vol
            .meta
            .iter()
            .map(|m| (m.map, m.file, m.mirror))
            .collect();
        for (map, file, mirror) in locs {
            let Some(under) = self.vol.under(map) else {
                continue;
            };
            let load = |lbn: u32, ft: u8| -> Option<Vec<Run>> {
                let a = Lba {
                    part: under as u16,
                    lbn,
                };
                let fe = self.read_fe_direct(None, a, false).ok()?;
                if fe.file_type() != ft {
                    return None;
                }
                match self.content(None, &fe).ok()? {
                    Content::Runs(r) => Some(r),
                    Content::Embedded { .. } => None,
                }
            };
            let main = load(file, FT_META);
            let mir = if mirror != file {
                load(mirror, FT_META_MIRROR)
            } else {
                None
            };
            if main.is_none() && mir.is_none() {
                return Err(ImageError::corrupt(
                    FMT,
                    "metadata file and mirror not readable",
                ));
            }
            self.vol.set_meta(map, main, mir);
        }
        Ok(())
    }

    /// Reads a VAT ICB (UDF 2.2.10 or 1.50 2.3.10) in the physical partition space:
    /// (table, earlier VAT ICB block).
    fn parse_vat(&self, a: Lba) -> Option<(Vec<u32>, Option<u32>)> {
        let fe = self.read_fe_direct(None, a, false).ok()?;
        let ft = fe.file_type();
        if ft != FT_VAT20 && ft != 0 {
            return None;
        }
        let c = self.read_all(None, &fe).ok()?;
        let (table, prev) = if ft == FT_VAT20 {
            let hl = le16(&c, 0) as usize;
            if hl < 152 || hl > c.len() {
                return None;
            }
            (&c[hl..], le32(&c, 132))
        } else {
            let n = c.len().checked_sub(36)?;
            if sub(&c, n + 1, 22) != b"*UDF Virtual Alloc Tbl" {
                return None;
            }
            (&c[..n], le32(&c, c.len() - 4))
        };
        let vat = table
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| u32::from_le_bytes(*b))
            .collect();
        Some((vat, (prev != u32::MAX).then_some(prev)))
    }

    /// Searches for the current VAT at the end of the medium and follows the chain of earlier VATs.
    fn load_vats(&mut self) -> Result<()> {
        let Some((_, under)) = self.vol.virtual_map() else {
            return Ok(());
        };
        let Some((start, blocks)) = self.vol.phys_blocks(under) else {
            return Err(ImageError::corrupt(
                FMT,
                "virtual partition without partition",
            ));
        };
        let (ss, lbs) = (self.vol.ss, self.vol.lbs);
        let last = (self.dev.size() / ss).saturating_sub(1);
        let mut found = None;
        for k in 0..MAX_VAT_SEARCH {
            let Some(byte) = last.checked_sub(k).and_then(|s| s.checked_mul(ss)) else {
                break;
            };
            if byte < start || !(byte - start).is_multiple_of(lbs) {
                continue;
            }
            let lbn = (byte - start) / lbs;
            if lbn >= blocks || lbn > u32::MAX as u64 {
                continue;
            }
            let a = Lba {
                part: under as u16,
                lbn: lbn as u32,
            };
            if let Some(v) = self.parse_vat(a) {
                found = Some((a.lbn, v));
                break;
            }
        }
        let (lbn, (vat, mut prev)) =
            found.ok_or_else(|| ImageError::corrupt(FMT, "virtual allocation table not found"))?;
        self.vats.push((lbn, vat));
        let mut seen: HashSet<u32> = HashSet::from([lbn]);
        while let Some(p) = prev {
            if self.vats.len() > MAX_VAT_HISTORY {
                break;
            }
            // Reference as a block in the physical partition space, otherwise as a virtual block.
            let mut cands = vec![p];
            if let Some(&q) = self.vat(0).and_then(|v| v.get(p as usize)) {
                cands.push(q);
            }
            let Some((l, (v, pp))) = cands.into_iter().find_map(|l| {
                if seen.contains(&l) {
                    return None;
                }
                self.parse_vat(Lba {
                    part: under as u16,
                    lbn: l,
                })
                .map(|x| (l, x))
            }) else {
                break;
            };
            seen.insert(l);
            self.vats.push((l, v));
            prev = pp;
        }
        Ok(())
    }

    /// Walks the directory tree from `root` in state `view`.
    fn walk(&self, view: usize, root: Lba, collect_deleted: bool) -> Result<WalkOut> {
        let v = self.vat(view);
        let mut out = WalkOut::default();
        let mut stack = vec![(root, String::new(), 0usize)];
        let mut dirs = HashSet::new();
        while let Some((icb, path, depth)) = stack.pop() {
            let is_root = depth == 0;
            let fe = match self.read_fe(v, icb, false) {
                Ok(f) => f,
                Err(e) if is_root => return Err(e),
                Err(_) => {
                    out.skipped += 1;
                    continue;
                }
            };
            if fe.file_type() != FT_DIR {
                if is_root {
                    return Err(ImageError::corrupt(FMT, "root is not a directory"));
                }
                continue;
            }
            if !dirs.insert(fe.at) {
                continue;
            }
            out.live.insert(fe.at);
            let data = match self.read_all(v, &fe) {
                Ok(d) => d,
                Err(e) if is_root => return Err(e),
                Err(_) => {
                    out.skipped += 1;
                    continue;
                }
            };
            let (fids, broken) = parse_fids(&data);
            // Earlier states share most directories with the current one: noted once.
            if view == 0 {
                for off in broken {
                    self.damage.note(
                        "directory area not readable, files or directories may be missing",
                        || format!("/{path} (byte {off})"),
                    );
                }
                if (data.len() as u64) < fe.size() {
                    self.damage.note(
                        "directory shorter than its size, files or directories may be missing",
                        || format!("/{path}: {} of {} bytes", data.len(), fe.size()),
                    );
                }
            }
            for fid in fids {
                if fid.chars & FID_PARENT != 0 {
                    continue;
                }
                if view == 0 && fid.name.is_none() && fid.chars & FID_DELETED == 0 {
                    self.damage.note(
                        "directory entry without a readable name, not listed",
                        || format!("/{path} (file entry at block {})", fid.icb.lbn),
                    );
                }
                let Some(name) = fid.name.and_then(path_name) else {
                    continue;
                };
                let p = join(&path, &name);
                if fid.chars & FID_DELETED != 0 {
                    if collect_deleted && fid.icb_len & 0x3FFF_FFFF != 0 {
                        out.deleted.push((p, fid.icb, fid.uid));
                    }
                    continue;
                }
                let Ok(child) = self.read_fe(v, fid.icb, false) else {
                    // Counted: a file (or a whole directory) is missing from the list.
                    out.skipped_entries += 1;
                    continue;
                };
                match child.file_type() {
                    FT_DIR if depth + 1 < MAX_DEPTH => stack.push((fid.icb, p, depth + 1)),
                    FT_FILE | FT_REALTIME => {
                        out.live.insert(child.at);
                        out.files.push((
                            child.entry(p),
                            Loc {
                                view: view as u16,
                                fe: child.at,
                            },
                        ));
                        check_count(out.files.len(), FMT)?;
                    }
                    _ => {}
                }
            }
        }
        Ok(out)
    }

    /// Deleted FIDs with a still valid file entry (current state only).
    fn deleted_files(&self, cur: &WalkOut) -> Result<Vec<(Entry, Loc)>> {
        let v = self.vat(0);
        let mut queue: Vec<(String, Lba, u32, usize)> = cur
            .deleted
            .iter()
            .map(|(p, a, u)| (p.clone(), *a, *u, 1))
            .collect();
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        let mut budget = MAX_DELETED;
        while let Some((path, icb, uid, depth)) = queue.pop() {
            budget = budget.saturating_sub(1);
            if budget == 0 {
                break;
            }
            // Deleted entries require a valid CRC (no false positives from garbage).
            let Ok(fe) = self.read_fe(v, icb, true) else {
                continue;
            };
            // Unique ID in the FID and in the file entry must match (block reallocated?).
            if cur.live.contains(&fe.at)
                || (uid != 0 && fe.unique_id() as u32 != uid)
                || !seen.insert(fe.at)
            {
                continue;
            }
            match fe.file_type() {
                FT_FILE | FT_REALTIME => {
                    let mut e = Entry::deleted("deleted", &path, fe.size());
                    fe.fill(&mut e);
                    out.push((e, Loc { view: 0, fe: fe.at }));
                    check_count(out.len(), FMT)?;
                }
                FT_DIR if depth < MAX_DEPTH => {
                    let Ok(data) = self.read_all(v, &fe) else {
                        continue;
                    };
                    for fid in parse_fids(&data).0 {
                        if fid.chars & FID_PARENT != 0 || fid.icb_len & 0x3FFF_FFFF == 0 {
                            continue;
                        }
                        if let Some(name) = fid.name.and_then(component) {
                            queue.push((join(&path, &name), fid.icb, fid.uid, depth + 1));
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(out)
    }

    /// First data area (device offset) and size of a file, for comparisons.
    fn first_offset(&self, loc: &Loc) -> Option<u64> {
        let v = self.vat(loc.view as usize);
        let fe = self.read_fe_direct(v, loc.fe, false).ok()?;
        if fe.size() == 0 {
            return None;
        }
        match self.content(v, &fe).ok()? {
            Content::Embedded { abs, .. } => Some(abs),
            Content::Runs(r) => r.iter().find_map(|r| r.phys),
        }
    }

    /// Files from earlier VATs that are missing from the current state or look different.
    fn vat_history(
        &self,
        root: Lba,
        current: &HashMap<String, (u64, Option<u64>)>,
    ) -> Result<Vec<(Entry, Loc)>> {
        let mut out = Vec::new();
        let mut seen: HashSet<(String, u64, Option<u64>)> = HashSet::new();
        for view in 1..self.vats.len() {
            let Ok(w) = self.walk(view, root, false) else {
                continue;
            };
            let state = format!("vat-{}", self.vats[view].0);
            for (e, loc) in w.files {
                let off = self.first_offset(&loc);
                if current.get(&e.path) == Some(&(e.size, off))
                    || !seen.insert((e.path.clone(), e.size, off))
                {
                    continue;
                }
                let mut d = Entry::deleted(&state, &e.path, e.size);
                d.mtime = e.mtime;
                d.atime = e.atime;
                d.ctime = e.ctime;
                d.btime = e.btime;
                d.local_times = e.local_times;
                d.inode = e.inode;
                out.push((d, loc));
                check_count(out.len(), FMT)?;
            }
        }
        Ok(out)
    }

    /// Reads `len` bytes from block `a` (via sparing), at most `max`.
    fn read_extent(&self, a: Lba, len: u64, max: u64) -> Option<Vec<u8>> {
        if len == 0 || len > max || len > MAX_META_READ as u64 || len > self.dev.size() {
            return None;
        }
        let mut chunks = Vec::new();
        self.vol.map(a, len, None, false, &mut chunks).ok()?;
        let mut buf = vec![0u8; usize::try_from(len).ok()?];
        let mut pos = 0usize;
        for c in &chunks {
            let n = usize::try_from(c.len).ok()?;
            self.dev
                .read_exact_at(c.abs, buf.get_mut(pos..pos.checked_add(n)?)?)
                .ok()?;
            pos += n;
        }
        Some(buf)
    }

    /// Free extents (block, count) from a space bitmap descriptor of partition `part`
    /// with `blocks` blocks; `None` if the descriptor is not valid or too short.
    fn space_bitmap(&self, part: u16, pos: u32, len: u64, blocks: u64) -> Option<Vec<(u64, u64)>> {
        let lbs = self.vol.lbs;
        let max = (blocks / 8).saturating_add(24 + 2 * lbs);
        let d = self.read_extent(Lba { part, lbn: pos }, len, max)?;
        if !tag_ok(&d, &[TAG_SBD], pos, false) {
            return None;
        }
        let bits = u64::from(le32(&d, 16));
        let bytes = u64::from(le32(&d, 20));
        let map = sub(&d, 24, usize::try_from(bytes).ok()?);
        if bits > blocks || bits.div_ceil(8) > bytes || (map.len() as u64) < bits.div_ceil(8) {
            return None;
        }
        let mut out = Vec::new();
        let mut start: Option<u64> = None;
        for i in 0..bits {
            let free = map[(i / 8) as usize] & (1 << (i % 8)) != 0;
            match (free, start) {
                (true, None) => start = Some(i),
                (false, Some(s)) => {
                    out.push((s, i - s));
                    start = None;
                }
                _ => {}
            }
        }
        if let Some(s) = start {
            out.push((s, bits - s));
        }
        Some(out)
    }

    /// Free extents (block, count) from an unallocated space entry including the chain of
    /// allocation extent descriptors; `None` for invalid descriptors, references into another
    /// partition, or extents outside the partition.
    fn space_table(&self, part: u16, pos: u32, blocks: u64) -> Option<Vec<(u64, u64)>> {
        let lbs = self.vol.lbs;
        let at = Lba { part, lbn: pos };
        let d = self.read_extent(at, lbs, lbs)?;
        if !tag_ok(&d, &[TAG_USE], pos, false) {
            return None;
        }
        let t = le16(&d, 34) & 7;
        let adsz = ad_size(t)?;
        let mut buf = sub(
            &d,
            40,
            (le32(&d, 36) as usize).min(d.len().saturating_sub(40)),
        )
        .to_vec();
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        loop {
            let mut next = None;
            for ad in buf.chunks_exact(adsz) {
                let (lr, a) = read_ad(ad, 0, t, part);
                let len = u64::from(lr & 0x3FFF_FFFF);
                if len == 0 {
                    break;
                }
                if a.part != part {
                    return None;
                }
                if lr >> 30 == 3 {
                    next = Some(a);
                    break;
                }
                let n = len.div_ceil(lbs);
                if u64::from(a.lbn) + n > blocks || out.len() >= MAX_ADS {
                    return None;
                }
                out.push((u64::from(a.lbn), n));
            }
            let Some(a) = next else { break };
            if seen.len() >= MAX_AEDS || !seen.insert(a) {
                return None;
            }
            let d = self.read_extent(a, lbs, lbs)?;
            if !tag_ok(&d, &[TAG_AED], a.lbn, false) {
                return None;
            }
            buf = sub(
                &d,
                24,
                (le32(&d, 20) as usize).min(d.len().saturating_sub(24)),
            )
            .to_vec();
        }
        Some(out)
    }

    fn fe_of(&self, path: &str) -> Result<(Option<&[u32]>, Fe)> {
        let loc = *self.index.get(path)?;
        let v = self.vat(loc.view as usize);
        Ok((v, self.read_fe_direct(v, loc.fe, false)?))
    }
}

impl FileSystem for Udf {
    fn kind(&self) -> &'static str {
        "udf"
    }

    fn warnings(&self) -> Vec<String> {
        let mut w = Vec::new();
        if self.skipped_dirs > 0 {
            w.push(format!(
                "UDF: {} unreadable directories skipped",
                self.skipped_dirs
            ));
        }
        if self.skipped_entries > 0 {
            w.push(format!(
                "UDF: {} directory entries skipped whose file entry is not readable (files or directories missing)",
                self.skipped_entries
            ));
        }
        w.extend(self.damage.list());
        w
    }

    fn entries(&self) -> &[Entry] {
        &self.index.entries
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        let (v, fe) = self.fe_of(path)?;
        let size = fe.size();
        match self.content(v, &fe)? {
            Content::Embedded { data, .. } => Ok(Box::new(Cursor::new(data))),
            Content::Runs(runs) => {
                // Unrecorded extents are holes; what no extent covers is lost.
                let lost = gaps(&runs, size);
                let r = RunReader::new(self.dev.clone(), runs, size);
                Ok(with_lost(Box::new(r), FMT, lost))
            }
        }
    }

    fn allocated(&self, path: &str) -> Option<u64> {
        let (v, fe) = self.fe_of(path).ok()?;
        match self.content(v, &fe).ok()? {
            Content::Embedded { data, .. } => Some(data.len() as u64),
            Content::Runs(runs) => Some(allocated_bytes(&runs)),
        }
    }

    fn data_offset(&self, path: &str) -> Option<u64> {
        let loc = *self.index.get(path).ok()?;
        self.first_offset(&loc)
    }

    /// See module docs: space bitmaps or space tables of the physical partitions.
    fn unallocated(&self) -> Option<FreeSpace> {
        let lbs = self.vol.lbs;
        let block = u32::try_from(lbs).ok()?;
        if self.vol.virtual_map().is_some() {
            return None;
        }
        let mut ranges = Vec::new();
        let mut chunks: Vec<Chunk> = Vec::new();
        let mut any = false;
        for (i, m) in self.vol.maps.iter().enumerate() {
            let Map::Phys { blocks, space, .. } = m else {
                continue;
            };
            let part = u16::try_from(i).ok()?;
            for (k, &(len, pos)) in space.iter().enumerate() {
                let len = u64::from(len & 0x3FFF_FFFF);
                if len == 0 {
                    continue;
                }
                any = true;
                let extents = if k % 2 == 1 {
                    self.space_bitmap(part, pos, len, *blocks)?
                } else {
                    self.space_table(part, pos, *blocks)?
                };
                for (lbn, n) in extents {
                    let a = Lba {
                        part,
                        lbn: u32::try_from(lbn).ok()?,
                    };
                    chunks.clear();
                    self.vol
                        .map(a, n.checked_mul(lbs)?, None, false, &mut chunks)
                        .ok()?;
                    ranges.extend(chunks.iter().map(|c| (c.abs, c.len)));
                }
            }
        }
        any.then(|| FreeSpace::new(block, ranges, self.dev.size()))
    }
}
