//! UFS1/UFS2 (Berkeley Fast File System: FreeBSD, NetBSD, OpenBSD, Solaris, older macOS and
//! NeXTSTEP), read-only. Format knowledge from the public BSD headers `ufs/ffs/fs.h`,
//! `ufs/ufs/dinode.h` and `ufs/ufs/dir.h` (BSD licence, read only as a format description),
//! McKusick et al. "A Fast File System for UNIX" and fs(5)/dir(5); no code copied.
//!
//! Layout: superblock at 8 KiB, 64 KiB, 0 or 256 KiB (magic `0x011954` UFS1, `0x19540119`
//! UFS2, both byte orders; Solaris "MTB" UFS `0xdecade` like UFS1). The device is divided into
//! cylinder groups of `fs_fpg` fragments; group `c` starts at `c·fpg` (UFS1 with
//! `fs_old_cgoffset`/`fs_old_cgmask` offset), its header (`struct cg`) lies at `fs_cblkno`,
//! its `fs_ipg` inodes at `fs_iblkno`. Inodes 128 bytes (UFS1, 32-bit block pointers, times
//! in 32 bits) or 256 bytes (UFS2, 64 bits, with creation time). Block pointers count in
//! fragments; 12 direct, then single, double and triple indirect blocks, pointer 0 = hole. The last
//! block of a small file may consist of fragments. Directories: `struct direct`
//! (inode, `d_reclen`, `d_type` + `d_namlen`, or the old format with 16-bit `d_namlen` without
//! type, e.g. Solaris) in blocks of 512 bytes. Symlinks, devices etc. are skipped.
//!
//! Deleted files (`[deleted]/unalloc/…`): on deletion FFS extends the `d_reclen` of the
//! preceding entry; the old entry remains behind it in the slack. Inodes that are free according to the
//! inode bitmap of the cylinder group are checked (regular, size > 0, mtime,
//! all block pointers in the data area, pointers beyond the end of the file 0, data fragments free according to the
//! free block bitmap). If a slack entry matches such an inode, the file carries
//! its path, otherwise `inode-<n>`. FreeBSD mostly zeros the block pointers on deletion; such
//! inodes are not returned (no data). Scans are capped.
//!
//! Tested only with NetBSD makefs images (UFS1 LE, UFS2 LE and BE); UFS1 BE, Solaris UFS,
//! Apple UFS and superblocks at 64 KiB/0 are read according to the format description, untested.
//! Extended attributes (UFS2 `di_extb`) are not returned.

use super::util::{
    Damage, Index, MAX_DEPTH, Run, RunList, RunReader, allocated_bytes, be16, be32, be64,
    check_count, check_size, component, escaped, join, le16, le32, le64, read_vec, sub, u8_at,
    valid_name, with_lost,
};
use super::{FileSystem, FreeSpace};
use crate::{BlockDevice, Entry, ImageError, ReadSeek, Result};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

const FMT: &str = "ufs";
const MAGIC_UFS1: u32 = 0x0001_1954;
const MAGIC_UFS2: u32 = 0x1954_0119;
/// Solaris "multi-terabyte" UFS (layout like UFS1).
const MAGIC_MTB: u32 = 0x00de_cade;
const CG_MAGIC: u32 = 0x0009_0255;
/// Possible superblock locations (UFS1, UFS2, floppy, "piggy").
const SB_LOCS: [u64; 4] = [8192, 65536, 0, 262_144];
const SB_LEN: usize = 1376;
const ROOT_INO: u32 = 2;
const DIRBLKSIZ: usize = 512;
const NDADDR: usize = 12;
const NIADDR: usize = 3;

const S_IFMT: u16 = 0xF000;
const S_IFREG: u16 = 0x8000;
const S_IFDIR: u16 = 0x4000;
const DT_UNKNOWN: u8 = 0;
const DT_REG: u8 = 8;
/// UFS2 snapshot file (`SF_SNAPSHOT`): pointers 1/2 mean "not copied".
const SF_SNAPSHOT: u32 = 0x0020_0000;

/// Limits against broken or hostile structures.
const MAX_DIR_SIZE: u64 = 64 << 20;
const MAX_INDIRECT_READS: u64 = 1 << 20;
/// At most this many separate runs per file.
const MAX_RUNS: u64 = 1 << 22;
const MAX_FREE_SCAN: usize = 1 << 22;
const MAX_DELETED: usize = 1 << 16;
const MAX_FREE_CHECK: u64 = 1 << 16;

/// Superblock values the reader needs.
#[derive(Debug, Clone)]
struct Sb {
    be: bool,
    ufs2: bool,
    bsize: u64,
    fsize: u64,
    frag: u64,
    ncg: u32,
    ipg: u32,
    fpg: u64,
    sblkno: u64,
    cblkno: u64,
    iblkno: u64,
    dblkno: u64,
    cgoffset: u64,
    cgmask: u32,
    cgsize: usize,
    /// Size in fragments.
    size: u64,
    isize: usize,
    nindir: u64,
}

impl Sb {
    fn u16(&self, b: &[u8], off: usize) -> u16 {
        if self.be { be16(b, off) } else { le16(b, off) }
    }

    fn u32(&self, b: &[u8], off: usize) -> u32 {
        if self.be { be32(b, off) } else { le32(b, off) }
    }

