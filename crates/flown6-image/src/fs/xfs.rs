//! XFS (read-only), following "XFS Algorithms & Data Structures" (3rd edition, xfs-documentation
//! on kernel.org, CC-BY-SA) and the man page `xfs(5)`; no code from xfsprogs or Linux.
//!
//! Supported: superblock v4 (with directories v2) and v5 (CRC, ftype, bigtime, nrext64,
//! sparse inodes; finobt/rmapbt/reflink are only tolerated), several allocation groups,
//! inode formats `local`, `extents` and `btree` (BMBT with v4 and v5 header), unwritten extents
//! and holes (read zeros), directories shortform, block, leaf and node (only the
//! data blocks below 32 GiB logical; the leaf and free indexes are not needed).
//! Checksums are not verified (forensically, reading is better than rejecting).
//!
//! Not supported: files on the realtime device (`open` → `Unsupported`, the entry
//! appears), external log (not needed), directories v1 (`Unsupported`),
//! unknown incompat features (`Unsupported`).
//!
//! Deleted files see [`deleted`] (free inodes and internal log, [`log`]).

mod deleted;
mod dir;
mod log;

use super::util::{
    Index, MAX_DEPTH, MetaWindows, RunList, RunReader, allocated_bytes, be16, be32, be64,
    check_count, check_size, join, read_vec, sub, u8_at, with_lost,
};
use super::{FileSystem, FreeSpace};
use crate::{BlockDevice, Entry, ImageError, ReadSeek, Result};
use std::collections::HashSet;
use std::io::Cursor;
use std::sync::Arc;

const FMT: &str = "xfs";
const SB_MAGIC: u32 = 0x5846_5342; // "XFSB"
const INODE_MAGIC: u16 = 0x494E; // "IN"
const BMAP_MAGIC: u32 = 0x424D_4150; // "BMAP"
const BMA3_MAGIC: u32 = 0x424D_4133; // "BMA3"

const VERSION_DIRV2: u16 = 0x2000;
const VERSION_MOREBITS: u16 = 0x8000;
const FEAT2_FTYPE: u32 = 0x200;
const INCOMPAT_FTYPE: u32 = 0x1;
const INCOMPAT_SPINODES: u32 = 0x2;
/// Known incompat bits: ftype, spinodes, meta_uuid, bigtime, needsrepair, nrext64,
/// exchange, parent, metadir, zoned. They change nothing about the data fork and directories.
const INCOMPAT_KNOWN: u32 = 0x3FF;

const FMT_LOCAL: u8 = 1;
const FMT_EXTENTS: u8 = 2;
const FMT_BTREE: u8 = 3;

const DIFLAG_REALTIME: u16 = 0x1;
const DIFLAG2_BIGTIME: u64 = 0x8;
const DIFLAG2_NREXT64: u64 = 0x10;

const S_IFMT: u16 = 0xF000;
const S_IFREG: u16 = 0x8000;
const S_IFDIR: u16 = 0x4000;

/// Bigtime counts nanoseconds from 1901-12-13 20:45:52 UTC (= Unix time −2^31).
const BIGTIME_EPOCH_OFFSET: i64 = 1 << 31;
/// At most this many extents per file (protection against broken trees).
const MAX_EXTENTS: usize = 16 << 20;
/// Highest BMBT depth (XFS allows considerably less).
const MAX_BMBT_LEVEL: u16 = 12;

/// Recognises XFS by the superblock magic and opens it.
pub(crate) fn probe(
    dev: &Arc<dyn BlockDevice>,
    head: &[u8],
) -> Result<Option<Box<dyn FileSystem>>> {
    if be32(head, 0) != SB_MAGIC {
        return Ok(None);
    }
    // Version and block size must fit, otherwise it is just a random "XFSB".
    let ver = be16(head, 100) & 0xF;
    let bs = be32(head, 4);
    if !(ver == 4 || ver == 5) || !bs.is_power_of_two() || !(512..=65536).contains(&bs) {
        return Ok(None);
    }
    Ok(Some(Box::new(Xfs::open(dev.clone(), head)?)))
}

