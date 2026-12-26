//! EROFS (Android system partitions, container images), read-only.
//!
//! Superblock at 1024 (block size, root NID, metadata area, feature flags,
//! `available_compr_algs`), compact (32 B) and extended (64 B) inodes, directory blocks
//! (dirents with `nameoff`), data layouts FLAT_PLAIN, FLAT_INLINE (tail packing),
//! CHUNK_BASED (chunk indexes or block map, holes as zeros) and compressed
//! (COMPRESSED_FULL with 8-byte lcluster indexes, COMPRESSED_COMPACT with 2/4-byte packs):
//! HEAD1/HEAD2/PLAIN/NONHEAD, big pcluster (CBLKCNT), ztailpacking (inline pcluster),
//! fragments in the packed inode (also whole files), dedupe (partial references are partly
//! unpacked), uncompressed pclusters (shifted or "interlaced"). Methods: lz4
//! (with/without 0-padding), lzma (MicroLZMA, via `lzma-rs` with a rebuilt LZMA header), deflate
//! (raw), zstd. Unknown methods, chunks on extra devices and unknown index formats
//! report `Unsupported` per file when opened; the file list stays complete.
//! Time: `mtime` (extended inodes directly, compact = `build_time` + `i_mtime`).
//!
//! Deleted files: EROFS is created once and only read (no allocator, no
//! freed entries); there are no deleted files.
//!
//! Format knowledge: Linux `Documentation/filesystems/erofs.rst` and the format definition
//! `erofs_fs.h` (erofs-utils, licence GPL-2.0-only OR Apache-2.0), section on
//! lcluster types and compact indexes; no code copied.

use super::FileSystem;
use super::squashfs::decomp::{self, Codec};
use super::util::{
    Damage, Index, MAX_DEPTH, MAX_META_READ, Run, RunList, RunReader, allocated_bytes, check_count,
    check_size, join, le16, le32, le64, path_name, read_vec, seek_pos,
};
use crate::{BlockDevice, Entry, ImageError, ReadSeek, Result};
use std::collections::HashSet;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::Arc;

const FMT: &str = "erofs";
const SB_OFF: usize = 1024;
const MAGIC: u32 = 0xE0F5_E1E2;
const INCOMPAT_COMPR_CFGS: u32 = 0x02;
const INCOMPAT_KNOWN: u32 = 0x7F;
const NULL_ADDR: u32 = 0xFFFF_FFFF;

const LAYOUT_FLAT_PLAIN: u8 = 0;
const LAYOUT_COMPRESSED_FULL: u8 = 1;
const LAYOUT_FLAT_INLINE: u8 = 2;
const LAYOUT_COMPRESSED_COMPACT: u8 = 3;
const LAYOUT_CHUNK_BASED: u8 = 4;

const ADVISE_COMPACTED_2B: u16 = 0x01;
const ADVISE_BIG_PCLUSTER_1: u16 = 0x02;
const ADVISE_BIG_PCLUSTER_2: u16 = 0x04;
const ADVISE_INLINE_PCLUSTER: u16 = 0x08;
const ADVISE_INTERLACED_PCLUSTER: u16 = 0x10;
const ADVISE_FRAGMENT_PCLUSTER: u16 = 0x20;

const LC_PLAIN: u8 = 0;
const LC_HEAD1: u8 = 1;
const LC_NONHEAD: u8 = 2;
const LC_HEAD2: u8 = 3;
const D0_CBLKCNT: u32 = 1 << 11;

/// Largest compressed or unpacked pcluster size.
const PCLUSTER_MAX: u64 = 1 << 20;
const PCLUSTER_MAX_DSIZE: u64 = 12 << 20;
/// Largest directory size read in one piece.
const MAX_DIR: u64 = 256 << 20;

/// Recognises the file system from `head` (first [`super::HEAD_LEN`] bytes) and opens it.
pub(crate) fn probe(
    dev: &Arc<dyn BlockDevice>,
    head: &[u8],
) -> Result<Option<Box<dyn FileSystem>>> {
    if le32(head, SB_OFF) != MAGIC {
        return Ok(None);
    }
    Ok(Some(Box::new(Erofs::open(dev.clone(), head)?)))
}

/// Inode, as far as needed here.
#[derive(Debug, Clone)]
struct Inode {
    nid: u64,
    /// Byte position directly behind the inode and inline xattrs (inline data, indexes).
    inline: u64,
    layout: u8,
    mode: u16,
    size: u64,
    iu: u32,
    mtime: i64,
}

impl Inode {
    fn is_dir(&self) -> bool {
        self.mode & 0xF000 == 0x4000
    }
    fn is_reg(&self) -> bool {
        self.mode & 0xF000 == 0x8000
    }
}

