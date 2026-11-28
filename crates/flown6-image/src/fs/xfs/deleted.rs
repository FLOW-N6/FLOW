//! Deleted files in XFS (best effort, state `unalloc`). Two sources for the extents:
//!
//! - **Literal area of the free inode.** According to the literature, older kernels set
//!   mode, size and extent counters to 0 when freeing, but leave the old extent list
//!   in place (only synthetically tested here). Linux 6.12 (test images) zeros it – there only
//!   the log helps.
//! - **Internal log** ([`super::log`]): logged inode cores and extent lists of the
//!   latest transactions (ring buffer, so only recently deleted files).
//!
//! Procedure:
//!
//! 1. Collect the free space per AG from the bnobt (B+-tree by start block).
//! 2. Walk the inode chunks per AG via the inobt (sparse chunks: respect the hole mask) and
//!    read only the inodes free according to the free bitmask. A candidate is a free inode with
//!    magic `IN`, a valid version (v3: own number in the inode), mode 0 or regular, format
//!    `extents` and at least one extent in the literal area (up to the first empty or
//!    implausible entry: ascending, non-overlapping, entirely within one AG).
//! 3. Then every inode logged in the log as a regular file with an extent list that is
//!    not allocated today (mode 0 or no longer a valid inode). Size and times from the
//!    last core with size > 0 (deletion first truncates to 0).
//! 4. In both cases **all** extents must be free according to the bnobt – otherwise the data
//!    has already been overwritten. If the first block starts with a directory magic, it was a
//!    directory and is skipped.
//! 5. Size: `di_size` if known; otherwise up to the end of the last extent (whole blocks,
//!    the rest of the last block is slack).
//! 6. Names: free areas in directory data blocks keep the lower 32 bits of the
//!    inode number, name length, name and ftype ([`super::dir`]). If exactly one such
//!    name matches a candidate, the file is called `<parent-path>/<name>`, otherwise `inode-<n>`.
//!    Shortform directories shift the entries together on deletion; names are lost
//!    there.
//!
//! Not found are files that were in B+-tree format when deleted (literal area
//! and log then only contain the BMBT root), and, without a log entry, files in completely
//! freed inode chunks (the inobt entry is gone).

use super::{
    BIGTIME_EPOCH_OFFSET, DIFLAG2_BIGTIME, Ext, FMT_EXTENTS, Geo, Loc, S_IFMT, S_IFREG, Xfs, log,
    parse_ext,
};
use crate::Entry;
use crate::fs::util::{be16, be32, be64, join, read_vec};
use std::collections::{HashMap, HashSet};

/// At most this many free inodes are examined.
const MAX_FREE_INODES: usize = 4 << 20;
/// At most this many B+-tree nodes (bnobt and inobt together).
const MAX_NODES: usize = 1 << 20;
/// At most this many free space entries.
const MAX_FREE_RECS: usize = 8 << 20;
/// At most this many remembered names of deleted entries.
const MAX_NAMES: usize = 1 << 20;
const MAX_SBTREE_LEVEL: u32 = 12;

const AGF_MAGIC: u32 = 0x5841_4746; // "XAGF"
const AGI_MAGIC: u32 = 0x5841_4749; // "XAGI"
const BNOBT_V4: u32 = 0x4142_5442; // "ABTB"
const BNOBT_V5: u32 = 0x4142_3342; // "AB3B"
const INOBT_V4: u32 = 0x4941_4254; // "IABT"
const INOBT_V5: u32 = 0x4941_4233; // "IAB3"
const DIR_MAGICS: [u32; 4] = [0x5844_3242, 0x5844_3244, 0x5844_4233, 0x5844_4433];

/// Names of deleted directory entries: lower 32 bits of the inode number → paths.
#[derive(Default)]
pub(super) struct Names {
    map: HashMap<u32, Vec<String>>,
    count: usize,
}

impl Names {
    pub(super) fn add(&mut self, lo: u32, parent: &str, name: String) {
        if self.count >= MAX_NAMES {
            return;
        }
        self.count += 1;
        self.map.entry(lo).or_default().push(join(parent, &name));
    }

    /// Unique path for an inode number.
    fn get(&self, ino: u64) -> Option<&str> {
        match self.map.get(&(ino as u32))?.as_slice() {
            [one] => Some(one),
            _ => None,
        }
    }
}

/// Extents from the literal area of a (freed) inode up to the first implausible one.
pub(super) fn literal_extents(g: &Geo, ino: &super::Inode) -> Vec<Ext> {
    let lit = crate::fs::util::sub(&ino.raw, ino.lit, ino.raw.len().saturating_sub(ino.lit));
    let mut out = Vec::new();
    let mut next = 0u64;
    for rec in lit.as_chunks::<16>().0 {
        if rec.iter().all(|&b| b == 0) {
            break;
        }
        let e = parse_ext(rec);
        if e.len == 0 || e.off < next || g.extent_byte(e.start, e.len).is_none() {
            break;
        }
        next = e.off.saturating_add(e.len);
        out.push(e);
    }
    out
}