/// Geometry from the superblock.
#[derive(Debug, Clone)]
struct Geo {
    bs: u64,
    agblocks: u64,
    agcount: u64,
    agblklog: u32,
    isize: u64,
    inopblog: u32,
    sectsize: u64,
    dirblksize: u64,
    v5: bool,
    ftype: bool,
    spinodes: bool,
    rootino: u64,
}

impl Geo {
    fn parse(sb: &[u8]) -> Result<Geo> {
        if be32(sb, 0) != SB_MAGIC {
            return Err(ImageError::corrupt(FMT, "no XFS superblock"));
        }
        let bad = |what: &str| ImageError::corrupt(FMT, format!("superblock: {what} invalid"));
        let bs = be32(sb, 4) as u64;
        let blocklog = u8_at(sb, 120) as u32;
        if !bs.is_power_of_two()
            || !(512..=65536).contains(&bs)
            || 1u64.checked_shl(blocklog) != Some(bs)
        {
            return Err(bad("block size"));
        }
        let versionnum = be16(sb, 100);
        let v5 = match versionnum & 0xF {
            4 => false,
            5 => true,
            v => {
                return Err(ImageError::Unsupported(format!(
                    "XFS superblock version {v}"
                )));
            }
        };
        if !v5 && versionnum & VERSION_DIRV2 == 0 {
            return Err(ImageError::Unsupported(
                "XFS with directory format v1 is not read".into(),
            ));
        }
        let incompat = if v5 { be32(sb, 216) } else { 0 };
        if incompat & !INCOMPAT_KNOWN != 0 {
            return Err(ImageError::Unsupported(format!(
                "XFS with unknown incompat features {:#x}",
                incompat & !INCOMPAT_KNOWN
            )));
        }
        let features2 = if versionnum & VERSION_MOREBITS != 0 {
            be32(sb, 200)
        } else {
            0
        };
        let sectsize = be16(sb, 102) as u64;
        if !sectsize.is_power_of_two() || !(512..=32768).contains(&sectsize) {
            return Err(bad("sector size"));
        }
        let isize = be16(sb, 104) as u64;
        let inodelog = u8_at(sb, 122) as u32;
        let inopblog = u8_at(sb, 123) as u32;
        if !isize.is_power_of_two()
            || !(256..=2048).contains(&isize)
            || isize > bs
            || 1u64.checked_shl(inodelog) != Some(isize)
            || Some(inopblog) != blocklog.checked_sub(inodelog)
        {
            return Err(bad("inode size"));
        }
        let agblocks = be32(sb, 84) as u64;
        let agcount = be32(sb, 88) as u64;
        let agblklog = u8_at(sb, 124) as u32;
        if agblocks == 0
            || agcount == 0
            || agblklog > 31
            || agblocks > 1u64 << agblklog
            || (agblklog > 0 && agblocks <= 1u64 << (agblklog - 1))
        {
            return Err(bad("AG geometry"));
        }
        let dirblklog = u8_at(sb, 192) as u32;
        if blocklog + dirblklog > 16 {
            return Err(bad("directory block size"));
        }
        let ftype = if v5 {
            incompat & INCOMPAT_FTYPE != 0
        } else {
            features2 & FEAT2_FTYPE != 0
        };
        Ok(Geo {
            bs,
            agblocks,
            agcount,
            agblklog,
            isize,
            inopblog,
            sectsize,
            dirblksize: bs << dirblklog,
            v5,
            ftype,
            spinodes: v5 && incompat & INCOMPAT_SPINODES != 0,
            rootino: be64(sb, 56),
        })
    }

    /// Byte offset of an AG-relative block.
    fn ag_byte(&self, agno: u64, agbno: u64) -> Option<u64> {
        if agno >= self.agcount || agbno >= self.agblocks {
            return None;
        }
        agno.checked_mul(self.agblocks)?
            .checked_add(agbno)?
            .checked_mul(self.bs)
    }

    /// Splits a file system block number (AG << agblklog | agbno).
    fn split_fsb(&self, fsb: u64) -> (u64, u64) {
        (fsb >> self.agblklog, fsb & ((1u64 << self.agblklog) - 1))
    }

