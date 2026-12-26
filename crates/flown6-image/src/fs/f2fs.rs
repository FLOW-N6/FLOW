//! F2FS (read-only), following the kernel documentation (Documentation/filesystems/f2fs.rst)
//! and `include/linux/f2fs_fs.h`. Superblock, newest valid checkpoint, NAT (with
//! version bitmap and NAT journal of the summary blocks), inode/direct/indirect node
//! blocks, dentry blocks, inline dentries and inline data. Encrypted (fscrypt)
//! inodes are skipped; compressed files return `Unsupported` when opened.
//!
//! Deleted files (`[deleted]/node/…`, ADR 0028): F2FS never rewrites node blocks in
//! place. The inode block of a deleted file remains until its segment is
//! reallocated. Only the node segments are read (segment type according to the SIT), never the
//! data segments. An inode block that is invalid in the checkpoint's state (SIT bitmap
//! incl. SIT journal) and whose inode number is free today or belongs to another file
//! (different `i_generation`) is a deleted file; older versions of still existing files
//! do not count. Per file the youngest version applies (checkpoint version in the footer); versions
//! with `i_links > 0` take precedence over one already unlinked. The name comes from `i_name`,
//! the path from `i_pino` (existing or likewise deleted directories, otherwise `[orphan]`).
//! The content is only returned if all data blocks are free according to the SIT, still belong
//! to the same node according to the summary area (SSA), and all direct/indirect node blocks of the file with
//! a matching footer were found; otherwise the file appears with name and times, size 0.
//! Inline data lies in the inode block and is always complete. Not detected: files whose
//! inode block has been overwritten.
//!
//! Roll-forward (`fs/f2fs/recovery.c`): what was written via `fsync` but not captured by any checkpoint
//! (volume unmounted uncleanly) hangs as a chain of node blocks behind the
//! checkpoint: start at the next free block of the warm node log (`cur_node_segno[1]`,
//! `cur_node_blkoff[1]`), continuing via `next_blkaddr` in the footer as long as `cp_ver` in the footer matches the
//! checkpoint (version, with `CP_CRC_RECOVERY` plus the checkpoint's checksum in the upper
//! half). Like the driver at mount time, the reader takes, per inode with an fsync mark, all
//! chain blocks up to the last fsync mark: the youngest inode block replaces the NAT entry,
//! direct node blocks replace their section of the block list (position from the node number in the
//! footer; the matching indirect blocks are only written by the next checkpoint), new files with
//! a dentry mark appear under `i_pino`/`i_name` as allocated files. The chain blocks and
//! their data blocks count as allocated (not deleted, not unallocated). Limits: names deleted,
//! renamed or overwritten after the checkpoint and new xattr blocks are
//! not replayed; the old blocks of a file rewritten via fsync stay allocated.
//!
//! Unallocated space ([`FileSystem::unallocated`]): blocks of the main area that the SIT in the
//! checkpoint's state does not list as valid, excluding the blocks of the roll-forward chain.

use super::util::{
    Index, MAX_DEPTH, MAX_FILE_SIZE, RunList, RunReader, allocated_bytes, check_count, check_size,
    component, join, le16, le32, le64, path_name, read_vec, sub, u8_at, utf16le, with_lost,
};
use super::{FileSystem, FreeSpace};
use crate::{BlockDevice, Entry, ImageError, ReadSeek, Result};
use std::collections::hash_map::Entry as MapEntry;
use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::sync::Arc;

const FMT: &str = "f2fs";
const MAGIC: u32 = 0xF2F5_2010;
const BLOCK: u64 = 4096;
const NAT_ENTRY_SIZE: usize = 9;
const NAT_PER_BLOCK: u32 = 455;
const ADDRS_PER_INODE: usize = 923;
const ADDRS_PER_BLOCK: usize = 1018;
const NIDS_PER_BLOCK: usize = 1018;
const I_ADDR: usize = 360;
const I_NID: usize = I_ADDR + ADDRS_PER_INODE * 4;
const DEFAULT_INLINE_XATTR_ADDRS: usize = 50;

const INLINE_XATTR: u8 = 0x01;
const INLINE_DATA: u8 = 0x02;
const INLINE_DENTRY: u8 = 0x04;
const EXTRA_ATTR: u8 = 0x20;
const FADVISE_ENCRYPT: u8 = 0x04;
const F2FS_COMPR_FL: u32 = 0x04;
const FEATURE_FLEXIBLE_INLINE_XATTR: u32 = 0x40;

const CP_COMPACT_SUM: u32 = 0x4;
const CP_UMOUNT: u32 = 0x1;
const CP_FASTBOOT: u32 = 0x20;
const CP_LARGE_NAT_BITMAP: u32 = 0x400;
const CP_CRC_RECOVERY: u32 = 0x40;
const CP_NOCRC_RECOVERY: u32 = 0x200;
/// Footer marks of a node block (`flag`): fsync, new directory entry; from bit 3 the
/// number of the node in the file's tree.
const NODE_FSYNC: u32 = 1 << 1;
const NODE_DENT: u32 = 1 << 2;
const NODE_OFS_SHIFT: u32 = 3;
/// At most this many blocks of the roll-forward chain are followed.
const MAX_RF_CHAIN: usize = 1 << 18;

const S_IFMT: u16 = 0xF000;
const S_IFREG: u16 = 0x8000;
const S_IFDIR: u16 = 0x4000;
const MAX_DIR_BYTES: u64 = 256 << 20;

/// State of the deleted files: from leftover node blocks.
const STATE: &str = "node";
/// The SIT bitmap covers 512 blocks per segment (`log_blocks_per_seg` = 9, as the kernel requires).
const SEG_BLOCKS: u64 = 512;
const SIT_ENTRY_SIZE: usize = 74;
const SIT_PER_BLOCK: u64 = 55;
const SIT_MAP: usize = 64;
/// Segment types of the SIT: 0–2 data, 3–5 nodes (hot, warm, cold).
const SEG_NODE_MIN: u8 = 3;
const SEG_NODE_MAX: u8 = 5;
/// Footer of a node block: nid, ino, flag, cp_ver, next_blkaddr.
const FOOTER: usize = 4072;

pub(crate) fn detect(b: &[u8]) -> bool {
    le32(b, 1024) == MAGIC
}

pub(crate) struct F2fs {
    dev: Arc<dyn BlockDevice>,
    /// Blocks of the file system that lie in the image (declared size, at most the device).
    blocks: u64,
    /// Blocks according to the superblock; more than `blocks` in a truncated image.
    declared_blocks: u64,
    nat_blkaddr: u64,
    log_blocks_per_seg: u32,
    nat_bitmap: Vec<u8>,
    nat_journal: HashMap<u32, u32>,
    flexible_inline_xattr: bool,
    index: Index<Loc>,
    /// Allocation according to the SIT; `None` if it is not readable (then neither deleted files
    /// nor `unallocated`).
    sit: Option<Arc<Sit>>,
    deleted: Vec<Deleted>,
    /// Leftover direct/indirect node blocks of deleted files: (ino, nid) → block.
    stale_nodes: HashMap<(u32, u32), u32>,
    /// Roll-forward: ino → (sequence number of the direct node → block address in the chain).
    rf_dnodes: HashMap<u32, HashMap<u32, u32>>,
    /// Unreadable directories skipped during the walk (for `warnings()`).
    skipped_dirs: usize,
    /// Directory entries skipped because their inode is unreadable (for `warnings()`).
    skipped_entries: usize,
    /// NAT blocks read, by block address (at most [`MAX_NAT_CACHE`]): every inode and
    /// every node block of a file is looked up via the NAT, one block carries 455 entries.
    nat_cache: std::sync::Mutex<HashMap<u64, Arc<Vec<u8>>>>,
}

/// This many NAT blocks (4 KiB each) stay in memory.
const MAX_NAT_CACHE: usize = 8192;

