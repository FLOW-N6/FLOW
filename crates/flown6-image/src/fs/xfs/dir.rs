//! XFS directories v2/v3: shortform (in the inode), block, leaf and node. Only the
//! data blocks are read (logically below 32 GiB); leaf and free blocks are pure indexes.
//! Free areas of the data blocks yield names of deleted entries ([`super::deleted`]).

use super::deleted::Names;
use super::{FMT, FMT_BTREE, FMT_EXTENTS, FMT_LOCAL, Inode, Xfs};
use crate::fs::util::{RunReader, be16, be32, be64, escaped, path_name, sub, u8_at, valid_name};
use crate::{ImageError, Result};

pub(super) const FT_REG: u8 = 1;
pub(super) const FT_DIR: u8 = 2;

const XD2B: u32 = 0x5844_3242; // block directory v2
const XD2D: u32 = 0x5844_3244; // data block v2
const XDB3: u32 = 0x5844_4233; // block directory v3
const XDD3: u32 = 0x5844_4433; // data block v3
/// Logical start of the leaf blocks; the data blocks lie below.
const LEAF_OFFSET: u64 = 32 << 30;
/// Limit for the data blocks read per directory.
const MAX_DIR_BYTES: u64 = 256 << 20;
const FREE_TAG: u16 = 0xFFFF;

/// A directory entry (without `.` and `..`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DirEnt {
    pub name: String,
    pub ino: u64,
    /// File type from the ftype byte (0 = unknown).
    pub ftype: u8,
}

/// Reads all entries of a directory inode into `out`; names of deleted entries from
/// free areas end up in `names` (with `path` as the parent path). `false` if a part of the
/// directory was unreadable or damaged (entries missing).
pub(super) fn read(
    fs: &Xfs,
    dir: &Inode,
    out: &mut Vec<DirEnt>,
    names: &mut Names,
    path: &str,
) -> Result<bool> {
    match dir.format {
        FMT_LOCAL => Ok(shortform(dir.fork(), fs.g.ftype, out)),
        FMT_EXTENTS | FMT_BTREE => {
            let exts = fs.extents(dir)?;
            let dbs = fs.g.dirblksize;
            let bs = fs.g.bs;
            // Indexes of the directory blocks in the data area.
            let mut blocks = Vec::new();
            for e in &exts {
                let (Some(lo), Some(len)) = (e.off.checked_mul(bs), e.len.checked_mul(bs)) else {
                    continue;
                };
                if lo >= LEAF_OFFSET || e.unwritten {
                    continue;
                }
                let hi = lo.saturating_add(len).min(LEAF_OFFSET);
                let mut b = lo / dbs;
                while b * dbs < hi {
                    blocks.push(b);
                    if blocks.len() as u64 * dbs > MAX_DIR_BYTES {
                        return Err(ImageError::corrupt(FMT, "directory too large"));
                    }
                    b += 1;
                }
            }
            blocks.sort_unstable();
            blocks.dedup();
            let runs = fs.runs(&exts, LEAF_OFFSET)?.finish(LEAF_OFFSET);
            let r = RunReader::new(fs.dev.clone(), runs, LEAF_OFFSET);
            let mut buf = vec![0u8; dbs as usize];
            let mut complete = true;
            for b in blocks {
                if r.read_exact_at(b * dbs, &mut buf).is_err() {
                    complete = false;
                    continue;
                }
                complete &= data_block(&buf, fs.g.ftype, out, &mut |q, name| {
                    names.add(q, path, name)
                });
            }
            Ok(complete)
        }
        f => Err(ImageError::corrupt(
            FMT,
            format!("directory with inode format {f}"),
        )),
    }
}