    /// Byte offset of an extent if it lies entirely within one AG.
    fn extent_byte(&self, fsb: u64, len: u64) -> Option<u64> {
        let (agno, agbno) = self.split_fsb(fsb);
        if len == 0 || agbno.checked_add(len)? > self.agblocks {
            return None;
        }
        self.ag_byte(agno, agbno)
    }

    /// Byte offset of an inode.
    fn inode_byte(&self, ino: u64) -> Option<u64> {
        let shift = self.agblklog + self.inopblog;
        let agno = ino >> shift;
        let agino = ino & ((1u64 << shift) - 1);
        let agbno = agino >> self.inopblog;
        let idx = agino & ((1u64 << self.inopblog) - 1);
        self.ag_byte(agno, agbno)?.checked_add(idx * self.isize)
    }

    fn agino_to_ino(&self, agno: u64, agino: u64) -> u64 {
        agno << (self.agblklog + self.inopblog) | agino
    }
}

/// An extent of the data fork (units: file system blocks).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ext {
    off: u64,
    start: u64,
    len: u64,
    unwritten: bool,
}

/// Decodes a packed 128-bit extent (flag 1, start offset 54, start block 52, length 21).
fn parse_ext(rec: &[u8; 16]) -> Ext {
    let l0 = be64(rec, 0);
    let l1 = be64(rec, 8);
    Ext {
        unwritten: l0 >> 63 != 0,
        off: (l0 & ((1 << 63) - 1)) >> 9,
        start: (l0 & 0x1FF) << 43 | l1 >> 21,
        len: l1 & ((1 << 21) - 1),
    }
}

struct Inode {
    off: u64,
    raw: Vec<u8>,
    mode: u16,
    format: u8,
    size: u64,
    nextents: u64,
    flags: u16,
    flags2: u64,
    /// Start and length of the data fork in the inode.
    lit: usize,
    dsize: usize,
}

impl Inode {
    fn fork(&self) -> &[u8] {
        sub(&self.raw, self.lit, self.dsize)
    }

    fn time(&self, off: usize) -> Option<i64> {
        if self.flags2 & DIFLAG2_BIGTIME != 0 {
            let ns = be64(&self.raw, off);
            Some((ns / 1_000_000_000) as i64 - BIGTIME_EPOCH_OFFSET)
        } else {
            Some(be32(&self.raw, off) as i32 as i64)
        }
    }

    /// Nanoseconds within the second of the timestamp at `off`.
    fn nanos(&self, off: usize) -> u32 {
        if self.flags2 & DIFLAG2_BIGTIME != 0 {
            (be64(&self.raw, off) % 1_000_000_000) as u32
        } else {
            be32(&self.raw, off + 4)
        }
    }

    /// Copy the times into an [`Entry`] (btime only for v3 inodes), with milliseconds.
    fn fill_times(&self, e: &mut Entry) {
        let v3 = u8_at(&self.raw, 4) == 3;
        for (i, off) in [
            (crate::T_A, 32),
            (crate::T_M, 40),
            (crate::T_C, 48),
            (crate::T_B, 144),
        ] {
            if i == crate::T_B && !v3 {
                e.btime = None;
                continue;
            }
            e.set_unix_ns(i, self.time(off), self.nanos(off));
        }
    }
}

/// Where a file from `entries()` lies.
#[derive(Debug, Clone, Copy)]
struct Loc {
    ino: u64,
    /// Deleted file: size and index of its extents in `Xfs::deleted`.
    deleted: Option<(u64, usize)>,
}

pub(crate) struct Xfs {
    dev: Arc<dyn BlockDevice>,
    g: Geo,
    index: Index<Loc>,
    /// Extents of deleted files (from free inodes or the log).
    deleted: Vec<Vec<Ext>>,
    /// Free space according to the bnobt of all AGs (byte offset, length).
    free: Vec<(u64, u64)>,
    /// Unreadable directories skipped during the walk (for `warnings()`).
    skipped_dirs: usize,
    /// Directories with unreadable or damaged blocks, listed as far as possible.
    damaged_dirs: usize,
    /// Directory entries whose inode could not be read (files or whole subtrees missing).
    skipped_entries: usize,
    /// Why the root directory could not be read (the walk then only yields deleted and
    /// orphaned files, like ext4).
    root_error: Option<String>,
}