/// Range of a compressed file: `len` bytes from `la`.
#[derive(Debug, Clone, Copy)]
struct ZExt {
    la: u64,
    len: u64,
    kind: ZKind,
}

#[derive(Debug, Clone, Copy)]
enum ZKind {
    /// Compressed pcluster (`alg` from the map header) at byte `pa` with `plen` bytes.
    Comp { pa: u64, plen: u64, alg: u8 },
    /// Uncompressed, data from `pa`.
    Shifted { pa: u64, plen: u64 },
    /// Uncompressed, rotated within the block by `la % blksz`.
    Interlaced { pa: u64, plen: u64 },
    /// In the packed inode from offset `off`.
    Fragment { off: u64 },
}

/// Last unpacked range (index, data).
type Cache = Option<(usize, Arc<Vec<u8>>)>;

/// Storage of a file.
enum Data {
    Runs(Vec<Run>),
    Z(Vec<ZExt>),
}

/// An lcluster index (decoded).
#[derive(Debug, Clone, Copy, Default)]
struct Lc {
    ty: u8,
    /// HEAD/PLAIN: offset in the lcluster; NONHEAD: raw value (delta0 or CBLKCNT).
    lo: u32,
    /// HEAD/PLAIN: block address of the pcluster.
    pblk: u64,
}

pub(crate) struct Erofs {
    dev: Arc<dyn BlockDevice>,
    blkbits: u32,
    meta: u64,
    build_time: u64,
    algs: u16,
    extra_devices: u16,
    /// Packed inode for fragments (if present and readable).
    packed: Option<(Data, u64)>,
    index: Index<u64>,
    /// Skipped damaged parts (ADR 0065).
    damage: Damage,
    /// Last unpacked pcluster of the compressed packed inode, shared by all readers: the
    /// fragments (tails) of many small files lie in the same pcluster, which would otherwise
    /// be unpacked again for every file.
    packed_cache: std::sync::Mutex<Cache>,
}

impl Erofs {
    fn open(dev: Arc<dyn BlockDevice>, head: &[u8]) -> Result<Erofs> {
        let sb = head
            .get(SB_OFF..SB_OFF + 128)
            .ok_or_else(|| ImageError::corrupt(FMT, "superblock truncated"))?;
        let blkbits = u32::from(sb[12]);
        if !(9..=16).contains(&blkbits) {
            return Err(ImageError::corrupt(
                FMT,
                format!("block size 2^{blkbits} invalid"),
            ));
        }
        let incompat = le32(sb, 80);
        if incompat & !INCOMPAT_KNOWN != 0 {
            return Err(ImageError::Unsupported(format!(
                "EROFS features 0x{:x} are not supported",
                incompat & !INCOMPAT_KNOWN
            )));
        }
        if sb[90] != 0 {
            return Err(ImageError::Unsupported(format!(
                "EROFS directory block size (dirblkbits {}) is not supported",
                sb[90]
            )));
        }
        let meta = u64::from(le32(sb, 40)) << blkbits;
        let algs = if incompat & INCOMPAT_COMPR_CFGS != 0 {
            le16(sb, 84)
        } else {
            1 // lz4 only
        };
        let mut fs = Erofs {
            dev,
            blkbits,
            meta,
            build_time: le64(sb, 24),
            algs,
            extra_devices: le16(sb, 86),
            packed: None,
            index: Index::new(Vec::new()),
            damage: Damage::default(),
            packed_cache: std::sync::Mutex::new(None),
        };
        let packed_nid = le64(sb, 96);
        if packed_nid != 0 {
            // Errors here only affect files with fragments (error on open).
            match fs
                .inode(packed_nid)
                .and_then(|i| Ok((fs.data(&i, false)?, i.size)))
            {
                Ok(p) => fs.packed = Some(p),
                Err(e) => fs.damage.note("packed inode unreadable", || {
                    format!("NID {packed_nid}: {e}")
                }),
            }
        }
        let root = fs.inode(u64::from(le16(sb, 14)))?;
        if !root.is_dir() {
            return Err(ImageError::corrupt(FMT, "root is not a directory"));
        }
        let mut items = Vec::new();
        let mut seen = HashSet::from([root.nid]);
        fs.walk(&root, "", 0, &mut seen, &mut items)?;
        fs.index = Index::new(items);
        Ok(fs)
    }

    fn blksz(&self) -> u64 {
        1 << self.blkbits
    }

    fn corrupt(d: impl Into<String>) -> ImageError {
        ImageError::corrupt(FMT, d)
    }

