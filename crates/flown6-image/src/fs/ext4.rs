//! ext2/ext3/ext4 (read-only), following the kernel documentation
//! (Documentation/filesystems/ext4/). Supports 32/64-bit group descriptors, META_BG, extent
//! trees, classic block lists, inline data, htree directories (read linearly) and sparse files.
//! Inodes encrypted with fscrypt are skipped.
//!
//! # Deleted files (ADR 0028)
//!
//! On deletion the driver frees inode and blocks in the bitmaps. What else remains depends on
//! the driver:
//!
//! - **State `inode`:** the ext2 driver writes the inode with `dtime` but leaves size and block
//!   pointers in place. Such inodes are read directly. In exchange it zeroes the inode number in
//!   the directory entry – name and inode can no longer be linked; the file appears as
//!   `[deleted]/inode/[orphan]/inode-<n>`.
//! - **State `journal`:** ext3 and ext4 zero the block pointers or extent header and the size.
//!   But older copies of the inode table block are often still in the jbd2 journal
//!   ([`journal`]); the newest copy with a valid inode (`dtime == 0`, links > 0) provides size,
//!   times and block mapping. Extent leaves and indirect blocks are also taken from the journal
//!   if they have been cleared on the device.
//! - **State `fast-commit`:** ext4 with the `fast_commit` feature writes tags into the last
//!   blocks of the journal on `fsync` ([`fast_commit`]): `INODE` tags are complete older inode
//!   copies, `ADD_RANGE`/`DEL_RANGE` the block mapping, `CREAT`/`LINK`/`UNLINK` name, parent
//!   inode and inode. The area is never cleared; valid tag sequences (CRC in the `TAIL`) remain
//!   even after a clean unmount until a later fast commit overwrites them. Of all inode copies
//!   (jbd2 and fast commit) the newest valid one wins; a fast commit of transaction *t* is newer
//!   than jbd2 copies from transactions < *t*.
//! - **State `dirent`:** only the name remains (directory entry with inode 0); size 0, no
//!   times.
//!
//! Names come from the slack of directory blocks (entries behind the shortened `rec_len`;
//! Linux 5.13+ overwrites deleted entries on ext4 with zeros) and from older copies of the
//! directory blocks in the journal. Deleted directories are thus searched as well. An entry only
//! counts if its inode is free today according to the inode bitmap (otherwise the file was
//! renamed or the inode reassigned). The same applies to names from fast-commit tags; their
//! parent inode is resolved to a path via the allocated directories or via further tags,
//! otherwise the file is placed under `[orphan]/<name>`.
//!
//! Revoke entries of the journal separate a block's copies by owner (see [`journal`]): names
//! and extent leaves only come from copies that belong to the same owner as the state that
//! refers to the block.
//!
//! The content is only delivered if all blocks are free according to the block bitmap.
//! Otherwise the file appears with name and times but size 0. Inodes without a name appear as
//! `[orphan]/inode-<n>` and only with recoverable content. Without a journal the inode tables
//! are read for this (at most [`MAX_TABLE_SCAN`] bytes), with a journal only the inodes from the
//! journal copies.
//!
//! For an inode copy from the fast-commit area the block mapping must match the inode's block
//! count (`i_blocks`): extents in the inode itself, otherwise the `ADD_RANGE` tags (a fast
//! commit does not write extent leaves), otherwise the extent tree on the device or in the
//! journal. If nothing matches, only name and times remain.
//!
//! The journal is not replayed. After a crash the device shows the state of the last written-out
//! transaction: a file deleted only via fast commit then still appears as allocated.
//!
//! # External journal
//!
//! If the journal lives on a separate device (`s_journal_inum == 0`, `s_journal_uuid` set),
//! this module does not see it: [`probe`](super::probe) only passes in the file system's device.
//! [`Ext4::open_with_journal`] accepts the journal device and evaluates it like an internal one
//! (journal superblock behind the ext superblock, UUID match); the volume layer does not call it
//! yet, [`journal_device_uuid`] and [`Ext4::external_journal`] are prepared for it. Without the
//! journal device only slack names and inodes with `dtime` remain. The journal device itself
//! (feature `journal_dev`) is rejected with a clear message instead of as a broken file system.

pub(crate) mod backup;
mod fast_commit;
mod journal;

use super::util::{
    Index, MAX_DEPTH, MetaWindows, Run, RunList, RunReader, allocated_bytes, check_count,
    check_size, escaped, join, le16, le32, path_name, read_vec, sub, u8_at, valid_name,
};
use super::{FileSystem, FreeSpace};
use crate::{BlockDevice, Entry, ImageError, ReadSeek, Result};
pub(crate) use fast_commit::crc32c;
use fast_commit::{FastCommit, OldInode};
use journal::{Journal, NOW};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Cursor;
use std::sync::Arc;

const FMT: &str = "ext4";
const MAGIC: u16 = 0xEF53;
const ROOT_INO: u32 = 2;

const COMPAT_HAS_JOURNAL: u32 = 0x4;
const COMPAT_FAST_COMMIT: u32 = 0x400;
const INCOMPAT_JOURNAL_DEV: u32 = 0x8;
const INCOMPAT_META_BG: u32 = 0x10;
const INCOMPAT_64BIT: u32 = 0x80;
const RO_COMPAT_SPARSE_SUPER: u32 = 0x1;
const RO_COMPAT_GDT_CSUM: u32 = 0x10;
const RO_COMPAT_BIGALLOC: u32 = 0x200;
const RO_COMPAT_METADATA_CSUM: u32 = 0x400;

const BG_INODE_UNINIT: u16 = 0x1;
const BG_BLOCK_UNINIT: u16 = 0x2;

const FL_INDEX: u32 = 0x1000;

const FL_ENCRYPT: u32 = 0x800;
const FL_HUGE_FILE: u32 = 0x40000;
const FL_EXTENTS: u32 = 0x80000;
const FL_INLINE_DATA: u32 = 0x1000_0000;

const S_IFMT: u16 = 0xF000;
const S_IFREG: u16 = 0x8000;
const S_IFDIR: u16 = 0x4000;

/// Limit on the number of directory blocks read per directory.
const MAX_DIR_BYTES: u64 = 256 << 20;
/// Without a journal, at most this many bytes of the inode tables are searched for deleted
/// inodes.
const MAX_TABLE_SCAN: u64 = 256 << 20;
/// Upper limit for deleted-file candidates (names from slack and journal).
const MAX_CANDIDATES: usize = 2_000_000;
/// This many bitmap blocks stay in memory while opening.
const MAX_BITMAP_CACHE: usize = 4096;

const STATE_INODE: &str = "inode";
const STATE_JOURNAL: &str = "journal";
const STATE_FAST_COMMIT: &str = "fast-commit";
const STATE_DIRENT: &str = "dirent";
/// This many deleted parent directories are resolved via fast-commit names.
const MAX_FC_PARENTS: usize = 64;
const ORPHAN_DIR: &str = "[orphan]";

/// Detects ext2/3/4 by the superblock magic.
pub(crate) fn detect(sb_area: &[u8]) -> bool {
    le16(sb_area, 1024 + 56) == MAGIC
}

/// Is the device an external journal (feature `journal_dev`)? Then its UUID, under which the
/// file systems reference it in `s_journal_uuid`. `sb_area` begins at the start of the device.
pub(crate) fn journal_device_uuid(sb_area: &[u8]) -> Option<[u8; 16]> {
    if le16(sb_area, 1024 + 56) != MAGIC || le32(sb_area, 1024 + 96) & INCOMPAT_JOURNAL_DEV == 0 {
        return None;
    }
    sub(sb_area, 1024 + 0x68, 16).try_into().ok()
}

pub(crate) struct Ext4 {
    dev: Arc<dyn BlockDevice>,
    bs: u64,
    blocks: u64,
    inode_size: u64,
    inodes_per_group: u32,
    inodes_count: u32,
    first_ino: u32,
    first_data_block: u64,
    blocks_per_group: u64,
    /// Blocks per bit of the block bitmap (bigalloc: cluster), otherwise 1.
    ratio: u64,
    /// `bg_flags` (BLOCK_UNINIT, INODE_UNINIT) are valid.
    gdt_csum: bool,
    /// Blocks at the start of a group with a superblock copy (superblock, descriptors, reserve).
    super_blocks: u64,
    sparse: bool,
    groups: Vec<Group>,
    index: Index<Loc>,
    kind: &'static str,
    /// UUID of the external journal (`s_journal_uuid`) if the file system requires one.
    ext_journal: Option<[u8; 16]>,
    /// Notes on skipped damaged areas (at most [`MAX_WARNINGS`]).
    warnings: std::sync::Mutex<Vec<String>>,
}

/// At most this many notes per file system.
const MAX_WARNINGS: usize = 100;

struct Group {
    block_bitmap: u64,
    inode_bitmap: u64,
    inode_table: u64,
    flags: u16,
    /// Never-used inodes at the end of the table (only with `gdt_csum`).
    itable_unused: u32,
}