impl Xfs {
    fn open(dev: Arc<dyn BlockDevice>, head: &[u8]) -> Result<Xfs> {
        let sb = if head.len() >= 512 {
            head[..512].to_vec()
        } else {
            read_vec(dev.as_ref(), 0, 512, FMT)?
        };
        let mut g = Geo::parse(&sb)?;
        // AGs that start beyond the end of the device hold nothing readable; a broken
        // `sb_agcount` (up to 2^32) would otherwise mean billions of AG header reads and a
        // per-AG free space list of that length.
        let ag_bytes = g.agblocks.saturating_mul(g.bs);
        g.agcount = g.agcount.min(dev.size().div_ceil(ag_bytes).max(1));
        let mut fs = Xfs {
            dev,
            g,
            index: Index::new(Vec::new()),
            deleted: Vec::new(),
            free: Vec::new(),
            skipped_dirs: 0,
            damaged_dirs: 0,
            skipped_entries: 0,
            root_error: None,
        };
        let mut names = deleted::Names::default();
        let (mut items, (skipped, skipped_entries, damaged), root_error) = fs.walk(&mut names)?;
        fs.skipped_dirs = skipped;
        fs.skipped_entries = skipped_entries;
        fs.damaged_dirs = damaged;
        fs.root_error = root_error;
        let found = deleted::scan(&fs, &sb, &names);
        items.extend(found.items);
        check_count(items.len(), FMT)?;
        fs.index = Index::new(items);
        fs.deleted = found.exts;
        fs.free = found.free;
        Ok(fs)
    }

    fn read_inode(&self, ino: u64) -> Result<Inode> {
        let off = self
            .g
            .inode_byte(ino)
            .ok_or_else(|| ImageError::corrupt(FMT, format!("inode {ino} outside")))?;
        let raw = read_vec(self.dev.as_ref(), off, self.g.isize as usize, FMT)?;
        self.parse_inode(ino, off, raw)
    }

    /// Like [`Xfs::read_inode`], through a few cached 64 KiB windows ([`MetaWindows`]): the
    /// inodes of a directory mostly lie in the same inode chunks.
    fn read_inode_cached(&self, ino: u64, cache: &mut MetaWindows) -> Result<Inode> {
        let off = self
            .g
            .inode_byte(ino)
            .ok_or_else(|| ImageError::corrupt(FMT, format!("inode {ino} outside")))?;
        let raw = cache.read(self.dev.as_ref(), off, self.g.isize as usize, FMT)?;
        self.parse_inode(ino, off, raw)
    }

    fn parse_inode(&self, ino: u64, off: u64, raw: Vec<u8>) -> Result<Inode> {
        if be16(&raw, 0) != INODE_MAGIC {
            return Err(ImageError::corrupt(
                FMT,
                format!("inode {ino}: magic missing"),
            ));
        }
        let version = u8_at(&raw, 4);
        let lit = match version {
            1 | 2 => 100,
            3 if self.g.v5 => 176,
            _ => {
                return Err(ImageError::corrupt(
                    FMT,
                    format!("inode {ino}: version {version}"),
                ));
            }
        };
        if version == 3 && be64(&raw, 152) != ino {
            return Err(ImageError::corrupt(
                FMT,
                format!("inode {ino}: wrong inode number"),
            ));
        }
        let flags2 = if version == 3 { be64(&raw, 120) } else { 0 };
        let room = raw.len().saturating_sub(lit);
        let forkoff = u8_at(&raw, 82) as usize * 8;
        let dsize = if forkoff == 0 {
            room
        } else {
            forkoff.min(room)
        };
        let nextents = if flags2 & DIFLAG2_NREXT64 != 0 {
            be64(&raw, 24)
        } else {
            be32(&raw, 76) as u64
        };
        Ok(Inode {
            off,
            mode: be16(&raw, 2),
            format: u8_at(&raw, 5),
            size: be64(&raw, 56),
            nextents,
            flags: be16(&raw, 90),
            flags2,
            lit,
            dsize,
            raw,
        })
    }

