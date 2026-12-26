//! ReiserFS 3.5/3.6 (Linux, read-only), following the public format description
//! "The structure of the Reiser file system" (Florian Buchholz) and the Namesys documentation
//! on ReiserFS 3 as format knowledge.
//!
//! Layout: superblock at 64 KiB (old 3.5 location: 8 KiB) with magic `ReIsErFs` (3.5),
//! `ReIsEr2Fs` (3.6) or `ReIsEr3Fs` (relocated journal). An S+-tree contains all
//! metadata and small data: internal nodes (level ≥ 2) with keys and child pointers,
//! leaf nodes (level 1) with item headers. Keys: (dir_id, objectid, offset, type), type
//! and offset in format v1 (uniqueness) or v2 (4-bit type, 60-bit offset). Items:
//! stat data (v1 32 bytes, v2 44 bytes), directory (entry heads with `deh_location`, names at
//! the end of the item), direct (file tails) and indirect (block pointers, 0 = hole). The file offsets of
//! items are 1-based. Directories are walked completely (no hash lookup).
//! Times in seconds; ReiserFS has no creation time. `inode` = objectid.
//!
//! Deleted files: blocks that are free according to the bitmap, and the blocks of the journal, are
//! searched (capped) for leaf nodes that pass strict validation (level 1, item headers
//! descending without gaps up to the end of the block, free space correct, keys ascending, only
//! known item types). Objects whose stat data lies there, describes a regular file,
//! and whose key is missing from the current tree appear as
//! `[deleted]/unalloc/…` or `[deleted]/journal/…` (copy in the journal). The data comes from
//! the direct/indirect items found there; an indirect block that is allocated again today
//! discards the file. Names from directory items found there, otherwise `<dir_id>-<objectid>`.
//! `data_offset` gives the first data area only if it lies outside the journal: a
//! tail (direct item) in a leaf copy in the journal lies in allocated blocks and is not a
//! location for carving (ADR 0028).
//!
//! Lost data (ADR 0065): a pointer outside the file system, and for a tree with unreadable
//! nodes also a range without any item, is reported as damage of the file. In an intact tree a
//! range without an item is a hole, as the kernel driver reads it.

use super::util::{
    Damage, Index, MAX_DEPTH, Run, RunList, RunReader, allocated_bytes, check_count, check_size,
    gaps, join, le16, le32, le64, path_name, read_vec, sub, with_lost,
};
use super::{FileSystem, FreeSpace};
use crate::{BlockDevice, Entry, ImageError, ReadSeek, Result};
use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

const FMT: &str = "reiserfs";
const SB_OFF: usize = 65536;
const SB_OFF_OLD: usize = 8192;
const SB_LEN: usize = 204;
const BLKH: usize = 24;
const IH: usize = 24;
const KEY: usize = 16;
const DC: usize = 8;
const DEH: usize = 16;
const ROOT_KEY: Key = (1, 2);
/// `deh_state`: entry visible.
const DEH_VISIBLE: u16 = 1 << 2;

const S_IFMT: u16 = 0xF000;
const S_IFREG: u16 = 0x8000;
const S_IFDIR: u16 = 0x4000;

/// Limits against broken or hostile structures.
const MAX_TREE_HEIGHT: u16 = 16;
/// At most this many free blocks are searched for old leaf nodes.
const MAX_FREE_SCAN: u64 = 1 << 19;
/// At most this many journal blocks are searched.
const MAX_JOURNAL_SCAN: u64 = 1 << 16;
/// At most this many deleted files are returned.
const MAX_DELETED: usize = 1 << 16;
/// Blocks per read operation while searching.
const SCAN_CHUNK: u64 = 64;

/// (dir_id, objectid)
type Key = (u32, u32);

/// Recognises ReiserFS by the superblock magic (at 64 KiB, old 3.5 location at 8 KiB).
fn find_sb(head: &[u8]) -> Option<(usize, u8)> {
    for off in [SB_OFF, SB_OFF_OLD] {
        let m = sub(head, off + 52, 10);
        let v = if m.starts_with(b"ReIsErFs\0") {
            1
        } else if m.starts_with(b"ReIsEr2Fs\0") {
            2
        } else if m.starts_with(b"ReIsEr3Fs\0") {
            3
        } else {
            continue;
        };
        return Some((off, v));
    }
    None
}

/// Recognises ReiserFS 3 and opens it.
pub(crate) fn probe(
    dev: &Arc<dyn BlockDevice>,
    head: &[u8],
) -> Result<Option<Box<dyn FileSystem>>> {
    let Some((off, magic)) = find_sb(head) else {
        return Ok(None);
    };
    Ok(Some(Box::new(Reiser::open(
        dev.clone(),
        sub(head, off, SB_LEN),
        off,
        magic,
    )?)))
}

/// Kind of an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Stat,
    Dir,
    Direct,
    Indirect,
}