struct Inode {
    mode: u16,
    flags: u32,
    size: u64,
    links: u16,
    dtime: u32,
    raw: Vec<u8>,
}

impl Inode {
    fn parse(raw: Vec<u8>) -> Inode {
        Inode {
            mode: le16(&raw, 0),
            flags: le32(&raw, 0x20),
            size: le32(&raw, 4) as u64 | (le32(&raw, 0x6C) as u64) << 32,
            links: le16(&raw, 0x1A),
            dtime: le32(&raw, 0x14),
            raw,
        }
    }
}

/// Where an entry's content is located.
enum Loc {
    /// Allocated file: inode number.
    Live(u32),
    /// Deleted file.
    Gone(GoneData),
}

enum GoneData {
    /// Content no longer recoverable (size 0).
    Empty,
    Inline(Vec<u8>),
    Runs(Vec<Run>, u64),
}

/// A possible deleted directory entry.
struct Cand {
    parent: String,
    name: String,
    /// 0: only the name is known.
    ino: u32,
    ftype: u8,
    depth: usize,
}

/// Entry of a directory block, including slack.
struct Found {
    name: String,
    ino: u32,
    ftype: u8,
    /// Is in the valid entry chain with inode ≠ 0.
    live: bool,
}

/// Recovered inode.
struct Recovered {
    meta: Inode,
    state: &'static str,
    /// Transaction of the state ([`NOW`]: inode on the device).
    seq: u32,
    data: GoneData,
}

/// Journal plus the transaction of the state for which cleared metadata blocks are looked up.
#[derive(Clone, Copy)]
struct Old<'a> {
    j: &'a Journal,
    seq: u32,
}

/// Sources of older states.
#[derive(Clone, Copy)]
struct Sources<'a> {
    j: Option<&'a Journal>,
    fc: Option<&'a FastCommit>,
}

impl<'a> Sources<'a> {
    fn old(&self, seq: u32) -> Option<Old<'a>> {
        self.j.map(|j| Old { j, seq })
    }
}

/// Cache of bitmap blocks while opening.
#[derive(Default)]
struct Bitmaps {
    blocks: HashMap<u64, Option<Vec<u8>>>,
}

impl Ext4 {
    pub(crate) fn open(dev: Arc<dyn BlockDevice>) -> Result<Ext4> {
        Ext4::open_with_journal(dev, None)
    }

    /// Like [`Ext4::open`], with the device of an external journal. It is only used if the
    /// file system requires an external journal and the UUID matches.
    pub(crate) fn open_with_journal(
        dev: Arc<dyn BlockDevice>,
        journal_dev: Option<Arc<dyn BlockDevice>>,
    ) -> Result<Ext4> {
        let sb = read_vec(dev.as_ref(), 1024, 1024, FMT)?;
        if le16(&sb, 56) != MAGIC {
            return Err(ImageError::corrupt(FMT, "no ext superblock"));
        }
        if le32(&sb, 96) & INCOMPAT_JOURNAL_DEV != 0 {
            let uuid = super::uuid_text(sub(&sb, 0x68, 16)).unwrap_or_else(|| "unknown".into());
            return Err(ImageError::Unsupported(format!(
                "external journal (jbd2, UUID {uuid}) of an ext3/ext4 file system: contains no \
                 files itself"
            )));
        }
        let log_bs = le32(&sb, 24);
        if log_bs > 6 {
            return Err(ImageError::corrupt(FMT, "invalid block size"));
        }
        let bs = 1024u64 << log_bs;
        let incompat = le32(&sb, 96);
        let ro_compat = le32(&sb, 100);
        let compat = le32(&sb, 92);
        let compat_journal = compat & COMPAT_HAS_JOURNAL != 0;
        let is64 = incompat & INCOMPAT_64BIT != 0;
        let mut blocks = le32(&sb, 4) as u64;
        if is64 {
            blocks |= (le32(&sb, 0x150) as u64) << 32;
        }
        // more than 2^48 blocks do not exist; prevents overflows in block × size
        let blocks = blocks.min(1 << 48);
        let first_data_block = le32(&sb, 20) as u64;
        let blocks_per_group = le32(&sb, 32) as u64;
        let inodes_per_group = le32(&sb, 40);
        let inodes_count = le32(&sb, 0);
        let rev = le32(&sb, 76);
        let inode_size = if rev == 0 { 128 } else { le16(&sb, 88) as u64 };
        if blocks_per_group == 0
            || inodes_per_group == 0
            || !(128..=bs).contains(&inode_size)
            || !inode_size.is_power_of_two()
            || first_data_block >= blocks.max(1)
        {
            return Err(ImageError::corrupt(FMT, "inconsistent superblock"));
        }
        let desc_size = if is64 {
            (le16(&sb, 0xFE) as u64).max(32)
        } else {
            32
        };
        if desc_size > bs || !desc_size.is_power_of_two() {
            return Err(ImageError::corrupt(FMT, "invalid descriptor size"));
        }
        let groups = (blocks - first_data_block).div_ceil(blocks_per_group);
        if groups == 0
            || groups > (1 << 24)
            || groups * inodes_per_group as u64 > u32::MAX as u64 + inodes_per_group as u64
        {
            return Err(ImageError::corrupt(FMT, "invalid group count"));
        }
        let per_block = bs / desc_size;
        let desc_blocks = groups.div_ceil(per_block);
        let first_meta_bg = le32(&sb, 0x104) as u64;
        let sparse = ro_compat & RO_COMPAT_SPARSE_SUPER != 0;
        // The group count comes from the superblock: preallocate only within limits.
        let mut group_list = Vec::with_capacity((groups as usize).min(1 << 16));
        let mut warnings = Vec::new();
        for i in 0..desc_blocks {
            let blk = if incompat & INCOMPAT_META_BG != 0 && i >= first_meta_bg {
                let g = i * per_block;
                first_data_block + g * blocks_per_group + u64::from(has_super(g, sparse))
            } else {
                first_data_block + 1 + i
            };
            if blk >= blocks {
                return Err(ImageError::corrupt(FMT, "group descriptor out of range"));
            }
            // Unreadable descriptor block: its groups stay without an inode table (their inodes
            // are missing), the other groups stay readable.
            let buf = match read_vec(dev.as_ref(), blk * bs, bs as usize, FMT) {
                Ok(b) => b,
                Err(e) => {
                    if warnings.len() < MAX_WARNINGS {
                        warnings.push(format!("group descriptor block {blk}: {e}"));
                    }
                    vec![0u8; bs as usize]
                }
            };
            for d in buf.chunks_exact(desc_size as usize) {
                if group_list.len() as u64 >= groups {
                    break;
                }
                let wide = is64 && desc_size >= 64;
                let field = |lo: usize, hi: usize| {
                    let mut v = le32(d, lo) as u64;
                    if wide {
                        v |= (le32(d, hi) as u64) << 32;
                    }
                    v
                };
                let mut unused = le16(d, 0x1C) as u32;
                if wide {
                    unused |= (le16(d, 0x32) as u32) << 16;
                }
                group_list.push(Group {
                    block_bitmap: field(0, 0x20),
                    inode_bitmap: field(4, 0x24),
                    inode_table: field(8, 0x28),
                    flags: le16(d, 0x12),
                    itable_unused: unused,
                });
            }
        }
        let ratio = if ro_compat & RO_COMPAT_BIGALLOC != 0 {
            let log_cluster = le32(&sb, 28);
            if log_cluster < log_bs || log_cluster - log_bs > 16 {
                return Err(ImageError::corrupt(FMT, "invalid cluster size"));
            }
            1u64 << (log_cluster - log_bs)
        } else {
            1
        };
        let super_blocks = if incompat & INCOMPAT_META_BG != 0 {
            2
        } else {
            1 + desc_blocks + le16(&sb, 0xCE) as u64
        };
        let journal_ino = if compat_journal && le32(&sb, 0xE4) == 0 {
            le32(&sb, 0xE0)
        } else {
            0
        };
        let kind = if incompat & 0x82C0 != 0 || ro_compat & 0x478 != 0 {
            "ext4"
        } else if compat_journal {
            "ext3"
        } else {
            "ext2"
        };
        let mut fs = Ext4 {
            dev,
            bs,
            blocks,
            inode_size,
            inodes_per_group,
            inodes_count,
            first_ino: if rev == 0 { 11 } else { le32(&sb, 84).max(1) },
            first_data_block,
            blocks_per_group,
            ratio,
            gdt_csum: ro_compat & (RO_COMPAT_GDT_CSUM | RO_COMPAT_METADATA_CSUM) != 0,
            super_blocks,
            sparse,
            groups: group_list,
            index: Index::new(Vec::new()),
            kind,
            ext_journal: (compat_journal && le32(&sb, 0xE0) == 0)
                .then(|| sub(&sb, 0xD0, 16).try_into().unwrap_or_default())
                .filter(|u: &[u8; 16]| u.iter().any(|&b| b != 0)),
            warnings: std::sync::Mutex::new(warnings),
        };
        let fc_feature = compat & COMPAT_FAST_COMMIT != 0;
        let (journal, fc) = match (journal_ino, journal_dev) {
            (0, Some(jd)) => fs.open_external_journal(jd, fc_feature),
            _ => fs.open_journal(journal_ino, fc_feature),
        }
        .unwrap_or((None, None));
        let src = Sources {
            j: journal.as_ref(),
            fc: fc.as_ref(),
        };
        // Parent inodes of the fast-commit names: the walk records their paths.
        let mut dirs: HashMap<u32, String> = HashMap::new();
        if let Some(fc) = src.fc {
            dirs.extend(fc.names.iter().map(|n| (n.parent, String::new())));
        }
        let mut bm = Bitmaps::default();
        let mut cands = Vec::new();
        let mut items = fs.walk(src.j, &mut bm, &mut cands, &mut dirs)?;
        // Deleted files are a bonus: errors there do not prevent opening.
        if let Some(fc) = src.fc {
            fs.fc_candidates(fc, &dirs, &mut bm, &mut cands);
        }
        fs.recover(src, &mut bm, cands, &mut items);
        fs.index = Index::new(items);
        Ok(fs)
    }