    /// All extents of the data fork (format `extents` or `btree`), unordered.
    fn extents(&self, ino: &Inode) -> Result<Vec<Ext>> {
        let fork = ino.fork();
        match ino.format {
            FMT_EXTENTS => {
                let n = ino.nextents;
                if n > (fork.len() / 16) as u64 {
                    return Err(ImageError::corrupt(FMT, "too many extents in the inode"));
                }
                Ok(fork
                    .as_chunks::<16>()
                    .0
                    .iter()
                    .take(n as usize)
                    .map(parse_ext)
                    .collect())
            }
            FMT_BTREE => {
                // Root in the inode: level, numrecs, keys and pointers 8 bytes each.
                let level = be16(fork, 0);
                let numrecs = be16(fork, 2) as usize;
                let mut out = Vec::new();
                if level == 0 {
                    if 4 + numrecs * 16 > fork.len() {
                        return Err(ImageError::corrupt(FMT, "BMBT root invalid"));
                    }
                    out.extend(
                        sub(fork, 4, numrecs * 16)
                            .as_chunks::<16>()
                            .0
                            .iter()
                            .map(parse_ext),
                    );
                    return Ok(out);
                }
                let maxrecs = fork.len().saturating_sub(4) / 16;
                if level > MAX_BMBT_LEVEL || numrecs > maxrecs {
                    return Err(ImageError::corrupt(FMT, "BMBT root invalid"));
                }
                let mut seen = HashSet::new();
                for i in 0..numrecs {
                    let ptr = be64(fork, 4 + maxrecs * 8 + i * 8);
                    self.bmbt_node(ptr, level - 1, &mut out, &mut seen)?;
                }
                Ok(out)
            }
            f => Err(ImageError::Unsupported(format!(
                "XFS inode format {f} for file data"
            ))),
        }
    }

    fn bmbt_node(
        &self,
        fsb: u64,
        level: u16,
        out: &mut Vec<Ext>,
        seen: &mut HashSet<u64>,
    ) -> Result<()> {
        if !seen.insert(fsb) || seen.len() > MAX_EXTENTS {
            return Err(ImageError::corrupt(FMT, "BMBT cycle"));
        }
        let off = self
            .g
            .extent_byte(fsb, 1)
            .ok_or_else(|| ImageError::corrupt(FMT, "BMBT block outside"))?;
        let b = read_vec(self.dev.as_ref(), off, self.g.bs as usize, FMT)?;
        let hdr = match be32(&b, 0) {
            BMAP_MAGIC if !self.g.v5 => 24,
            BMA3_MAGIC if self.g.v5 => 72,
            _ => return Err(ImageError::corrupt(FMT, "BMBT block: wrong magic")),
        };
        let numrecs = be16(&b, 6) as usize;
        if be16(&b, 4) != level {
            return Err(ImageError::corrupt(FMT, "BMBT block: wrong level"));
        }
        let maxrecs = (b.len() - hdr) / 16;
        if numrecs > maxrecs {
            return Err(ImageError::corrupt(FMT, "BMBT block: too many entries"));
        }
        if level == 0 {
            out.extend(
                sub(&b, hdr, numrecs * 16)
                    .as_chunks::<16>()
                    .0
                    .iter()
                    .map(parse_ext),
            );
            if out.len() > MAX_EXTENTS {
                return Err(ImageError::corrupt(FMT, "too many extents"));
            }
            return Ok(());
        }
        for i in 0..numrecs {
            let ptr = be64(&b, hdr + maxrecs * 8 + i * 8);
            self.bmbt_node(ptr, level - 1, out, seen)?;
        }
        Ok(())
    }

    /// File ranges of extents with an address outside the file system.
    fn invalid(&self, exts: &[Ext], size: u64) -> Vec<(u64, u64)> {
        let bs = self.g.bs;
        let mut rl = RunList::new();
        for e in exts {
            if !e.unwritten && self.g.extent_byte(e.start, e.len).is_none() {
                rl.push(e.off.saturating_mul(bs), e.len.saturating_mul(bs), None);
            }
        }
        rl.finish(size).iter().map(|r| (r.logical, r.len)).collect()
    }