/// Where a file from `entries()` lies.
#[derive(Clone, Copy)]
enum Loc {
    /// Inode number in the checkpoint's state.
    Live(u32),
    /// Index into `F2fs::deleted`.
    Deleted(usize),
}

/// A deleted file.
struct Deleted {
    ino: u32,
    /// Block address of the leftover inode block.
    addr: u32,
    /// Content recoverable (all blocks free, node blocks present).
    ok: bool,
    /// Byte offset of the first data block (not for inline data).
    first: Option<u64>,
}

/// Allocation of the main area according to the SIT (current checkpoint incl. SIT journal).
struct Sit {
    main_blkaddr: u64,
    segs: u64,
    /// 64 bytes of validity bitmap per segment (MSB first).
    maps: Vec<u8>,
    /// Segment type per segment.
    types: Vec<u8>,
    ssa_blkaddr: u64,
    /// Active segments: their summary is in the checkpoint, not in the SSA.
    cursegs: Vec<u64>,
}

impl Sit {
    /// Is the block valid in the checkpoint's state? Outside the main area: yes
    /// (metadata, never free).
    fn valid(&self, blk: u64) -> bool {
        let Some(rel) = blk.checked_sub(self.main_blkaddr) else {
            return true;
        };
        if rel >= self.segs * SEG_BLOCKS {
            return true;
        }
        let i = (rel / SEG_BLOCKS) as usize * SIT_MAP + (rel % SEG_BLOCKS / 8) as usize;
        self.maps
            .get(i)
            .is_none_or(|b| b & (0x80 >> (rel & 7)) != 0)
    }

    /// Marks a block of the main area as allocated (roll-forward chain).
    fn set_valid(&mut self, blk: u64) {
        if !self.in_main(blk) {
            return;
        }
        let rel = blk - self.main_blkaddr;
        let i = (rel / SEG_BLOCKS) as usize * SIT_MAP + (rel % SEG_BLOCKS / 8) as usize;
        if let Some(b) = self.maps.get_mut(i) {
            *b |= 0x80 >> (rel & 7);
        }
    }

    fn in_main(&self, blk: u64) -> bool {
        blk >= self.main_blkaddr && blk - self.main_blkaddr < self.segs * SEG_BLOCKS
    }

    fn is_node_seg(&self, seg: u64) -> bool {
        self.types
            .get(seg as usize)
            .is_some_and(|t| (SEG_NODE_MIN..=SEG_NODE_MAX).contains(t))
    }
}

/// Source of the direct/indirect node blocks when building the block list.
#[derive(Clone, Copy)]
enum Src {
    /// Via the NAT (allocated file).
    Live,
    /// Leftover node blocks of the deleted file with this inode number.
    Stale(u32),
}

/// State while building a block list.
struct Cx {
    src: Src,
    /// Budget: node blocks read plus data blocks mapped ≤ blocks in the FS.
    budget: u64,
    /// Deleted files only: a data block is allocated today or belongs to another node
    /// according to the SSA, or a node block is missing.
    lost: bool,
    /// Ranges of the file whose block address is lost (node block unreadable, address outside
    /// the file system); holes are not among them.
    gone: RunList,
    /// Last SSA block read (segment, content).
    ssa: Option<(u64, Vec<u8>)>,
    /// Inode with direct node blocks from the roll-forward chain (`F2fs::rf_dnodes`).
    rf: Option<u32>,
    /// Number of addresses in the inode block: the first direct node starts there.
    base: u64,
}

impl Cx {
    fn new(src: Src, budget: u64) -> Cx {
        Cx {
            src,
            budget,
            lost: false,
            gone: RunList::new(),
            ssa: None,
            rf: None,
            base: 0,
        }
    }
}

/// Version of an inode block that is invalid in the checkpoint's state.
struct Cand {
    addr: u32,
    ver: u32,
    /// `i_ctime` in nanoseconds: orders versions of the same checkpoint.
    ctime: u128,
    links: u32,
    mode: u16,
    advise: u8,
    pino: u32,
    name: String,
    has_nids: bool,
}

impl Cand {
    /// Rank: versions not unlinked first, then the youngest.
    fn rank(&self) -> (bool, u32, u128, u32) {
        (self.links > 0, self.ver, self.ctime, self.addr)
    }
}

struct Inode {
    raw: Vec<u8>,
    mode: u16,
    size: u64,
    inline: u8,
    flags: u32,
    advise: u8,
}

impl Inode {
    fn extra_slots(&self) -> usize {
        if self.inline & EXTRA_ATTR != 0 {
            (le16(&self.raw, I_ADDR) as usize / 4).min(ADDRS_PER_INODE)
        } else {
            0
        }
    }
}