    fn inode(&self, nid: u64) -> Result<Inode> {
        let off = nid
            .checked_mul(32)
            .and_then(|o| o.checked_add(self.meta))
            .ok_or_else(|| Self::corrupt("NID overflow"))?;
        let b = read_vec(&*self.dev, off, 32, FMT)?;
        let fmt = le16(&b, 0);
        let extended = fmt & 1 != 0;
        let isize = if extended { 64 } else { 32 };
        let b = if extended {
            read_vec(&*self.dev, off, 64, FMT)?
        } else {
            b
        };
        let icount = u64::from(le16(&b, 2));
        let xattr = if icount == 0 {
            0
        } else {
            12 + 4 * (icount - 1)
        };
        let (size, mtime) = if extended {
            (le64(&b, 8), le64(&b, 32) as i64)
        } else {
            (
                u64::from(le32(&b, 8)),
                (self.build_time as i64).saturating_add(i64::from(le32(&b, 12))),
            )
        };
        check_size(size, FMT)?;
        Ok(Inode {
            nid,
            inline: off + isize + xattr,
            layout: ((fmt >> 1) & 7) as u8,
            mode: le16(&b, 4),
            size,
            iu: le32(&b, 16),
            mtime,
        })
    }

    /// Determines the storage of a file. `allow_frag`: fragments in the packed inode allowed.
    fn data(&self, ino: &Inode, allow_frag: bool) -> Result<Data> {
        let bs = self.blksz();
        let size = ino.size;
        match ino.layout {
            LAYOUT_FLAT_PLAIN | LAYOUT_FLAT_INLINE => {
                let mut rl = RunList::new();
                if size == 0 {
                    return Ok(Data::Runs(Vec::new()));
                }
                let base = u64::from(ino.iu) << self.blkbits;
                if ino.layout == LAYOUT_FLAT_PLAIN {
                    rl.push(0, size, Some(base));
                } else {
                    let last = size.div_ceil(bs) - 1;
                    let tail = size - last * bs;
                    if (ino.inline & (bs - 1)) + tail > bs {
                        return Err(Self::corrupt("inline data across the block boundary"));
                    }
                    rl.push(0, last * bs, Some(base));
                    rl.push(last * bs, tail, Some(ino.inline));
                }
                Ok(Data::Runs(rl.finish(size)))
            }
            LAYOUT_CHUNK_BASED => self.chunks(ino),
            LAYOUT_COMPRESSED_FULL | LAYOUT_COMPRESSED_COMPACT => {
                let exts = self.zmap(ino)?;
                if !allow_frag
                    && exts
                        .iter()
                        .any(|e| matches!(e.kind, ZKind::Fragment { .. }))
                {
                    return Err(Self::corrupt("packed inode refers to fragments"));
                }
                Ok(Data::Z(exts))
            }
            n => Err(ImageError::Unsupported(format!(
                "EROFS data layout {n} unknown"
            ))),
        }
    }

    fn chunks(&self, ino: &Inode) -> Result<Data> {
        let format = ino.iu & 0xFFFF;
        if format & !0x3F != 0 {
            return Err(ImageError::Unsupported(format!(
                "EROFS chunk format 0x{format:x}"
            )));
        }
        let chunkbits = self.blkbits + (format & 0x1F);
        if chunkbits > 48 {
            return Err(Self::corrupt("chunk size invalid"));
        }
        let csz = 1u64 << chunkbits;
        let n = ino.size.div_ceil(csz);
        let n = usize::try_from(n).map_err(|_| Self::corrupt("too many chunks"))?;
        check_count(n, FMT)?;
        let indexes = format & 0x20 != 0;
        let unit = if indexes { 8 } else { 4 };
        let pos = ino.inline.next_multiple_of(unit as u64);
        let len = n.checked_mul(unit).filter(|&l| l <= MAX_META_READ);
        let raw = read_vec(
            &*self.dev,
            pos,
            len.ok_or_else(|| Self::corrupt("chunk table too large"))?,
            FMT,
        )?;
        let mut rl = RunList::new();
        for (i, e) in raw.chunks_exact(unit).enumerate() {
            let (dev_id, addr) = if indexes {
                (le16(e, 2), le32(e, 4))
            } else {
                (0, le32(e, 0))
            };
            if addr == NULL_ADDR {
                continue;
            }
            if dev_id != 0 && self.extra_devices != 0 {
                return Err(ImageError::Unsupported(
                    "EROFS chunk on an extra device (multi-device) is not read".into(),
                ));
            }
            rl.push(i as u64 * csz, csz, Some(u64::from(addr) << self.blkbits));
        }
        Ok(Data::Runs(rl.finish(ino.size)))
    }