/// Walks an AG B+-tree with short pointers and calls `f` for every leaf record.
#[allow(clippy::too_many_arguments)]
fn sbtree(
    fs: &Xfs,
    agno: u64,
    agbno: u64,
    level: u32,
    magic: u32,
    key_len: usize,
    rec_len: usize,
    nodes: &mut usize,
    seen: &mut HashSet<u64>,
    f: &mut dyn FnMut(&[u8]) -> bool,
) -> Option<()> {
    if *nodes == 0 || !seen.insert(agbno) {
        return None;
    }
    *nodes -= 1;
    let off = fs.g.ag_byte(agno, agbno)?;
    let b = read_vec(fs.dev.as_ref(), off, fs.g.bs as usize, super::FMT).ok()?;
    let hdr = if fs.g.v5 { 56 } else { 16 };
    if be32(&b, 0) != magic || be16(&b, 4) as u32 != level {
        return None;
    }
    let numrecs = be16(&b, 6) as usize;
    if level == 0 {
        if hdr + numrecs * rec_len > b.len() {
            return None;
        }
        for i in 0..numrecs {
            if !f(crate::fs::util::sub(&b, hdr + i * rec_len, rec_len)) {
                return None;
            }
        }
        return Some(());
    }
    let maxrecs = (b.len() - hdr) / (key_len + 4);
    if numrecs > maxrecs {
        return None;
    }
    for i in 0..numrecs {
        let ptr = be32(&b, hdr + maxrecs * key_len + i * 4) as u64;
        // Skip broken subtrees, keep walking the rest.
        let _ = sbtree(
            fs,
            agno,
            ptr,
            level - 1,
            magic,
            key_len,
            rec_len,
            nodes,
            seen,
            f,
        );
    }
    Some(())
}

/// Reads an AG header (AGF at sector 1, AGI at sector 2) and returns (root, levels).
fn ag_header(
    fs: &Xfs,
    agno: u64,
    sector: u64,
    magic: u32,
    root_at: usize,
    lvl_at: usize,
) -> Option<(u64, u32)> {
    let off = fs.g.ag_byte(agno, 0)?.checked_add(sector * fs.g.sectsize)?;
    let h = read_vec(fs.dev.as_ref(), off, fs.g.sectsize as usize, super::FMT).ok()?;
    let levels = be32(&h, lvl_at);
    if be32(&h, 0) != magic
        || be32(&h, 8) as u64 != agno
        || levels == 0
        || levels > MAX_SBTREE_LEVEL
    {
        return None;
    }
    Some((be32(&h, root_at) as u64, levels - 1))
}

/// Free space of an AG as a sorted list (start block, length).
fn free_space(fs: &Xfs, agno: u64, nodes: &mut usize, recs: &mut usize) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    let Some((root, level)) = ag_header(fs, agno, 1, AGF_MAGIC, 16, 28) else {
        return out;
    };
    let magic = if fs.g.v5 { BNOBT_V5 } else { BNOBT_V4 };
    let mut seen = HashSet::new();
    let mut f = |r: &[u8]| {
        if *recs == 0 {
            return false;
        }
        *recs -= 1;
        out.push((be32(r, 0) as u64, be32(r, 4) as u64));
        true
    };
    let _ = sbtree(fs, agno, root, level, magic, 8, 8, nodes, &mut seen, &mut f);
    out.sort_unstable();
    out
}

fn is_free(free: &[(u64, u64)], agbno: u64, len: u64) -> bool {
    let i = free.partition_point(|&(s, _)| s <= agbno);
    i > 0 && {
        let (s, l) = free[i - 1];
        agbno.saturating_add(len) <= s.saturating_add(l)
    }
}

/// Searches for deleted files (see module header).
/// Result of the search: entries and, per deleted file, its extents (index in `Loc`).
pub(super) struct Found {
    pub items: Vec<(Entry, Loc)>,
    pub exts: Vec<Vec<Ext>>,
    /// Free space according to the bnobt as `(byte offset, length)`, for [`crate::fs::FileSystem::unallocated`].
    pub free: Vec<(u64, u64)>,
}