/// Type and (1-based) offset of an item key; `None` for an unknown type.
fn item_kind(ih: &[u8]) -> Option<(Kind, u64)> {
    match le16(ih, 22) {
        0 => {
            let off = u64::from(le32(ih, 8));
            let k = match le32(ih, 12) {
                0 => Kind::Stat,
                500 => Kind::Dir,
                0xFFFF_FFFE => Kind::Indirect,
                0xFFFF_FFFF => Kind::Direct,
                _ => return None,
            };
            Some((k, off))
        }
        1 => {
            let v = le64(ih, 8);
            let off = v & ((1u64 << 60) - 1);
            let k = match v >> 60 {
                0 => Kind::Stat,
                1 => Kind::Indirect,
                2 => Kind::Direct,
                3 => Kind::Dir,
                _ => return None,
            };
            Some((k, off))
        }
        _ => None,
    }
}

/// Sort value of a key for the "ascending" check.
fn key_order(ih: &[u8], kind: Kind, off: u64) -> (u32, u32, u64, u8) {
    let t = match kind {
        Kind::Stat => 0,
        Kind::Indirect => 1,
        Kind::Direct => 2,
        Kind::Dir => 3,
    };
    (le32(ih, 0), le32(ih, 4), off, t)
}

fn time(b: &[u8], off: usize) -> Option<i64> {
    let s = le32(b, off);
    (s != 0).then_some(i64::from(s))
}

/// Evaluated stat data.
#[derive(Debug, Clone, Copy)]
struct Sd {
    mode: u16,
    size: u64,
    atime: Option<i64>,
    mtime: Option<i64>,
    ctime: Option<i64>,
}

fn parse_sd(b: &[u8]) -> Option<Sd> {
    match b.len() {
        44 => Some(Sd {
            mode: le16(b, 0),
            size: le64(b, 8),
            atime: time(b, 24),
            mtime: time(b, 28),
            ctime: time(b, 32),
        }),
        32 => Some(Sd {
            mode: le16(b, 0),
            size: u64::from(le32(b, 8)),
            atime: time(b, 12),
            mtime: time(b, 16),
            ctime: time(b, 20),
        }),
        _ => None,
    }
}

/// A data piece of a file from a direct or indirect item.
#[derive(Debug, Clone, Copy)]
struct Piece {
    /// Block in which the item lay (only relevant for deleted files).
    src: u64,
    run: Run,
    indirect: bool,
}

/// Everything found for an object (dir_id, objectid).
#[derive(Debug, Default)]
struct Obj {
    /// Stat data with source block and, for copies in the journal, the transaction number.
    sds: Vec<(Sd, u64, Option<u32>)>,
    /// Directory entries (name, target).
    dir: Vec<(String, Key)>,
    pieces: Vec<Piece>,
    /// File ranges (offset, length) whose block pointer lies outside the file system.
    bad: Vec<(u64, u64)>,
}

impl Obj {
    fn push_bad(&mut self, logical: u64, len: u64) {
        match self.bad.last_mut() {
            Some(l) if l.0.checked_add(l.1) == Some(logical) => l.1 = l.1.saturating_add(len),
            _ => self.bad.push((logical, len)),
        }
    }

    fn push_piece(&mut self, p: Piece) {
        if let Some(last) = self.pieces.last_mut()
            && last.src == p.src
            && last.indirect == p.indirect
            && last.run.logical.checked_add(last.run.len) == Some(p.run.logical)
            && match (last.run.phys, p.run.phys) {
                (Some(a), Some(b)) => a.checked_add(last.run.len) == Some(b),
                (None, None) => true,
                _ => false,
            }
            && let Some(len) = last.run.len.checked_add(p.run.len)
        {
            last.run.len = len;
            return;
        }
        self.pieces.push(p);
    }
}

/// Location of a file: runs and size.
struct Loc {
    runs: Vec<Run>,
    size: u64,
    /// Ranges (offset, length) whose data is lost ([`with_lost`]).
    lost: Vec<(u64, u64)>,
}

pub(crate) struct Reiser {
    dev: Arc<dyn BlockDevice>,
    index: Index<Loc>,
    /// Free blocks according to the bitmap; `None` if the bitmap is not readable.
    free: Option<FreeSpace>,
    /// Journal on this device: byte range (start, end).
    journal: Option<(u64, u64)>,
    /// Skipped damaged parts (ADR 0065).
    damage: Damage,
}

/// Opened superblock and read helpers.
struct Ctx {
    dev: Arc<dyn BlockDevice>,
    bs: u64,
    blocks: u64,
    /// Nodes or items of the tree could not be read: file ranges without an item may be lost.
    lost: Cell<bool>,
}

impl Ctx {
    fn read_block(&self, n: u64) -> Result<Vec<u8>> {
        if n >= self.blocks {
            return Err(ImageError::corrupt(
                FMT,
                format!("block {n} outside the file system"),
            ));
        }
        let off = n
            .checked_mul(self.bs)
            .ok_or_else(|| ImageError::corrupt(FMT, "block offset too large"))?;
        read_vec(self.dev.as_ref(), off, self.bs as usize, FMT)
    }