impl F2fs {
    pub(crate) fn open(dev: Arc<dyn BlockDevice>) -> Result<F2fs> {
        // first valid superblock (copy 1 in block 0, copy 2 in block 1)
        let mut sb = None;
        for blk in 0..2u64 {
            let b = read_vec(dev.as_ref(), blk * BLOCK + 1024, 3072, FMT)?;
            if le32(&b, 0) == MAGIC && le32(&b, 16) == 12 && (1..=12).contains(&le32(&b, 20)) {
                sb = Some(b);
                break;
            }
        }
        let sb = sb.ok_or_else(|| ImageError::corrupt(FMT, "no valid superblock"))?;
        let log_blocks_per_seg = le32(&sb, 20);
        let blocks_per_seg = 1u64 << log_blocks_per_seg;
        let declared_blocks = le64(&sb, 36);
        let blocks = declared_blocks.min(dev.size() / BLOCK);
        let cp_blkaddr = le32(&sb, 76) as u64;
        let nat_blkaddr = le32(&sb, 84) as u64;
        let cp_payload = le32(&sb, 1664) as u64;
        let feature = le32(&sb, 2180);
        let root_ino = le32(&sb, 96);
        let segs_nat = le32(&sb, 60) as u64;
        if cp_blkaddr >= blocks || nat_blkaddr >= blocks || segs_nat == 0 {
            return Err(ImageError::corrupt(FMT, "area addresses invalid"));
        }

        // newest valid checkpoint from the two CP packs
        let mut best: Option<(u64, u64, Vec<u8>)> = None;
        for pack in 0..2u64 {
            let start = cp_blkaddr + pack * blocks_per_seg;
            let Ok(cp) = read_vec(dev.as_ref(), start * BLOCK, BLOCK as usize, FMT) else {
                continue;
            };
            let ver = le64(&cp, 0);
            let total = le32(&cp, 136) as u64;
            if total < 2 || total > blocks_per_seg {
                continue;
            }
            let Ok(tail) = read_vec(
                dev.as_ref(),
                (start + total - 1) * BLOCK,
                BLOCK as usize,
                FMT,
            ) else {
                continue;
            };
            if le64(&tail, 0) != ver || !cp_crc_ok(&cp) {
                continue;
            }
            if best.as_ref().is_none_or(|b| ver > b.0) {
                best = Some((ver, start, cp));
            }
        }
        let (_, cp_start, cp) =
            best.ok_or_else(|| ImageError::corrupt(FMT, "no valid checkpoint"))?;
        let flags = le32(&cp, 132);
        let total = le32(&cp, 136) as u64;
        let sit_bm = le32(&cp, 156) as usize;
        let nat_bm = le32(&cp, 160) as usize;
        let nat_off = if flags & CP_LARGE_NAT_BITMAP != 0 {
            192 + 4
        } else if cp_payload > 0 {
            192
        } else {
            192 + sit_bm
        };
        let nat_bitmap = sub(&cp, nat_off, nat_bm).to_vec();
        if nat_bitmap.len() != nat_bm {
            return Err(ImageError::corrupt(
                FMT,
                "NAT bitmap outside the checkpoint",
            ));
        }
        // NAT journal: in the summary block for CURSEG_HOT_DATA
        let mut nat_journal = HashMap::new();
        let (sum_blk, jofs) = if flags & CP_COMPACT_SUM != 0 {
            (cp_start + le32(&cp, 140) as u64, 0)
        } else if flags & (CP_UMOUNT | CP_FASTBOOT) != 0 {
            ((cp_start + total).saturating_sub(7), 3584)
        } else {
            ((cp_start + total).saturating_sub(4), 3584)
        };
        if let Ok(sum) = read_vec(dev.as_ref(), sum_blk * BLOCK, BLOCK as usize, FMT) {
            let n = (le16(&sum, jofs) as usize).min(38);
            for i in 0..n {
                let e = jofs + 2 + i * 13;
                nat_journal.insert(le32(&sum, e), le32(&sum, e + 9));
            }
        }
        // SIT bitmap of the checkpoint and SIT journal (summary block for CURSEG_COLD_DATA).
        let sit_bitmap = if flags & CP_LARGE_NAT_BITMAP != 0 {
            sub(&cp, 192 + 4 + nat_bm, sit_bm).to_vec()
        } else if cp_payload > 0 {
            if sit_bm as u64 <= cp_payload.saturating_mul(BLOCK) {
                read_vec(dev.as_ref(), (cp_start + 1) * BLOCK, sit_bm, FMT).unwrap_or_default()
            } else {
                Vec::new()
            }
        } else {
            sub(&cp, 192, sit_bm).to_vec()
        };
        let (sit_sum, sit_jofs) = if flags & CP_COMPACT_SUM != 0 {
            (sum_blk, 507)
        } else {
            (sum_blk + 2, 3584)
        };
        let sit = if log_blocks_per_seg == 9 && sit_bitmap.len() == sit_bm {
            load_sit(
                dev.as_ref(),
                &sb,
                &cp,
                blocks,
                &sit_bitmap,
                sit_sum,
                sit_jofs,
            )
        } else {
            None
        };
        let flexible_inline_xattr = feature & FEATURE_FLEXIBLE_INLINE_XATTR != 0;
        let mut sit = sit;
        let rf = roll_forward(
            dev.as_ref(),
            &cp,
            le32(&sb, 92) as u64,
            blocks,
            flexible_inline_xattr,
            sit.as_mut(),
        );
        // The youngest inode block of the chain counts like an entry of the NAT journal.
        for &(ino, addr, _) in &rf.inodes {
            nat_journal.insert(ino, addr);
        }
        let mut fs = F2fs {
            dev,
            blocks,
            declared_blocks,
            nat_blkaddr,
            log_blocks_per_seg,
            nat_bitmap,
            nat_journal,
            flexible_inline_xattr,
            index: Index::new(Vec::new()),
            sit: sit.map(Arc::new),
            deleted: Vec::new(),
            stale_nodes: HashMap::new(),
            rf_dnodes: rf.dnodes,
            skipped_dirs: 0,
            skipped_entries: 0,
            nat_cache: std::sync::Mutex::new(HashMap::new()),
        };
        let (mut live, dirs, (skipped, skipped_entries)) = fs.walk(root_ino)?;
        fs.skipped_dirs = skipped;
        fs.skipped_entries = skipped_entries;
        fs.recover_dentries(&rf.inodes, &dirs, &mut live);
        let mut items: Vec<(Entry, Loc)> =
            live.into_iter().map(|(e, i)| (e, Loc::Live(i))).collect();
        // Deleted files are a bonus: an error there does not prevent reading.
        if let Ok(del) = fs.scan_deleted(&dirs, HashSet::new()) {
            for (e, d) in del {
                items.push((e, Loc::Deleted(fs.deleted.len())));
                fs.deleted.push(d);
            }
        }
        fs.index = Index::new(items);
        Ok(fs)
    }

    /// Node ID → block address via NAT journal or NAT (current copy according to the bitmap).
    fn nat(&self, nid: u32) -> Result<u32> {
        if let Some(&a) = self.nat_journal.get(&nid) {
            return Ok(a);
        }
        let block_off = (nid / NAT_PER_BLOCK) as u64;
        let bps = 1u64 << self.log_blocks_per_seg;
        let seg_off = block_off >> self.log_blocks_per_seg;
        let mut addr =
            self.nat_blkaddr + (seg_off << self.log_blocks_per_seg << 1) + (block_off & (bps - 1));
        let byte = (block_off >> 3) as usize;
        if byte >= self.nat_bitmap.len() {
            return Err(ImageError::corrupt(
                FMT,
                format!("node {nid} outside the NAT"),
            ));
        }
        if self.nat_bitmap[byte] & (0x80 >> (block_off & 7)) != 0 {
            addr += bps;
        }
        let e = (nid % NAT_PER_BLOCK) as usize * NAT_ENTRY_SIZE;
        if let Ok(c) = self.nat_cache.lock()
            && let Some(b) = c.get(&addr)
        {
            return Ok(le32(b, e + 5));
        }
        let b = Arc::new(read_vec(
            self.dev.as_ref(),
            addr * BLOCK,
            BLOCK as usize,
            FMT,
        )?);
        let v = le32(&b, e + 5);
        if let Ok(mut c) = self.nat_cache.lock() {
            if c.len() >= MAX_NAT_CACHE {
                c.clear();
            }
            c.insert(addr, b);
        }
        Ok(v)
    }

    /// Reads a node block and checks that the footer matches the node ID.
    fn node(&self, nid: u32) -> Result<Vec<u8>> {
        let addr = self.nat(nid)? as u64;
        if addr == 0 || addr >= self.blocks {
            return Err(ImageError::corrupt(
                FMT,
                format!("node {nid} without a valid address"),
            ));
        }
        let b = read_vec(self.dev.as_ref(), addr * BLOCK, BLOCK as usize, FMT)?;
        if le32(&b, 4072) != nid {
            return Err(ImageError::corrupt(
                FMT,
                format!("node footer does not match {nid}"),
            ));
        }
        Ok(b)
    }

    fn inode(&self, ino: u32) -> Result<Inode> {
        let raw = self.node(ino)?;
        if le32(&raw, 4076) != ino {
            return Err(ImageError::corrupt(FMT, "not an inode block"));
        }
        Ok(inode_from(raw))
    }

    /// Node block of a file: via the NAT or, for deleted files, the leftover
    /// block with a matching footer (nid and ino).
    fn node_of(&self, src: Src, nid: u32) -> Result<Vec<u8>> {
        match src {
            Src::Live => self.node(nid),
            Src::Stale(ino) => {
                let addr = self
                    .stale_nodes
                    .get(&(ino, nid))
                    .copied()
                    .ok_or_else(|| ImageError::corrupt(FMT, "node block no longer present"))?;
                let b = read_vec(self.dev.as_ref(), addr as u64 * BLOCK, BLOCK as usize, FMT)?;
                if le32(&b, FOOTER) != nid || le32(&b, FOOTER + 4) != ino {
                    return Err(ImageError::corrupt(FMT, "node block overwritten"));
                }
                Ok(b)
            }
        }
    }

    /// Is data block `addr` of a deleted file still untouched? Free according to the SIT and,
    /// where the SSA provides information, last allocated by node `owner`.
    fn block_untouched(&self, addr: u64, owner: u32, cx: &mut Cx) -> bool {
        let Some(sit) = &self.sit else { return false };
        if !sit.in_main(addr) || sit.valid(addr) {
            return false;
        }
        let rel = addr - sit.main_blkaddr;
        let seg = rel / SEG_BLOCKS;
        if sit.cursegs.contains(&seg) {
            return true;
        }
        if cx.ssa.as_ref().is_none_or(|(s, _)| *s != seg) {
            let b = read_vec(
                self.dev.as_ref(),
                (sit.ssa_blkaddr + seg) * BLOCK,
                BLOCK as usize,
                FMT,
            )
            .unwrap_or_default();
            cx.ssa = Some((seg, b));
        }
        let nid = cx
            .ssa
            .as_ref()
            .map_or(0, |(_, b)| le32(b, (rel % SEG_BLOCKS) as usize * 7));
        // 0: no information (summary never written or not readable).
        nid == 0 || nid == owner
    }