    /// UUID of the external journal if the file system requires one (then, without
    /// [`Ext4::open_with_journal`], no journal has been evaluated).
    #[allow(dead_code)] // interface for the volume layer, see module docs
    pub(crate) fn external_journal(&self) -> Option<[u8; 16]> {
        self.ext_journal
    }

    /// Internal journal (inode `ino`, usually 8) plus fast-commit area; `None` without a journal
    /// or with a broken one.
    fn open_journal(&self, ino: u32, fc: bool) -> Option<(Option<Journal>, Option<FastCommit>)> {
        if ino == 0 {
            return None;
        }
        let inode = self.read_inode(ino).ok()?;
        if inode.mode & S_IFMT != S_IFREG || inode.size > self.dev.size() {
            return None;
        }
        let runs = self.runs(&inode, inode.size, None).ok()?.finish(inode.size);
        let reader = RunReader::new(self.dev.clone(), runs, inode.size);
        Some(self.split_journal(Journal::scan(reader, self.bs, self.blocks, 0, fc)?))
    }

    /// External journal on `jd`: ext superblock with `journal_dev`, the same block size and the
    /// UUID from `s_journal_uuid`; the journal superblock is in the block after it.
    fn open_external_journal(
        &self,
        jd: Arc<dyn BlockDevice>,
        fc: bool,
    ) -> Option<(Option<Journal>, Option<FastCommit>)> {
        let want = self.ext_journal?;
        let head = read_vec(jd.as_ref(), 0, 2048, FMT).ok()?;
        if journal_device_uuid(&head) != Some(want)
            || 1024u64 << le32(&head, 1024 + 24).min(6) != self.bs
        {
            return None;
        }
        let size = jd.size();
        let whole = vec![Run {
            logical: 0,
            len: size,
            phys: Some(0),
        }];
        let reader = RunReader::new(jd, whole, size);
        let sb_blk = 1024 / self.bs + 1;
        Some(self.split_journal(Journal::scan(reader, self.bs, self.blocks, sb_blk, fc)?))
    }

    /// Reads the fast-commit area and discards empty parts.
    fn split_journal(&self, j: Journal) -> (Option<Journal>, Option<FastCommit>) {
        let n = j.fast_commit_blocks();
        let fc = (n > 0)
            .then(|| {
                FastCommit::parse(
                    n,
                    self.bs as usize,
                    self.inodes_count,
                    self.inode_size as usize,
                    |i| j.fast_commit_block(i),
                )
            })
            .filter(|fc| !fc.is_empty());
        (Some(j).filter(|j| !j.is_empty()), fc)
    }

    /// Device offset of the inode in the inode table.
    fn inode_offset(&self, ino: u32) -> Result<u64> {
        if ino == 0 || ino > self.inodes_count {
            return Err(ImageError::corrupt(
                FMT,
                format!("inode {ino} out of range"),
            ));
        }
        let idx = (ino - 1) as u64;
        let group = (idx / self.inodes_per_group as u64) as usize;
        let table = self
            .groups
            .get(group)
            .ok_or_else(|| ImageError::corrupt(FMT, "group missing"))?
            .inode_table;
        if table == 0 || table >= self.blocks {
            return Err(ImageError::corrupt(FMT, "inode table out of range"));
        }
        // table < 2^48, bs ≤ 2^16: the product fits, the sum not necessarily.
        (table * self.bs)
            .checked_add((idx % self.inodes_per_group as u64) * self.inode_size)
            .ok_or_else(|| ImageError::corrupt(FMT, "inode table out of range"))
    }

    fn read_inode(&self, ino: u32) -> Result<Inode> {
        let off = self.inode_offset(ino)?;
        let raw = read_vec(self.dev.as_ref(), off, self.inode_size as usize, FMT)?;
        Ok(Inode::parse(raw))
    }

    /// Like [`Ext4::read_inode`], but through windows of the inode tables ([`MetaWindows`]):
    /// the inodes of one directory mostly lie close together, so the walk reads a few
    /// 64 KiB pieces instead of one tiny device access per directory entry.
    fn read_inode_cached(&self, ino: u32, cache: &mut MetaWindows) -> Result<Inode> {
        let off = self.inode_offset(ino)?;
        let raw = cache.read(self.dev.as_ref(), off, self.inode_size as usize, FMT)?;
        Ok(Inode::parse(raw))
    }

    /// Timestamp (seconds, with epoch extension from the `_extra` field).
    fn time(&self, ino: &Inode, off: usize, extra_off: Option<usize>) -> Option<i64> {
        let base = le32(&ino.raw, off) as i32 as i64;
        let extra = extra_off
            .filter(|&e| self.has_extra(ino, e))
            .map_or(0, |e| le32(&ino.raw, e));
        Some(base + (((extra & 3) as i64) << 32))
    }

    fn has_extra(&self, ino: &Inode, field_off: usize) -> bool {
        if ino.raw.len() <= 128 {
            return false;
        }
        let extra = le16(&ino.raw, 0x80) as usize;
        128 + extra >= field_off + 4 && ino.raw.len() >= field_off + 4
    }

    /// Content of a file with inline data (i_block plus the `system.data` attribute).
    fn inline_data(&self, ino: &Inode) -> Vec<u8> {
        let mut data = sub(&ino.raw, 0x28, 60).to_vec();
        if let Some(extra) = self.ibody_xattr(ino, 7, b"data") {
            data.extend_from_slice(&extra);
        }
        data
    }

    /// Looks up an extended attribute in the inode body.
    fn ibody_xattr(&self, ino: &Inode, index: u8, name: &[u8]) -> Option<Vec<u8>> {
        if ino.raw.len() <= 128 {
            return None;
        }
        let start = 128 + le16(&ino.raw, 0x80) as usize;
        if le32(&ino.raw, start) != 0xEA02_0000 {
            return None;
        }
        let base = start + 4;
        let mut p = base;
        for _ in 0..256 {
            if p + 16 > ino.raw.len() || le32(&ino.raw, p) == 0 {
                break;
            }
            let name_len = u8_at(&ino.raw, p) as usize;
            let name_index = u8_at(&ino.raw, p + 1);
            let value_offs = le16(&ino.raw, p + 2) as usize;
            let value_size = le32(&ino.raw, p + 8) as usize;
            if name_index == index && sub(&ino.raw, p + 16, name_len) == name {
                let v = sub(&ino.raw, base + value_offs, value_size);
                return (v.len() == value_size).then(|| v.to_vec());
            }
            p += (16 + name_len).div_ceil(4) * 4;
        }
        None
    }

    /// Maps a file's logical blocks to device bytes.
    /// With `j` (deleted files), cleared extent and indirect blocks are replaced by their newest
    /// usable copy from the journal that belongs to state `j.seq`.
    fn runs(&self, ino: &Inode, size: u64, j: Option<Old>) -> Result<RunList> {
        self.runs_counted(ino, size, j, &mut 0)
    }

    /// Like [`Ext4::runs`]; for extent files `count` counts the blocks of all extents (including
    /// uninitialized ones) and of the tree nodes outside the inode.
    fn runs_counted(
        &self,
        ino: &Inode,
        size: u64,
        j: Option<Old>,
        count: &mut u64,
    ) -> Result<RunList> {
        check_size(size, FMT)?;
        let mut rl = RunList::new();
        let nblocks = size.div_ceil(self.bs);
        if ino.flags & FL_EXTENTS != 0 {
            let root = sub(&ino.raw, 0x28, 60).to_vec();
            let mut budget = 1_000_000u32;
            self.extent_node(&root, 6, &mut rl, &mut budget, j, count)?;
        } else {
            let mut ptrs = [0u32; 15];
            for (i, p) in ptrs.iter_mut().enumerate() {
                *p = le32(&ino.raw, 0x28 + 4 * i);
            }
            let mut lblk = 0u64;
            // Budget: indirect blocks read plus data blocks mapped ≤ blocks in the FS
            // (and on the device – the block count in the superblock is not trustworthy)
            let mut budget = self.blocks.min(self.dev.size() / self.bs + 1);
            for &p in &ptrs[..12] {
                if lblk >= nblocks {
                    break;
                }
                self.map_block(&mut rl, lblk, p, &mut budget)?;
                lblk += 1;
            }
            for (level, &p) in ptrs[12..].iter().enumerate() {
                if lblk >= nblocks {
                    break;
                }
                self.indirect(&mut rl, p, level as u32, &mut lblk, nblocks, &mut budget, j)?;
            }
        }
        Ok(rl)
    }