    /// Checks a leaf node. `strict`: for blocks outside the tree (gaps, free
    /// space, key order and item types must be exactly right).
    fn leaf_ok(&self, b: &[u8], strict: bool) -> bool {
        let bs = b.len();
        let nr = usize::from(le16(b, 2));
        if le16(b, 0) != 1 || BLKH + nr * IH > bs {
            return false;
        }
        if !strict {
            return true;
        }
        if nr == 0 {
            return false;
        }
        let mut end = bs;
        let mut prev: Option<(u32, u32, u64, u8)> = None;
        for i in 0..nr {
            let ih = sub(b, BLKH + i * IH, IH);
            let len = usize::from(le16(ih, 18));
            let loc = usize::from(le16(ih, 20));
            let Some((kind, off)) = item_kind(ih) else {
                return false;
            };
            if len == 0 || loc + len != end || loc < BLKH + nr * IH {
                return false;
            }
            end = loc;
            let k = key_order(ih, kind, off);
            if prev.is_some_and(|p| p >= k) || k.1 == 0 {
                return false;
            }
            prev = Some(k);
            let ok = match kind {
                Kind::Stat => (len == 32 || len == 44) && off == 0,
                Kind::Dir => {
                    let n = usize::from(le16(ih, 16));
                    n > 0 && n * DEH < len
                }
                Kind::Indirect => len % 4 == 0 && off >= 1,
                Kind::Direct => off >= 1,
            };
            if !ok {
                return false;
            }
        }
        usize::from(le16(b, 4)) == end - (BLKH + nr * IH)
    }

    /// Evaluates a (checked) leaf node.
    fn parse_leaf(
        &self,
        b: &[u8],
        src: u64,
        seq: Option<u32>,
        objs: &mut HashMap<Key, Obj>,
        damage: &Damage,
    ) -> Result<()> {
        let bs = b.len();
        let nr = usize::from(le16(b, 2));
        for i in 0..nr {
            let ih = sub(b, BLKH + i * IH, IH);
            let len = usize::from(le16(ih, 18));
            let loc = usize::from(le16(ih, 20));
            if loc < BLKH + nr * IH || loc + len > bs {
                self.lost.set(true);
                damage.note("item skipped", || {
                    format!("Block {src}, item {i}: location outside the node")
                });
                continue;
            }
            let Some((kind, off)) = item_kind(ih) else {
                self.lost.set(true);
                damage.note("item skipped", || {
                    format!("Block {src}, item {i}: unknown item type")
                });
                continue;
            };
            let key = (le32(ih, 0), le32(ih, 4));
            let body = sub(b, loc, len);
            let phys = src
                .checked_mul(self.bs)
                .and_then(|p| p.checked_add(loc as u64));
            match kind {
                Kind::Stat => {
                    if let Some(sd) = parse_sd(body) {
                        objs.entry(key).or_default().sds.push((sd, src, seq));
                    } else {
                        damage.note("item skipped", || {
                            format!("Block {src}, item {i}: stat data with length {len}")
                        });
                    }
                }
                Kind::Dir => {
                    let (names, broken) = dir_entries(body, usize::from(le16(ih, 16)));
                    if let Some(why) = broken {
                        damage.note("directory entries lost", || {
                            format!("Block {src}, directory {}-{}: {why}", key.0, key.1)
                        });
                    }
                    if !names.is_empty() {
                        objs.entry(key).or_default().dir.extend(names);
                    }
                }
                Kind::Direct => {
                    let (Some(logical), Some(phys)) = (off.checked_sub(1), phys) else {
                        continue;
                    };
                    objs.entry(key).or_default().push_piece(Piece {
                        src,
                        run: Run {
                            logical,
                            len: len as u64,
                            phys: Some(phys),
                        },
                        indirect: false,
                    });
                }
                Kind::Indirect => {
                    let Some(start) = off.checked_sub(1) else {
                        continue;
                    };
                    let o = objs.entry(key).or_default();
                    for (k, p) in body.as_chunks::<4>().0.iter().enumerate() {
                        let ptr = u64::from(u32::from_le_bytes(*p));
                        let Some(logical) = (k as u64)
                            .checked_mul(self.bs)
                            .and_then(|x| x.checked_add(start))
                        else {
                            break;
                        };
                        if ptr >= self.blocks {
                            // Nothing foreign is read, but it is no hole either.
                            damage.note("block pointer outside the file system", || {
                                format!("object {}-{}, offset {logical}: block {ptr}", key.0, key.1)
                            });
                            o.push_bad(logical, self.bs);
                            continue;
                        }
                        let phys = (ptr != 0).then(|| ptr * self.bs);
                        o.push_piece(Piece {
                            src,
                            run: Run {
                                logical,
                                len: self.bs,
                                phys,
                            },
                            indirect: true,
                        });
                    }
                }
            }
        }
        check_count(objs.len(), FMT)?;
        Ok(())
    }