    /// Decodes all lcluster indexes and builds the ranges of the file from them.
    fn zmap(&self, ino: &Inode) -> Result<Vec<ZExt>> {
        let size = ino.size;
        if size == 0 {
            return Ok(Vec::new());
        }
        let hpos = ino.inline.next_multiple_of(8);
        let h = read_vec(&*self.dev, hpos, 8, FMT)?;
        if h[7] & 0x80 != 0 {
            // whole file in the packed inode
            let off = le64(&h, 0) ^ (1 << 63);
            return Ok(vec![ZExt {
                la: 0,
                len: size,
                kind: ZKind::Fragment { off },
            }]);
        }
        let advise = le16(&h, 4);
        let algs = [h[6] & 15, h[6] >> 4];
        let lbits = self.blkbits + u32::from(h[7] & 7);
        let big1 = advise & ADVISE_BIG_PCLUSTER_1 != 0;
        let big2 = advise & ADVISE_BIG_PCLUSTER_2 != 0;
        let nl = usize::try_from(size.div_ceil(1u64 << lbits))
            .map_err(|_| Self::corrupt("too many lclusters"))?;
        check_count(nl, FMT)?;
        let (lcs, tail_next) = if ino.layout == LAYOUT_COMPRESSED_FULL {
            self.full_indexes(hpos + 16, nl, big1 || big2)?
        } else {
            if big1 != big2 {
                return Err(Self::corrupt("big pcluster HEAD1/HEAD2 inconsistent"));
            }
            self.compact_indexes(hpos + 8, nl, lbits, advise, size)?
        };
        // collect heads
        let mut heads = Vec::new();
        for (lcn, lc) in lcs.iter().enumerate() {
            if lc.ty != LC_NONHEAD {
                if lc.lo >= 1 << lbits {
                    return Err(Self::corrupt("clusterofs too large"));
                }
                heads.push(((lcn as u64) << lbits | u64::from(lc.lo), lcn));
            }
        }
        if heads.first().map(|h| h.0) != Some(0) {
            return Err(Self::corrupt("first lcluster is not a HEAD"));
        }
        let bs = self.blksz();
        let mut out = Vec::with_capacity(heads.len());
        for (k, &(la, lcn)) in heads.iter().enumerate() {
            let end = heads.get(k + 1).map_or(size, |h| h.0).min(size);
            if end <= la {
                if la >= size {
                    break;
                }
                return Err(Self::corrupt("lcluster heads not ascending"));
            }
            let len = end - la;
            if len > PCLUSTER_MAX_DSIZE {
                return Err(ImageError::Unsupported(format!(
                    "EROFS range with {len} bytes too large"
                )));
            }
            let lc = lcs[lcn];
            let last = k + 1 == heads.len() || heads[k + 1].0 >= size;
            let (pa, plen) = if last && advise & ADVISE_INLINE_PCLUSTER != 0 {
                let plen = u64::from(le16(&h, 2));
                if plen == 0 || (tail_next & (bs - 1)) + plen > bs {
                    return Err(Self::corrupt("tail packing size invalid"));
                }
                (tail_next, plen)
            } else if last && advise & ADVISE_FRAGMENT_PCLUSTER != 0 {
                let mut off = u64::from(le32(&h, 0));
                if ino.layout == LAYOUT_COMPRESSED_FULL {
                    off |= lc.pblk << 32;
                }
                out.push(ZExt {
                    la,
                    len,
                    kind: ZKind::Fragment { off },
                });
                continue;
            } else {
                let big = match lc.ty {
                    LC_HEAD1 => big1,
                    _ => big2,
                };
                let mut cblk = 1u64;
                if big
                    && ((lcn as u64 + 1) << lbits) < size
                    && let Some(nx) = lcs.get(lcn + 1)
                    && nx.ty == LC_NONHEAD
                {
                    if nx.lo & D0_CBLKCNT == 0 {
                        return Err(Self::corrupt("CBLKCNT missing"));
                    }
                    cblk = u64::from(nx.lo & !D0_CBLKCNT);
                }
                let plen = cblk << self.blkbits;
                if cblk == 0 || plen > PCLUSTER_MAX {
                    return Err(ImageError::Unsupported(format!(
                        "EROFS pcluster with {cblk} blocks"
                    )));
                }
                (lc.pblk << self.blkbits, plen)
            };
            let kind = if lc.ty == LC_PLAIN {
                if len > plen {
                    return Err(Self::corrupt("uncompressed pcluster too short"));
                }
                if advise & ADVISE_INTERLACED_PCLUSTER != 0 {
                    ZKind::Interlaced { pa, plen }
                } else {
                    ZKind::Shifted { pa, plen }
                }
            } else {
                let alg = if lc.ty == LC_HEAD2 { algs[1] } else { algs[0] };
                if alg <= 3 && self.algs & (1 << alg) == 0 {
                    return Err(Self::corrupt(format!(
                        "compression method {alg} not announced in the superblock"
                    )));
                }
                ZKind::Comp { pa, plen, alg }
            };
            out.push(ZExt { la, len, kind });
        }
        Ok(out)
    }

