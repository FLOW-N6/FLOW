//! JFS (IBM Journaled File System, Linux/OS/2/AIX JFS2 layout, read-only), following the
//! public layout description "JFS Overview"/"JFS Layout" (IBM developerWorks) and the
//! structure definitions of the jfsutils headers (`jfs_superblock.h`, `jfs_dinode.h`,
//! `jfs_xtree.h`, `jfs_dtree.h`, `jfs_imap.h`) as format knowledge.
//!
//! Layout: aggregate superblock at 32 KiB (`JFS1`), aggregate inode table at 44 KiB;
//! aggregate inode 16 (FILESYSTEM_I) is the inode allocation map of the fileset (control page
//! plus IAGs with 128 inode extents of 32 inodes each, allocation in `pmap`). Inodes 512 bytes;
//! file data via an xtree (root in the inode, internal and leaf pages of 4 KiB),
//! directories via a dtree (root in the inode with 8 slots, external pages, entries with
//! UTF-16 names via continuation slots). Times in seconds + nanoseconds, `di_otime` as
//! creation time. JFS has no inline data for regular files (only fast symlinks and
//! inline EAs, neither relevant).
//!
//! Deleted files: inodes that are free according to `pmap`, lie in still allocated inode extents
//! and have plausible content (own inode number, fileset 16, regular file,
//! size > 0, valid xtree root with extents in the aggregate) appear as
//! `[deleted]/unalloc/…`. Names come from free dtree slots: on deletion JFS overwrites
//! the first two bytes of every freed slot (free list), and with them the lower 16 bits of the
//! inode number. A name is only assigned if it is unique (exactly one free inode
//! and exactly one free name with the same upper 16 bits); otherwise `inode-<n>`. Scans are capped.
//! Content is only available if all extents of the file (and the xtree pages outside the inode)
//! are free according to the block allocation map; otherwise – or if the map is not readable – the
//! file appears with name and times, but size 0 (ADR 0028).

use super::util::{
    Damage, Index, MAX_DEPTH, Run, RunList, RunReader, allocated_bytes, check_count, check_size,
    component, join, le16, le32, le64, read_vec, sub, u8_at, utf16le,
};
use super::{FileSystem, FreeSpace};
use crate::{BlockDevice, Entry, ImageError, ReadSeek, Result};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

const FMT: &str = "jfs";
const SB_OFF: usize = 0x8000;
const AITBL_OFF: u64 = 0xB000;
const PSIZE: usize = 4096;
const INODE_SIZE: usize = 512;
const FILESYSTEM_I: u32 = 16;
/// Aggregate inode of the block allocation map.
const BMAP_I: u32 = 2;
/// Blocks per dmap page of the block allocation map.
const BPERDMAP: u64 = 8192;
const MAX_DMAPS: u64 = 1 << 24;
const ROOT_I: u32 = 2;
/// Offset of the xtree/dtree root in the inode.
const ROOT_OFF: usize = 224;
const ROOT_LEN: usize = 288;

const INOS_PER_EXT: u32 = 32;
const EXTS_PER_IAG: u32 = 128;
const INOS_PER_IAG: u32 = INOS_PER_EXT * EXTS_PER_IAG;

const BT_ROOT: u8 = 0x01;
const BT_LEAF: u8 = 0x02;
const BT_INTERNAL: u8 = 0x04;
const XAD_NOTRECORDED: u8 = 0x08;
const JFS_DIR_INDEX: u32 = 0x0020_0000;

const S_IFMT: u32 = 0xF000;
const S_IFREG: u32 = 0x8000;
const S_IFDIR: u32 = 0x4000;

/// Limits against broken or hostile structures.
const MAX_TREE_DEPTH: usize = 16;
const MAX_TREE_PAGES: usize = 1 << 20;
const MAX_IAGS: usize = 1 << 20;
/// At most this many free inodes are checked for recoverability.
const MAX_FREE_SCAN: usize = 1 << 22;
/// At most this many deleted files are returned.
const MAX_DELETED: usize = 1 << 16;

/// Recognises the superblock by its magic.
fn detect(head: &[u8]) -> bool {
    sub(head, SB_OFF, 4) == b"JFS1"
}

/// Recognises JFS by the aggregate superblock at 32 KiB and opens it.
pub(crate) fn probe(
    dev: &Arc<dyn BlockDevice>,
    head: &[u8],
) -> Result<Option<Box<dyn FileSystem>>> {
    if !detect(head) {
        return Ok(None);
    }
    Ok(Some(Box::new(Jfs::open(dev.clone(), head)?)))
}

/// (length in blocks, address in blocks) of a `pxd_t`.
fn pxd(b: &[u8], off: usize) -> (u64, u64) {
    let la = le32(b, off);
    let len = u64::from(la & 0x00FF_FFFF);
    let addr = (u64::from(la >> 24) << 32) | u64::from(le32(b, off + 4));
    (len, addr)
}

fn time(b: &[u8], off: usize) -> Option<i64> {
    let s = le32(b, off);
    (s != 0).then_some(i64::from(s))
}