    /// Walks the whole tree from the root. A broken node below the root only costs
    /// its subtree (noted in `damage`).
    fn walk_tree(&self, root: u64, objs: &mut HashMap<Key, Obj>, damage: &Damage) -> Result<()> {
        let rb = self.read_block(root)?;
        let level = le16(&rb, 0);
        if !(1..=MAX_TREE_HEIGHT).contains(&level) {
            return Err(ImageError::corrupt(FMT, "invalid level of the tree root"));
        }
        let mut stack = vec![(root, rb, level)];
        let mut seen = HashSet::from([root]);
        while let Some((blk, b, level)) = stack.pop() {
            if le16(&b, 0) != level {
                self.lost.set(true);
                damage.note("B-tree node unreadable", || {
                    format!("Block {blk}: level {} instead of {level}", le16(&b, 0))
                });
                continue;
            }
            if level == 1 {
                if !self.leaf_ok(&b, false) {
                    self.lost.set(true);
                    damage.note("B-tree node unreadable", || {
                        format!("Block {blk}: invalid leaf node")
                    });
                    continue;
                }
                self.parse_leaf(&b, blk, None, objs, damage)?;
                continue;
            }
            let nr = usize::from(le16(&b, 2));
            let dc0 = BLKH + nr * KEY;
            if dc0 + (nr + 1) * DC > b.len() {
                self.lost.set(true);
                damage.note("B-tree node unreadable", || {
                    format!("Block {blk}: invalid internal node ({nr} keys)")
                });
                continue;
            }
            // Backwards onto the stack so that the leaves come in key order.
            for k in (0..=nr).rev() {
                let child = u64::from(le32(&b, dc0 + k * DC));
                if seen.len() as u64 > self.blocks {
                    return Err(ImageError::corrupt(FMT, "tree too large"));
                }
                if child == 0 || !seen.insert(child) {
                    self.lost.set(true);
                    damage.note("B-tree pointer invalid", || {
                        format!("Block {blk}, pointer {k}: block {child} (zero or cycle)")
                    });
                    continue;
                }
                match self.read_block(child) {
                    Ok(c) => stack.push((child, c, level - 1)),
                    Err(e) => {
                        self.lost.set(true);
                        damage.note("B-tree node unreadable", || {
                            format!("Block {child} (from block {blk}): {e}")
                        });
                    }
                }
            }
        }
        Ok(())
    }
}

/// Entries of a directory item: (name, target), visible ones only; plus why the rest of a
/// damaged item could not be read.
fn dir_entries(body: &[u8], count: usize) -> (Vec<(String, Key)>, Option<String>) {
    let mut out = Vec::new();
    let heads = count.saturating_mul(DEH);
    if heads > body.len() {
        let why = format!("{count} entries do not fit into {} bytes", body.len());
        return (out, Some(why));
    }
    let mut end = body.len();
    for j in 0..count {
        let d = j * DEH;
        let loc = usize::from(le16(body, d + 12));
        let state = le16(body, d + 14);
        if loc < heads || loc > end {
            // Names lie in descending order; otherwise the rest is unusable.
            let why = format!("name of entry {} of {count} at an invalid position", j + 1);
            return (out, Some(why));
        }
        let raw = &body[loc..end];
        end = loc;
        if state & DEH_VISIBLE == 0 {
            continue;
        }
        let raw = match raw.iter().position(|&c| c == 0) {
            Some(p) => &raw[..p],
            None => raw,
        };
        let Some(name) = path_name(String::from_utf8_lossy(raw).into_owned()) else {
            continue;
        };
        out.push((name, (le32(body, d + 4), le32(body, d + 8))));
    }
    (out, None)
}

/// Runs from the data pieces; `None` if there is no data.
fn runs_of(pieces: &[Piece], size: u64) -> Vec<Run> {
    let mut rl = RunList::new();
    for p in pieces {
        rl.push(p.run.logical, p.run.len, p.run.phys);
    }
    rl.finish(size)
}

/// Lost ranges of a file with the runs `runs`: every range without a piece if `all`, otherwise
/// only those a pointer outside the file system leads to (`bad`).
fn lost_ranges(runs: &[Run], size: u64, all: bool, bad: &[(u64, u64)]) -> Vec<(u64, u64)> {
    if !all && bad.is_empty() {
        return Vec::new();
    }
    let gaps = gaps(runs, size);
    if all {
        return gaps;
    }
    let mut sorted = bad.to_vec();
    sorted.sort_unstable();
    let mut bad: Vec<(u64, u64)> = Vec::new();
    for (o, l) in sorted {
        match bad.last_mut() {
            Some(p) if p.0.saturating_add(p.1) >= o => {
                p.1 = p.1.max(o.saturating_add(l) - p.0);
            }
            _ => bad.push((o, l)),
        }
    }
    let mut out: Vec<(u64, u64)> = Vec::new();
    let mut from = 0;
    for (o, l) in gaps {
        let end = o.saturating_add(l);
        // Both lists ascend: what ends before this gap ends before the following ones too.
        while bad.get(from).is_some_and(|b| b.0.saturating_add(b.1) <= o) {
            from += 1;
        }
        for &(bo, bl) in bad[from..].iter().take_while(|b| b.0 < end) {
            let next = out.last().map_or(o, |p| p.0 + p.1).max(o);
            let (s, e) = (bo.max(next), bo.saturating_add(bl).min(end));
            if s < e {
                out.push((s, e - s));
            }
        }
    }
    out
}

/// `state`: deleted, with the discriminator of a further file with the same path.
fn entry(sd: &Sd, path: &str, objid: u32, state: Option<(&str, Option<&str>)>) -> Entry {
    let mut e = match state {
        Some((s, disc)) => Entry::deleted_in(s, disc, path, sd.size),
        None => Entry::new(path, sd.size),
    };
    e.atime = sd.atime;
    e.mtime = sd.mtime;
    e.ctime = sd.ctime;
    e.inode = Some(objid.to_string());
    e
}