    /// Non-compact indexes (8 bytes per lcluster). Also returns the position behind the
    /// index of the last lcluster (inline pcluster with ztailpacking).
    fn full_indexes(&self, base: u64, nl: usize, big: bool) -> Result<(Vec<Lc>, u64)> {
        let len = nl
            .checked_mul(8)
            .filter(|&l| l <= MAX_META_READ)
            .ok_or_else(|| Self::corrupt("index too large"))?;
        let raw = read_vec(&*self.dev, base, len, FMT)?;
        let mut v = Vec::with_capacity(nl);
        for d in raw.as_chunks::<8>().0 {
            let adv = le16(d, 0);
            let ty = (adv & 3) as u8;
            let lc = if ty == LC_NONHEAD {
                let d0 = u32::from(le16(d, 4));
                if d0 & D0_CBLKCNT != 0 && !big {
                    return Err(Self::corrupt("CBLKCNT without big pcluster"));
                }
                Lc {
                    ty,
                    lo: d0,
                    pblk: 0,
                }
            } else {
                Lc {
                    ty,
                    lo: u32::from(le16(d, 2)),
                    pblk: u64::from(le32(d, 4)),
                }
            };
            v.push(lc);
        }
        Ok((v, base + len as u64))
    }

    /// Compact indexes: packs of 2 × 4 bytes or 16 × 2 bytes with a shared block address
    /// at the end of the pack.
    fn compact_indexes(
        &self,
        ebase: u64,
        nl: usize,
        lbits: u32,
        advise: u16,
        size: u64,
    ) -> Result<(Vec<Lc>, u64)> {
        if lbits > 14 {
            return Err(ImageError::Unsupported(format!(
                "EROFS lcluster 2^{lbits} with compact indexes"
            )));
        }
        let big = advise & ADVISE_BIG_PCLUSTER_1 != 0;
        let totalidx = size.div_ceil(self.blksz());
        let init4 = ((32 - ebase % 32) / 4) & 7;
        let c2b = if advise & ADVISE_COMPACTED_2B != 0 && init4 < totalidx {
            (totalidx - init4) / 16 * 16
        } else {
            0
        };
        // (position, pack size) of an lcluster
        let place = |lcn: u64| -> (u64, u64) {
            if lcn < init4 {
                (ebase + lcn * 4, 8)
            } else if lcn - init4 < c2b {
                (ebase + init4 * 4 + (lcn - init4) * 2, 32)
            } else {
                (ebase + init4 * 4 + c2b * 2 + (lcn - init4 - c2b) * 4, 8)
            }
        };
        if c2b > 0 && lbits > 12 {
            return Err(ImageError::Unsupported(format!(
                "EROFS lcluster 2^{lbits} with 2-byte indexes"
            )));
        }
        let (lastpos, lastpack) = place(nl as u64 - 1);
        let start = ebase - ebase % 32;
        let end = lastpos - lastpos % lastpack + lastpack;
        let raw = read_vec(
            &*self.dev,
            start,
            usize::try_from(end - start)
                .ok()
                .filter(|&l| l <= MAX_META_READ)
                .ok_or_else(|| Self::corrupt("index too large"))?,
            FMT,
        )?;
        let lobits = lbits.max(12);
        let mut v = Vec::with_capacity(nl);
        for lcn in 0..nl as u64 {
            let (pos, pack) = place(lcn);
            let vcnt = if pack == 8 { 2usize } else { 16 };
            let shift = if pack == 8 { 2 } else { 1 };
            let pstart = pos - pos % pack;
            let p = sub_pack(&raw, (pstart - start) as usize, pack as usize)?;
            let encodebits = ((pack as usize - 4) * 8) / vcnt;
            let el = |i: usize| -> (u32, u8) {
                let bit = encodebits * i;
                let w = le32(p, bit / 8) >> (bit & 7);
                (w & ((1 << lobits) - 1), ((w >> lobits) & 3) as u8)
            };
            let i = ((pos - pstart) >> shift) as usize;
            let (lo, ty) = el(i);
            if ty == LC_NONHEAD {
                if lo & D0_CBLKCNT != 0 && !big {
                    return Err(Self::corrupt("CBLKCNT without big pcluster"));
                }
                v.push(Lc { ty, lo, pblk: 0 });
                continue;
            }
            // Block address: base at the end of the pack plus blocks of the previous heads in the pack.
            let mut nblk: u64 = if big { 0 } else { 1 };
            let mut j = i as isize;
            while j > 0 {
                j -= 1;
                let (l, t) = el(j as usize);
                if big {
                    if t == LC_NONHEAD {
                        if l & D0_CBLKCNT != 0 {
                            j -= 1;
                            nblk += u64::from(l & !D0_CBLKCNT);
                            continue;
                        }
                        if l <= 1 {
                            return Err(Self::corrupt("invalid delta0 with big pcluster"));
                        }
                        j -= l as isize - 2;
                        continue;
                    }
                    nblk += 1;
                } else {
                    if t == LC_NONHEAD {
                        j -= l as isize;
                    }
                    if j >= 0 {
                        nblk += 1;
                    }
                }
            }
            let base = u64::from(le32(p, pack as usize - 4));
            v.push(Lc {
                ty,
                lo,
                pblk: base + nblk,
            });
        }
        Ok((v, lastpos - lastpos % lastpack + lastpack))
    }