    /// Address slots reserved for inline xattrs, as the kernel determines them
    /// (`do_read_inode`): with `flexible_inline_xattr` the number is in the inode; otherwise it is 50
    /// as soon as inline xattrs **or** inline dentries are present – an inline directory
    /// reserves the space even without `INLINE_XATTR` (mount option `noinline_xattr`).
    fn inline_xattr_slots(&self, ino: &Inode) -> usize {
        inline_xattr_slots(
            ino.inline,
            self.flexible_inline_xattr,
            le16(&ino.raw, I_ADDR + 2),
        )
    }

    /// Inline area (data or dentries) of an inode.
    fn inline_area<'a>(&self, ino: &'a Inode) -> &'a [u8] {
        let extra = ino.extra_slots();
        let slots = ADDRS_PER_INODE.saturating_sub(extra + self.inline_xattr_slots(ino) + 1);
        sub(&ino.raw, I_ADDR + (extra + 1) * 4, slots * 4)
    }

    /// Data blocks of a file as runs. `cx` determines the source of the node blocks and, for deleted
    /// files, records whether something is lost. The `owner` of the blocks in the inode is the inode itself.
    fn runs_cx(&self, ino: &Inode, cx: &mut Cx) -> Result<RunList> {
        check_size(ino.size, FMT)?;
        let owner = le32(&ino.raw, FOOTER);
        let mut rl = RunList::new();
        let nblocks = ino.size.div_ceil(BLOCK);
        let extra = ino.extra_slots();
        let addrs = ADDRS_PER_INODE.saturating_sub(extra + self.inline_xattr_slots(ino));
        cx.base = addrs as u64;
        cx.rf =
            (matches!(cx.src, Src::Live) && self.rf_dnodes.contains_key(&owner)).then_some(owner);
        let mut lblk = 0u64;
        for i in 0..addrs {
            if lblk >= nblocks {
                return Ok(rl);
            }
            self.map(
                &mut rl,
                lblk,
                le32(&ino.raw, I_ADDR + (extra + i) * 4),
                owner,
                cx,
            )?;
            lblk += 1;
        }
        // i_nid[0..2] direct, [2..4] indirect, [4] double indirect
        for (k, level) in [0u32, 0, 1, 1, 2].iter().enumerate() {
            if lblk >= nblocks {
                break;
            }
            let nid = le32(&ino.raw, I_NID + k * 4);
            self.node_tree(&mut rl, nid, *level, &mut lblk, nblocks, cx)?;
        }
        Ok(rl)
    }

    fn map(&self, rl: &mut RunList, lblk: u64, addr: u32, owner: u32, cx: &mut Cx) -> Result<()> {
        // 0 = NULL_ADDR, 0xFFFFFFFF = NEW_ADDR, 0xFFFFFFFE = COMPRESS_ADDR: hole
        if addr != 0 && addr < 0xFFFF_FFFE && (addr as u64) < self.blocks {
            spend(&mut cx.budget)?;
            if matches!(cx.src, Src::Stale(_)) && !self.block_untouched(addr as u64, owner, cx) {
                cx.lost = true;
            }
            rl.push(lblk * BLOCK, BLOCK, Some(addr as u64 * BLOCK));
        } else if addr != 0
            && addr < 0xFFFF_FFFE
            && (addr as u64) < self.declared_blocks
            && matches!(cx.src, Src::Live)
        {
            // In the file system, but beyond the end of a truncated image: the block stays in
            // the list, so reading it fails ("data block outside the device") and the file is
            // reported as unreadable – instead of a hole that reads as zeros under the same name
            // and size.
            spend(&mut cx.budget)?;
            rl.push(lblk * BLOCK, BLOCK, Some(addr as u64 * BLOCK));
        } else if addr != 0 && addr < 0xFFFF_FFFE {
            cx.lost = true;
            cx.gone.push(lblk * BLOCK, BLOCK, None);
        }
        Ok(())
    }

    fn node_tree(
        &self,
        rl: &mut RunList,
        nid: u32,
        level: u32,
        lblk: &mut u64,
        nblocks: u64,
        cx: &mut Cx,
    ) -> Result<()> {
        let span = (ADDRS_PER_BLOCK as u64) * (NIDS_PER_BLOCK as u64).pow(level);
        // Roll-forward: direct node blocks from the chain take precedence over the tree, and the way
        // to them (indirect blocks) may still be missing in the checkpoint's state.
        let rf = cx.rf.and_then(|i| self.rf_dnodes.get(&i).map(|m| (i, m)));
        let first = (*lblk).saturating_sub(cx.base) / ADDRS_PER_BLOCK as u64;
        let mut b = None;
        let mut missing = false;
        if let (0, Some((ino, m))) = (level, rf) {
            let addr = u32::try_from(first).ok().and_then(|k| m.get(&k));
            if let Some(&addr) = addr {
                spend(&mut cx.budget)?;
                b = read_vec(self.dev.as_ref(), addr as u64 * BLOCK, BLOCK as usize, FMT)
                    .ok()
                    .filter(|b| le32(b, FOOTER + 4) == ino && le32(b, FOOTER) != ino);
            }
        }
        if b.is_none() && nid != 0 {
            spend(&mut cx.budget)?;
            // For files from the chain the NAT may still point to foreign, old blocks for new
            // node IDs: the footer must also name the inode.
            b = self
                .node_of(cx.src, nid)
                .ok()
                .filter(|b| rf.is_none_or(|(ino, _)| le32(b, FOOTER + 4) == ino));
            missing = b.is_none();
            cx.lost |= missing;
        }
        let Some(b) = b else {
            let below = first..first.saturating_add(span / ADDRS_PER_BLOCK as u64);
            if level > 0 && rf.is_some_and(|(_, m)| m.keys().any(|&k| below.contains(&(k as u64))))
            {
                for _ in 0..NIDS_PER_BLOCK {
                    if *lblk >= nblocks {
                        break;
                    }
                    self.node_tree(rl, 0, level - 1, lblk, nblocks, cx)?;
                }
                return Ok(());
            }
            if missing {
                cx.gone.push(*lblk * BLOCK, span * BLOCK, None);
            }
            *lblk += span;
            return Ok(());
        };
        let nid = le32(&b, FOOTER);
        if level == 0 {
            for i in 0..ADDRS_PER_BLOCK {
                if *lblk >= nblocks {
                    break;
                }
                self.map(rl, *lblk, le32(&b, i * 4), nid, cx)?;
                *lblk += 1;
            }
        } else {
            for i in 0..NIDS_PER_BLOCK {
                if *lblk >= nblocks {
                    break;
                }
                self.node_tree(rl, le32(&b, i * 4), level - 1, lblk, nblocks, cx)?;
            }
        }
        Ok(())
    }

    /// Roll-forward: enter new files whose inode block in the chain carries a dentry mark and
    /// which are in no directory in the checkpoint's state under `i_pino`/`i_name`.
    /// Only into existing directories and only if the path is still free.
    fn recover_dentries(
        &self,
        inodes: &[(u32, u32, bool)],
        dirs: &HashMap<u32, String>,
        live: &mut Vec<(Entry, u32)>,
    ) {
        if !inodes.iter().any(|i| i.2) {
            return;
        }
        let known: HashSet<u32> = live.iter().map(|l| l.1).collect();
        let mut paths: HashSet<String> = live.iter().map(|l| l.0.path.clone()).collect();
        for &(n, _, dent) in inodes {
            if !dent || known.contains(&n) || dirs.contains_key(&n) {
                continue;
            }
            let Ok(ino) = self.inode(n) else { continue };
            let len = le32(&ino.raw, 88) as usize;
            if ino.mode & S_IFMT != S_IFREG
                || ino.advise & FADVISE_ENCRYPT != 0
                || le32(&ino.raw, 12) == 0
                || check_size(ino.size, FMT).is_err()
                || len == 0
                || len > 255
            {
                continue;
            }
            let name = path_name(String::from_utf8_lossy(sub(&ino.raw, 92, len)).into_owned());
            let Some(name) = name else { continue };
            let Some(parent) = dirs.get(&le32(&ino.raw, 84)) else {
                continue;
            };
            let path = join(parent, &name);
            if !paths.insert(path.clone()) {
                continue;
            }
            let mut e = Entry::new(path, ino.size);
            set_times(&mut e, &ino);
            e.inode = Some(n.to_string());
            live.push((e, n));
        }
    }

    /// Reads the node segments (allocated and free ones; the segment type persists until
    /// reallocation) and calls `f(block address, valid according to SIT, block)` for every block.
    fn each_node_block(
        &self,
        sit: &Sit,
        mut f: impl FnMut(u64, bool, &[u8]) -> Result<()>,
    ) -> Result<()> {
        let mut buf = vec![0u8; (SEG_BLOCKS * BLOCK) as usize];
        for seg in 0..sit.segs {
            if !sit.is_node_seg(seg) {
                continue;
            }
            let start = sit.main_blkaddr + seg * SEG_BLOCKS;
            if self.dev.read_exact_at(start * BLOCK, &mut buf).is_err() {
                continue;
            }
            for (k, b) in buf.as_chunks::<{ BLOCK as usize }>().0.iter().enumerate() {
                let blk = start + k as u64;
                f(blk, sit.valid(blk), b)?;
            }
        }
        Ok(())
    }

    /// Searches for deleted files in leftover inode blocks of the node segments
    /// (see module docs). `dirs`: paths of the existing directories.
    fn scan_deleted(
        &mut self,
        dirs: &HashMap<u32, String>,
        mut taken: HashSet<String>,
    ) -> Result<Vec<(Entry, Deleted)>> {
        let Some(sit) = self.sit.clone() else {
            return Ok(Vec::new());
        };
        self.scan_deleted_with(&sit, dirs, &mut taken)
    }

    fn scan_deleted_with(
        &mut self,
        sit: &Sit,
        dirs: &HashMap<u32, String>,
        taken: &mut HashSet<String>,
    ) -> Result<Vec<(Entry, Deleted)>> {
        // Pass 1: generation of the existing inodes and invalid inode blocks. With a
        // roll-forward chain two generations may be allocated for one inode number.
        let mut live_gen: HashSet<(u32, u32)> = HashSet::new();
        let mut cands: HashMap<(u32, u32), Cand> = HashMap::new();
        self.each_node_block(sit, |blk, valid, b| {
            let nid = le32(b, FOOTER);
            if nid == 0 || nid != le32(b, FOOTER + 4) {
                return Ok(());
            }
            let generation = le32(b, 68);
            if valid {
                live_gen.insert((nid, generation));
                return Ok(());
            }
            let Some(c) = candidate(b, blk) else {
                return Ok(());
            };
            match cands.entry((nid, generation)) {
                MapEntry::Occupied(mut o) => {
                    if c.rank() > o.get().rank() {
                        o.insert(c);
                    }
                }
                MapEntry::Vacant(v) => {
                    v.insert(c);
                }
            }
            check_count(cands.len(), FMT)
        })?;
        // Older versions of existing files are not deleted.
        cands.retain(|key, _| !live_gen.contains(key));
        drop(live_gen);
        if cands.is_empty() {
            return Ok(Vec::new());
        }
        // Deleted directories for the paths; per inode number the youngest version.
        let mut del_dirs: HashMap<u32, &Cand> = HashMap::new();
        for ((ino, _), c) in &cands {
            if c.mode & S_IFMT == S_IFDIR && del_dirs.get(ino).is_none_or(|o| c.rank() > o.rank()) {
                del_dirs.insert(*ino, c);
            }
        }
        let mut files: Vec<(u32, &Cand)> = cands
            .iter()
            .filter(|(_, c)| c.mode & S_IFMT == S_IFREG && c.advise & FADVISE_ENCRYPT == 0)
            .map(|((ino, _), c)| (*ino, c))
            .collect();
        files.sort_by_key(|(ino, c)| (*ino, c.addr));

        // Pass 2, only if needed: direct/indirect node blocks of the deleted files.
        let wanted: HashSet<u32> = files
            .iter()
            .filter(|(_, c)| c.has_nids)
            .map(|(i, _)| *i)
            .collect();
        if !wanted.is_empty() {
            let mut found: HashMap<(u32, u32), (u32, u32)> = HashMap::new();
            self.each_node_block(sit, |blk, valid, b| {
                let (nid, ino) = (le32(b, FOOTER), le32(b, FOOTER + 4));
                if valid || nid == 0 || nid == ino || !wanted.contains(&ino) {
                    return Ok(());
                }
                let v = (le64(b, FOOTER + 12) as u32, blk as u32);
                let e = found.entry((ino, nid)).or_insert(v);
                if v > *e {
                    *e = v;
                }
                check_count(found.len(), FMT)
            })?;
            self.stale_nodes = found.into_iter().map(|(k, (_, a))| (k, a)).collect();
        }

        let mut out = Vec::with_capacity(files.len());
        for (ino, c) in files {
            let Ok(raw) = read_vec(
                self.dev.as_ref(),
                c.addr as u64 * BLOCK,
                BLOCK as usize,
                FMT,
            ) else {
                continue;
            };
            let inode = inode_from(raw);
            let (mut ok, mut first) = (true, None);
            if inode.inline & INLINE_DATA != 0 {
                ok = inode.size <= self.inline_area(&inode).len() as u64;
            } else if inode.size > 0 {
                let mut cx = Cx::new(Src::Stale(ino), self.blocks);
                match self.runs_cx(&inode, &mut cx) {
                    Ok(rl) => {
                        let runs = rl.finish(inode.size);
                        first = runs.iter().find_map(|r| r.phys);
                        // Without a single data block nothing is recoverable.
                        ok = !cx.lost && first.is_some();
                    }
                    Err(_) => ok = false,
                }
            }
            let parent = deleted_parent(c.pino, dirs, &del_dirs);
            let path = join(&parent, &c.name);
            // Same path more than once: the inode (then its block address) goes into the state
            // (`[deleted]/node#<ino>/…`), the path stays.
            let mut disc = None;
            if !taken.insert(path.clone()) {
                let mut d = ino.to_string();
                if !taken.insert(format!("{path}{}{d}", crate::STATE_DISC)) {
                    d = format!("{ino}-{}", c.addr);
                    taken.insert(format!("{path}{}{d}", crate::STATE_DISC));
                }
                disc = Some(d);
            }
            let mut e = Entry::deleted_in(
                STATE,
                disc.as_deref(),
                &path,
                if ok { inode.size } else { 0 },
            );
            // Content not recoverable: keep the size from the inode.
            e.recorded_size = (!ok && inode.size > 0).then_some(inode.size);
            set_times(&mut e, &inode);
            e.inode = Some(ino.to_string());
            out.push((
                e,
                Deleted {
                    ino,
                    addr: c.addr,
                    ok,
                    first: if ok { first } else { None },
                },
            ));
        }
        Ok(out)
    }

    /// Inode and block list of a deleted file with recoverable content.
    fn deleted_inode(&self, d: &Deleted) -> Result<Inode> {
        let raw = read_vec(
            self.dev.as_ref(),
            d.addr as u64 * BLOCK,
            BLOCK as usize,
            FMT,
        )?;
        if le32(&raw, FOOTER) != d.ino || le32(&raw, FOOTER + 4) != d.ino {
            return Err(ImageError::corrupt(FMT, "inode block overwritten"));
        }
        Ok(inode_from(raw))
    }

    /// Opens the content of an inode; `src` determines the source of the node blocks.
    fn open_inode(&self, ino: &Inode, src: Src, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        if ino.flags & F2FS_COMPR_FL != 0 {
            return Err(ImageError::Unsupported(format!(
                "F2FS-compressed file: {path}"
            )));
        }
        if ino.inline & INLINE_DATA != 0 {
            let area = self.inline_area(ino);
            if ino.size > area.len() as u64 {
                return Err(ImageError::corrupt(
                    FMT,
                    "inline file larger than the inline area",
                ));
            }
            return Ok(Box::new(Cursor::new(area[..ino.size as usize].to_vec())));
        }
        let mut cx = Cx::new(src, self.blocks);
        let runs = self.runs_cx(ino, &mut cx)?.finish(ino.size);
        let lost = cx.gone.finish(ino.size);
        let lost = lost.iter().map(|r| (r.logical, r.len)).collect();
        let r = RunReader::new(self.dev.clone(), runs, ino.size);
        Ok(with_lost(Box::new(r), "f2fs", lost))
    }

    /// Files, the paths of all directories (inode number → path, root = `""`) and the number of
    /// skipped (directories, directory entries whose inode is unreadable).
    #[allow(clippy::type_complexity)]
    fn walk(&self, root: u32) -> Result<(Vec<(Entry, u32)>, HashMap<u32, String>, (usize, usize))> {
        let mut skipped = 0usize;
        let mut skipped_entries = 0usize;
        let mut out = Vec::new();
        let mut dirs = HashMap::new();
        let mut seen = HashSet::new();
        let mut stack = vec![(root, String::new(), 0usize)];
        while let Some((dir_ino, path, depth)) = stack.pop() {
            if depth > MAX_DEPTH || !seen.insert(dir_ino) {
                continue;
            }
            let dir = match self.inode(dir_ino) {
                Ok(d) if d.mode & S_IFMT == S_IFDIR && d.advise & FADVISE_ENCRYPT == 0 => d,
                Ok(_) => continue,
                Err(e) if dir_ino == root => return Err(e),
                Err(_) => {
                    skipped += 1;
                    continue;
                }
            };
            dirs.insert(dir_ino, path.clone());
            let dentries = if dir.inline & INLINE_DENTRY != 0 {
                inline_dentries(self.inline_area(&dir))
            } else {
                if dir.size > MAX_DIR_BYTES || dir.size > self.blocks.saturating_mul(BLOCK) {
                    skipped += 1;
                    continue;
                }
                // A broken subdirectory only costs its content.
                let mut cx = Cx::new(Src::Live, self.blocks);
                let runs = match self.runs_cx(&dir, &mut cx) {
                    Ok(r) => r.finish(dir.size),
                    Err(e) if dir_ino == root => return Err(e),
                    Err(_) => {
                        skipped += 1;
                        continue;
                    }
                };
                let mut dentries = Vec::new();
                let mut blk = vec![0u8; BLOCK as usize];
                let mut unreadable = cx.lost;
                for r in runs {
                    let Some(p) = r.phys else { continue };
                    // A partial last block (size not block-aligned) still holds dentries.
                    for i in 0..r.len.div_ceil(BLOCK) {
                        if self.dev.read_exact_at(p + i * BLOCK, &mut blk).is_ok() {
                            dentries.extend(dentry_block(&blk));
                        } else {
                            unreadable = true;
                        }
                    }
                }
                // Partly readable: the rest is listed, the directory counts as damaged.
                skipped += usize::from(unreadable);
                dentries
            };
            for (name, child) in dentries {
                let Ok(ino) = self.inode(child) else {
                    // Counted: a file (or a whole directory) is missing from the list.
                    skipped_entries += 1;
                    continue;
                };
                if ino.advise & FADVISE_ENCRYPT != 0 {
                    continue;
                }
                let p = join(&path, &name);
                match ino.mode & S_IFMT {
                    S_IFDIR => stack.push((child, p, depth + 1)),
                    S_IFREG => {
                        let mut e = Entry::new(p, ino.size);
                        set_times(&mut e, &ino);
                        e.inode = Some(child.to_string());
                        out.push((e, child));
                        check_count(out.len(), FMT)?;
                    }
                    _ => {}
                }
            }
        }
        Ok((out, dirs, (skipped, skipped_entries)))
    }
}