impl Reiser {
    fn open(dev: Arc<dyn BlockDevice>, sb: &[u8], sb_off: usize, magic: u8) -> Result<Reiser> {
        if sb.len() < 76 {
            return Err(ImageError::corrupt(FMT, "superblock truncated"));
        }
        let blocks = u64::from(le32(sb, 0));
        let root = u64::from(le32(sb, 8));
        let bs = u64::from(le16(sb, 44));
        if !(512..=32768).contains(&bs) || !bs.is_power_of_two() {
            return Err(ImageError::corrupt(FMT, format!("invalid block size {bs}")));
        }
        if root == 0 || root >= blocks {
            return Err(ImageError::corrupt(FMT, "invalid tree root"));
        }
        let ctx = Ctx {
            dev: dev.clone(),
            bs,
            blocks,
            lost: Cell::new(false),
        };
        let damage = Damage::default();
        let mut objs = HashMap::new();
        ctx.walk_tree(root, &mut objs, &damage)?;
        let mut items = Vec::new();
        let dirs = walk_dirs(&objs, &mut items, ctx.lost.get(), &damage)?;
        // Deleted files: errors during the search do not abort opening.
        let sb_block = sb_off as u64 / bs;
        let journal = (magic != 3 || le32(sb, 16) == 0).then(|| {
            (
                u64::from(le32(sb, 12)),
                u64::from(le32(sb, 20)).saturating_add(1),
            )
        });
        let mut free = None;
        if let Some(bitmap) = read_bitmap(&ctx, sb_block, sb_off == SB_OFF_OLD, le16(sb, 70)) {
            if let Err(e) = deleted(&ctx, &bitmap, journal, &objs, &dirs, &mut items, &damage) {
                damage.note("search for deleted files aborted", || e.to_string());
            }
            free = free_space(&ctx, &bitmap);
        } else {
            damage.note("bitmap unreadable", || {
                "no deleted files, no carving area".to_string()
            });
        }
        let journal = journal.map(|(first, len)| {
            let start = first.saturating_mul(bs);
            (start, start.saturating_add(len.saturating_mul(bs)))
        });
        Ok(Reiser {
            dev,
            index: Index::new(items),
            free,
            journal,
            damage,
        })
    }
}

/// Directory tree from the root; returns objectid → path of all directories. `broken`: parts of
/// the tree are lost, so ranges of a file without an item count as lost.
fn walk_dirs(
    objs: &HashMap<Key, Obj>,
    items: &mut Vec<(Entry, Loc)>,
    broken: bool,
    damage: &Damage,
) -> Result<HashMap<Key, String>> {
    let root = objs
        .get(&ROOT_KEY)
        .and_then(|o| o.sds.first())
        .ok_or_else(|| ImageError::corrupt(FMT, "root directory missing"))?;
    if root.0.mode & S_IFMT != S_IFDIR {
        return Err(ImageError::corrupt(FMT, "root is not a directory"));
    }
    let mut dirs = HashMap::from([(ROOT_KEY, String::new())]);
    let mut stack = vec![(ROOT_KEY, String::new(), 0usize)];
    while let Some((key, path, depth)) = stack.pop() {
        let Some(dir) = objs.get(&key) else { continue };
        for (name, child) in &dir.dir {
            let p = join(&path, name);
            let Some((o, (sd, _, _))) = objs.get(child).and_then(|o| o.sds.first().map(|s| (o, s)))
            else {
                damage.note("object missing", || {
                    format!("{p} ({}-{}): no stat data in the tree", child.0, child.1)
                });
                continue;
            };
            match sd.mode & S_IFMT {
                S_IFDIR => {
                    if depth < MAX_DEPTH && !dirs.contains_key(child) {
                        dirs.insert(*child, p.clone());
                        stack.push((*child, p, depth + 1));
                    }
                }
                // A file with an implausible size only costs itself.
                S_IFREG if check_size(sd.size, FMT).is_err() => {
                    damage.note("file skipped", || {
                        format!("{p} (object {}): implausible size {}", child.1, sd.size)
                    });
                }
                S_IFREG => {
                    let runs = runs_of(&o.pieces, sd.size);
                    let lost = lost_ranges(&runs, sd.size, broken, &o.bad);
                    items.push((
                        entry(sd, &p, child.1, None),
                        Loc {
                            runs,
                            size: sd.size,
                            lost,
                        },
                    ));
                    check_count(items.len(), FMT)?;
                }
                _ => {}
            }
        }
    }
    Ok(dirs)
}

/// Reads the block bitmap (bit set = allocated); `None` if it is not readable.
fn read_bitmap(ctx: &Ctx, sb_block: u64, old_layout: bool, bmap_nr: u16) -> Option<Vec<u8>> {
    let per = ctx.bs * 8;
    let n = ctx.blocks.div_ceil(per);
    if bmap_nr != 0 && u64::from(bmap_nr) != n {
        return None;
    }
    let total = usize::try_from(n.checked_mul(ctx.bs)?).ok()?;
    if total > super::util::MAX_META_READ {
        return None;
    }
    let mut out = Vec::with_capacity(total);
    for i in 0..n {
        let blk = if old_layout {
            sb_block + 1 + i
        } else if i == 0 {
            sb_block + 1
        } else {
            i * per
        };
        out.extend_from_slice(&ctx.read_block(blk).ok()?);
    }
    Some(out)
}