    fn u64(&self, b: &[u8], off: usize) -> u64 {
        if self.be { be64(b, off) } else { le64(b, off) }
    }

    /// Reads and checks a superblock; `None` if the magic does not match.
    fn parse(b: &[u8]) -> Option<Result<Sb>> {
        let (le, be) = (le32(b, 1372), be32(b, 1372));
        let (big, magic) = if [MAGIC_UFS1, MAGIC_UFS2, MAGIC_MTB].contains(&le) {
            (false, le)
        } else if [MAGIC_UFS1, MAGIC_UFS2, MAGIC_MTB].contains(&be) {
            (true, be)
        } else {
            return None;
        };
        let ufs2 = magic == MAGIC_UFS2;
        let mut sb = Sb {
            be: big,
            ufs2,
            bsize: 0,
            fsize: 0,
            frag: 0,
            ncg: 0,
            ipg: 0,
            fpg: 0,
            sblkno: 0,
            cblkno: 0,
            iblkno: 0,
            dblkno: 0,
            cgoffset: 0,
            cgmask: 0,
            cgsize: 0,
            size: 0,
            isize: if ufs2 { 256 } else { 128 },
            nindir: 0,
        };
        sb.sblkno = u64::from(sb.u32(b, 8));
        sb.cblkno = u64::from(sb.u32(b, 12));
        sb.iblkno = u64::from(sb.u32(b, 16));
        sb.dblkno = u64::from(sb.u32(b, 20));
        sb.ncg = sb.u32(b, 44);
        sb.bsize = u64::from(sb.u32(b, 48));
        sb.fsize = u64::from(sb.u32(b, 52));
        sb.frag = u64::from(sb.u32(b, 56));
        sb.nindir = u64::from(sb.u32(b, 116));
        let inopb = u64::from(sb.u32(b, 120));
        sb.cgsize = sb.u32(b, 160) as usize;
        sb.ipg = sb.u32(b, 184);
        sb.fpg = u64::from(sb.u32(b, 188));
        if ufs2 {
            sb.size = sb.u64(b, 1080);
        } else {
            sb.cgoffset = u64::from(sb.u32(b, 24));
            sb.cgmask = sb.u32(b, 28);
            sb.size = u64::from(sb.u32(b, 36));
        }
        let ptr = if ufs2 { 8 } else { 4 };
        let ok = (4096..=65536).contains(&sb.bsize)
            && sb.bsize.is_power_of_two()
            && (512..=sb.bsize).contains(&sb.fsize)
            && sb.fsize.is_power_of_two()
            && sb.frag == sb.bsize / sb.fsize
            && sb.frag <= 8
            && sb.nindir == sb.bsize / ptr
            && inopb == sb.bsize / sb.isize as u64
            && sb.ncg >= 1
            && sb.ipg >= 1
            && sb.fpg >= sb.frag
            && sb.iblkno > sb.cblkno
            && sb.dblkno > sb.iblkno
            && sb.dblkno < sb.fpg
            && sb.size > 0
            && sb.cgsize >= 104
            && sb.cgsize as u64 <= sb.bsize
            && u64::from(sb.ncg)
                .checked_mul(u64::from(sb.ipg))
                .is_some_and(|n| n <= u64::from(u32::MAX))
            && sb.size.checked_mul(sb.fsize).is_some_and(|b| b < 1 << 60)
            && sb
                .dblkno
                .checked_sub(sb.iblkno)
                .and_then(|d| d.checked_mul(sb.fsize))
                .is_some_and(|d| d >= u64::from(sb.ipg) * sb.isize as u64);
        if !ok {
            return Some(Err(ImageError::corrupt(FMT, "invalid superblock")));
        }
        Some(Ok(sb))
    }

    /// First fragment of cylinder group `c` (without the UFS1 offset).
    fn cgbase(&self, c: u64) -> Option<u64> {
        c.checked_mul(self.fpg)
    }

    /// Start of the metadata of cylinder group `c` (UFS1: with the "rotation" offset).
    fn cgstart(&self, c: u64) -> Option<u64> {
        let base = self.cgbase(c)?;
        if self.ufs2 {
            return Some(base);
        }
        let off = self.cgoffset.checked_mul(c & u64::from(!self.cgmask))?;
        base.checked_add(off)
    }

    fn max_ino(&self) -> u64 {
        u64::from(self.ncg) * u64::from(self.ipg)
    }

    /// Byte offset of inode `n`.
    fn inode_off(&self, n: u64) -> Option<u64> {
        if n >= self.max_ino() {
            return None;
        }
        let c = n / u64::from(self.ipg);
        let i = n % u64::from(self.ipg);
        let frag = self.cgstart(c)?.checked_add(self.iblkno)?;
        frag.checked_mul(self.fsize)?
            .checked_add(i * self.isize as u64)
    }

    /// Does fragment `f` lie in a metadata area (superblock copy, cg header, inodes)?
    fn is_meta(&self, f: u64) -> bool {
        let c = f / self.fpg;
        match self.cgstart(c) {
            Some(s) => f >= s.saturating_add(self.sblkno) && f < s.saturating_add(self.dblkno),
            None => true,
        }
    }
}