fn inode_from(raw: Vec<u8>) -> Inode {
    Inode {
        mode: le16(&raw, 0),
        size: le64(&raw, 16),
        inline: u8_at(&raw, 3),
        flags: le32(&raw, 80),
        advise: u8_at(&raw, 2),
        raw,
    }
}

fn set_times(e: &mut Entry, ino: &Inode) {
    // i_atime/i_ctime/i_mtime (le64 seconds) at 32/40/48, their nanoseconds (le32) at 56/60/64.
    let r = &ino.raw;
    let at = |s: usize, ns: usize| (Some(le64(r, s) as i64), le32(r, ns));
    for (i, (s, ns)) in [
        (crate::T_A, at(32, 56)),
        (crate::T_C, at(40, 60)),
        (crate::T_M, at(48, 64)),
    ] {
        e.set_unix_ns(i, s, ns);
    }
    // i_crtime lies in the extra area (from offset 12, with nsec up to 24)
    if ino.inline & EXTRA_ATTR != 0 && le16(r, I_ADDR) >= 24 {
        e.set_unix_ns(
            crate::T_B,
            Some(le64(r, I_ADDR + 12) as i64),
            le32(r, I_ADDR + 20),
        );
    }
}

/// Checks an invalid node block with nid == ino for a plausible inode (file or
/// directory with a name).
fn candidate(b: &[u8], blk: u64) -> Option<Cand> {
    let mode = le16(b, 0);
    if !matches!(mode & S_IFMT, S_IFREG | S_IFDIR) || le64(b, 16) > MAX_FILE_SIZE {
        return None;
    }
    let len = le32(b, 88) as usize;
    if len == 0 || len > 255 {
        return None;
    }
    let name = component(String::from_utf8_lossy(sub(b, 92, len)).into_owned())?;
    Some(Cand {
        addr: u32::try_from(blk).ok()?,
        // With CP_CRC_RECOVERY the upper half carries the checkpoint's checksum.
        ver: le64(b, FOOTER + 12) as u32,
        ctime: u128::from(le64(b, 40)) * 1_000_000_000 + u128::from(le32(b, 60)),
        links: le32(b, 12),
        mode,
        advise: u8_at(b, 2),
        pino: le32(b, 84),
        name,
        has_nids: (0..5).any(|k| le32(b, I_NID + k * 4) != 0),
    })
}