/// Free blocks of the bitmap as ranges (journal, superblock and bitmap blocks are allocated in the
/// bitmap). Fully allocated bytes are skipped.
fn free_space(ctx: &Ctx, bitmap: &[u8]) -> Option<FreeSpace> {
    let block = u32::try_from(ctx.bs).ok()?;
    let dev_size = ctx.dev.size();
    let mut ranges: Vec<(u64, u64)> = Vec::new();
    let mut start: Option<u64> = None;
    for (i, &byte) in bitmap.iter().enumerate() {
        let base = i as u64 * 8;
        if base >= ctx.blocks {
            break;
        }
        if byte == 0xFF && start.is_none() {
            continue;
        }
        for bit in 0..8u64 {
            let blk = base + bit;
            let is_free = blk < ctx.blocks && byte & (1 << bit) == 0;
            match (is_free, start) {
                (true, None) => start = Some(blk),
                (false, Some(s)) => {
                    ranges.push((s * ctx.bs, (blk - s) * ctx.bs));
                    start = None;
                }
                _ => {}
            }
        }
    }
    if let Some(s) = start {
        ranges.push((s * ctx.bs, (ctx.blocks.saturating_sub(s)) * ctx.bs));
    }
    Some(FreeSpace::new(block, ranges, dev_size))
}

fn is_used(bitmap: &[u8], blk: u64) -> bool {
    usize::try_from(blk / 8)
        .ok()
        .and_then(|i| bitmap.get(i))
        .is_none_or(|b| b & (1 << (blk % 8)) != 0)
}

/// Searches for old leaf nodes in free blocks and in the journal and returns the files that are
/// missing from the current tree.
fn deleted(
    ctx: &Ctx,
    bitmap: &[u8],
    journal: Option<(u64, u64)>,
    live: &HashMap<Key, Obj>,
    dirs: &HashMap<Key, String>,
    items: &mut Vec<(Entry, Loc)>,
    damage: &Damage,
) -> Result<()> {
    let mut objs: HashMap<Key, Obj> = HashMap::new();
    let bs = ctx.bs as usize;
    // Ranges (start, length, journal?) to search.
    let mut ranges: Vec<(u64, u64, bool)> = Vec::new();
    if let Some((first, len)) = journal
        && first > 0
        && first < ctx.blocks
    {
        ranges.push((
            first,
            len.min(MAX_JOURNAL_SCAN).min(ctx.blocks - first),
            true,
        ));
    }
    let mut free = 0u64;
    let mut blk = 0u64;
    while blk < ctx.blocks && free < MAX_FREE_SCAN {
        if is_used(bitmap, blk) {
            blk += 1;
            continue;
        }
        let start = blk;
        while blk < ctx.blocks
            && blk - start < SCAN_CHUNK
            && free < MAX_FREE_SCAN
            && !is_used(bitmap, blk)
        {
            blk += 1;
            free += 1;
        }
        ranges.push((start, blk - start, false));
    }
    let seqs = journal_seqs(ctx, journal);
    for (start, len, journal) in ranges {
        let mut done = 0;
        while done < len {
            let n = (len - done).min(SCAN_CHUNK);
            let first = start + done;
            done += n;
            let Ok(buf) = read_vec(ctx.dev.as_ref(), first * ctx.bs, (n * ctx.bs) as usize, FMT)
            else {
                continue;
            };
            for (k, b) in buf.chunks_exact(bs).enumerate() {
                if ctx.leaf_ok(b, true) {
                    let blk = first + k as u64;
                    let seq = journal.then(|| seqs.get(&blk).copied().unwrap_or(0));
                    ctx.parse_leaf(b, blk, seq, &mut objs, damage)?;
                }
            }
        }
    }
    // Names: target → (parent directory, name), the first find applies.
    let mut names: HashMap<Key, (Key, &str)> = HashMap::new();
    for (k, o) in &objs {
        for (name, child) in &o.dir {
            names.entry(*child).or_insert((*k, name.as_str()));
        }
    }
    let mut taken: HashSet<String> = HashSet::new();
    let sorted: BTreeMap<&Key, &Obj> = objs.iter().filter(|(k, _)| !live.contains_key(k)).collect();
    let mut count = 0usize;
    for (key, o) in sorted {
        if count >= MAX_DELETED {
            break;
        }
        // Newest stat data of a regular file: highest ctime, on a tie the youngest
        // journal transaction.
        let Some(&(sd, src, seq)) = o
            .sds
            .iter()
            .filter(|s| s.0.mode & S_IFMT == S_IFREG)
            .max_by_key(|s| (s.0.ctime, s.2))
        else {
            continue;
        };
        if sd.size == 0 || check_size(sd.size, FMT).is_err() {
            continue;
        }
        // Pieces from the same block first (with equal offsets the first wins).
        let mut pieces: Vec<Piece> = o.pieces.iter().filter(|p| p.src == src).copied().collect();
        pieces.extend(o.pieces.iter().filter(|p| p.src != src).copied());
        let runs = runs_of(&pieces, sd.size);
        // Indirect blocks must be free (otherwise they belong to other files today).
        let reused = pieces.iter().filter(|p| p.indirect).any(|p| {
            p.run.phys.is_some_and(|ph| {
                let b0 = ph / ctx.bs;
                let n = p.run.len.div_ceil(ctx.bs).min(sd.size.div_ceil(ctx.bs));
                (b0..b0.saturating_add(n)).any(|b| is_used(bitmap, b))
            })
        });
        if reused || allocated_bytes(&runs) == 0 {
            continue;
        }
        let fallback = format!("{}-{}", key.0, key.1);
        let path = name_of(*key, &names, dirs).unwrap_or_else(|| fallback.clone());
        let state = if seq.is_some() { "journal" } else { "unalloc" };
        // Same path more than once: the key goes into the state (`[deleted]/unalloc#1-5/…`),
        // the path stays.
        let mut disc = None;
        if !taken.insert(path.clone()) {
            if !taken.insert(format!("{path}{}{fallback}", crate::STATE_DISC)) {
                continue;
            }
            disc = Some(fallback);
        }
        // Holes are stored as zero pointers: a range without a piece was not found.
        let lost = lost_ranges(&runs, sd.size, true, &[]);
        items.push((
            entry(&sd, &path, key.1, Some((state, disc.as_deref()))),
            Loc {
                runs,
                size: sd.size,
                lost,
            },
        ));
        count += 1;
    }
    Ok(())
}