    /// Reads a metadata block; if it is empty according to `usable`, or according to the journal
    /// (revoke and a later copy) no longer belongs to state `j.seq`, returns the newest usable
    /// copy from the journal that belongs to that state.
    fn meta_block(&self, blk: u64, j: Option<Old>, usable: fn(&[u8]) -> bool) -> Result<Vec<u8>> {
        let buf = read_vec(self.dev.as_ref(), blk * self.bs, self.bs as usize, FMT)?;
        let Some(Old { j, seq }) = j else {
            return Ok(buf);
        };
        let device_ok = j.device_ok(blk, seq);
        if device_ok && usable(&buf) {
            return Ok(buf);
        }
        if let Some((_, copy)) = j.copies_at(blk, seq).into_iter().find(|c| usable(&c.1)) {
            return Ok(copy);
        }
        if device_ok {
            return Ok(buf);
        }
        Err(ImageError::corrupt(FMT, "metadata block reassigned"))
    }

    fn map_block(&self, rl: &mut RunList, lblk: u64, pblk: u32, budget: &mut u64) -> Result<()> {
        if pblk != 0 && (pblk as u64) < self.blocks {
            spend(budget)?;
            rl.push(lblk * self.bs, self.bs, Some(pblk as u64 * self.bs));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn indirect(
        &self,
        rl: &mut RunList,
        blk: u32,
        level: u32,
        lblk: &mut u64,
        nblocks: u64,
        budget: &mut u64,
        j: Option<Old>,
    ) -> Result<()> {
        let per = self.bs / 4;
        let span = per.pow(level + 1);
        if blk == 0 || blk as u64 >= self.blocks {
            *lblk += span;
            return Ok(());
        }
        spend(budget)?;
        let buf = self.meta_block(blk as u64, j, |b| b.iter().any(|&x| x != 0))?;
        for i in 0..per as usize {
            if *lblk >= nblocks {
                break;
            }
            let p = le32(&buf, i * 4);
            if level == 0 {
                self.map_block(rl, *lblk, p, budget)?;
                *lblk += 1;
            } else {
                self.indirect(rl, p, level - 1, lblk, nblocks, budget, j)?;
            }
        }
        Ok(())
    }

    fn extent_node(
        &self,
        node: &[u8],
        max_depth: u16,
        rl: &mut RunList,
        budget: &mut u32,
        j: Option<Old>,
        count: &mut u64,
    ) -> Result<()> {
        if le16(node, 0) != 0xF30A {
            return Err(ImageError::corrupt(FMT, "invalid extent header"));
        }
        let entries = le16(node, 2) as usize;
        let depth = le16(node, 6);
        if depth > max_depth || 12 + entries * 12 > node.len() {
            return Err(ImageError::corrupt(FMT, "invalid extent node"));
        }
        for i in 0..entries {
            let e = 12 + i * 12;
            if *budget == 0 {
                return Err(ImageError::corrupt(FMT, "extent tree too large"));
            }
            *budget -= 1;
            if depth == 0 {
                let lblk = le32(node, e) as u64;
                let raw_len = le16(node, e + 4) as u64;
                let (len, uninit) = if raw_len > 32768 {
                    (raw_len - 32768, true)
                } else {
                    (raw_len, false)
                };
                let start = (le16(node, e + 6) as u64) << 32 | le32(node, e + 8) as u64;
                *count += len;
                if uninit || start.saturating_add(len) > self.blocks {
                    continue; // uninitialized or broken: reads as zeros
                }
                rl.push(lblk * self.bs, len * self.bs, Some(start * self.bs));
            } else {
                let leaf = (le16(node, e + 8) as u64) << 32 | le32(node, e + 4) as u64;
                if leaf >= self.blocks {
                    return Err(ImageError::corrupt(FMT, "extent index out of range"));
                }
                let child =
                    self.meta_block(leaf, j, |b| le16(b, 0) == 0xF30A && le16(b, 2) != 0)?;
                *count += 1;
                self.extent_node(&child, depth - 1, rl, budget, j, count)?;
            }
        }
        Ok(())
    }

    /// Reads the content (for directories) into memory, bounded.
    fn read_all(&self, ino: &Inode) -> Result<Vec<u8>> {
        if ino.size > MAX_DIR_BYTES || ino.size > self.dev.size() {
            return Err(ImageError::corrupt(FMT, "directory too large"));
        }
        if ino.flags & FL_INLINE_DATA != 0 {
            let mut d = self.inline_data(ino);
            d.truncate(ino.size as usize);
            return Ok(d);
        }
        let runs = self.runs(ino, ino.size, None)?.finish(ino.size);
        let r = RunReader::new(self.dev.clone(), runs, ino.size);
        let mut buf = vec![0u8; ino.size as usize];
        // Unreadable blocks stay zeros; `parse_dir` skips over them to the next block.
        if r.read_lossy(0, &mut buf) > 0 {
            self.warn("directory with unreadable blocks".into());
        }
        Ok(buf)
    }

    fn warn(&self, msg: String) {
        if let Ok(mut w) = self.warnings.lock()
            && w.len() < MAX_WARNINGS
        {
            w.push(msg);
        }
    }

    fn file_entry(&self, mut e: Entry, ino: &Inode, no: u32) -> Entry {
        e.atime = self.time(ino, 0x08, Some(0x8C));
        e.ctime = self.time(ino, 0x0C, Some(0x84));
        e.mtime = self.time(ino, 0x10, Some(0x88));
        e.btime = self
            .has_extra(ino, 0x90)
            .then(|| self.time(ino, 0x90, Some(0x94)))
            .flatten();
        // Nanoseconds in the upper 30 bits of the `_extra` fields (large inodes only).
        for (i, extra) in [
            (crate::T_A, 0x8C),
            (crate::T_C, 0x84),
            (crate::T_M, 0x88),
            (crate::T_B, 0x94),
        ] {
            if e.time(i).is_some() && self.has_extra(ino, extra) {
                let nanos = le32(&ino.raw, extra) >> 2;
                e.set_unix_ns(i, e.time(i), nanos);
            }
        }
        e.inode = Some(no.to_string());
        e
    }

    fn walk(
        &self,
        j: Option<&Journal>,
        bm: &mut Bitmaps,
        cands: &mut Vec<Cand>,
        dirs: &mut HashMap<u32, String>,
    ) -> Result<Vec<(Entry, Loc)>> {
        // `dirs`: wanted directory inodes; found ones get their path, the rest is dropped.
        let mut found: HashMap<u32, String> = HashMap::new();
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut stack = vec![(ROOT_INO, String::new(), 0usize)];
        let mut windows = MetaWindows::default();
        // Directory entries whose inode is unreadable (bad checksum, unreadable inode table).
        let mut skipped_entries = 0u64;
        while let Some((dir_ino, path, depth)) = stack.pop() {
            if depth > MAX_DEPTH || !seen.insert(dir_ino) {
                continue;
            }
            // An unreadable directory (including the root) only costs its entries; deleted and
            // orphaned files from the inode tables remain.
            let dir = match self.read_inode_cached(dir_ino, &mut windows) {
                Ok(d) if d.mode & S_IFMT == S_IFDIR && d.flags & FL_ENCRYPT == 0 => d,
                Ok(_) if dir_ino == ROOT_INO => {
                    self.warn("root inode is not a directory".into());
                    continue;
                }
                Ok(_) => continue,
                Err(e) => {
                    self.warn(format!("directory inode {dir_ino}: {e}"));
                    continue;
                }
            };
            let data = match self.read_all(&dir) {
                Ok(d) => d,
                Err(e) => {
                    self.warn(format!("directory {dir_ino}: {e}"));
                    continue;
                }
            };
            if dirs.contains_key(&dir_ino) {
                found.insert(dir_ino, path.clone());
            }
            // Inline directories begin with the parent inode number (4 bytes).
            let start = if dir.flags & FL_INLINE_DATA != 0 {
                4
            } else {
                0
            };
            self.dir_candidates(&dir, &data, start, &path, depth, j, bm, cands);
            for (name, child) in parse_dir(&data, start, self.bs as usize) {
                let Ok(ino) = self.read_inode_cached(child, &mut windows) else {
                    // Counted: a file (or a whole directory) is missing from the list.
                    skipped_entries += 1;
                    continue;
                };
                if ino.flags & FL_ENCRYPT != 0 {
                    continue;
                }
                let p = join(&path, &name);
                match ino.mode & S_IFMT {
                    S_IFDIR => stack.push((child, p, depth + 1)),
                    S_IFREG => {
                        let e = self.file_entry(Entry::new(p, ino.size), &ino, child);
                        out.push((e, Loc::Live(child)));
                        check_count(out.len(), FMT)?;
                    }
                    _ => {}
                }
            }
        }
        if skipped_entries > 0 {
            self.warn(format!(
                "{skipped_entries} directory entries skipped whose inode is not readable (files or directories missing)"
            ));
        }
        *dirs = found;
        Ok(out)
    }
}

/// Reads linear directory entries; htree index blocks appear as empty entries.
fn parse_dir(data: &[u8], start: usize, bs: usize) -> Vec<(String, u32)> {
    let mut out = Vec::new();
    let mut p = start;
    while p + 8 <= data.len() {
        let ino = le32(data, p);
        let rec_len = le16(data, p + 4) as usize;
        let name_len = u8_at(data, p + 6) as usize;
        if rec_len < 8 || !rec_len.is_multiple_of(4) || p + rec_len > data.len() {
            // broken entry: jump to the next block
            let next = (p / bs + 1) * bs;
            if next <= p || start > 0 {
                break;
            }
            p = next;
            continue;
        }
        if ino != 0 && name_len > 0 && 8 + name_len <= rec_len {
            let name = String::from_utf8_lossy(sub(data, p + 8, name_len)).into_owned();
            if let Some(name) = path_name(name) {
                out.push((name, ino));
            }
        }
        p += rec_len;
    }
    out
}

/// Consumes one unit of the work budget (protection against broken block lists).
fn spend(budget: &mut u64) -> Result<()> {
    *budget = budget
        .checked_sub(1)
        .ok_or_else(|| ImageError::corrupt(FMT, "block list larger than the file system"))?;
    Ok(())
}

fn has_super(g: u64, sparse: bool) -> bool {
    if !sparse || g <= 1 {
        return true;
    }
    [3u64, 5, 7].iter().any(|&b| {
        let mut x = g;
        while x.is_multiple_of(b) {
            x /= b;
        }
        x == 1
    })
}

impl FileSystem for Ext4 {
    fn warnings(&self) -> Vec<String> {
        self.warnings.lock().map(|w| w.clone()).unwrap_or_default()
    }

    fn kind(&self) -> &'static str {
        self.kind
    }

    fn volume_info(&self) -> super::VolumeInfo {
        // Superblock (from byte 1024): s_uuid 0x68 (16 bytes), s_volume_name 0x78 (16 bytes).
        let mut sb = [0u8; 256];
        if self.dev.read_exact_at(1024, &mut sb).is_err() {
            return super::VolumeInfo::default();
        }
        super::VolumeInfo {
            label: std::str::from_utf8(&sb[0x78..0x88])
                .ok()
                .map(|s| s.trim_end_matches('\0').trim().to_string())
                .filter(|s| !s.is_empty()),
            serial: None,
            uuid: super::uuid_text(&sb[0x68..0x78]),
        }
    }

    fn entries(&self) -> &[Entry] {
        &self.index.entries
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        let ino_no = match self.index.get(path)? {
            Loc::Live(n) => *n,
            Loc::Gone(GoneData::Empty) => return Ok(Box::new(Cursor::new(Vec::new()))),
            Loc::Gone(GoneData::Inline(d)) => return Ok(Box::new(Cursor::new(d.clone()))),
            Loc::Gone(GoneData::Runs(runs, size)) => {
                return Ok(Box::new(RunReader::new(
                    self.dev.clone(),
                    runs.clone(),
                    *size,
                )));
            }
        };
        let ino = self.read_inode(ino_no)?;
        if ino.flags & FL_INLINE_DATA != 0 {
            let mut d = self.inline_data(&ino);
            if ino.size > 1 << 20 {
                return Err(ImageError::corrupt(FMT, "inline file too large"));
            }
            d.resize(ino.size as usize, 0);
            return Ok(Box::new(Cursor::new(d)));
        }
        let runs = self.runs(&ino, ino.size, None)?.finish(ino.size);
        Ok(Box::new(RunReader::new(self.dev.clone(), runs, ino.size)))
    }

    fn allocated(&self, path: &str) -> Option<u64> {
        let ino = match self.index.get(path).ok()? {
            Loc::Live(n) => self.read_inode(*n).ok()?,
            Loc::Gone(GoneData::Runs(runs, _)) => return Some(allocated_bytes(runs)),
            Loc::Gone(GoneData::Inline(d)) => return Some(d.len() as u64),
            Loc::Gone(GoneData::Empty) => return Some(0),
        };
        if ino.flags & FL_INLINE_DATA != 0 {
            return Some(ino.size.min(self.inode_size));
        }
        let runs = self.runs(&ino, ino.size, None).ok()?.finish(ino.size);
        Some(allocated_bytes(&runs))
    }

    fn data_offset(&self, path: &str) -> Option<u64> {
        match self.index.get(path).ok()? {
            Loc::Gone(GoneData::Runs(runs, _)) => runs.iter().find_map(|r| r.phys),
            _ => None,
        }
    }

    fn unallocated(&self) -> Option<FreeSpace> {
        Some(self.free_space())
    }
}

// ------------------------------------------------------------------ deleted files

impl Ext4 {
    /// Bitmap block from the cache; `None` if it is not readable.
    fn bitmap<'a>(&self, bm: &'a mut Bitmaps, blk: u64) -> Option<&'a [u8]> {
        if blk == 0 || blk >= self.blocks {
            return None;
        }
        if bm.blocks.len() >= MAX_BITMAP_CACHE && !bm.blocks.contains_key(&blk) {
            bm.blocks.clear();
        }
        bm.blocks
            .entry(blk)
            .or_insert_with(|| {
                read_vec(self.dev.as_ref(), blk * self.bs, self.bs as usize, FMT).ok()
            })
            .as_deref()
    }

    /// Is the inode free according to the inode bitmap? Never-used groups (INODE_UNINIT) do not count.
    fn inode_free(&self, bm: &mut Bitmaps, ino: u32) -> bool {
        if ino < self.first_ino || ino > self.inodes_count {
            return false;
        }
        let idx = (ino - 1) as u64;
        let Some(g) = self
            .groups
            .get((idx / self.inodes_per_group as u64) as usize)
        else {
            return false;
        };
        if self.gdt_csum && g.flags & BG_INODE_UNINIT != 0 {
            return false;
        }
        let bit = (idx % self.inodes_per_group as u64) as usize;
        let blk = g.inode_bitmap;
        self.bitmap(bm, blk)
            .and_then(|b| b.get(bit / 8))
            .is_some_and(|byte| byte & (1 << (bit % 8)) == 0)
    }

    /// Is the block free according to the block bitmap?
    fn block_free(&self, bm: &mut Bitmaps, blk: u64) -> bool {
        if blk < self.first_data_block || blk >= self.blocks {
            return false;
        }
        let rel = blk - self.first_data_block;
        let Some(g) = self.groups.get((rel / self.blocks_per_group) as usize) else {
            return false;
        };
        if self.gdt_csum && g.flags & BG_BLOCK_UNINIT != 0 {
            return true; // bitmap never written: the group contains no file data
        }
        let bit = ((rel % self.blocks_per_group) / self.ratio) as usize;
        let bb = g.block_bitmap;
        self.bitmap(bm, bb)
            .and_then(|b| b.get(bit / 8))
            .is_some_and(|byte| byte & (1 << (bit % 8)) == 0)
    }

    fn runs_free(&self, bm: &mut Bitmaps, runs: &[Run]) -> bool {
        runs.iter().all(|r| match r.phys {
            None => true,
            Some(p) => {
                let first = p / self.bs;
                let n = r.len.div_ceil(self.bs);
                n <= self.blocks && (first..first + n).all(|b| self.block_free(bm, b))
            }
        })
    }

    /// Content of a deleted regular file from inode `meta`; `None` if nothing is mapped or a
    /// block is allocated today.
    fn content(&self, meta: &Inode, j: Option<Old>, bm: &mut Bitmaps) -> Option<GoneData> {
        if meta.mode & S_IFMT != S_IFREG
            || meta.size == 0
            || meta.size > self.dev.size()
            || meta.flags & FL_ENCRYPT != 0
        {
            return None;
        }
        if meta.flags & FL_INLINE_DATA != 0 {
            let mut d = self.inline_data(meta);
            if meta.size > 1 << 20 || d.iter().all(|&b| b == 0) {
                return None;
            }
            d.resize(meta.size as usize, 0);
            return Some(GoneData::Inline(d));
        }
        let runs = self.runs(meta, meta.size, j).ok()?.finish(meta.size);
        if allocated_bytes(&runs) == 0 || !self.runs_free(bm, &runs) {
            return None;
        }
        Some(GoneData::Runs(runs, meta.size))
    }

    /// Data blocks the inode occupies according to `i_blocks`, including extent nodes outside the
    /// inode (without the extended-attribute block). `None` if this cannot be counted in whole
    /// blocks (bigalloc).
    fn inode_blocks(&self, meta: &Inode) -> Option<u64> {
        if self.ratio != 1 {
            return None;
        }
        let raw = le32(&meta.raw, 0x1C) as u64 | (le16(&meta.raw, 0x74) as u64) << 32;
        let mut n = if meta.flags & FL_HUGE_FILE != 0 {
            raw
        } else {
            let per = self.bs / 512;
            if !raw.is_multiple_of(per) {
                return None;
            }
            raw / per
        };
        if le32(&meta.raw, 0x68) != 0 || le16(&meta.raw, 0x76) != 0 {
            n = n.checked_sub(1)?;
        }
        Some(n)
    }

    /// Content for an inode copy from the fast-commit area. Stricter than [`Ext4::content`]:
    /// the block mapping must match `i_blocks` (see module docs).
    fn fc_content(
        &self,
        ino: u32,
        meta: &Inode,
        old: &OldInode,
        src: Sources,
        bm: &mut Bitmaps,
    ) -> Option<GoneData> {
        let j = src.old(old.tid);
        if meta.flags & FL_EXTENTS == 0 || meta.flags & FL_INLINE_DATA != 0 {
            return self.content(meta, j, bm);
        }
        if meta.mode & S_IFMT != S_IFREG
            || meta.size == 0
            || meta.size > self.dev.size()
            || meta.flags & FL_ENCRYPT != 0
        {
            return None;
        }
        let want = self.inode_blocks(meta)?;
        let depth = le16(&meta.raw, 0x28 + 6);
        let leaves = le16(&meta.raw, 0x28 + 2) as u64;
        let mut rl = None;
        if depth == 1
            && let Some(fc) = src.fc
        {
            // The leaves are not in the fast commit; the ranges are.
            let ext = fc.extents(ino, old);
            let sum = ext.iter().fold(0u64, |s, e| s.saturating_add(e.len));
            if sum.checked_add(leaves) == Some(want)
                && ext
                    .iter()
                    .all(|e| e.pblk.saturating_add(e.len) <= self.blocks)
            {
                let mut list = RunList::new();
                for e in ext.iter().filter(|e| !e.unwritten) {
                    list.push(e.lblk * self.bs, e.len * self.bs, Some(e.pblk * self.bs));
                }
                rl = Some(list);
            }
        }
        if rl.is_none() {
            let mut count = 0u64;
            let list = self.runs_counted(meta, meta.size, j, &mut count).ok()?;
            if count != want {
                return None;
            }
            rl = Some(list);
        }
        let runs = rl?.finish(meta.size);
        if allocated_bytes(&runs) == 0 || !self.runs_free(bm, &runs) {
            return None;
        }
        Some(GoneData::Runs(runs, meta.size))
    }

    /// Recovers the free inode `ino`; `copies` are the journal copies of its inode table block
    /// (newest first, with transaction number). The copies from the fast-commit area are added
    /// to these.
    fn recover_with(
        &self,
        ino: u32,
        copies: &[(u32, Vec<u8>)],
        src: Sources,
        bm: &mut Bitmaps,
    ) -> Option<Recovered> {
        if !self.inode_free(bm, ino) {
            return None;
        }
        let cur = self.read_inode(ino).ok()?;
        if cur.flags & FL_ENCRYPT != 0 {
            return None;
        }
        if let Some(data) = self.content(&cur, None, bm) {
            return Some(Recovered {
                meta: cur,
                state: STATE_INODE,
                seq: NOW,
                data,
            });
        }
        let within = (self.inode_offset(ino).ok()? % self.bs) as usize;
        // Both sources are each ordered by age; a fast commit of transaction t ran before its
        // full write-out and is thus older than the jbd2 copy from t.
        let mut from_j = copies.iter().peekable();
        let mut from_fc = src
            .fc
            .map_or(&[][..], |fc| fc.inodes(ino))
            .iter()
            .peekable();
        loop {
            let take_fc = match (from_j.peek(), from_fc.peek()) {
                (Some(c), Some(f)) => f.tid > c.0,
                (None, Some(_)) => true,
                (Some(_), None) => false,
                (None, None) => break,
            };
            let (raw, fc_copy, seq) = if take_fc {
                let f = from_fc.next()?;
                (f.raw.as_slice(), Some(f), f.tid)
            } else {
                let c = from_j.next()?;
                (sub(&c.1, within, self.inode_size as usize), None, c.0)
            };
            if raw.is_empty() {
                continue;
            }
            let old = Inode::parse(raw.to_vec());
            let typ = old.mode & S_IFMT;
            if old.dtime != 0
                || old.links == 0
                || !(typ == S_IFREG || typ == S_IFDIR)
                || old.flags & FL_ENCRYPT != 0
            {
                continue;
            }
            let data = match fc_copy {
                Some(f) => self.fc_content(ino, &old, f, src, bm),
                None => self.content(&old, src.old(seq), bm),
            };
            return Some(Recovered {
                meta: old,
                state: if take_fc {
                    STATE_FAST_COMMIT
                } else {
                    STATE_JOURNAL
                },
                seq,
                data: data.unwrap_or(GoneData::Empty),
            });
        }
        let typ = cur.mode & S_IFMT;
        ((typ == S_IFREG || typ == S_IFDIR) && cur.dtime != 0).then_some(Recovered {
            meta: cur,
            state: STATE_INODE,
            seq: NOW,
            data: GoneData::Empty,
        })
    }

    fn recover_inode(&self, ino: u32, src: Sources, bm: &mut Bitmaps) -> Option<Recovered> {
        let copies = match (src.j, self.inode_offset(ino)) {
            (Some(j), Ok(off)) => j.copies(off / self.bs),
            _ => Vec::new(),
        };
        self.recover_with(ino, &copies, src, bm)
    }

    /// Candidates from the names of the fast-commit area. `dirs`: paths of the allocated
    /// directories among the parent inodes. A deleted parent directory is resolved via its own
    /// name in the fast-commit area; otherwise `[orphan]`.
    fn fc_candidates(
        &self,
        fc: &FastCommit,
        dirs: &HashMap<u32, String>,
        bm: &mut Bitmaps,
        cands: &mut Vec<Cand>,
    ) {
        // Newest name per inode.
        let by_ino: HashMap<u32, &fast_commit::Name> =
            fc.names.iter().map(|n| (n.ino, n)).collect();
        for n in &fc.names {
            if cands.len() >= MAX_CANDIDATES {
                return;
            }
            let mut parts: Vec<&str> = Vec::new();
            let mut at = n.parent;
            let base = loop {
                if let Some(p) = dirs.get(&at) {
                    break Some(p.as_str());
                }
                match by_ino.get(&at) {
                    Some(up)
                        if parts.len() < MAX_FC_PARENTS
                            && up.ino != up.parent
                            && self.inode_free(bm, at) =>
                    {
                        parts.push(&up.name);
                        at = up.parent;
                    }
                    _ => break None,
                }
            };
            let mut parent = base.unwrap_or(ORPHAN_DIR).to_string();
            if base.is_some() {
                for p in parts.iter().rev() {
                    parent = join(&parent, p);
                }
            }
            let depth = parent.split('/').filter(|s| !s.is_empty()).count();
            let found = Found {
                name: n.name.clone(),
                ino: n.ino,
                ftype: 0,
                live: false,
            };
            self.push_cand(found, &parent, depth, bm, cands);
        }
    }

    /// Device blocks of a directory (not for inline directories).
    fn dir_blocks(&self, dir: &Inode, j: Option<Old>) -> Vec<u64> {
        if dir.size > MAX_DIR_BYTES || dir.flags & FL_INLINE_DATA != 0 {
            return Vec::new();
        }
        let Ok(rl) = self.runs(dir, dir.size, j) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for r in rl.finish(dir.size) {
            if let Some(p) = r.phys {
                let first = p / self.bs;
                out.extend(first..first + r.len.div_ceil(self.bs));
            }
        }
        out
    }

    fn push_cand(
        &self,
        f: Found,
        parent: &str,
        depth: usize,
        bm: &mut Bitmaps,
        cands: &mut impl Extend<Cand>,
    ) {
        if f.ino == 0 && f.ftype == 2 {
            return; // directory name without inode: not a file
        }
        if f.ino != 0 && !self.inode_free(bm, f.ino) {
            return; // inode allocated: renamed, hard link or reassigned
        }
        cands.extend([Cand {
            parent: parent.to_string(),
            name: f.name,
            ino: f.ino,
            ftype: f.ftype,
            depth,
        }]);
    }

    /// Candidates from an allocated directory: slack of the blocks on the device and all entries
    /// of older copies of these blocks in the journal.
    #[allow(clippy::too_many_arguments)]
    fn dir_candidates(
        &self,
        dir: &Inode,
        data: &[u8],
        start: usize,
        path: &str,
        depth: usize,
        j: Option<&Journal>,
        bm: &mut Bitmaps,
        cands: &mut Vec<Cand>,
    ) {
        if cands.len() >= MAX_CANDIDATES {
            return;
        }
        let indexed = dir.flags & FL_INDEX != 0;
        let bs = self.bs as usize;
        for f in scan_dir(data, start, bs, indexed, self.inodes_count) {
            if !f.live {
                self.push_cand(f, path, depth, bm, cands);
            }
        }
        let Some(j) = j else { return };
        for blk in self.dir_blocks(dir, None) {
            if !j.has(blk) {
                continue;
            }
            // Only copies of the current owner: before a revoke the block belonged to others.
            for (_, copy) in j.copies_at(blk, NOW) {
                for f in scan_dir(&copy, 0, bs, indexed, self.inodes_count) {
                    self.push_cand(f, path, depth, bm, cands);
                }
            }
        }
    }

    /// Turns the candidates into entries, searches deleted directories and adds nameless inodes
    /// with recoverable content.
    fn recover(
        &self,
        src: Sources,
        bm: &mut Bitmaps,
        cands: Vec<Cand>,
        items: &mut Vec<(Entry, Loc)>,
    ) {
        let bs = self.bs as usize;
        let mut queue: VecDeque<Cand> = cands.into();
        let mut seen: HashSet<(String, String, u32)> = HashSet::new();
        let mut seen_dirs: HashSet<u32> = HashSet::new();
        let mut paths: HashSet<String> = HashSet::new();
        let mut named: HashSet<(String, String)> = HashSet::new();
        let mut done: HashSet<u32> = HashSet::new();
        let mut name_only = Vec::new();
        let mut budget = MAX_CANDIDATES;
        while let Some(c) = queue.pop_front() {
            if budget == 0 || check_count(items.len(), FMT).is_err() {
                return;
            }
            budget -= 1;
            if !seen.insert((c.parent.clone(), c.name.clone(), c.ino)) {
                continue;
            }
            if c.ino == 0 {
                name_only.push(c);
                continue;
            }
            let Some(r) = self.recover_inode(c.ino, src, bm) else {
                continue;
            };
            let typ = r.meta.mode & S_IFMT;
            if !matches!((c.ftype, typ), (0 | 1, S_IFREG) | (0 | 2, S_IFDIR)) {
                continue;
            }
            let path = join(&c.parent, &c.name);
            if typ == S_IFDIR {
                if c.depth >= MAX_DEPTH || !seen_dirs.insert(c.ino) {
                    continue;
                }
                let indexed = r.meta.flags & FL_INDEX != 0;
                for blk in self.dir_blocks(&r.meta, src.old(r.seq)) {
                    let mut versions: Vec<Vec<u8>> = src
                        .j
                        .map(|j| j.copies_at(blk, r.seq))
                        .unwrap_or_default()
                        .into_iter()
                        .map(|c| c.1)
                        .collect();
                    if self.block_free(bm, blk)
                        && src.j.is_none_or(|j| j.device_ok(blk, r.seq))
                        && let Ok(b) = read_vec(self.dev.as_ref(), blk * self.bs, bs, FMT)
                    {
                        versions.push(b);
                    }
                    for v in versions {
                        for f in scan_dir(&v, 0, bs, indexed, self.inodes_count) {
                            if queue.len() < MAX_CANDIDATES {
                                self.push_cand(f, &path, c.depth + 1, bm, &mut queue);
                            }
                        }
                    }
                }
                continue;
            }
            named.insert((c.parent, c.name));
            done.insert(c.ino);
            self.push_gone(items, &mut paths, &path, c.ino, r);
        }
        for c in name_only {
            if named.contains(&(c.parent.clone(), c.name.clone())) {
                continue;
            }
            let e = Entry::deleted(STATE_DIRENT, &join(&c.parent, &c.name), 0);
            if paths.insert(e.path.clone()) {
                items.push((e, Loc::Gone(GoneData::Empty)));
            }
        }
        self.orphans(src, bm, &done, &mut paths, items);
    }

    fn push_gone(
        &self,
        items: &mut Vec<(Entry, Loc)>,
        paths: &mut HashSet<String>,
        path: &str,
        ino: u32,
        r: Recovered,
    ) {
        let size = match &r.data {
            GoneData::Empty => 0,
            GoneData::Inline(d) => d.len() as u64,
            GoneData::Runs(_, s) => *s,
        };
        let mut e = Entry::deleted(r.state, path, size);
        if !paths.insert(e.path.clone()) {
            // Same path deleted more than once: the inode goes into the state, the path stays.
            e = Entry::deleted_in(r.state, Some(&ino.to_string()), path, size);
            if !paths.insert(e.path.clone()) {
                return;
            }
        }
        let mut e = self.file_entry(e, &r.meta, ino);
        // Content lost (blocks reused or extents cleared): keep the size from the inode, so the
        // entry reads "content overwritten" and not as an empty file.
        if matches!(r.data, GoneData::Empty) && r.meta.size > 0 && r.meta.size <= self.dev.size() {
            e.recorded_size = Some(r.meta.size);
        }
        items.push((e, Loc::Gone(r.data)));
    }

    /// Deleted inodes without a name, only with recoverable content: with a journal the inodes
    /// from the journal copies of the inode tables, without a journal the inode tables themselves.
    fn orphans(
        &self,
        src: Sources,
        bm: &mut Bitmaps,
        done: &HashSet<u32>,
        paths: &mut HashSet<String>,
        items: &mut Vec<(Entry, Loc)>,
    ) {
        let ipg = self.inodes_per_group as u64;
        // Fast-commit and journal copies can name the same inode.
        let mut tried: HashSet<u32> = HashSet::new();
        let mut add = |fs: &Ext4, ino: u64, copies: &[(u32, Vec<u8>)], bm: &mut Bitmaps| {
            let Ok(ino) = u32::try_from(ino) else { return };
            if done.contains(&ino) || check_count(items.len(), FMT).is_err() || !tried.insert(ino) {
                return;
            }
            if let Some(r) = fs.recover_with(ino, copies, src, bm)
                && r.meta.mode & S_IFMT == S_IFREG
                && !matches!(r.data, GoneData::Empty)
            {
                let path = format!("{ORPHAN_DIR}/inode-{ino}");
                fs.push_gone(items, paths, &path, ino, r);
            }
        };
        if let Some(fc) = src.fc {
            for ino in fc.inode_numbers() {
                let copies = match (src.j, self.inode_offset(ino)) {
                    (Some(j), Ok(off)) => j.copies(off / self.bs),
                    _ => Vec::new(),
                };
                add(self, u64::from(ino), &copies, bm);
            }
        }
        if let Some(j) = src.j {
            let table_blocks = (ipg * self.inode_size).div_ceil(self.bs);
            let per_block = self.bs / self.inode_size;
            let mut tables: Vec<(u64, u64)> = self
                .groups
                .iter()
                .enumerate()
                .map(|(g, x)| (x.inode_table, g as u64))
                .collect();
            tables.sort_unstable();
            for blk in j.blocks() {
                let i = tables.partition_point(|t| t.0 <= blk);
                let Some(&(table, g)) = i.checked_sub(1).and_then(|i| tables.get(i)) else {
                    continue;
                };
                if table == 0 || blk - table >= table_blocks {
                    continue;
                }
                let copies = j.copies(blk);
                let first = (blk - table) * per_block;
                for idx in first..(first + per_block).min(ipg) {
                    add(self, g * ipg + idx + 1, &copies, bm);
                }
            }
            return;
        }
        let mut budget = MAX_TABLE_SCAN;
        let isz = self.inode_size as usize;
        for (g, grp) in self.groups.iter().enumerate() {
            if budget == 0 {
                break;
            }
            if grp.inode_table == 0
                || grp.inode_table >= self.blocks
                || (self.gdt_csum && grp.flags & BG_INODE_UNINIT != 0)
            {
                continue;
            }
            let unused = if self.gdt_csum {
                (grp.itable_unused as u64).min(ipg)
            } else {
                0
            };
            let used = ipg - unused;
            let mut idx = 0u64;
            while idx < used && budget > 0 {
                let n = (used - idx).min((1 << 20) / self.inode_size);
                let len = n * self.inode_size;
                budget = budget.saturating_sub(len);
                // inode_table < blocks ≤ 2^48 and bs ≤ 2^16: the product fits, the sum not
                // necessarily.
                let Some(off) = (grp.inode_table * self.bs).checked_add(idx * self.inode_size)
                else {
                    break;
                };
                let Ok(buf) = read_vec(self.dev.as_ref(), off, len as usize, FMT) else {
                    break;
                };
                for (k, raw) in buf.chunks_exact(isz).enumerate() {
                    if le32(raw, 0x14) != 0 && le16(raw, 0) & S_IFMT == S_IFREG {
                        add(self, g as u64 * ipg + idx + k as u64 + 1, &[], bm);
                    }
                }
                idx += n;
            }
        }
    }

    /// Unallocated blocks from the groups' block bitmaps. Groups with BLOCK_UNINIT have no written
    /// bitmap: everything there is free except the superblock copy, descriptors and the bitmaps
    /// and inode tables that (flex_bg) are located in this group. Groups with an unreadable
    /// bitmap count as allocated.
    fn free_space(&self) -> FreeSpace {
        let mut ranges: Vec<(u64, u64)> = Vec::new();
        let mut push = |start: u64, n: u64| {
            if n == 0 {
                return;
            }
            match ranges.last_mut() {
                Some((o, l)) if *o + *l == start * self.bs => *l += n * self.bs,
                _ => ranges.push((start * self.bs, n * self.bs)),
            }
        };
        let table_blocks = (self.inodes_per_group as u64 * self.inode_size).div_ceil(self.bs);
        let uninit = |g: &Group| self.gdt_csum && g.flags & BG_BLOCK_UNINIT != 0;
        let mut meta: Vec<(u64, u64)> = Vec::new();
        if self.groups.iter().any(uninit) {
            for g in &self.groups {
                meta.push((g.block_bitmap, 1));
                meta.push((g.inode_bitmap, 1));
                meta.push((g.inode_table, table_blocks));
            }
            meta.sort_unstable();
        }
        for (g, grp) in self.groups.iter().enumerate() {
            let start = self.first_data_block + g as u64 * self.blocks_per_group;
            let end = (start + self.blocks_per_group).min(self.blocks);
            if start >= end {
                break;
            }
            if uninit(grp) {
                let mut at = start;
                if has_super(g as u64, self.sparse) {
                    at += self.super_blocks.min(end - start);
                }
                let first = meta.partition_point(|m| m.0.saturating_add(m.1) <= at);
                for &(m, len) in &meta[first..] {
                    if m >= end {
                        break;
                    }
                    push(at, m.saturating_sub(at));
                    at = at.max(m.saturating_add(len));
                }
                if at < end {
                    push(at, end - at);
                }
                continue;
            }
            if grp.block_bitmap == 0 || grp.block_bitmap >= self.blocks {
                continue;
            }
            let Ok(map) = read_vec(
                self.dev.as_ref(),
                grp.block_bitmap * self.bs,
                self.bs as usize,
                FMT,
            ) else {
                continue;
            };
            // Not beyond the bitmap (broken `blocks_per_group` > 8 × block size): there would be no
            // information past it, and missing bytes would read as "free".
            let units = (end - start).div_ceil(self.ratio).min(map.len() as u64 * 8);
            let mut i = 0u64;
            while i < units {
                let byte = u8_at(&map, (i / 8) as usize);
                if i.is_multiple_of(8) && i + 8 <= units && (byte == 0xFF || byte == 0) {
                    if byte == 0 {
                        push(start + i * self.ratio, 8 * self.ratio);
                    }
                    i += 8;
                    continue;
                }
                if (i / 8) as usize >= map.len() {
                    break;
                }
                if byte & (1 << (i % 8)) == 0 {
                    let b = start + i * self.ratio;
                    push(b, self.ratio.min(end - b));
                }
                i += 1;
            }
        }
        FreeSpace::new(
            u32::try_from(self.bs).unwrap_or(4096),
            ranges,
            self.dev.size(),
        )
    }
}