/// Allocation and location of the inode extents of an IAG.
struct Iag {
    pmap: [u32; EXTS_PER_IAG as usize],
    /// Byte offset of the inode extent, 0 = not present.
    ext: [u64; EXTS_PER_IAG as usize],
}

/// Entries of a directory (name, inode) and names from free slots (upper 16 bits of the
/// inode number, name).
type DirEntries = (Vec<(String, u32)>, Vec<(u32, String)>);

/// A free dtree entry (name of a deleted object).
struct FreeName {
    high16: u32,
    path: String,
}

pub(crate) struct Jfs {
    dev: Arc<dyn BlockDevice>,
    bsize: u64,
    dir_index: bool,
    iags: Vec<Option<Iag>>,
    /// Deleted inodes whose blocks are (partly) reallocated: no content.
    reused: HashSet<u32>,
    index: Index<u32>,
    /// Skipped damaged parts (ADR 0065).
    damage: Damage,
}

impl Jfs {
    fn open(dev: Arc<dyn BlockDevice>, head: &[u8]) -> Result<Jfs> {
        let sb = sub(head, SB_OFF, 256);
        let version = le32(sb, 4);
        let bsize = le32(sb, 16);
        let l2bsize = le16(sb, 20);
        let pbsize = le32(sb, 24);
        let flag = le32(sb, 36);
        if !(1..=2).contains(&version) {
            return Err(ImageError::Unsupported(format!("JFS version {version}")));
        }
        if !(512..=4096).contains(&bsize)
            || !bsize.is_power_of_two()
            || 1u32.checked_shl(u32::from(l2bsize)) != Some(bsize)
            || !(512..=4096).contains(&pbsize)
            || !pbsize.is_power_of_two()
        {
            return Err(ImageError::corrupt(FMT, "invalid block size"));
        }
        let mut fs = Jfs {
            dev,
            bsize: u64::from(bsize),
            dir_index: flag & JFS_DIR_INDEX != 0,
            iags: Vec::new(),
            reused: HashSet::new(),
            index: Index::new(Vec::new()),
            damage: Damage::default(),
        };
        // Aggregate inode 16: inode allocation map of the fileset.
        let ai = read_vec(
            fs.dev.as_ref(),
            AITBL_OFF + u64::from(FILESYSTEM_I) * INODE_SIZE as u64,
            INODE_SIZE,
            FMT,
        )?;
        if le32(&ai, 8) != FILESYSTEM_I {
            return Err(ImageError::corrupt(FMT, "aggregate inode 16 missing"));
        }
        let map_size = le64(&ai, 24);
        check_size(map_size, FMT)?;
        let runs = fs.xtree(&ai, map_size, false)?;
        let map = RunReader::new(fs.dev.clone(), runs, map_size);
        let n_iags = usize::try_from(map_size / PSIZE as u64)
            .unwrap_or(usize::MAX)
            .saturating_sub(1)
            .min(MAX_IAGS);
        let mut page = vec![0u8; PSIZE];
        for k in 0..n_iags {
            let off = (k as u64 + 1) * PSIZE as u64;
            if let Err(e) = map.read_exact_at(off, &mut page) {
                fs.damage.note("IAG unreadable", || format!("IAG {k}: {e}"));
                fs.iags.push(None);
                continue;
            }
            if le32(&page, 8) as usize != k {
                fs.damage
                    .note("IAG unreadable", || format!("IAG {k}: wrong IAG number"));
                fs.iags.push(None);
                continue;
            }
            let mut iag = Iag {
                pmap: [0; EXTS_PER_IAG as usize],
                ext: [0; EXTS_PER_IAG as usize],
            };
            for e in 0..EXTS_PER_IAG as usize {
                iag.pmap[e] = le32(&page, 2560 + 4 * e);
                let (len, addr) = pxd(&page, 3072 + 8 * e);
                if len > 0 && addr > 0 {
                    iag.ext[e] = addr.saturating_mul(fs.bsize);
                }
            }
            fs.iags.push(Some(iag));
        }
        if fs.iags.first().is_none_or(Option::is_none) {
            return Err(ImageError::corrupt(FMT, "IAG 0 missing"));
        }
        let mut items = Vec::new();
        let mut free_names = Vec::new();
        fs.walk(&mut items, &mut free_names)?;
        fs.reused = fs.deleted(&mut items, free_names)?;
        fs.index = Index::new(items);
        Ok(fs)
    }

    /// Byte offset of a fileset inode and whether it is allocated according to `pmap`.
    fn inode_loc(&self, n: u32) -> Option<(u64, bool)> {
        let iag = self.iags.get((n / INOS_PER_IAG) as usize)?.as_ref()?;
        let within = n % INOS_PER_IAG;
        let e = (within / INOS_PER_EXT) as usize;
        let i = within % INOS_PER_EXT;
        let base = *iag.ext.get(e)?;
        if base == 0 {
            return None;
        }
        let used = iag.pmap.get(e)? & (0x8000_0000 >> i) != 0;
        Some((base.checked_add(u64::from(i) * INODE_SIZE as u64)?, used))
    }