/// Transaction numbers of the journal blocks from the descriptor blocks (magic `ReIsErLB` at the
/// end of the block; the `j_len` logged blocks follow in a ring).
fn journal_seqs(ctx: &Ctx, journal: Option<(u64, u64)>) -> HashMap<u64, u32> {
    let mut out = HashMap::new();
    let Some((first, len)) = journal else {
        return out;
    };
    // Without the header block at the end.
    let size = len.saturating_sub(1).min(MAX_JOURNAL_SCAN);
    if first == 0 || first.saturating_add(size) > ctx.blocks || size == 0 {
        return out;
    }
    let bs = ctx.bs as usize;
    for i in 0..size {
        let Ok(b) = ctx.read_block(first + i) else {
            continue;
        };
        if sub(&b, bs - 12, 8) != b"ReIsErLB" {
            continue;
        }
        let trans = le32(&b, 0);
        let n = u64::from(le32(&b, 4)).min(size);
        for k in 0..n {
            let blk = first + (i + 1 + k) % size;
            let e = out.entry(blk).or_insert(trans);
            *e = (*e).max(trans);
        }
    }
    out
}

/// Path of a deleted object from the directory entries found.
fn name_of(
    key: Key,
    names: &HashMap<Key, (Key, &str)>,
    dirs: &HashMap<Key, String>,
) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    let mut cur = key;
    for _ in 0..32 {
        if let Some(p) = dirs.get(&cur) {
            let mut path = p.clone();
            for n in parts.iter().rev() {
                path = join(&path, n);
            }
            return Some(path);
        }
        let (parent, name) = names.get(&cur)?;
        parts.push(*name);
        cur = *parent;
    }
    None
}