/// Path of the parent directory of a deleted file: existing directory, otherwise a chain
/// of deleted directories, otherwise `[orphan]`.
fn deleted_parent(
    pino: u32,
    dirs: &HashMap<u32, String>,
    del_dirs: &HashMap<u32, &Cand>,
) -> String {
    let mut names: Vec<&str> = Vec::new();
    let mut cur = pino;
    let mut base = "[orphan]".to_string();
    for _ in 0..MAX_DEPTH {
        if let Some(p) = dirs.get(&cur) {
            base = p.clone();
            break;
        }
        let Some(c) = del_dirs.get(&cur) else { break };
        names.push(&c.name);
        cur = c.pino;
    }
    for n in names.iter().rev() {
        base = join(&base, n);
    }
    base
}

/// Reads the SIT (current copy per block according to the bitmap) and the SIT journal; `None` if the
/// area information is inconsistent or a block is not readable.
fn load_sit(
    dev: &dyn BlockDevice,
    sb: &[u8],
    cp: &[u8],
    blocks: u64,
    bitmap: &[u8],
    sum_blk: u64,
    jofs: usize,
) -> Option<Sit> {
    let sit_blkaddr = le32(sb, 80) as u64;
    let ssa_blkaddr = le32(sb, 88) as u64;
    let main_blkaddr = le32(sb, 92) as u64;
    let sit_blocks = (le32(sb, 56) as u64 / 2) * SEG_BLOCKS;
    if main_blkaddr == 0 || main_blkaddr >= blocks || sit_blkaddr >= blocks {
        return None;
    }
    let segs = (le32(sb, 68) as u64).min((blocks - main_blkaddr) / SEG_BLOCKS);
    let sit_needed = segs.div_ceil(SIT_PER_BLOCK);
    if segs == 0 || sit_needed > sit_blocks {
        return None;
    }
    let mut maps = vec![0u8; usize::try_from(segs).ok()?.checked_mul(SIT_MAP)?];
    let mut types = vec![0u8; segs as usize];
    let mut put = |seg: u64, e: &[u8]| {
        if seg < segs && e.len() >= 2 + SIT_MAP {
            let i = seg as usize;
            types[i] = (le16(e, 0) >> 10) as u8;
            maps[i * SIT_MAP..(i + 1) * SIT_MAP].copy_from_slice(&e[2..2 + SIT_MAP]);
        }
    };
    let mut b = vec![0u8; BLOCK as usize];
    for blk in 0..sit_needed {
        let second = bitmap
            .get((blk >> 3) as usize)
            .is_some_and(|x| x & (0x80 >> (blk & 7)) != 0);
        let addr = sit_blkaddr + blk + if second { sit_blocks } else { 0 };
        dev.read_exact_at(addr * BLOCK, &mut b).ok()?;
        for k in 0..SIT_PER_BLOCK {
            put(
                blk * SIT_PER_BLOCK + k,
                sub(&b, k as usize * SIT_ENTRY_SIZE, SIT_ENTRY_SIZE),
            );
        }
    }
    // SIT journal: (segno u32, SIT entry) × at most 6.
    if dev.read_exact_at(sum_blk * BLOCK, &mut b).is_ok() {
        let n = (le16(&b, jofs) as usize).min(6);
        for i in 0..n {
            let e = jofs + 2 + i * (4 + SIT_ENTRY_SIZE);
            put(le32(&b, e) as u64, sub(&b, e + 4, SIT_ENTRY_SIZE));
        }
    }
    // cur_node_segno[8] from 36, cur_data_segno[8] from 84.
    let cursegs = (0..8)
        .flat_map(|i| [le32(cp, 36 + i * 4), le32(cp, 84 + i * 4)])
        .filter(|s| *s != u32::MAX)
        .map(u64::from)
        .collect();
    Some(Sit {
        main_blkaddr,
        segs,
        maps,
        types,
        ssa_blkaddr,
        cursegs,
    })
}