    fn walk(
        &self,
        dir: &Inode,
        path: &str,
        depth: usize,
        seen: &mut HashSet<u64>,
        out: &mut Vec<(Entry, u64)>,
    ) -> Result<()> {
        if depth > MAX_DEPTH {
            return Err(Self::corrupt("directories nested too deeply"));
        }
        if dir.size > MAX_DIR {
            return Err(Self::corrupt("directory too large"));
        }
        let mut content = Vec::new();
        self.reader(dir)?
            .read_to_end(&mut content)
            .map_err(|e| Self::corrupt(format!("directory {path}: {e}")))?;
        let bs = self.blksz() as usize;
        for (bi, blk) in content.chunks(bs).enumerate() {
            let first = le16(blk, 8) as usize;
            let n = first / 12;
            if blk.len() < 12 || n == 0 || first > blk.len() || !first.is_multiple_of(12) {
                // Only this block is missing; the other blocks of the directory remain.
                self.damage.note("directory block invalid", || {
                    format!("/{path} (NID {}) block {bi}: name start {first}", dir.nid)
                });
                continue;
            }
            for i in 0..n {
                let d = &blk[i * 12..i * 12 + 12];
                let nid = le64(d, 0);
                let start = le16(d, 8) as usize;
                let ftype = d[10];
                let end = if i + 1 < n {
                    le16(blk, (i + 1) * 12 + 8) as usize
                } else {
                    blk.len()
                };
                let Some(raw) = blk.get(start..end).filter(|_| start >= first) else {
                    self.damage.note("directory entry invalid", || {
                        format!("/{path} (NID {}) block {bi}: name offset {start}", dir.nid)
                    });
                    continue;
                };
                let raw = raw.split(|&c| c == 0).next().unwrap_or_default();
                // only regular files and directories (type 1 and 2; 0 = unknown)
                if !matches!(ftype, 0..=2) {
                    continue;
                }
                let Some(name) = path_name(String::from_utf8_lossy(raw).into_owned()) else {
                    continue;
                };
                let child = join(path, &name);
                let ino = match self.inode(nid) {
                    Ok(i) => i,
                    Err(e) => {
                        self.damage
                            .note("inode unreadable", || format!("/{child} (NID {nid}): {e}"));
                        continue;
                    }
                };
                if ino.is_dir() {
                    if seen.insert(nid)
                        && let Err(e) = self.walk(&ino, &child, depth + 1, seen, out)
                    {
                        // A broken subdirectory does not discard the whole tree.
                        self.damage
                            .note("directory skipped", || format!("/{child} (NID {nid}): {e}"));
                    }
                } else if ino.is_reg() {
                    check_count(out.len(), FMT)?;
                    let mut e = Entry::new(child, ino.size);
                    e.mtime = Some(ino.mtime);
                    e.inode = Some(nid.to_string());
                    out.push((e, nid));
                }
            }
        }
        Ok(())
    }