    /// Maps extents to device bytes; unwritten and invalid extents read zeros (the invalid
    /// ones are lost data, see [`Xfs::invalid`]).
    fn runs(&self, exts: &[Ext], size: u64) -> Result<RunList> {
        check_size(size, FMT)?;
        let mut rl = RunList::new();
        for e in exts {
            let (Some(lo), Some(len)) =
                (e.off.checked_mul(self.g.bs), e.len.checked_mul(self.g.bs))
            else {
                continue;
            };
            if lo >= size {
                continue;
            }
            let phys = if e.unwritten {
                None
            } else {
                self.g.extent_byte(e.start, e.len)
            };
            if phys.is_some() || e.unwritten {
                rl.push(lo, len, phys);
            }
        }
        Ok(rl)
    }

    /// All files from the root; plus the number of skipped (unreadable) directories and, if the
    /// root itself was unreadable, why. An unreadable root only costs the live tree: deleted
    /// and orphaned files from the inode chunks and the log remain (as in ext4).
    #[allow(clippy::type_complexity)]
    fn walk(
        &self,
        names: &mut deleted::Names,
    ) -> Result<(Vec<(Entry, Loc)>, (usize, usize, usize), Option<String>)> {
        let mut skipped = 0usize;
        let mut skipped_entries = 0usize;
        let mut damaged = 0usize;
        let mut root_error = None;
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut stack = vec![(self.g.rootino, String::new(), 0usize)];
        let mut ents = Vec::new();
        let mut windows = MetaWindows::default();
        while let Some((dir_ino, path, depth)) = stack.pop() {
            if depth > MAX_DEPTH || !seen.insert(dir_ino) {
                continue;
            }
            let is_root = dir_ino == self.g.rootino;
            let dir = match self.read_inode_cached(dir_ino, &mut windows) {
                Ok(d) if d.mode & S_IFMT == S_IFDIR => d,
                Ok(_) if is_root => {
                    root_error = Some("root inode is not a directory".to_string());
                    continue;
                }
                Err(e) if is_root => {
                    root_error = Some(format!("root inode: {e}"));
                    continue;
                }
                _ => {
                    skipped += 1;
                    continue;
                }
            };
            ents.clear();
            match dir::read(self, &dir, &mut ents, names, &path) {
                Ok(complete) => damaged += usize::from(!complete),
                Err(e) if is_root => {
                    root_error = Some(format!("root directory: {e}"));
                    continue;
                }
                Err(_) => {
                    skipped += 1;
                    continue;
                }
            }
            for d in ents.drain(..) {
                // With ftype, symlinks, devices etc. can be skipped without reading the inode.
                if self.g.ftype && !matches!(d.ftype, 0 | dir::FT_REG | dir::FT_DIR) {
                    continue;
                }
                let Ok(ino) = self.read_inode_cached(d.ino, &mut windows) else {
                    // Counted: a file (or a whole directory) is missing from the list.
                    skipped_entries += 1;
                    continue;
                };
                let p = join(&path, &d.name);
                match ino.mode & S_IFMT {
                    S_IFDIR => stack.push((d.ino, p, depth + 1)),
                    S_IFREG => {
                        let mut e = Entry::new(p, ino.size);
                        ino.fill_times(&mut e);
                        e.inode = Some(d.ino.to_string());
                        out.push((
                            e,
                            Loc {
                                ino: d.ino,
                                deleted: None,
                            },
                        ));
                        check_count(out.len(), FMT)?;
                    }
                    _ => {}
                }
            }
        }
        Ok((out, (skipped, skipped_entries, damaged), root_error))
    }