/// Shortform directory: header (count, i8count, parent inode 4/8 bytes), then entries
/// (namelen, offset 2 bytes, name, [ftype], inode 4/8 bytes). `false` if it is damaged.
pub(super) fn shortform(d: &[u8], ftype: bool, out: &mut Vec<DirEnt>) -> bool {
    let count = u8_at(d, 0) as usize;
    let i8count = u8_at(d, 1) as usize;
    let isz = if i8count > 0 { 8 } else { 4 };
    let n = if count == 0 { i8count } else { count };
    let mut p = 2 + isz;
    for _ in 0..n {
        let namelen = u8_at(d, p) as usize;
        let name_at = p + 3;
        let ino_at = name_at + namelen + usize::from(ftype);
        if namelen == 0 || ino_at + isz > d.len() {
            return false;
        }
        let ft = if ftype {
            u8_at(d, name_at + namelen)
        } else {
            0
        };
        let ino = if isz == 8 {
            be64(d, ino_at)
        } else {
            be32(d, ino_at) as u64
        };
        push(out, sub(d, name_at, namelen), ino, ft);
        p = ino_at + isz;
    }
    true
}

fn push(out: &mut Vec<DirEnt>, name: &[u8], ino: u64, ftype: u8) {
    if ino != 0
        && let Some(name) = path_name(String::from_utf8_lossy(name).into_owned())
    {
        out.push(DirEnt { name, ino, ftype });
    }
}

/// Size of a data block entry (8-byte aligned, incl. the tag at the end).
fn entsize(namelen: usize, ftype: bool) -> usize {
    (8 + 1 + namelen + usize::from(ftype) + 2).div_ceil(8) * 8
}

/// Parses a data or block directory block. `deleted` receives (low 32 bits of the
/// inode number, name) of deleted entries in free areas. `false` if the block is damaged: the
/// entries from the damaged spot on are missing.
pub(super) fn data_block(
    b: &[u8],
    ftype: bool,
    out: &mut Vec<DirEnt>,
    deleted: &mut dyn FnMut(u32, String),
) -> bool {
    let (hdr, block_form) = match be32(b, 0) {
        XD2B => (16, true),
        XD2D => (16, false),
        XDB3 => (64, true),
        XDD3 => (64, false),
        _ => return false,
    };
    let mut end = b.len();
    if block_form {
        // End: leaf entries (8 bytes each) and tail (count, stale).
        let count = be32(b, b.len().saturating_sub(8)) as usize;
        end = match count
            .checked_mul(8)
            .and_then(|l| b.len().checked_sub(8 + l))
        {
            Some(e) if e >= hdr => e,
            _ => return false,
        };
    }
    let mut p = hdr;
    while p + 8 <= end {
        if be16(b, p) == FREE_TAG {
            let len = be16(b, p + 2) as usize;
            if len < 8 || !len.is_multiple_of(8) || p + len > end {
                return false;
            }
            free_region(b, p, p + len, hdr, ftype, deleted);
            p += len;
            continue;
        }
        let namelen = u8_at(b, p + 8) as usize;
        let size = entsize(namelen, ftype);
        if namelen == 0 || p + size > end {
            return false;
        }
        let ft = if ftype { u8_at(b, p + 9 + namelen) } else { 0 };
        push(out, sub(b, p + 9, namelen), be64(b, p), ft);
        p += size;
    }
    true
}

/// Searches a free area for remains of deleted entries. When freeing,
/// XFS only overwrites the first 4 bytes (free tag 0xffff and length) and the tag at the end;
/// the lower 32 bits of the inode number, name length, name and ftype remain.
/// A remain is plausible only with a valid UTF-8 name, ftype "regular" (if present)
/// and an old tag pointing to an 8-byte aligned offset ≤ entry.
fn free_region(
    b: &[u8],
    start: usize,
    end: usize,
    hdr: usize,
    ftype: bool,
    deleted: &mut dyn FnMut(u32, String),
) {
    let mut q = start;
    while q + 16 <= end {
        let namelen = u8_at(b, q + 8) as usize;
        let size = entsize(namelen, ftype);
        let lo = be32(b, q + 4);
        if namelen > 0 && lo != 0 && q + size <= end {
            let tag = be16(b, q + size - 2) as usize;
            let ft_ok = !ftype || u8_at(b, q + 9 + namelen) == FT_REG;
            let tag_ok = tag.is_multiple_of(8) && tag >= hdr && tag <= q;
            if ft_ok
                && tag_ok
                && let Ok(name) = std::str::from_utf8(sub(b, q + 9, namelen))
                && valid_name(name)
                && !name.chars().any(char::is_control)
            {
                deleted(lo, escaped(name.to_string()));
                q += size;
                continue;
            }
        }
        q += 8;
    }
}