/// The required fields of an inode.
#[derive(Debug, Clone)]
struct Ino {
    mode: u16,
    size: u64,
    atime: Option<i64>,
    mtime: Option<i64>,
    ctime: Option<i64>,
    btime: Option<i64>,
    flags: u32,
    db: [u64; NDADDR],
    ib: [u64; NIADDR],
}

/// State while mapping the block pointers of a file.
struct Mapper {
    rl: RunList,
    size: u64,
    nblocks: u64,
    snap: bool,
    strict: bool,
    reads_left: u64,
    /// Data blocks: no more than the file system has (or [`MAX_RUNS`]).
    pushes_left: u64,
    runs_left: u64,
    /// Where the next block would continue the last run.
    next: u64,
    /// File ranges (offset, length) behind unusable pointers, ascending.
    lost: Vec<(u64, u64)>,
}

/// Runs of a file and its lost ranges ([`with_lost`]).
type Mapped = (Vec<Run>, Vec<(u64, u64)>);

/// A directory entry (name, inode, `d_type`).
type DirEnt = (Vec<u8>, u32, u8);
/// A remnant of a deleted entry in the slack (name, inode).
type SlackEnt = (Vec<u8>, u32);

pub(crate) struct Ufs {
    dev: Arc<dyn BlockDevice>,
    sb: Sb,
    index: Index<u32>,
    /// Skipped damaged parts (ADR 0065).
    damage: Damage,
}

/// Recognises UFS1/UFS2 by the superblock and opens it.
pub(crate) fn probe(
    dev: &Arc<dyn BlockDevice>,
    head: &[u8],
) -> Result<Option<Box<dyn FileSystem>>> {
    let mut err = None;
    for loc in SB_LOCS {
        let at = loc as usize;
        let buf = match head.get(at..at + SB_LEN) {
            Some(b) => b.to_vec(),
            None => {
                if loc + SB_LEN as u64 > dev.size() || at < head.len() {
                    continue;
                }
                let mut b = vec![0u8; SB_LEN];
                if dev.read_exact_at(loc, &mut b).is_err() {
                    continue;
                }
                b
            }
        };
        match Sb::parse(&buf) {
            None => {}
            Some(Ok(sb)) => return Ok(Some(Box::new(Ufs::open(dev.clone(), sb)?))),
            // A broken superblock only counts at the standard locations; at 0 and 256 KiB the
            // magic may occur by chance in foreign data.
            Some(Err(e)) if loc == 8192 || loc == 65536 => {
                err.get_or_insert(e);
            }
            Some(Err(_)) => {}
        }
    }
    match err {
        Some(e) => Err(e),
        None => Ok(None),
    }
}

fn time(v: i64) -> Option<i64> {
    (v != 0).then_some(v)
}

/// Space required by a directory entry with a `namlen`-byte name (incl. NUL, rounded to 4).
fn dirsiz(namlen: usize) -> usize {
    (8 + namlen + 1 + 3) & !3
}

/// Is `name` a plausible name from the slack (UTF-8, no control characters)?
fn slack_name(name: &[u8]) -> Option<String> {
    let s = std::str::from_utf8(name).ok()?;
    (valid_name(s) && !s.chars().any(char::is_control)).then(|| escaped(s.to_string()))
}

impl Ufs {
    fn open(dev: Arc<dyn BlockDevice>, sb: Sb) -> Result<Ufs> {
        let mut fs = Ufs {
            dev,
            sb,
            index: Index::new(Vec::new()),
            damage: Damage::default(),
        };
        let root = fs.inode(u64::from(ROOT_INO))?;
        if root.mode & S_IFMT != S_IFDIR {
            return Err(ImageError::corrupt(FMT, "root is not a directory"));
        }
        let mut items = Vec::new();
        let mut names = HashMap::new();
        fs.walk(&mut items, &mut names)?;
        fs.deleted(&mut items, &names)?;
        fs.index = Index::new(items);
        Ok(fs)
    }

    fn parse_inode(&self, b: &[u8]) -> Ino {
        let s = &self.sb;
        let mut db = [0u64; NDADDR];
        let mut ib = [0u64; NIADDR];
        if s.ufs2 {
            for (k, d) in db.iter_mut().enumerate() {
                *d = s.u64(b, 112 + 8 * k);
            }
            for (k, d) in ib.iter_mut().enumerate() {
                *d = s.u64(b, 208 + 8 * k);
            }
            Ino {
                mode: s.u16(b, 0),
                size: s.u64(b, 16),
                atime: time(s.u64(b, 32) as i64),
                mtime: time(s.u64(b, 40) as i64),
                ctime: time(s.u64(b, 48) as i64),
                btime: time(s.u64(b, 56) as i64),
                flags: s.u32(b, 88),
                db,
                ib,
            }
        } else {
            for (k, d) in db.iter_mut().enumerate() {
                *d = u64::from(s.u32(b, 40 + 4 * k));
            }
            for (k, d) in ib.iter_mut().enumerate() {
                *d = u64::from(s.u32(b, 88 + 4 * k));
            }
            Ino {
                mode: s.u16(b, 0),
                size: s.u64(b, 8),
                atime: time(i64::from(s.u32(b, 16) as i32)),
                mtime: time(i64::from(s.u32(b, 24) as i32)),
                ctime: time(i64::from(s.u32(b, 32) as i32)),
                btime: None,
                flags: s.u32(b, 100),
                db,
                ib,
            }
        }
    }