/// What the roll-forward chain behind the checkpoint holds (see module docs).
#[derive(Default)]
struct RollForward {
    /// (ino, block address of the youngest inode block, dentry mark seen), in chain order.
    inodes: Vec<(u32, u32, bool)>,
    /// ino → (sequence number of the direct node → block address).
    dnodes: HashMap<u32, HashMap<u32, u32>>,
}

/// Sequence number of the direct node (0 = first behind the inode) from the node number in the
/// footer (`f2fs_start_bidx_of_node`); `None` for inode, indirect and xattr nodes.
fn dnode_index(ofs: u32) -> Option<u32> {
    let n = NIDS_PER_BLOCK as u32;
    let indirect = 2 * n + 4;
    match ofs {
        0 | 3 => None,
        1 | 2 => Some(ofs - 1),
        // XATTR_NODE_OFFSET, second indirect block, double indirect block.
        _ if ofs == u32::MAX >> NODE_OFS_SHIFT || ofs == 4 + n || ofs == 5 + 2 * n => None,
        _ if ofs <= indirect => Some(ofs - 2 - (ofs - 4) / (n + 1)),
        // Indirect blocks under the double indirect one.
        _ if (ofs - indirect - 2).is_multiple_of(n + 1) => None,
        _ => Some(ofs - 5 - (ofs - indirect - 3) / (n + 1)),
    }
}

/// Follows the roll-forward chain and marks its blocks including data blocks in `sit` as
/// allocated. As in the driver, only inodes with an fsync mark are taken, each up to the last
/// block so marked.
fn roll_forward(
    dev: &dyn BlockDevice,
    cp: &[u8],
    main_blkaddr: u64,
    blocks: u64,
    flexible: bool,
    mut sit: Option<&mut Sit>,
) -> RollForward {
    let mut out = RollForward::default();
    let flags = le32(cp, 132);
    let mut want = le64(cp, 0);
    let nocrc = flags & CP_NOCRC_RECOVERY != 0;
    if !nocrc && flags & CP_CRC_RECOVERY != 0 {
        want |= u64::from(le32(cp, le32(cp, 164) as usize)) << 32;
    }
    let matches = |ver: u64| {
        if nocrc {
            ver << 32 == want << 32
        } else {
            ver == want
        }
    };
    // Warm node log: cur_node_segno[1], cur_node_blkoff[1].
    let seg = le32(cp, 40);
    if main_blkaddr == 0 || seg == u32::MAX {
        return out;
    }
    let mut blk = main_blkaddr + u64::from(seg) * SEG_BLOCKS + u64::from(le16(cp, 70));
    // (Block, nid, ino, flag)
    let mut chain: Vec<(u64, u32, u32, u32)> = Vec::new();
    let mut seen = HashSet::new();
    let mut b = vec![0u8; BLOCK as usize];
    while blk >= main_blkaddr
        && blk < blocks
        && chain.len() < MAX_RF_CHAIN
        && seen.insert(blk)
        && dev.read_exact_at(blk * BLOCK, &mut b).is_ok()
        && matches(le64(&b, FOOTER + 12))
    {
        chain.push((
            blk,
            le32(&b, FOOTER),
            le32(&b, FOOTER + 4),
            le32(&b, FOOTER + 8),
        ));
        blk = u64::from(le32(&b, FOOTER + 20));
    }
    // Last fsync mark per inode.
    let mut last: HashMap<u32, usize> = HashMap::new();
    for (i, c) in chain.iter().enumerate() {
        if c.3 & NODE_FSYNC != 0 && c.1 != 0 && c.2 != 0 {
            last.insert(c.2, i);
        }
    }
    let mut ino_at: HashMap<u32, usize> = HashMap::new();
    for (i, &(blk, nid, ino, flag)) in chain.iter().enumerate() {
        if last.get(&ino).is_none_or(|&l| i > l) || dev.read_exact_at(blk * BLOCK, &mut b).is_err()
        {
            continue;
        }
        // Unchanged between the passes? (device with read errors)
        if le32(&b, FOOTER) != nid || le32(&b, FOOTER + 4) != ino {
            continue;
        }
        let Ok(addr) = u32::try_from(blk) else {
            continue;
        };
        let range = if nid == ino {
            let dent = flag & NODE_DENT != 0;
            match ino_at.get(&ino) {
                Some(&k) => {
                    out.inodes[k].1 = addr;
                    out.inodes[k].2 |= dent;
                }
                None => {
                    ino_at.insert(ino, out.inodes.len());
                    out.inodes.push((ino, addr, dent));
                }
            }
            let inline = u8_at(&b, 3);
            if inline & (INLINE_DATA | INLINE_DENTRY) != 0 {
                0..0
            } else {
                let extra = if inline & EXTRA_ATTR != 0 {
                    (le16(&b, I_ADDR) as usize / 4).min(ADDRS_PER_INODE)
                } else {
                    0
                };
                let xattr = inline_xattr_slots(inline, flexible, le16(&b, I_ADDR + 2));
                let n = ADDRS_PER_INODE.saturating_sub(extra + xattr);
                I_ADDR + extra * 4..I_ADDR + (extra + n) * 4
            }
        } else if let Some(k) = dnode_index(flag >> NODE_OFS_SHIFT) {
            out.dnodes.entry(ino).or_default().insert(k, addr);
            0..ADDRS_PER_BLOCK * 4
        } else {
            0..0
        };
        if let Some(sit) = sit.as_deref_mut() {
            sit.set_valid(blk);
            for a in sub(&b, range.start, range.len()).as_chunks::<4>().0 {
                let a = u32::from_le_bytes(*a);
                if a != 0 && a < 0xFFFF_FFFE {
                    sit.set_valid(u64::from(a));
                }
            }
        }
    }
    out
}