    fn reader(&self, ino: &Inode) -> Result<Box<dyn ReadSeek + '_>> {
        Ok(match self.data(ino, true)? {
            Data::Runs(runs) => Box::new(RunReader::new(self.dev.clone(), runs, ino.size)),
            Data::Z(exts) => {
                if let Some(alg) = exts.iter().find_map(|e| match e.kind {
                    ZKind::Comp { alg, .. } if alg > 3 => Some(alg),
                    _ => None,
                }) {
                    return Err(ImageError::Unsupported(format!(
                        "EROFS compression method {alg} unknown"
                    )));
                }
                Box::new(ZReader {
                    fs: self,
                    exts,
                    size: ino.size,
                    pos: 0,
                    cache: None,
                    pcache: None,
                })
            }
        })
    }

    /// Unpacks a range completely (except fragments).
    fn decode(&self, e: &ZExt) -> Result<Vec<u8>> {
        let len = e.len as usize;
        match e.kind {
            ZKind::Shifted { pa, .. } => read_vec(&*self.dev, pa, len, FMT),
            ZKind::Interlaced { pa, plen } => {
                let bs = self.blksz();
                if plen > bs || e.len > bs {
                    return Err(Self::corrupt("interlaced pcluster larger than a block"));
                }
                let raw = read_vec(&*self.dev, pa, bs as usize, FMT)?;
                let skip = (e.la & (bs - 1)) as usize;
                let right = (bs as usize - skip).min(len);
                let mut out = raw[skip..skip + right].to_vec();
                out.extend_from_slice(&raw[..len - right]);
                Ok(out)
            }
            ZKind::Comp { pa, plen, alg } => {
                let codec = match alg {
                    0 => Codec::Lz4,
                    1 => Codec::MicroLzma,
                    2 => Codec::Deflate,
                    3 => Codec::Zstd,
                    n => {
                        return Err(ImageError::Unsupported(format!(
                            "EROFS compression method {n} unknown"
                        )));
                    }
                };
                let raw = read_vec(&*self.dev, pa, plen as usize, FMT)?;
                // 0-padding: compressed data is right-aligned in the pcluster.
                let margin = raw.iter().take_while(|&&b| b == 0).count();
                if margin >= raw.len() {
                    return Err(Self::corrupt("empty pcluster"));
                }
                let out = decomp::decompress(codec, &raw[margin..], len, true, FMT)?;
                if out.len() != len {
                    return Err(Self::corrupt(format!(
                        "{} pcluster yields {} instead of {len} bytes",
                        codec.name(),
                        out.len()
                    )));
                }
                Ok(out)
            }
            ZKind::Fragment { .. } => Err(Self::corrupt("fragment without packed inode")),
        }
    }

    /// Reads from a compressed file from `pos` (at most up to the end of the range).
    #[allow(clippy::too_many_arguments)]
    fn zread(
        &self,
        exts: &[ZExt],
        size: u64,
        pos: u64,
        buf: &mut [u8],
        cache: &mut Cache,
        pcache: Option<&mut Cache>,
    ) -> Result<usize> {
        if pos >= size || buf.is_empty() {
            return Ok(0);
        }
        let idx = exts.partition_point(|e| e.la <= pos);
        let e = idx
            .checked_sub(1)
            .and_then(|i| exts.get(i))
            .filter(|e| pos < e.la + e.len)
            .ok_or_else(|| Self::corrupt(format!("position {pos} not mapped")))?;
        let rel = pos - e.la;
        let n = (buf.len() as u64).min(e.len - rel).min(size - pos) as usize;
        if let ZKind::Fragment { off } = e.kind {
            let pc = pcache.ok_or_else(|| Self::corrupt("fragment in the packed inode"))?;
            let (pdata, psize) = self
                .packed
                .as_ref()
                .ok_or_else(|| Self::corrupt("packed inode missing or unreadable"))?;
            let at = off
                .checked_add(rel)
                .filter(|&a| a < *psize)
                .ok_or_else(|| Self::corrupt("fragment outside the packed inode"))?;
            return match pdata {
                Data::Runs(runs) => {
                    let rr = RunReader::new(self.dev.clone(), runs.clone(), *psize);
                    let got = rr.read_at(at, &mut buf[..n])?;
                    if got == 0 {
                        return Err(Self::corrupt("fragment empty"));
                    }
                    Ok(got)
                }
                Data::Z(pexts) => {
                    // Start from the pcluster that any reader unpacked last.
                    if let Ok(shared) = self.packed_cache.lock()
                        && shared.is_some()
                    {
                        pc.clone_from(&shared);
                    }
                    let r = self.zread(pexts, *psize, at, &mut buf[..n], pc, None);
                    if let Ok(mut shared) = self.packed_cache.lock() {
                        shared.clone_from(pc);
                    }
                    r
                }
            };
        }
        let i = idx - 1;
        let data = match cache {
            Some((k, d)) if *k == i => d.clone(),
            _ => {
                let d = Arc::new(self.decode(e)?);
                *cache = Some((i, d.clone()));
                d
            }
        };
        let src = data
            .get(rel as usize..rel as usize + n)
            .ok_or_else(|| Self::corrupt("range too short"))?;
        buf[..n].copy_from_slice(src);
        Ok(n)
    }
}