    /// Location of a file from the index.
    fn locate(&self, path: &str) -> Result<Data> {
        let loc = *self.index.get(path)?;
        if let Some((size, i)) = loc.deleted {
            let exts = self.deleted.get(i).cloned().unwrap_or_default();
            return Ok(Data::Extents(exts, size));
        }
        let ino = self.read_inode(loc.ino)?;
        if ino.mode & S_IFMT != S_IFREG {
            return Err(ImageError::corrupt(FMT, "inode is no longer a file"));
        }
        if ino.flags & DIFLAG_REALTIME != 0 {
            return Err(ImageError::Unsupported(format!(
                "{path}: data lies on the XFS realtime device (not read)"
            )));
        }
        if ino.format == FMT_LOCAL {
            return Ok(Data::Inline(ino));
        }
        let size = ino.size;
        Ok(Data::Extents(self.extents(&ino)?, size))
    }
}

/// Data of a file: in the inode (local) or in extents (with file size).
enum Data {
    Inline(Inode),
    Extents(Vec<Ext>, u64),
}

impl FileSystem for Xfs {
    fn kind(&self) -> &'static str {
        "xfs"
    }

    fn volume_info(&self) -> super::VolumeInfo {
        // Superblock: sb_uuid at 32 (16 bytes), sb_fname at 108 (12 bytes, padded with zeros).
        let mut sb = [0u8; 128];
        if self.dev.read_exact_at(0, &mut sb).is_err() {
            return super::VolumeInfo::default();
        }
        super::VolumeInfo {
            label: super::fixed_label(&sb[108..120]),
            serial: None,
            uuid: super::uuid_text(&sb[32..48]),
        }
    }

    fn warnings(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(e) = &self.root_error {
            out.push(format!(
                "XFS: {e}; only deleted and orphaned files are listed"
            ));
        }
        if self.skipped_dirs > 0 {
            out.push(format!(
                "XFS: {} unreadable directories skipped",
                self.skipped_dirs
            ));
        }
        if self.damaged_dirs > 0 {
            out.push(format!(
                "XFS: {} directories partly unreadable or damaged (files or directories missing)",
                self.damaged_dirs
            ));
        }
        if self.skipped_entries > 0 {
            out.push(format!(
                "XFS: {} directory entries skipped whose inode is not readable (files or directories missing)",
                self.skipped_entries
            ));
        }
        out
    }

    fn entries(&self) -> &[Entry] {
        &self.index.entries
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        match self.locate(path)? {
            Data::Inline(ino) => {
                let fork = ino.fork();
                if ino.size > fork.len() as u64 {
                    return Err(ImageError::corrupt(FMT, "inline file too large"));
                }
                Ok(Box::new(Cursor::new(fork[..ino.size as usize].to_vec())))
            }
            Data::Extents(exts, size) => {
                let runs = self.runs(&exts, size)?.finish(size);
                let lost = self.invalid(&exts, size);
                let r = RunReader::new(self.dev.clone(), runs, size);
                Ok(with_lost(Box::new(r), "xfs", lost))
            }
        }
    }

    fn allocated(&self, path: &str) -> Option<u64> {
        match self.locate(path).ok()? {
            Data::Inline(ino) => Some(ino.size.min(ino.dsize as u64)),
            Data::Extents(exts, size) => {
                // unwritten extents are allocated, even though they read zeros.
                let mut rl = RunList::new();
                for e in &exts {
                    let lo = e.off.checked_mul(self.g.bs)?;
                    let len = e.len.checked_mul(self.g.bs)?;
                    if self.g.extent_byte(e.start, e.len).is_some() {
                        rl.push(lo, len, Some(0));
                    }
                }
                Some(allocated_bytes(&rl.finish(size)))
            }
        }
    }

    fn data_offset(&self, path: &str) -> Option<u64> {
        match self.locate(path).ok()? {
            Data::Inline(ino) => ino.off.checked_add(ino.lit as u64),
            Data::Extents(exts, size) => {
                let runs = self.runs(&exts, size).ok()?.finish(size);
                runs.iter().find_map(|r| r.phys)
            }
        }
    }

    /// Free space according to the bnobt (free space tree by start block) of all AGs. Blocks of the AGFL and
    /// of the internal log are not in the bnobt and therefore count as allocated.
    fn unallocated(&self) -> Option<FreeSpace> {
        let bs = u32::try_from(self.g.bs).ok()?;
        Some(FreeSpace::new(bs, self.free.clone(), self.dev.size()))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