/// Searches for deleted files (see module header).
pub(super) fn scan(fs: &Xfs, sb: &[u8], names: &Names) -> Found {
    let g = &fs.g;
    let mut nodes = MAX_NODES;
    let mut recs = MAX_FREE_RECS;
    let mut inodes = MAX_FREE_INODES;
    let free: Vec<Vec<(u64, u64)>> = (0..g.agcount)
        .map(|agno| free_space(fs, agno, &mut nodes, &mut recs))
        .collect();
    let mut found = Found {
        items: Vec::new(),
        exts: Vec::new(),
        free: Vec::new(),
    };
    for (agno, list) in free.iter().enumerate() {
        for &(agbno, len) in list {
            // Only entries that lie entirely within the AG (broken bnobt entries drop out).
            if agbno.checked_add(len).is_some_and(|e| e <= g.agblocks)
                && let Some(off) = g.ag_byte(agno as u64, agbno)
            {
                found.free.push((off, len * g.bs));
            }
        }
    }
    let mut used = HashSet::new();
    let mut done = HashSet::new();
    let inobt = if g.v5 { INOBT_V5 } else { INOBT_V4 };
    // 1. Free inodes with a leftover extent list.
    'ags: for agno in 0..g.agcount {
        let Some((root, level)) = ag_header(fs, agno, 2, AGI_MAGIC, 20, 24) else {
            continue;
        };
        let mut chunks = Vec::new();
        let mut seen = HashSet::new();
        let mut f = |r: &[u8]| {
            let hole = if g.spinodes { be16(r, 4) } else { 0 };
            chunks.push((be32(r, 0) as u64, hole, be64(r, 8)));
            chunks.len() < MAX_FREE_INODES
        };
        let _ = sbtree(
            fs, agno, root, level, inobt, 4, 16, &mut nodes, &mut seen, &mut f,
        );
        for (start, hole, freemask) in chunks {
            for i in 0..64u64 {
                if freemask & (1 << i) == 0 || hole & (1 << (i / 4)) != 0 {
                    continue;
                }
                if inodes == 0 {
                    break 'ags;
                }
                inodes -= 1;
                let ino_no = g.agino_to_ino(agno, start.saturating_add(i));
                let Ok(ino) = fs.read_inode(ino_no) else {
                    continue;
                };
                if (ino.mode != 0 && ino.mode & S_IFMT != S_IFREG) || ino.format != FMT_EXTENTS {
                    continue;
                }
                let exts = literal_extents(g, &ino);
                let mut e = Entry::new("", ino.size);
                ino.fill_times(&mut e);
                if add(
                    fs, &free, names, &mut used, &mut found, ino_no, ino.size, exts, e,
                ) {
                    done.insert(ino_no);
                }
            }
        }
    }
    // 2. Logged states from the log for inodes that are not allocated today.
    let mut logged: Vec<_> = log::scan(fs, sb).into_iter().collect();
    logged.sort_unstable_by_key(|(ino, _)| *ino);
    for (ino_no, l) in logged {
        if done.contains(&ino_no) || l.exts.is_empty() || l.mode == 0 {
            continue;
        }
        if let Ok(ino) = fs.read_inode(ino_no)
            && ino.mode != 0
        {
            continue; // allocated (or reused)
        }
        let mut exts = Vec::new();
        let mut next = 0u64;
        for e in &l.exts {
            if e.len == 0 || e.off < next || g.extent_byte(e.start, e.len).is_none() {
                break;
            }
            next = e.off.saturating_add(e.len);
            exts.push(*e);
        }
        let mut e = Entry::new("", l.size);
        let t = |raw: u64| {
            if l.flags2 & DIFLAG2_BIGTIME != 0 {
                Some((raw / 1_000_000_000) as i64 - BIGTIME_EPOCH_OFFSET)
            } else {
                Some(raw as u32 as i32 as i64)
            }
        };
        e.atime = t(l.times[0]);
        e.mtime = t(l.times[1]);
        e.ctime = t(l.times[2]);
        e.btime = (l.version == 3).then(|| t(l.times[3])).flatten();
        add(
            fs, &free, names, &mut used, &mut found, ino_no, l.size, exts, e,
        );
    }
    found
}

/// Checks the extents of a candidate and adds it. `e` carries times and size.
#[allow(clippy::too_many_arguments)]
fn add(
    fs: &Xfs,
    free: &[Vec<(u64, u64)>],
    names: &Names,
    used: &mut HashSet<String>,
    found: &mut Found,
    ino_no: u64,
    size: u64,
    exts: Vec<Ext>,
    times: Entry,
) -> bool {
    let g = &fs.g;
    let Some(last) = exts.last() else {
        return false;
    };
    for e in &exts {
        let (agno, agbno) = g.split_fsb(e.start);
        match free.get(agno as usize) {
            Some(f) if is_free(f, agbno, e.len) => {}
            _ => return false,
        }
    }
    let Some(first) = g.extent_byte(exts[0].start, 1) else {
        return false;
    };
    match read_vec(fs.dev.as_ref(), first, 4, super::FMT) {
        Ok(head) if !DIR_MAGICS.contains(&be32(&head, 0)) => {}
        _ => return false,
    }
    let size = if size > 0 {
        size
    } else {
        match last
            .off
            .checked_add(last.len)
            .and_then(|b| b.checked_mul(g.bs))
        {
            Some(s) => s,
            None => return false,
        }
    };
    if crate::fs::util::check_size(size, super::FMT).is_err() {
        return false;
    }
    let path = match names.get(ino_no) {
        Some(p) if !used.contains(p) => p.to_string(),
        _ => format!("inode-{ino_no}"),
    };
    used.insert(path.clone());
    let mut e = Entry::deleted("unalloc", &path, size);
    e.atime = times.atime;
    e.mtime = times.mtime;
    e.ctime = times.ctime;
    e.btime = times.btime;
    e.inode = Some(ino_no.to_string());
    found.items.push((
        e,
        Loc {
            ino: ino_no,
            deleted: Some((size, found.exts.len())),
        },
    ));
    found.exts.push(exts);
    true
}