    fn read_inode(&self, n: u32) -> Result<Vec<u8>> {
        let (off, _) = self
            .inode_loc(n)
            .ok_or_else(|| ImageError::corrupt(FMT, format!("inode {n} not in the map")))?;
        let b = read_vec(self.dev.as_ref(), off, INODE_SIZE, FMT)?;
        if le32(&b, 8) != n || le32(&b, 4) != FILESYSTEM_I {
            return Err(ImageError::corrupt(FMT, format!("inode {n} invalid")));
        }
        Ok(b)
    }

    /// Runs of a file from the xtree of inode `ino`. `strict`: every extent must lie within the
    /// device (for free inodes).
    fn xtree(&self, ino: &[u8], size: u64, strict: bool) -> Result<Vec<Run>> {
        self.xtree_pages(ino, size, strict, &mut Vec::new())
    }

    /// Like [`Self::xtree`]; additionally collects the byte offsets of the xtree pages outside
    /// the inode in `tree_pages`.
    fn xtree_pages(
        &self,
        ino: &[u8],
        size: u64,
        strict: bool,
        tree_pages: &mut Vec<u64>,
    ) -> Result<Vec<Run>> {
        let mut rl = RunList::new();
        let root = sub(ino, ROOT_OFF, ROOT_LEN).to_vec();
        if root.len() != ROOT_LEN {
            return Err(ImageError::corrupt(FMT, "inode too short"));
        }
        let mut stack: Vec<(Vec<u8>, usize)> = vec![(root, 0)];
        let mut seen = HashSet::new();
        let mut pages = 0usize;
        let dev_size = self.dev.size();
        while let Some((page, depth)) = stack.pop() {
            let flag = u8_at(&page, 16);
            let next = usize::from(le16(&page, 18));
            let max = usize::from(le16(&page, 20));
            let leaf = flag & BT_LEAF != 0;
            if leaf == (flag & BT_INTERNAL != 0)
                || next < 2
                || next > max
                || max * 16 > page.len()
                || (depth == 0) != (flag & BT_ROOT != 0)
            {
                return Err(ImageError::corrupt(FMT, "invalid xtree page"));
            }
            let mut children = Vec::new();
            for k in 2..next {
                let x = k * 16;
                let xflag = u8_at(&page, x);
                let off = (u64::from(u8_at(&page, x + 3)) << 32) | u64::from(le32(&page, x + 4));
                let (len, addr) = pxd(&page, x + 8);
                let phys = addr.checked_mul(self.bsize);
                let bytes = len.checked_mul(self.bsize);
                let (Some(phys), Some(bytes)) = (phys, bytes) else {
                    return Err(ImageError::corrupt(FMT, "xtree address too large"));
                };
                if strict
                    && (len == 0
                        || addr == 0
                        || phys.checked_add(bytes).is_none_or(|e| e > dev_size))
                {
                    return Err(ImageError::corrupt(FMT, "xtree extent outside"));
                }
                if leaf {
                    let Some(logical) = off.checked_mul(self.bsize) else {
                        return Err(ImageError::corrupt(FMT, "xtree offset too large"));
                    };
                    if logical >= size {
                        continue;
                    }
                    let p = (xflag & XAD_NOTRECORDED == 0).then_some(phys);
                    rl.push(logical, bytes, p);
                } else {
                    children.push(phys);
                }
            }
            if !leaf {
                if depth + 1 >= MAX_TREE_DEPTH {
                    return Err(ImageError::corrupt(FMT, "xtree too deep"));
                }
                // Backwards onto the stack so that the leaves come in order.
                for phys in children.into_iter().rev() {
                    pages += 1;
                    if pages > MAX_TREE_PAGES || !seen.insert(phys) {
                        return Err(ImageError::corrupt(FMT, "xtree cycle or too large"));
                    }
                    let p = read_vec(self.dev.as_ref(), phys, PSIZE, FMT)?;
                    tree_pages.push(phys);
                    stack.push((p, depth + 1));
                }
            }
        }
        Ok(rl.finish(size))
    }

    /// Reads the name (incl. continuation slots) of a dtree leaf entry in slot `si`. In a free
    /// slot (`!live`) control characters and invalid UTF-16 mean garbage; an allocated entry with
    /// such a name is a file like any other.
    fn slot_name(&self, p: &[u8], maxslot: usize, si: usize, live: bool) -> Option<String> {
        let base = si * 32;
        let first_len = if self.dir_index { 11 } else { 13 };
        let first_off = base + 6;
        let mut next = u8_at(p, base + 4) as i8;
        let namlen = usize::from(u8_at(p, base + 5));
        if namlen == 0 {
            return None;
        }
        let take = namlen.min(first_len);
        let mut units = sub(p, first_off, take * 2).to_vec();
        let mut left = namlen - take;
        let mut steps = 0;
        while left > 0 {
            let ns = usize::try_from(next).ok()?;
            steps += 1;
            if ns == 0 || ns >= maxslot || steps > maxslot {
                return None;
            }
            let b = ns * 32;
            if u8_at(p, b + 1) > 15 {
                return None;
            }
            let take = left.min(15);
            units.extend_from_slice(sub(p, b + 2, take * 2));
            left -= take;
            next = u8_at(p, b) as i8;
        }
        if units.len() != namlen * 2 {
            return None;
        }
        let name = utf16le(&units);
        if !live && name.chars().any(|c| c < ' ' || c == '\u{fffd}') {
            return None;
        }
        component(name)
    }