fn sub_pack(raw: &[u8], off: usize, len: usize) -> Result<&[u8]> {
    raw.get(off..off + len)
        .ok_or_else(|| Erofs::corrupt("index pack outside"))
}

impl FileSystem for Erofs {
    fn kind(&self) -> &'static str {
        "erofs"
    }

    fn entries(&self) -> &[Entry] {
        &self.index.entries
    }

    fn warnings(&self) -> Vec<String> {
        self.damage.list()
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        let nid = *self.index.get(path)?;
        let ino = self.inode(nid)?;
        self.reader(&ino)
    }

    fn allocated(&self, path: &str) -> Option<u64> {
        let ino = self.inode(*self.index.get(path).ok()?).ok()?;
        match self.data(&ino, true).ok()? {
            Data::Runs(r) => Some(allocated_bytes(&r)),
            Data::Z(exts) => {
                let mut seen = HashSet::new();
                Some(exts.iter().fold(0u64, |s, e| {
                    let add = match e.kind {
                        ZKind::Comp { pa, plen, .. }
                        | ZKind::Shifted { pa, plen }
                        | ZKind::Interlaced { pa, plen } => {
                            if seen.insert(pa) {
                                plen
                            } else {
                                0
                            }
                        }
                        ZKind::Fragment { .. } => e.len,
                    };
                    s.saturating_add(add)
                }))
            }
        }
    }

    fn data_offset(&self, path: &str) -> Option<u64> {
        let ino = self.inode(*self.index.get(path).ok()?).ok()?;
        match self.data(&ino, true).ok()? {
            Data::Runs(r) => r.first().filter(|r| r.logical == 0).and_then(|r| r.phys),
            Data::Z(exts) => match exts.first()?.kind {
                ZKind::Shifted { pa, .. } => Some(pa),
                _ => None,
            },
        }
    }
}

/// Read stream of a compressed file; keeps the last unpacked range.
struct ZReader<'a> {
    fs: &'a Erofs,
    exts: Vec<ZExt>,
    size: u64,
    pos: u64,
    cache: Cache,
    /// Cache for the packed inode (fragments).
    pcache: Cache,
}

impl Read for ZReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self
            .fs
            .zread(
                &self.exts,
                self.size,
                self.pos,
                buf,
                &mut self.cache,
                Some(&mut self.pcache),
            )
            .map_err(io::Error::other)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for ZReader<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.pos = seek_pos(self.pos, self.size, pos)?;
        Ok(self.pos)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::MemDevice;

    #[test]
    fn hostile_images_do_not_panic() {
        let mut seed = 0x0123_4567_89AB_CDEFu64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for i in 0..3000u64 {
            let mut b: Vec<u8> = (0..16384).map(|_| rnd() as u8).collect();
            b[SB_OFF..SB_OFF + 4].copy_from_slice(&MAGIC.to_le_bytes());
            b[SB_OFF + 12] = 12;
            b[SB_OFF + 14..SB_OFF + 16].copy_from_slice(&((rnd() % 400) as u16).to_le_bytes());
            b[SB_OFF + 40..SB_OFF + 44].copy_from_slice(&((i % 3) as u32).to_le_bytes());
            b[SB_OFF + 80..SB_OFF + 84].copy_from_slice(&((rnd() as u32) & 0x3F).to_le_bytes());
            b[SB_OFF + 90] = 0;
            // Root as a directory
            let meta = (i % 3) as usize * 4096;
            let root = le16(&b, SB_OFF + 14) as usize * 32 + meta;
            if root + 6 < b.len() {
                b[root + 4..root + 6].copy_from_slice(&0x41EDu16.to_le_bytes());
            }
            let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(b.clone()));
            if let Ok(Some(fs)) = probe(&dev, &b) {
                for e in fs.entries().iter().take(50) {
                    let _ = fs.allocated(&e.path);
                    if let Ok(mut r) = fs.open(&e.path) {
                        let mut v = Vec::new();
                        let _ = r.by_ref().take(1 << 20).read_to_end(&mut v);
                    }
                }
            }
        }
    }

    #[test]
    fn unknown_features_are_rejected() {
        let mut b = vec![0u8; 8192];
        b[SB_OFF..SB_OFF + 4].copy_from_slice(&MAGIC.to_le_bytes());
        b[SB_OFF + 12] = 12;
        b[SB_OFF + 80..SB_OFF + 84].copy_from_slice(&0x100u32.to_le_bytes());
        let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(b.clone()));
        assert!(matches!(probe(&dev, &b), Err(ImageError::Unsupported(_))));
        assert!(probe(&dev, &[0u8; 2048]).unwrap().is_none());
    }
}