impl FileSystem for Reiser {
    fn kind(&self) -> &'static str {
        FMT
    }

    fn entries(&self) -> &[Entry] {
        &self.index.entries
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        let l = self.index.get(path)?;
        let r = RunReader::new(self.dev.clone(), l.runs.clone(), l.size);
        Ok(with_lost(Box::new(r), FMT, l.lost.clone()))
    }

    fn allocated(&self, path: &str) -> Option<u64> {
        Some(allocated_bytes(&self.index.get(path).ok()?.runs))
    }

    /// First data area; `None` if it lies in the journal (tail of a deleted file in
    /// a leaf copy of the journal: allocated blocks).
    fn data_offset(&self, path: &str) -> Option<u64> {
        let off = self
            .index
            .get(path)
            .ok()?
            .runs
            .iter()
            .find_map(|r| r.phys)?;
        self.journal
            .is_none_or(|(start, end)| off < start || off >= end)
            .then_some(off)
    }

    fn unallocated(&self) -> Option<FreeSpace> {
        self.free.clone()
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

    const BS: usize = 4096;

    /// Device with 64 blocks and superblock (root `root`, height 2).
    fn image(root: u32) -> Vec<u8> {
        let mut d = vec![0u8; 64 * BS];
        let sb = &mut d[SB_OFF..SB_OFF + SB_LEN];
        sb[0..4].copy_from_slice(&64u32.to_le_bytes());
        sb[8..12].copy_from_slice(&root.to_le_bytes());
        sb[44..46].copy_from_slice(&(BS as u16).to_le_bytes());
        sb[52..62].copy_from_slice(b"ReIsEr2Fs\0");
        sb[68..70].copy_from_slice(&2u16.to_le_bytes());
        d
    }

    fn open(d: Vec<u8>) -> Result<Option<Box<dyn FileSystem>>> {
        let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(d));
        let mut head = vec![0u8; super::super::HEAD_LEN.min(dev.size() as usize)];
        dev.read_exact_at(0, &mut head).unwrap();
        probe(&dev, &head)
    }

    #[test]
    fn no_magic_is_none() {
        assert!(open(vec![0u8; 128 * 1024]).unwrap().is_none());
    }

    #[test]
    fn internal_cycle_is_an_error() {
        // Block 20: internal node (level 2) with one child that points to itself.
        let mut d = image(20);
        let b = &mut d[20 * BS..21 * BS];
        b[0..2].copy_from_slice(&2u16.to_le_bytes());
        b[2..4].copy_from_slice(&1u16.to_le_bytes());
        let dc = BLKH + KEY;
        b[dc..dc + 4].copy_from_slice(&20u32.to_le_bytes());
        b[dc + 8..dc + 12].copy_from_slice(&20u32.to_le_bytes());
        assert!(open(d).is_err());
    }

    #[test]
    fn hostile_root_and_leaf() {
        // Root outside, implausible level, leaf with too many items.
        assert!(open(image(1000)).is_err());
        let mut d = image(20);
        d[20 * BS..20 * BS + 2].copy_from_slice(&900u16.to_le_bytes());
        assert!(open(d).is_err());
        let mut d = image(20);
        d[20 * BS..20 * BS + 2].copy_from_slice(&1u16.to_le_bytes());
        d[20 * BS + 2..20 * BS + 4].copy_from_slice(&999u16.to_le_bytes());
        assert!(open(d).is_err());
        // Empty leaf: root directory missing.
        let mut d = image(20);
        d[20 * BS..20 * BS + 2].copy_from_slice(&1u16.to_le_bytes());
        assert!(open(d).is_err());
        // Random bytes with magic: never panic.
        let mut x = 0x2545_F491_4F6C_DD1Du64;
        for _ in 0..50 {
            let mut d = image(20);
            for v in d[16 * BS..40 * BS].iter_mut() {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                *v = x as u8;
            }
            d[20 * BS..20 * BS + 2].copy_from_slice(&1u16.to_le_bytes());
            let _ = open(d);
        }
    }

    #[test]
    fn dir_entries_are_bounded() {
        // Two heads, names descending; the second points behind the first → abort.
        let mut body = vec![0u8; 2 * DEH + 8];
        body[12..14].copy_from_slice(&(2 * DEH as u16).to_le_bytes());
        body[14..16].copy_from_slice(&DEH_VISIBLE.to_le_bytes());
        body[2 * DEH..2 * DEH + 3].copy_from_slice(b"abc");
        body[DEH + 12..DEH + 14].copy_from_slice(&40u16.to_le_bytes());
        body[DEH + 14..DEH + 16].copy_from_slice(&DEH_VISIBLE.to_le_bytes());
        let (e, broken) = dir_entries(&body, 2);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].0, "abc");
        assert_eq!(
            broken.as_deref(),
            Some("name of entry 2 of 2 at an invalid position")
        );
        assert_eq!(dir_entries(&body, 1).1, None);
        for (b, n) in [(&body[..], 1000), (&[][..], 1)] {
            let (e, broken) = dir_entries(b, n);
            assert!(e.is_empty() && broken.is_some());
        }
    }

    #[test]
    fn lost_ranges_are_told_from_holes() {
        let run = |logical, len, phys| Run { logical, len, phys };
        // Data, hole, then nothing up to 100.
        let runs = [
            run(0, 10, Some(500)),
            run(20, 10, None),
            run(60, 10, Some(700)),
        ];
        assert_eq!(lost_ranges(&runs, 100, false, &[]), []);
        assert_eq!(
            lost_ranges(&runs, 100, true, &[]),
            [(10, 10), (30, 30), (70, 30)]
        );
        // Only what a bad pointer covers, and not where another piece has the data.
        let bad = [(80, 10), (0, 15), (35, 5), (38, 4)];
        assert_eq!(
            lost_ranges(&runs, 100, false, &bad),
            [(10, 5), (35, 7), (80, 10)]
        );
    }

    #[test]
    fn strict_leaf_rejects_garbage() {
        let ctx = Ctx {
            dev: Arc::new(MemDevice(vec![0u8; BS])),
            bs: BS as u64,
            blocks: 1,
            lost: Cell::new(false),
        };
        let mut b = vec![0u8; BS];
        b[0..2].copy_from_slice(&1u16.to_le_bytes());
        assert!(!ctx.leaf_ok(&b, true));
        // One stat data item (v2, 44 bytes) at the end of the block, free space correct.
        b[2..4].copy_from_slice(&1u16.to_le_bytes());
        let loc = BS - 44;
        b[4..6].copy_from_slice(&((loc - BLKH - IH) as u16).to_le_bytes());
        let ih = &mut b[BLKH..BLKH + IH];
        ih[0..4].copy_from_slice(&5u32.to_le_bytes());
        ih[4..8].copy_from_slice(&7u32.to_le_bytes());
        ih[18..20].copy_from_slice(&44u16.to_le_bytes());
        ih[20..22].copy_from_slice(&(loc as u16).to_le_bytes());
        ih[22..24].copy_from_slice(&1u16.to_le_bytes());
        assert!(ctx.leaf_ok(&b, true));
        b[4] ^= 1;
        assert!(!ctx.leaf_ok(&b, true));
    }
}