    /// Entries of a directory (name, inode) and names from free slots.
    fn dir_entries(&self, ino: &[u8]) -> Result<DirEntries> {
        let mut out = Vec::new();
        let mut free = Vec::new();
        let root = sub(ino, ROOT_OFF, ROOT_LEN);
        if root.len() != ROOT_LEN {
            return Err(ImageError::corrupt(FMT, "inode too short"));
        }
        // (page, maxslot, stbl offset, depth)
        let mut stack: Vec<(Vec<u8>, usize, usize, usize)> = vec![(root.to_vec(), 9, 24, 0)];
        let mut seen = HashSet::new();
        let mut pages = 0usize;
        while let Some((p, maxslot, stbl, depth)) = stack.pop() {
            let flag = u8_at(&p, 16);
            let nextindex = usize::from(u8_at(&p, 17));
            let leaf = flag & BT_LEAF != 0;
            if leaf == (flag & BT_INTERNAL != 0) || nextindex >= maxslot {
                return Err(ImageError::corrupt(FMT, "invalid dtree page"));
            }
            for k in 0..nextindex {
                let si = u8_at(&p, stbl + k) as i8;
                let Ok(si) = usize::try_from(si) else {
                    return Err(ImageError::corrupt(FMT, "invalid dtree index"));
                };
                if si == 0 || si >= maxslot {
                    return Err(ImageError::corrupt(FMT, "invalid dtree index"));
                }
                if leaf {
                    let n = le32(&p, si * 32);
                    if let Some(name) = self.slot_name(&p, maxslot, si, true) {
                        out.push((name, n));
                    } else {
                        self.damage.note("directory entry skipped", || {
                            format!("Inode {n}: invalid name in dtree slot {si}")
                        });
                    }
                } else {
                    let (len, addr) = pxd(&p, si * 32);
                    if depth + 1 >= MAX_TREE_DEPTH {
                        return Err(ImageError::corrupt(FMT, "dtree too deep"));
                    }
                    pages += 1;
                    if pages > MAX_TREE_PAGES || !seen.insert(addr) {
                        return Err(ImageError::corrupt(FMT, "dtree cycle or too large"));
                    }
                    let bytes = len
                        .checked_mul(self.bsize)
                        .filter(|&b| (512..=PSIZE as u64).contains(&b))
                        .ok_or_else(|| ImageError::corrupt(FMT, "invalid dtree page size"))?;
                    let phys = addr
                        .checked_mul(self.bsize)
                        .ok_or_else(|| ImageError::corrupt(FMT, "dtree address too large"))?;
                    // A broken page only costs its entries, not the whole directory.
                    let c = match read_vec(self.dev.as_ref(), phys, bytes as usize, FMT) {
                        Ok(c) => c,
                        Err(e) => {
                            self.damage
                                .note("dtree page unreadable", || format!("Block {addr}: {e}"));
                            continue;
                        }
                    };
                    let maxslot = usize::from(u8_at(&c, 20));
                    let stblindex = usize::from(u8_at(&c, 21));
                    if maxslot * 32 > c.len()
                        || maxslot < 2
                        || stblindex == 0
                        || stblindex >= maxslot
                    {
                        self.damage.note("dtree page unreadable", || {
                            format!("Block {addr}: invalid dtree page header")
                        });
                        continue;
                    }
                    stack.push((c, maxslot, stblindex * 32, depth + 1));
                }
            }
            if leaf {
                self.free_slots(&p, maxslot, &mut free);
            }
        }
        Ok((out, free))
    }

    /// Names from the free list of a dtree leaf page: (upper 16 bits of the inode number, name).
    fn free_slots(&self, p: &[u8], maxslot: usize, out: &mut Vec<(u32, String)>) {
        let mut set = Vec::new();
        let mut cur = u8_at(p, 19) as i8;
        while let Ok(i) = usize::try_from(cur) {
            if i == 0 || i >= maxslot || set.contains(&i) {
                break;
            }
            set.push(i);
            cur = u8_at(p, i * 32) as i8;
        }
        for &si in &set {
            let b = si * 32;
            // Head slot: continuations must be free as well.
            let namlen = usize::from(u8_at(p, b + 5));
            let mut next = u8_at(p, b + 4) as i8;
            let mut left = namlen.saturating_sub(if self.dir_index { 11 } else { 13 });
            let mut ok = namlen > 0;
            while ok && left > 0 {
                match usize::try_from(next) {
                    Ok(n) if set.contains(&n) => {
                        next = u8_at(p, n * 32) as i8;
                        left = left.saturating_sub(15);
                    }
                    _ => ok = false,
                }
            }
            if self.dir_index && le32(p, b + 28) < 2 {
                ok = false;
            }
            if !ok {
                continue;
            }
            // The continuation chain in the original is intact except for the last slot.
            if let Some(name) = self.slot_name(p, maxslot, si, false) {
                out.push((u32::from(le16(p, b + 2)), name));
            }
        }
    }