/// Checks a directory entry at `p` that must end before `end`. Returns the entry and its
/// actual length (without slack). Strict, because slack also contains garbage.
fn dirent_at(data: &[u8], p: usize, end: usize, max_ino: u32) -> Option<(Found, usize)> {
    let ino = le32(data, p);
    let rec_len = le16(data, p + 4) as usize;
    let name_len = u8_at(data, p + 6) as usize;
    let ftype = u8_at(data, p + 7);
    if name_len == 0
        || ino > max_ino
        || ftype > 7
        || rec_len < 8 + name_len
        || !rec_len.is_multiple_of(4)
        || p + rec_len > end
    {
        return None;
    }
    let name = std::str::from_utf8(sub(data, p + 8, name_len)).ok()?;
    if !valid_name(name) || name.chars().any(char::is_control) {
        return None;
    }
    let found = Found {
        name: escaped(name.to_string()),
        ino,
        ftype,
        live: false,
    };
    Some((found, (8 + name_len).div_ceil(4) * 4))
}

/// All entries of a directory including slack: the valid chain (`live` if inode ≠ 0) and the
/// deleted entries left behind or in between. `start` as in [`parse_dir`]; `indexed` skips the
/// htree index data.
fn scan_dir(data: &[u8], start: usize, bs: usize, indexed: bool, max_ino: u32) -> Vec<Found> {
    let mut out = Vec::new();
    let slack = |out: &mut Vec<Found>, from: usize, to: usize| {
        let mut q = from;
        while q + 12 <= to {
            match dirent_at(data, q, to, max_ino) {
                Some((f, len)) => {
                    out.push(f);
                    q += len;
                }
                None => q += 4,
            }
        }
    };
    let mut p = start;
    while p + 8 <= data.len() {
        let block_end = if start > 0 {
            data.len()
        } else {
            ((p / bs + 1) * bs).min(data.len())
        };
        let ino = le32(data, p);
        let rec_len = le16(data, p + 4) as usize;
        let name_len = u8_at(data, p + 6) as usize;
        if rec_len < 8 || !rec_len.is_multiple_of(4) || p + rec_len > block_end {
            // broken chain: read the rest of the block as slack
            slack(&mut out, p, block_end);
            if start > 0 || block_end <= p {
                break;
            }
            p = block_end;
            continue;
        }
        let mut used = 12.min(rec_len);
        let mut dots = false;
        if name_len > 0 && 8 + name_len <= rec_len {
            used = ((8 + name_len).div_ceil(4) * 4).min(rec_len);
            dots = matches!(sub(data, p + 8, name_len), b"." | b"..");
            if let Some((mut f, _)) = dirent_at(data, p, p + rec_len, max_ino) {
                f.live = ino != 0;
                out.push(f);
            }
        }
        // htree: root behind `..` in the first block, inner nodes behind an empty entry.
        let index_data =
            indexed && ((dots && p < bs) || (ino == 0 && name_len == 0 && p.is_multiple_of(bs)));
        if !index_data {
            slack(&mut out, p + used, p + rec_len);
        }
        p += rec_len;
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::MemDevice;
    use std::io::Read;

    fn load(name: &str) -> Vec<u8> {
        let p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data/fs")
            .join(format!("{name}.img.gz"));
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(std::fs::File::open(p).unwrap())
            .read_to_end(&mut out)
            .unwrap();
        out
    }

    fn gone(fs: &Ext4) -> Vec<(&str, u64)> {
        fs.entries()
            .iter()
            .filter(|e| e.deleted.is_some())
            .map(|e| (e.path.as_str(), e.size))
            .collect()
    }

    /// External journal (kernel driver, two loop devices): with the journal device the deleted
    /// files come out as with an internal journal; without it or with a foreign device, nothing.
    #[test]
    fn external_journal_device() {
        let img = load("ext4xj");
        let jimg = load("ext4xj-journal");
        let uuid = journal_device_uuid(&jimg).unwrap();
        assert!(journal_device_uuid(&img).is_none());

        let plain = Ext4::open(Arc::new(MemDevice(img.clone()))).unwrap();
        assert_eq!(plain.external_journal(), Some(uuid));
        assert!(gone(&plain).is_empty());

        let jdev: Arc<dyn BlockDevice> = Arc::new(MemDevice(jimg.clone()));
        let fs = Ext4::open_with_journal(Arc::new(MemDevice(img.clone())), Some(jdev)).unwrap();
        assert_eq!(
            gone(&fs),
            [
                ("[deleted]/journal/gone/big.bin", 100_000),
                ("[deleted]/journal/gone/deleted.txt", 17),
            ]
        );
        let mut data = Vec::new();
        FileSystem::open(&fs, "[deleted]/journal/gone/big.bin")
            .unwrap()
            .read_to_end(&mut data)
            .unwrap();
        let want: Vec<u8> = (0..100_000usize).map(|i| (i * 7 + 3) as u8).collect();
        assert_eq!(data, want);

        // Journal device with a different UUID: not used.
        let mut other = jimg;
        other[1024 + 0x68] ^= 0xFF;
        let jdev: Arc<dyn BlockDevice> = Arc::new(MemDevice(other));
        let fs = Ext4::open_with_journal(Arc::new(MemDevice(img)), Some(jdev)).unwrap();
        assert!(gone(&fs).is_empty());
    }

    /// A file system with an internal journal ignores a supplied journal device.
    #[test]
    fn internal_journal_ignores_extra_device() {
        let jdev: Arc<dyn BlockDevice> = Arc::new(MemDevice(load("ext4xj-journal")));
        let fs = Ext4::open_with_journal(Arc::new(MemDevice(load("ext4del"))), Some(jdev)).unwrap();
        assert!(fs.external_journal().is_none());
        assert_eq!(gone(&fs).len(), 5);
    }
}