    fn inode(&self, n: u64) -> Result<Ino> {
        let off = self
            .sb
            .inode_off(n)
            .ok_or_else(|| ImageError::corrupt(FMT, format!("inode {n} outside")))?;
        let b = read_vec(self.dev.as_ref(), off, self.sb.isize, FMT)?;
        Ok(self.parse_inode(&b))
    }

    /// Checks a block pointer (fragment number) and returns its byte offset.
    /// `strict`: additionally not in metadata and the whole block within the device.
    fn ptr_off(&self, p: u64, len: u64, strict: bool) -> Result<u64> {
        let s = &self.sb;
        let bad = || ImageError::corrupt(FMT, format!("block pointer {p} outside"));
        if p >= s.size {
            return Err(bad());
        }
        let off = p.checked_mul(s.fsize).ok_or_else(bad)?;
        if strict
            && (s.is_meta(p)
                || p < s.dblkno
                || off.checked_add(len).is_none_or(|e| e > self.dev.size()))
        {
            return Err(bad());
        }
        Ok(off)
    }

    /// Runs of a file from the block pointers of the inode. An unusable pointer only costs its
    /// range (`strict`: the whole file).
    fn runs(&self, ino: &Ino, strict: bool) -> Result<Mapped> {
        let s = &self.sb;
        let size = ino.size;
        check_size(size, FMT)?;
        let nblocks = size.div_ceil(s.bsize);
        // At most this many indirect blocks are needed by a file of this size (+ reserve).
        let legit = nblocks / s.nindir.max(2) * 2 + 8;
        let mut m = Mapper {
            rl: RunList::new(),
            size,
            nblocks,
            snap: ino.flags & SF_SNAPSHOT != 0,
            strict,
            reads_left: legit.min(MAX_INDIRECT_READS),
            pushes_left: (s.size / s.frag.max(1)).max(MAX_RUNS),
            runs_left: MAX_RUNS,
            next: u64::MAX,
            lost: Vec::new(),
        };
        for (lbn, &p) in ino.db.iter().enumerate() {
            self.map_ptr(&mut m, p, None, lbn as u64)?;
        }
        // First logical block of every indirect level and its span in blocks.
        let mut first = NDADDR as u64;
        let mut span = s.nindir;
        for (level, &p) in ino.ib.iter().enumerate() {
            self.map_ptr(&mut m, p, Some(level), first)?;
            first = first.saturating_add(span);
            span = span.saturating_mul(s.nindir);
        }
        Ok((m.rl.finish(size), m.lost))
    }

    /// A pointer to a data block (`level` = None) or an indirect block of
    /// level `level` (0 = single), mapping from logical block `first`.
    fn map_ptr(&self, m: &mut Mapper, p: u64, level: Option<usize>, first: u64) -> Result<()> {
        let s = &self.sb;
        if first >= m.nblocks {
            if m.strict && p != 0 {
                return Err(ImageError::corrupt(
                    FMT,
                    "pointer beyond the end of the file",
                ));
            }
            return Ok(());
        }
        if p == 0 || (m.snap && p <= 2) {
            return Ok(());
        }
        let Some(level) = level else {
            m.pushes_left = m
                .pushes_left
                .checked_sub(1)
                .ok_or_else(|| ImageError::corrupt(FMT, "too many data blocks"))?;
            let logical = first * s.bsize;
            let len = s.bsize.min(m.size - logical);
            let off = match self.ptr_off(p, len, m.strict) {
                Ok(o) => o,
                Err(e) if m.strict => return Err(e),
                Err(_) => {
                    m.lost.push((logical, len));
                    return Ok(());
                }
            };
            if off != m.next {
                m.runs_left = m
                    .runs_left
                    .checked_sub(1)
                    .ok_or_else(|| ImageError::corrupt(FMT, "too many data runs"))?;
            }
            m.next = off.saturating_add(len);
            m.rl.push(logical, len, Some(off));
            return Ok(());
        };
        // Blocks per pointer at this level.
        let per = (0..level).fold(1u64, |a, _| a.saturating_mul(s.nindir));
        m.reads_left = m
            .reads_left
            .checked_sub(1)
            .ok_or_else(|| ImageError::corrupt(FMT, "too many indirect blocks"))?;
        let blk = match self
            .ptr_off(p, s.bsize, m.strict)
            .and_then(|off| read_vec(self.dev.as_ref(), off, s.bsize as usize, FMT))
        {
            Ok(b) => b,
            Err(e) if m.strict => return Err(e),
            Err(_) => {
                let from = first * s.bsize;
                let len = per.saturating_mul(s.nindir).saturating_mul(s.bsize);
                m.lost.push((from, len.min(m.size - from)));
                return Ok(());
            }
        };
        let child = level.checked_sub(1);
        for k in 0..s.nindir {
            let q = if s.ufs2 {
                s.u64(&blk, (k * 8) as usize)
            } else {
                u64::from(s.u32(&blk, (k * 4) as usize))
            };
            let start = first.saturating_add(k.saturating_mul(per));
            self.map_ptr(m, q, child, start)?;
        }
        Ok(())
    }