    fn entry(&self, ino: &[u8], n: u32, path: &str, state: Option<&str>) -> Result<Entry> {
        let size = le64(ino, 24);
        check_size(size, FMT)?;
        let mut e = match state {
            Some(s) => Entry::deleted(s, path, size),
            None => Entry::new(path, size),
        };
        e.atime = time(ino, 56);
        e.ctime = time(ino, 64);
        e.mtime = time(ino, 72);
        e.btime = time(ino, 80);
        e.inode = Some(n.to_string());
        Ok(e)
    }

    /// Directory tree from the root.
    fn walk(&self, items: &mut Vec<(Entry, u32)>, free: &mut Vec<FreeName>) -> Result<()> {
        let root = self.read_inode(ROOT_I)?;
        if le32(&root, 52) & S_IFMT != S_IFDIR {
            return Err(ImageError::corrupt(FMT, "root is not a directory"));
        }
        let mut stack = vec![(ROOT_I, String::new(), 0usize)];
        let mut seen = HashSet::from([ROOT_I]);
        while let Some((dir, path, depth)) = stack.pop() {
            let shown = if path.is_empty() { "/" } else { path.as_str() };
            let ino = match self.read_inode(dir) {
                Ok(i) => i,
                Err(e) => {
                    self.damage.note("directory skipped", || {
                        format!("{shown} (Inode {dir}): {e}")
                    });
                    continue;
                }
            };
            let (entries, names) = match self.dir_entries(&ino) {
                Ok(d) => d,
                Err(e) => {
                    self.damage.note("directory skipped", || {
                        format!("{shown} (Inode {dir}): {e}")
                    });
                    continue;
                }
            };
            for (high16, name) in names {
                free.push(FreeName {
                    high16,
                    path: join(&path, &name),
                });
            }
            for (name, n) in entries {
                let p = join(&path, &name);
                let child = match self.read_inode(n) {
                    Ok(c) => c,
                    Err(e) => {
                        self.damage
                            .note("inode unreadable", || format!("{p} (Inode {n}): {e}"));
                        continue;
                    }
                };
                match le32(&child, 52) & S_IFMT {
                    S_IFDIR => {
                        if depth < MAX_DEPTH && seen.insert(n) {
                            stack.push((n, p, depth + 1));
                        }
                    }
                    S_IFREG => {
                        // A broken file (e.g. implausible size) only costs itself.
                        let e = match self.entry(&child, n, &p, None) {
                            Ok(e) => e,
                            Err(err) => {
                                self.damage
                                    .note("file skipped", || format!("{p} (Inode {n}): {err}"));
                                continue;
                            }
                        };
                        items.push((e, n));
                        check_count(items.len(), FMT)?;
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// Free, still plausible inodes as deleted files. Returns the inodes whose blocks
    /// are no longer all free according to the block map (size 0).
    fn deleted(&self, items: &mut Vec<(Entry, u32)>, names: Vec<FreeName>) -> Result<HashSet<u32>> {
        let mut found: Vec<(u32, Vec<u8>)> = Vec::new();
        let mut scanned = 0usize;
        let mut ext_buf = vec![0u8; INOS_PER_EXT as usize * INODE_SIZE];
        'outer: for (k, iag) in self.iags.iter().enumerate() {
            let Some(iag) = iag else { continue };
            for e in 0..EXTS_PER_IAG as usize {
                let base = iag.ext[e];
                if base == 0 || iag.pmap[e] == u32::MAX {
                    continue;
                }
                if let Err(err) = self.dev.read_exact_at(base, &mut ext_buf) {
                    self.damage.note("inode extent unreadable", || {
                        format!("IAG {k}, extent {e} (byte {base}): {err}")
                    });
                    continue;
                }
                for i in 0..INOS_PER_EXT {
                    if iag.pmap[e] & (0x8000_0000 >> i) != 0 {
                        continue;
                    }
                    scanned += 1;
                    if scanned > MAX_FREE_SCAN || found.len() >= MAX_DELETED {
                        break 'outer;
                    }
                    let n = k as u32 * INOS_PER_IAG + e as u32 * INOS_PER_EXT + i;
                    let ino = sub(&ext_buf, i as usize * INODE_SIZE, INODE_SIZE);
                    if self.plausible_free(ino, n) {
                        found.push((n, ino.to_vec()));
                    }
                }
            }
        }
        let nums: Vec<u32> = found.iter().map(|f| f.0).collect();
        let paths = assign_names(&nums, &names);
        let mut reused = HashSet::new();
        // The block map is only read if there are candidates.
        let free = if found.is_empty() {
            None
        } else {
            self.unallocated()
        };
        for ((n, ino), path) in found.into_iter().zip(paths) {
            let Ok(mut e) = self.entry(&ino, n, &path, Some("unalloc")) else {
                continue;
            };
            if !self.blocks_free(&ino, free.as_ref()) {
                e.size = 0;
                reused.insert(n);
            }
            items.push((e, n));
        }
        Ok(reused)
    }

    /// Are all extents and xtree pages of a deleted inode free according to the block map? Without
    /// a readable map nothing counts as free.
    fn blocks_free(&self, ino: &[u8], free: Option<&FreeSpace>) -> bool {
        let Some(free) = free else { return false };
        let mut pages = Vec::new();
        let Ok(runs) = self.xtree_pages(ino, le64(ino, 24), true, &mut pages) else {
            return false;
        };
        pages.iter().all(|&p| free.contains(p, PSIZE as u64))
            && runs
                .iter()
                .all(|r| r.phys.is_none_or(|p| free.contains(p, r.len)))
    }

    fn plausible_free(&self, ino: &[u8], n: u32) -> bool {
        if n <= FILESYSTEM_I
            || le32(ino, 8) != n
            || le32(ino, 4) != FILESYSTEM_I
            || le32(ino, 52) & S_IFMT != S_IFREG
        {
            return false;
        }
        let size = le64(ino, 24);
        if size == 0 || check_size(size, FMT).is_err() {
            return false;
        }
        self.xtree(ino, size, true)
            .is_ok_and(|r| allocated_bytes(&r) > 0)
    }

    fn runs_of(&self, n: u32) -> Result<(Vec<Run>, u64)> {
        if self.reused.contains(&n) {
            return Ok((Vec::new(), 0));
        }
        let ino = self.read_inode(n)?;
        let size = le64(&ino, 24);
        check_size(size, FMT)?;
        Ok((self.xtree(&ino, size, false)?, size))
    }
}

/// Paths of deleted inodes: a name from a free dtree slot only if it is unique
/// (exactly one free inode and exactly one name with the same upper 16 bits of the inode number),
/// otherwise `inode-<n>`.
fn assign_names(found: &[u32], names: &[FreeName]) -> Vec<String> {
    let mut by_key: HashMap<u32, (usize, Vec<&FreeName>)> = HashMap::new();
    for n in found {
        by_key.entry(n >> 16).or_default().0 += 1;
    }
    for f in names {
        if let Some(v) = by_key.get_mut(&f.high16) {
            v.1.push(f);
        }
    }
    found
        .iter()
        .map(|n| match by_key.get(&(n >> 16)) {
            Some((1, v)) if v.len() == 1 => v[0].path.clone(),
            _ => format!("inode-{n}"),
        })
        .collect()
}

impl FileSystem for Jfs {
    fn kind(&self) -> &'static str {
        FMT
    }

    fn entries(&self) -> &[Entry] {
        &self.index.entries
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        let n = *self.index.get(path)?;
        let (runs, size) = self.runs_of(n)?;
        Ok(Box::new(RunReader::new(self.dev.clone(), runs, size)))
    }

    fn allocated(&self, path: &str) -> Option<u64> {
        let n = *self.index.get(path).ok()?;
        Some(allocated_bytes(&self.runs_of(n).ok()?.0))
    }

    fn data_offset(&self, path: &str) -> Option<u64> {
        let n = *self.index.get(path).ok()?;
        self.runs_of(n).ok()?.0.iter().find_map(|r| r.phys)
    }

    /// Free blocks according to the block allocation map (aggregate inode 2, `jfs_dmap.h`): page 0 is
    /// the control page (`dn_mapsize`), then one L0 control page per 1024 dmap pages, one
    /// L1 control page per 1024 L0; every dmap page covers 8192 blocks. A block only counts as free if it
    /// is free in the persistent (`pmap`) and the working map (`wmap`) (bit 0, most significant
    /// bit first). Unreadable or mismatching dmap pages count as allocated.
    fn unallocated(&self) -> Option<FreeSpace> {
        let block = u32::try_from(self.bsize).ok()?;
        let ai = read_vec(
            self.dev.as_ref(),
            AITBL_OFF + u64::from(BMAP_I) * INODE_SIZE as u64,
            INODE_SIZE,
            FMT,
        )
        .ok()?;
        if le32(&ai, 8) != BMAP_I {
            return None;
        }
        let map_size = le64(&ai, 24);
        check_size(map_size, FMT).ok()?;
        let runs = self.xtree(&ai, map_size, false).ok()?;
        let map = RunReader::new(self.dev.clone(), runs, map_size);
        let mut page = vec![0u8; PSIZE];
        map.read_exact_at(0, &mut page).ok()?;
        let dev_size = self.dev.size();
        let nblocks = le64(&page, 0).min(dev_size / self.bsize);
        let mut ranges = Vec::new();
        for d in 0..nblocks.div_ceil(BPERDMAP).min(MAX_DMAPS) {
            let idx = 4 + d + (d >> 10) + (d >> 20);
            let start = d * BPERDMAP;
            if map.read_exact_at(idx * PSIZE as u64, &mut page).is_err() || le64(&page, 8) != start
            {
                continue;
            }
            let count = BPERDMAP.min(nblocks - start);
            let part = FreeSpace::from_units(block, start * self.bsize, count, dev_size, |i| {
                let w = (i / 32) as usize * 4;
                let bit = 0x8000_0000u32 >> (i % 32);
                (le32(&page, 2048 + w) | le32(&page, 3072 + w)) & bit == 0
            });
            ranges.extend(part.ranges);
        }
        Some(FreeSpace::new(block, ranges, dev_size))
    }

    fn warnings(&self) -> Vec<String> {
        self.damage.list()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::MemDevice;
    use std::io::Read;

    fn fs_with(dev: Vec<u8>) -> Jfs {
        Jfs {
            dev: Arc::new(MemDevice(dev)),
            bsize: 4096,
            dir_index: true,
            iags: Vec::new(),
            reused: HashSet::new(),
            index: Index::new(Vec::new()),
            damage: Damage::default(),
        }
    }

    /// Inode with a root (xtree or dtree) at `ROOT_OFF`.
    fn inode_with_root(root: &[u8]) -> Vec<u8> {
        let mut ino = vec![0u8; INODE_SIZE];
        ino[ROOT_OFF..ROOT_OFF + root.len()].copy_from_slice(root);
        ino
    }

    fn put_pxd(b: &mut [u8], off: usize, len: u32, addr: u32) {
        b[off..off + 4].copy_from_slice(&len.to_le_bytes());
        b[off + 4..off + 8].copy_from_slice(&addr.to_le_bytes());
    }

    #[test]
    fn xtree_cycle_is_an_error() {
        // Page in block 1 refers to itself as an internal node.
        let mut dev = vec![0u8; 4 * 4096];
        let page = &mut dev[4096..8192];
        page[16] = BT_INTERNAL;
        page[18..20].copy_from_slice(&3u16.to_le_bytes());
        page[20..22].copy_from_slice(&256u16.to_le_bytes());
        put_pxd(page, 32 + 8, 1, 1);
        let fs = fs_with(dev);
        let mut root = vec![0u8; ROOT_LEN];
        root[16] = BT_ROOT | BT_INTERNAL;
        root[18..20].copy_from_slice(&3u16.to_le_bytes());
        root[20..22].copy_from_slice(&18u16.to_le_bytes());
        put_pxd(&mut root, 32 + 8, 1, 1);
        assert!(fs.xtree(&inode_with_root(&root), 1 << 20, false).is_err());
        // nextindex beyond maxentry
        root[18..20].copy_from_slice(&40u16.to_le_bytes());
        assert!(fs.xtree(&inode_with_root(&root), 1 << 20, false).is_err());
    }

    #[test]
    fn unusual_names_only_count_when_live() {
        let fs = fs_with(vec![0u8; 4096]);
        let mut p = vec![0u8; 4096];
        p[32 + 4] = 0xFF; // no continuation
        p[32 + 5] = 4;
        for (i, u) in [u16::from(b'a'), 1, 0xD800, u16::from(b'b')]
            .iter()
            .enumerate()
        {
            p[38 + 2 * i..40 + 2 * i].copy_from_slice(&u.to_le_bytes());
        }
        assert_eq!(
            fs.slot_name(&p, 128, 1, true).as_deref(),
            Some("a\u{1}\u{fffd}b")
        );
        assert_eq!(fs.slot_name(&p, 128, 1, false), None);
    }

    #[test]
    fn dtree_cycle_and_bad_slots() {
        let mut dev = vec![0u8; 4 * 4096];
        let page = &mut dev[4096..8192];
        page[16] = BT_INTERNAL;
        page[17] = 1;
        page[20] = 128;
        page[21] = 1;
        page[32] = 2; // stbl[0] = slot 2
        put_pxd(page, 64, 1, 1);
        let fs = fs_with(dev);
        let mut root = vec![0u8; ROOT_LEN];
        root[16] = BT_ROOT | BT_INTERNAL;
        root[17] = 1;
        root[24] = 1;
        put_pxd(&mut root, 32, 1, 1);
        assert!(fs.dir_entries(&inode_with_root(&root)).is_err());
        // Leaf with a name whose continuation slots run in a circle.
        let mut root = vec![0u8; ROOT_LEN];
        root[16] = BT_ROOT | BT_LEAF;
        root[17] = 1;
        root[24] = 1;
        root[32..36].copy_from_slice(&77u32.to_le_bytes());
        root[36] = 2; // next
        root[37] = 200; // namlen
        root[64] = 2; // slot 2 refers to itself
        let (e, _) = fs.dir_entries(&inode_with_root(&root)).unwrap();
        assert!(e.is_empty());
    }

    #[test]
    fn names_only_when_unambiguous() {
        let names = vec![
            FreeName {
                high16: 0,
                path: "a/x.txt".into(),
            },
            FreeName {
                high16: 1,
                path: "b/y.txt".into(),
            },
        ];
        assert_eq!(assign_names(&[40, 65_600], &names), ["a/x.txt", "b/y.txt"]);
        assert_eq!(
            assign_names(&[40, 41, 65_600], &names),
            ["inode-40", "inode-41", "b/y.txt"]
        );
    }

    fn load_test_image() -> Vec<u8> {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/fs/jfs.img.gz");
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(std::fs::File::open(p).unwrap())
            .read_to_end(&mut out)
            .unwrap();
        out
    }

    /// The sum of the free blocks equals the counter `dn_nfree` of the control page.
    #[test]
    fn unallocated_matches_free_counter() {
        let img = load_test_image();
        let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img));
        let mut head = vec![0u8; super::super::HEAD_LEN];
        dev.read_exact_at(0, &mut head).unwrap();
        let fs = Jfs::open(dev.clone(), &head).unwrap();
        let ai = read_vec(
            dev.as_ref(),
            AITBL_OFF + 2 * INODE_SIZE as u64,
            INODE_SIZE,
            FMT,
        )
        .unwrap();
        let size = le64(&ai, 24);
        let map = RunReader::new(dev.clone(), fs.xtree(&ai, size, false).unwrap(), size);
        let mut ctl = vec![0u8; PSIZE];
        map.read_exact_at(0, &mut ctl).unwrap();
        let nfree = le64(&ctl, 8);
        let free = fs.unallocated().unwrap();
        assert!(nfree > 0);
        assert_eq!(free.bytes(), nfree * fs.bsize);
    }

    /// A block of the deleted file is allocated again according to the block map (bit in the `pmap` of the
    /// dmap page set, simulated): name and times remain, size 0, no content.
    #[test]
    fn deleted_with_reused_block_has_no_content() {
        const PATH: &str = "[deleted]/unalloc/gone/deleted_file_with_a_long_name.txt";
        let mut img = load_test_image();
        let open = |img: &[u8]| {
            let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img.to_vec()));
            let mut head = vec![0u8; super::super::HEAD_LEN];
            dev.read_exact_at(0, &mut head).unwrap();
            Jfs::open(dev, &head).unwrap()
        };
        let fs = open(&img);
        let e = fs.entries().iter().find(|e| e.path == PATH).unwrap();
        assert!(e.size > 0);
        let mtime = e.mtime;
        let (runs, size) = fs.runs_of(*fs.index.get(PATH).unwrap()).unwrap();
        // Last block of the file.
        let last = runs.last().unwrap();
        let blk = (last.phys.unwrap() + last.len - 1) / fs.bsize;
        assert!(fs.unallocated().unwrap().contains(blk * fs.bsize, 1));
        // Find the dmap page via the xtree of the block map (aggregate inode 2).
        let ai = read_vec(
            fs.dev.as_ref(),
            AITBL_OFF + 2 * INODE_SIZE as u64,
            INODE_SIZE,
            FMT,
        )
        .unwrap();
        let map_runs = fs.xtree(&ai, le64(&ai, 24), false).unwrap();
        let d = blk / BPERDMAP;
        let logical = (4 + d) * PSIZE as u64;
        let r = map_runs
            .iter()
            .find(|r| r.logical <= logical && logical < r.logical + r.len)
            .unwrap();
        let page = (r.phys.unwrap() + logical - r.logical) as usize;
        let i = (blk % BPERDMAP) as usize;
        img[page + 2048 + i / 32 * 4 + 3 - (i % 32) / 8] |= 0x80 >> (i % 8);
        let fs2 = open(&img);
        let e = fs2.entries().iter().find(|e| e.path == PATH).unwrap();
        assert_eq!((e.size, e.mtime), (0, mtime));
        assert_eq!(e.deleted.as_deref(), Some("unalloc"));
        let mut out = Vec::new();
        FileSystem::open(&fs2, PATH)
            .unwrap()
            .read_to_end(&mut out)
            .unwrap();
        assert!(out.is_empty());
        assert_eq!(fs2.data_offset(PATH), None);
        assert!(size > 0 && fs2.entries().len() == fs.entries().len());
    }

    /// Bit flips in the metadata of the test image (superblock, aggregate inodes, IAG,
    /// inode extents): only errors, never a panic.
    #[test]
    fn metadata_flips_never_panic() {
        let base = load_test_image();
        let head_len = super::super::HEAD_LEN;
        let meta: Vec<usize> = (0x8000..0x10000).chain(0x1C000..0x40000).collect();
        let mut x = 0x5DEE_CE66_D1CE_4E5Bu64;
        for _ in 0..150 {
            let mut img = base.clone();
            for _ in 0..3 {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let p = meta[(x as usize) % meta.len()];
                img[p] ^= 1 << (x % 8);
            }
            let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img));
            let head = {
                let mut h = vec![0u8; head_len];
                dev.read_exact_at(0, &mut h).unwrap();
                h
            };
            if let Ok(Some(fs)) = probe(&dev, &head) {
                for e in fs.entries() {
                    if let Ok(mut r) = fs.open(&e.path) {
                        let _ = r.by_ref().take(1 << 20).read_to_end(&mut Vec::new());
                    }
                }
            }
        }
    }
}