fn inline_xattr_slots(inline: u8, flexible: bool, on_disk: u16) -> usize {
    if flexible && inline & EXTRA_ATTR != 0 {
        on_disk as usize
    } else if inline & (INLINE_XATTR | INLINE_DENTRY) != 0 {
        DEFAULT_INLINE_XATTR_ADDRS
    } else {
        0
    }
}

/// Consumes one unit of the work budget (protection against broken node trees).
fn spend(budget: &mut u64) -> Result<()> {
    *budget = budget
        .checked_sub(1)
        .ok_or_else(|| ImageError::corrupt(FMT, "block list larger than the file system"))?;
    Ok(())
}

/// Checks the CRC32 of the checkpoint (seed = F2FS magic, not inverted).
fn cp_crc_ok(cp: &[u8]) -> bool {
    let off = le32(cp, 164) as usize;
    if !(192..=4092).contains(&off) {
        return false;
    }
    crc32_f2fs(&cp[..off]) == le32(cp, off)
}

fn crc32_f2fs(data: &[u8]) -> u32 {
    let mut crc = MAGIC;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    crc
}

/// Dentry slots: bitmap, dentries (hash u32, ino u32, name_len u16, type u8), name slots of 8 bytes each.
fn dentries(bitmap: &[u8], dents: &[u8], names: &[u8], n: usize) -> Vec<(String, u32)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        if bitmap.get(i / 8).is_none_or(|b| b & (1 << (i % 8)) == 0) {
            i += 1;
            continue;
        }
        let d = i * 11;
        let ino = le32(dents, d + 4);
        let len = le16(dents, d + 8) as usize;
        let slots = len.div_ceil(8).max(1);
        let name = sub(names, i * 8, len);
        if name.len() == len && len > 0 {
            let name = String::from_utf8_lossy(name).into_owned();
            if ino != 0
                && let Some(name) = path_name(name)
            {
                out.push((name, ino));
            }
        }
        i += slots;
    }
    out
}

fn dentry_block(b: &[u8]) -> Vec<(String, u32)> {
    const N: usize = 214;
    dentries(
        sub(b, 0, 27),
        sub(b, 30, N * 11),
        sub(b, 30 + N * 11, N * 8),
        N,
    )
}

fn inline_dentries(area: &[u8]) -> Vec<(String, u32)> {
    let max = area.len();
    let n = max * 8 / ((11 + 8) * 8 + 1);
    let bm = n.div_ceil(8);
    let reserved = max.saturating_sub(n * 19 + bm);
    let d = bm + reserved;
    dentries(
        sub(area, 0, bm),
        sub(area, d, n * 11),
        sub(area, d + n * 11, n * 8),
        n,
    )
}

impl FileSystem for F2fs {
    fn kind(&self) -> &'static str {
        "f2fs"
    }

    fn volume_info(&self) -> super::VolumeInfo {
        // Superblock (from byte 1024, copy in block 1): uuid at 108 (16 bytes), volume_name at
        // 124 (UTF-16LE, at most 512 units, NUL-terminated).
        let mut sb = vec![0u8; 124 + 1024];
        let found = (0..2u64).any(|blk| {
            self.dev.read_exact_at(blk * BLOCK + 1024, &mut sb).is_ok() && le32(&sb, 0) == MAGIC
        });
        if !found {
            return super::VolumeInfo::default();
        }
        let name = &sb[124..];
        let units = name
            .as_chunks::<2>()
            .0
            .iter()
            .position(|c| *c == [0, 0])
            .unwrap_or(name.len() / 2);
        let label = utf16le(&name[..units * 2]).trim().to_string();
        super::VolumeInfo {
            label: (!label.is_empty() && !label.chars().any(char::is_control)).then_some(label),
            serial: None,
            uuid: super::uuid_text(&sb[108..124]),
        }
    }

    fn warnings(&self) -> Vec<String> {
        let mut w = Vec::new();
        if self.skipped_dirs > 0 {
            w.push(format!(
                "F2FS: {} unreadable directories skipped",
                self.skipped_dirs
            ));
        }
        if self.skipped_entries > 0 {
            w.push(format!(
                "F2FS: {} directory entries skipped whose inode is not readable (files or directories missing)",
                self.skipped_entries
            ));
        }
        w
    }

    fn entries(&self) -> &[Entry] {
        &self.index.entries
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        match *self.index.get(path)? {
            Loc::Live(ino) => self.open_inode(&self.inode(ino)?, Src::Live, path),
            Loc::Deleted(i) => {
                let d = &self.deleted[i];
                if !d.ok {
                    return Ok(Box::new(Cursor::new(Vec::new())));
                }
                self.open_inode(&self.deleted_inode(d)?, Src::Stale(d.ino), path)
            }
        }
    }

    fn allocated(&self, path: &str) -> Option<u64> {
        let (ino, src) = match *self.index.get(path).ok()? {
            Loc::Live(ino) => (self.inode(ino).ok()?, Src::Live),
            Loc::Deleted(i) => {
                let d = &self.deleted[i];
                if !d.ok {
                    return Some(0);
                }
                (self.deleted_inode(d).ok()?, Src::Stale(d.ino))
            }
        };
        if ino.inline & INLINE_DATA != 0 {
            return Some(ino.size.min(BLOCK));
        }
        let runs = self
            .runs_cx(&ino, &mut Cx::new(src, self.blocks))
            .ok()?
            .finish(ino.size);
        Some(allocated_bytes(&runs))
    }

    fn data_offset(&self, path: &str) -> Option<u64> {
        match *self.index.get(path).ok()? {
            Loc::Deleted(i) => self.deleted[i].first,
            Loc::Live(_) => None,
        }
    }

    fn unallocated(&self) -> Option<FreeSpace> {
        let sit = self.sit.as_ref()?;
        Some(FreeSpace::from_units(
            BLOCK as u32,
            sit.main_blkaddr * BLOCK,
            sit.segs * SEG_BLOCKS,
            self.dev.size(),
            |i| !sit.valid(sit.main_blkaddr + i),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Node numbers as in the kernel (`IS_DNODE`, `f2fs_start_bidx_of_node`).
    #[test]
    fn dnode_index_follows_the_kernel() {
        let n = NIDS_PER_BLOCK as u32;
        for ofs in [0, 3, 4 + n, 5 + 2 * n, 6 + 2 * n, 7 + 3 * n, u32::MAX >> 3] {
            assert_eq!(dnode_index(ofs), None, "{ofs}");
        }
        assert_eq!(dnode_index(1), Some(0));
        assert_eq!(dnode_index(2), Some(1));
        assert_eq!(dnode_index(4), Some(2));
        assert_eq!(dnode_index(3 + n), Some(n + 1));
        assert_eq!(dnode_index(5 + n), Some(n + 2));
        assert_eq!(dnode_index(4 + 2 * n), Some(2 * n + 1));
        assert_eq!(dnode_index(7 + 2 * n), Some(2 * n + 2));
        assert_eq!(dnode_index(6 + 3 * n), Some(3 * n + 1));
        assert_eq!(dnode_index(8 + 3 * n), Some(3 * n + 2));
    }

    /// Slots as in the kernel (`do_read_inode`): an inline directory without `INLINE_XATTR`
    /// (mount option `noinline_xattr`) still reserves 50 slots; previously 0 were
    /// assumed, which shifted the bitmap and dentries of the inline directory.
    #[test]
    fn inline_xattr_slots_follow_the_kernel() {
        assert_eq!(inline_xattr_slots(INLINE_DENTRY, false, 0), 50);
        assert_eq!(inline_xattr_slots(INLINE_XATTR, false, 0), 50);
        assert_eq!(inline_xattr_slots(INLINE_DATA, false, 0), 0);
        assert_eq!(inline_xattr_slots(INLINE_DATA | EXTRA_ATTR, true, 0), 0);
        assert_eq!(inline_xattr_slots(INLINE_XATTR | EXTRA_ATTR, true, 20), 20);
        assert_eq!(inline_xattr_slots(INLINE_XATTR | EXTRA_ATTR, false, 20), 50);
    }
}