    /// Entries of a directory and candidates from the slack (name, inode).
    /// Damaged directory blocks are skipped from the broken spot onwards and reported.
    fn dir_entries(&self, n: u32, ino: &Ino) -> Result<(Vec<DirEnt>, Vec<SlackEnt>)> {
        if ino.size > MAX_DIR_SIZE {
            return Err(ImageError::corrupt(FMT, "directory too large"));
        }
        // Lost blocks read as zeros, which are no valid entries: noted below.
        let (runs, _) = self.runs(ino, false)?;
        let size = ino.size;
        let r = RunReader::new(self.dev.clone(), runs, size);
        let mut data = vec![0u8; size as usize];
        r.read_exact_at(0, &mut data)?;
        // Old format (16-bit `d_namlen`, without type): recognisable in little endian at the entry "."
        // (byte 6 = 1, byte 7 = 0); in big endian both formats read the same.
        let old = !self.sb.be && u8_at(&data, 6) == 1 && u8_at(&data, 7) == 0;
        let mut live = Vec::new();
        let mut slack = Vec::new();
        for (k, chunk) in data.chunks(DIRBLKSIZ).enumerate() {
            if let Err(off) = self.parse_chunk(chunk, old, &mut live, &mut slack) {
                self.damage.note("directory block damaged", || {
                    format!("directory inode {n}, block {k}, entry at offset {off}")
                });
            }
        }
        Ok((live, slack))
    }

    fn namlen(&self, c: &[u8], off: usize, old: bool) -> (usize, u8) {
        if old {
            (usize::from(self.sb.u16(c, off + 6)), DT_UNKNOWN)
        } else {
            (usize::from(u8_at(c, off + 7)), u8_at(c, off + 6))
        }
    }

    /// Entries of a directory block; `Err(offset)` at the first invalid entry (the
    /// rest of the block is skipped).
    fn parse_chunk(
        &self,
        c: &[u8],
        old: bool,
        live: &mut Vec<DirEnt>,
        slack: &mut Vec<SlackEnt>,
    ) -> std::result::Result<(), usize> {
        let s = &self.sb;
        let mut off = 0usize;
        while off + 8 <= c.len() {
            let ino = s.u32(c, off);
            let reclen = usize::from(s.u16(c, off + 4));
            if reclen < 8 || reclen % 4 != 0 || off + reclen > c.len() {
                return Err(off);
            }
            let (namlen, dtype) = self.namlen(c, off, old);
            let need = dirsiz(namlen);
            if need > reclen || namlen > 255 || (ino != 0 && namlen == 0) {
                return Err(off);
            }
            if ino != 0 {
                live.push((sub(c, off + 8, namlen).to_vec(), ino, dtype));
            }
            if reclen > need {
                self.scan_slack(c, off + need, off + reclen, old, slack);
            }
            off += reclen;
        }
        Ok(())
    }

    /// Searches `c[start..end]` for remnants of deleted entries.
    fn scan_slack(&self, c: &[u8], start: usize, end: usize, old: bool, out: &mut Vec<SlackEnt>) {
        let s = &self.sb;
        let mut p = start;
        while p + 12 <= end {
            let ino = s.u32(c, p);
            let reclen = usize::from(s.u16(c, p + 4));
            let (namlen, dtype) = self.namlen(c, p, old);
            let need = dirsiz(namlen);
            let ok = ino > ROOT_INO
                && u64::from(ino) < s.max_ino()
                && (1..=255).contains(&namlen)
                && p + need <= end
                && reclen >= need
                && reclen % 4 == 0
                && p + reclen <= c.len()
                && matches!(dtype, DT_UNKNOWN | DT_REG)
                && u8_at(c, p + 8 + namlen) == 0;
            if ok {
                let name = sub(c, p + 8, namlen);
                if slack_name(name).is_some() {
                    out.push((name.to_vec(), ino));
                    p += need;
                    continue;
                }
            }
            p += 4;
        }
    }

    fn entry(&self, ino: &Ino, n: u32, path: &str, state: Option<&str>) -> Entry {
        let mut e = match state {
            Some(s) => Entry::deleted(s, path, ino.size),
            None => Entry::new(path, ino.size),
        };
        e.atime = ino.atime;
        e.ctime = ino.ctime;
        e.mtime = ino.mtime;
        e.btime = ino.btime;
        e.inode = Some(n.to_string());
        e
    }

    /// Directory tree from the root; collects slack names (inode → path).
    fn walk(&self, items: &mut Vec<(Entry, u32)>, names: &mut HashMap<u32, String>) -> Result<()> {
        let mut stack = vec![(ROOT_INO, String::new(), 0usize)];
        let mut seen = HashSet::from([ROOT_INO]);
        while let Some((dir, path, depth)) = stack.pop() {
            let dino = match self.inode(u64::from(dir)) {
                Ok(d) => d,
                Err(e) => {
                    self.damage.note("directory skipped", || {
                        format!("/{path} (Inode {dir}): {e}")
                    });
                    continue;
                }
            };
            let (live, slack) = match self.dir_entries(dir, &dino) {
                Ok(d) => d,
                Err(e) => {
                    self.damage.note("directory skipped", || {
                        format!("/{path} (Inode {dir}): {e}")
                    });
                    continue;
                }
            };
            for (name, n) in slack {
                if let Some(name) = slack_name(&name) {
                    names.entry(n).or_insert_with(|| join(&path, &name));
                }
            }
            for (name, n, _) in live {
                let raw = String::from_utf8_lossy(&name).into_owned();
                let Some(name) = component(raw.clone()) else {
                    if raw == "." || raw == ".." {
                        continue;
                    }
                    self.damage.note("entry invalid", || {
                        format!("/{path}: name {raw:?} (Inode {n})")
                    });
                    continue;
                };
                let p = join(&path, &name);
                let child = match self.inode(u64::from(n)) {
                    Ok(c) => c,
                    Err(e) => {
                        self.damage
                            .note("inode unreadable", || format!("/{p} (Inode {n}): {e}"));
                        continue;
                    }
                };
                match child.mode & S_IFMT {
                    S_IFDIR if depth < MAX_DEPTH && seen.insert(n) => {
                        stack.push((n, p, depth + 1));
                    }
                    S_IFREG => {
                        if let Err(e) = check_size(child.size, FMT) {
                            self.damage
                                .note("inode invalid", || format!("/{p} (Inode {n}): {e}"));
                            continue;
                        }
                        items.push((self.entry(&child, n, &p, None), n));
                        check_count(items.len(), FMT)?;
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// Header of cylinder group `c` if it is valid.
    fn cg(&self, c: u32) -> Option<Vec<u8>> {
        let s = &self.sb;
        let frag = s.cgstart(u64::from(c))?.checked_add(s.cblkno)?;
        let b = read_vec(self.dev.as_ref(), frag.checked_mul(s.fsize)?, s.cgsize, FMT).ok()?;
        (s.u32(&b, 4) == CG_MAGIC && s.u32(&b, 12) == c).then_some(b)
    }

    /// Free, still plausible inodes as deleted files.
    fn deleted(&self, items: &mut Vec<(Entry, u32)>, names: &HashMap<u32, String>) -> Result<()> {
        let s = &self.sb;
        let mut free_maps: HashMap<u32, Option<Vec<u8>>> = HashMap::new();
        let mut scanned = 0usize;
        let mut found = 0usize;
        let mut used_paths = HashSet::new();
        let tbl_len = s.ipg as usize * s.isize;
        'outer: for c in 0..s.ncg {
            // Damaged group count: no group starts behind the end.
            if s.cgbase(u64::from(c)).is_none_or(|base| base >= s.size) {
                break;
            }
            let Some(cg) = self.cg(c) else {
                self.damage.note("cylinder group invalid", || {
                    format!("group {c}: header unreadable or wrong magic")
                });
                continue;
            };
            let iused = s.u32(&cg, 92) as usize;
            let mut count = s.ipg as usize;
            if s.ufs2 {
                count = count.min(s.u32(&cg, 120) as usize);
            }
            let bitmap = sub(&cg, iused, count.div_ceil(8));
            if bitmap.len() != count.div_ceil(8) {
                self.damage.note("cylinder group invalid", || {
                    format!("group {c}: inode bitmap outside the header")
                });
                continue;
            }
            let Some(tbl_off) = s.inode_off(u64::from(c) * u64::from(s.ipg)) else {
                continue;
            };
            // Read the inode table piecewise (at most 1 MiB at a time).
            let step = (1usize << 20).min(tbl_len.max(s.isize)) / s.isize;
            let mut i = 0usize;
            while i < count {
                let k = step.min(count - i);
                if bitmap[i / 8..(i + k).div_ceil(8)]
                    .iter()
                    .all(|&b| b == 0xFF)
                {
                    i += k;
                    continue;
                }
                let at = tbl_off + (i * s.isize) as u64;
                let tbl = match read_vec(self.dev.as_ref(), at, k * s.isize, FMT) {
                    Ok(t) => t,
                    Err(e) => {
                        self.damage.note("block unreadable", || {
                            format!("inode table group {c} at byte {at}: {e}")
                        });
                        break;
                    }
                };
                for j in i..i + k {
                    if bitmap[j / 8] & (1 << (j % 8)) != 0 {
                        continue;
                    }
                    scanned += 1;
                    if scanned > MAX_FREE_SCAN || found >= MAX_DELETED {
                        break 'outer;
                    }
                    let raw = sub(&tbl, (j - i) * s.isize, s.isize);
                    if u8_at(raw, 0) == 0 && u8_at(raw, 1) == 0 {
                        continue;
                    }
                    let n = c * s.ipg + j as u32;
                    let ino = self.parse_inode(raw);
                    if n <= ROOT_INO || !self.plausible_free(&ino, &mut free_maps) {
                        continue;
                    }
                    let path = match names.get(&n) {
                        Some(p) if used_paths.insert(p.clone()) => p.clone(),
                        _ => format!("inode-{n}"),
                    };
                    items.push((self.entry(&ino, n, &path, Some("unalloc")), n));
                    found += 1;
                }
                i += k;
            }
        }
        Ok(())
    }

    fn plausible_free(&self, ino: &Ino, maps: &mut HashMap<u32, Option<Vec<u8>>>) -> bool {
        let s = &self.sb;
        if ino.mode & S_IFMT != S_IFREG
            || ino.size == 0
            || ino.mtime.is_none()
            || ino.flags & SF_SNAPSHOT != 0
            || ino.size.div_ceil(s.fsize) > s.size
        {
            return false;
        }
        let Ok((runs, _)) = self.runs(ino, true) else {
            return false;
        };
        if allocated_bytes(&runs) == 0 {
            return false;
        }
        // All data fragments must be free according to the free block bitmap.
        let mut checked = 0u64;
        for r in &runs {
            let Some(p) = r.phys else { continue };
            let first = p / s.fsize;
            let last = (p + r.len).div_ceil(s.fsize);
            for f in first..last {
                checked += 1;
                if checked > MAX_FREE_CHECK {
                    return true;
                }
                if !self.frag_free(f, maps) {
                    return false;
                }
            }
        }
        true
    }

    /// Is fragment `f` free according to the free block bitmap of its cylinder group?
    fn frag_free(&self, f: u64, maps: &mut HashMap<u32, Option<Vec<u8>>>) -> bool {
        let s = &self.sb;
        let Ok(c) = u32::try_from(f / s.fpg) else {
            return false;
        };
        if c >= s.ncg {
            return false;
        }
        let map = maps.entry(c).or_insert_with(|| {
            let cg = self.cg(c)?;
            let freeoff = s.u32(&cg, 96) as usize;
            let bytes = s.fpg.div_ceil(8) as usize;
            let m = sub(&cg, freeoff, bytes);
            (m.len() == bytes).then(|| m.to_vec())
        });
        let Some(map) = map else { return false };
        let Some(base) = s.cgbase(u64::from(c)) else {
            return false;
        };
        let rel = (f - base) as usize;
        map.get(rel / 8).is_some_and(|b| b & (1 << (rel % 8)) != 0)
    }

    fn runs_of(&self, n: u32) -> Result<(Mapped, u64)> {
        let ino = self.inode(u64::from(n))?;
        Ok((self.runs(&ino, false)?, ino.size))
    }
}

impl FileSystem for Ufs {
    fn kind(&self) -> &'static str {
        if self.sb.ufs2 { "ufs2" } else { "ufs1" }
    }

    fn entries(&self) -> &[Entry] {
        &self.index.entries
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        let n = *self.index.get(path)?;
        let ((runs, lost), size) = self.runs_of(n)?;
        let r = RunReader::new(self.dev.clone(), runs, size);
        Ok(with_lost(Box::new(r), FMT, lost))
    }

    fn allocated(&self, path: &str) -> Option<u64> {
        let n = *self.index.get(path).ok()?;
        Some(allocated_bytes(&self.runs_of(n).ok()?.0.0))
    }

    fn data_offset(&self, path: &str) -> Option<u64> {
        let n = *self.index.get(path).ok()?;
        self.runs_of(n).ok()?.0.0.iter().find_map(|r| r.phys)
    }

    fn warnings(&self) -> Vec<String> {
        self.damage.list()
    }

    /// Free fragments according to the free block bitmap of every cylinder group (bit set = free).
    /// Cylinder groups with an invalid header and metadata areas count as allocated.
    fn unallocated(&self) -> Option<FreeSpace> {
        let s = &self.sb;
        let block = u32::try_from(s.fsize).ok()?;
        let dev_size = self.dev.size();
        let mut ranges = Vec::new();
        for c in 0..s.ncg {
            let Some(base) = s.cgbase(u64::from(c)) else {
                break;
            };
            if base >= s.size {
                break;
            }
            let Some(cg) = self.cg(c) else { continue };
            let count = s.fpg.min(s.size - base);
            let map = sub(&cg, s.u32(&cg, 96) as usize, count.div_ceil(8) as usize);
            if map.len() as u64 != count.div_ceil(8) {
                continue;
            }
            let Some(base_byte) = base.checked_mul(s.fsize) else {
                break;
            };
            let part = FreeSpace::from_units(block, base_byte, count, dev_size, |i| {
                map[(i / 8) as usize] & (1 << (i % 8)) != 0 && !s.is_meta(base + i)
            });
            ranges.extend(part.ranges);
        }
        Some(FreeSpace::new(block, ranges, dev_size))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::MemDevice;

    /// Small UFS1 skeleton (little endian, bsize 4096, fsize 512) without valid content.
    fn sb_bytes(be: bool) -> Vec<u8> {
        let mut b = vec![0u8; SB_LEN];
        let mut put = |off: usize, v: u32| {
            let a = if be { v.to_be_bytes() } else { v.to_le_bytes() };
            b[off..off + 4].copy_from_slice(&a);
        };
        put(8, 16); // sblkno
        put(12, 24); // cblkno
        put(16, 32); // iblkno
        put(20, 64); // dblkno
        put(28, u32::MAX); // cgmask
        put(36, 2048); // size
        put(44, 1); // ncg
        put(48, 4096);
        put(52, 512);
        put(56, 8);
        put(116, 1024); // nindir
        put(120, 32); // inopb
        put(160, 2048); // cgsize
        put(184, 128); // ipg
        put(188, 2048); // fpg
        put(1372, MAGIC_UFS1);
        b
    }

    fn fs_with(dev: Vec<u8>, be: bool) -> Ufs {
        Ufs {
            dev: Arc::new(MemDevice(dev)),
            sb: Sb::parse(&sb_bytes(be)).unwrap().unwrap(),
            index: Index::new(Vec::new()),
            damage: Damage::default(),
        }
    }

    #[test]
    fn superblock_parse_and_reject() {
        let sb = Sb::parse(&sb_bytes(false)).unwrap().unwrap();
        assert!(!sb.ufs2 && !sb.be);
        assert_eq!(sb.inode_off(2), Some(32 * 512 + 2 * 128));
        assert!(Sb::parse(&sb_bytes(true)).unwrap().unwrap().be);
        let mut b = sb_bytes(false);
        b[48..52].copy_from_slice(&4097u32.to_le_bytes());
        assert!(Sb::parse(&b).unwrap().is_err());
        assert!(Sb::parse(&[0u8; SB_LEN]).is_none());
        assert!(Sb::parse(&[0u8; 10]).is_none());
        // Random bytes with magic: never panic.
        let mut x = 0x1234_5678_9ABC_DEF1u64;
        for _ in 0..2000 {
            let mut b = vec![0u8; SB_LEN];
            for v in &mut b {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                *v = x as u8;
            }
            b[1372..1376].copy_from_slice(&MAGIC_UFS2.to_le_bytes());
            let _ = Sb::parse(&b);
        }
    }

    /// Old directory format (16-bit `d_namlen`, e.g. Solaris x86) and slack remnants.
    #[test]
    fn old_format_directory_and_slack() {
        let fs = fs_with(vec![0u8; 1 << 20], false);
        let mut c = vec![0u8; DIRBLKSIZ];
        let mut put = |off: usize, ino: u32, reclen: u16, name: &[u8]| {
            c[off..off + 4].copy_from_slice(&ino.to_le_bytes());
            c[off + 4..off + 6].copy_from_slice(&reclen.to_le_bytes());
            c[off + 6..off + 8].copy_from_slice(&(name.len() as u16).to_le_bytes());
            c[off + 8..off + 8 + name.len()].copy_from_slice(name);
        };
        put(0, 2, 12, b".");
        put(12, 2, 12, b"..");
        // "a.txt" with an extended reclen; behind it the old entry "old.txt".
        put(24, 5, 488, b"a.txt");
        put(40, 7, 472, b"old.txt");
        let mut live = Vec::new();
        let mut slack = Vec::new();
        fs.parse_chunk(&c, true, &mut live, &mut slack).unwrap();
        let names: Vec<_> = live.iter().map(|e| e.0.clone()).collect();
        assert_eq!(names, [b".".to_vec(), b"..".to_vec(), b"a.txt".to_vec()]);
        assert_eq!(slack, [(b"old.txt".to_vec(), 7)]);
        // Broken reclen: abort without panic.
        c[28..30].copy_from_slice(&0xFFFFu16.to_le_bytes());
        let (mut l, mut s) = (Vec::new(), Vec::new());
        assert_eq!(fs.parse_chunk(&c, true, &mut l, &mut s), Err(24));
        assert_eq!(l.len(), 2);
        // Garbage in the slack yields no names.
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut junk = vec![0u8; DIRBLKSIZ];
        for v in &mut junk {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *v = x as u8;
        }
        let mut out = Vec::new();
        fs.scan_slack(&junk, 0, DIRBLKSIZ, false, &mut out);
        assert!(out.len() <= 1);
    }

    #[test]
    fn bad_block_pointers_cost_their_range() {
        let fs = fs_with(vec![0u8; 1 << 20], false);
        let mut ino = Ino {
            mode: S_IFREG,
            size: 100_000,
            atime: None,
            mtime: Some(1),
            ctime: None,
            btime: None,
            flags: 0,
            db: [0; NDADDR],
            ib: [0; NIADDR],
        };
        ino.db[0] = 1 << 30;
        ino.db[1] = 100;
        // db[2] stays a hole; the indirect block covers everything from block 12.
        ino.ib[0] = 1 << 30;
        let (runs, lost) = fs.runs(&ino, false).unwrap();
        assert_eq!(allocated_bytes(&runs), 4096);
        assert_eq!(lost, [(0, 4096), (12 * 4096, 100_000 - 12 * 4096)]);
        assert!(fs.runs(&ino, true).is_err());
        ino.db[1] = 0;
        ino.ib[0] = 0;
        // Pointers into the inode table: rejected only in strict mode (deleted inodes).
        ino.db[0] = 40;
        assert!(fs.runs(&ino, false).is_ok());
        assert!(fs.runs(&ino, true).is_err());
        // Indirect block that points to itself: bounded, no hang.
        let mut dev = vec![0u8; 1 << 20];
        let blk = 256usize * 512;
        for k in 0..1024 {
            dev[blk + 4 * k..blk + 4 * k + 4].copy_from_slice(&256u32.to_le_bytes());
        }
        let fs = fs_with(dev, false);
        ino.db[0] = 0;
        ino.ib = [256, 256, 0];
        ino.size = 1 << 34;
        let r = fs.runs(&ino, false).unwrap();
        assert!(!r.0.is_empty());
        assert!(ino.size > allocated_bytes(&r.0));
    }
}
