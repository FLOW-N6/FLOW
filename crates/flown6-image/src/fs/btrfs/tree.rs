//! btrfs: chunk mapping (logical → physical) and B-tree walk with header check.

use super::FMT;
use crate::fs::util::{le16, le32, le64, read_vec, sub, u8_at};
use crate::{BlockDevice, ImageError, Result};
use std::collections::HashSet;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Length of the node header (`btrfs_header`).
pub(super) const HDR: usize = 0x65;
/// Leaf item: key (17) + offset (4) + size (4).
const LEAF_ITEM: usize = 25;
/// Pointer in an inner node: key (17) + bytenr (8) + generation (8).
const KEY_PTR: usize = 33;
/// Highest tree level (`BTRFS_MAX_LEVEL` = 8).
const MAX_LEVEL: u8 = 7;
/// Maximum number of nodes per tree walk (protection against bloated or cyclic trees).
pub(super) const MAX_NODES: u64 = 1 << 24;

pub(super) const CHUNK_ITEM: u8 = 228;

const BG_RAID0: u64 = 0x8;
const BG_RAID1: u64 = 0x10;
const BG_DUP: u64 = 0x20;
const BG_RAID10: u64 = 0x40;
const BG_RAID5: u64 = 0x80;
const BG_RAID6: u64 = 0x100;
const BG_RAID1C3: u64 = 0x200;
const BG_RAID1C4: u64 = 0x400;
const PROFILES: u64 =
    BG_RAID0 | BG_RAID1 | BG_DUP | BG_RAID10 | BG_RAID5 | BG_RAID6 | BG_RAID1C3 | BG_RAID1C4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct Key {
    pub obj: u64,
    pub ty: u8,
    pub off: u64,
}

impl Key {
    pub const MIN: Key = Key {
        obj: 0,
        ty: 0,
        off: 0,
    };
    pub const MAX: Key = Key {
        obj: u64::MAX,
        ty: u8::MAX,
        off: u64::MAX,
    };

    pub fn at(b: &[u8], o: usize) -> Key {
        Key {
            obj: le64(b, o),
            ty: u8_at(b, o.saturating_add(8)),
            off: le64(b, o.saturating_add(9)),
        }
    }
}

/// Root of a tree: logical address, level, expected generation (0 = unknown) and the
/// highest permitted generation of all nodes (old states: generation of the backup root).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Tree {
    pub bytenr: u64,
    pub level: u8,
    pub generation: u64,
    pub max_gen: u64,
}

impl Chunk {
    /// Every stripe is a complete, contiguous copy (SINGLE, DUP, RAID1*).
    pub fn mirrored(&self) -> bool {
        self.flags & (BG_RAID0 | BG_RAID10 | BG_RAID5 | BG_RAID6) == 0
    }

    /// Length of a stripe on the device; `None` for inconsistent geometry.
    pub fn stripe_bytes(&self) -> Option<u64> {
        let n = self.stripes.len() as u64;
        let data = if self.mirrored() {
            1
        } else if self.flags & BG_RAID0 != 0 {
            n
        } else if self.flags & BG_RAID10 != 0 {
            n.checked_div(self.sub_stripes.max(1))?
        } else if self.flags & BG_RAID5 != 0 {
            n.checked_sub(1)?
        } else {
            n.checked_sub(2)?
        };
        (data > 0).then(|| self.length.div_ceil(data))
    }
}

#[derive(Debug, Clone)]
pub(super) struct Chunk {
    pub logical: u64,
    pub length: u64,
    pub stripe_len: u64,
    pub flags: u64,
    pub sub_stripes: u64,
    /// (devid, physical offset)
    pub stripes: Vec<(u64, u64)>,
}

/// Reads a chunk item (`btrfs_chunk`) at `b[o..]`; `logical` from the key.
/// Returns the item and its length.
pub(super) fn parse_chunk(b: &[u8], o: usize, logical: u64) -> Result<(Chunk, usize)> {
    let fixed = sub(b, o, 48);
    if fixed.len() < 48 {
        return Err(ImageError::corrupt(FMT, "chunk item truncated"));
    }
    let length = le64(fixed, 0);
    let stripe_len = le64(fixed, 16);
    let flags = le64(fixed, 24);
    let num = le16(fixed, 44) as usize;
    let sub_stripes = le16(fixed, 46) as u64;
    let len = 48 + 32 * num;
    let all = sub(b, o, len);
    if num == 0 || all.len() < len {
        return Err(ImageError::corrupt(FMT, "chunk item without stripes"));
    }
    if length == 0
        || logical.checked_add(length).is_none()
        || !stripe_len.is_power_of_two()
        || !(512..=1 << 30).contains(&stripe_len)
    {
        return Err(ImageError::corrupt(
            FMT,
            format!("invalid chunk at {logical}"),
        ));
    }
    let stripes = (0..num)
        .map(|i| (le64(all, 48 + 32 * i), le64(all, 56 + 32 * i)))
        .collect();
    Ok((
        Chunk {
            logical,
            length,
            stripe_len,
            flags,
            sub_stripes,
            stripes,
        },
        len,
    ))
}

/// Device plus chunk table and header data for the node check.
pub(super) struct Geo {
    pub dev: Arc<dyn BlockDevice>,
    pub chunks: Vec<Chunk>,
    pub nodesize: usize,
    pub fsid: [u8; 16],
    pub devid: u64,
    /// Single-device file system: all stripes count as local.
    pub single_dev: bool,
    /// Skipped subtrees and leaf items (broken, cycle, multiple reference): the rest
    /// of the tree is still read; appears in `warnings()`.
    pub skipped: AtomicU64,
}

impl Geo {
    /// Sets the chunk table (sorted, overlaps discarded).
    pub fn set_chunks(&mut self, mut chunks: Vec<Chunk>) {
        chunks.sort_by_key(|c| c.logical);
        let mut out: Vec<Chunk> = Vec::with_capacity(chunks.len());
        for c in chunks {
            if let Some(last) = out.last()
                && last.logical.saturating_add(last.length) > c.logical
            {
                continue;
            }
            out.push(c);
        }
        self.chunks = out;
    }

    pub fn local(&self, devid: u64) -> bool {
        self.single_dev || devid == self.devid
    }

    /// Can every chunk be read with this device alone? (multi-device check)
    pub fn chunk_local(&self, c: &Chunk) -> bool {
        let n = c.stripes.len() as u64;
        let mut o = 0u64;
        // Map every stripe position of a full stripe set once.
        let rounds = n.saturating_mul(n).clamp(1, 4096);
        for _ in 0..rounds {
            if o >= c.length {
                break;
            }
            if self
                .map_chunk(c, o)
                .map(|(p, _)| p.is_empty())
                .unwrap_or(true)
            {
                return false;
            }
            o = o.saturating_add(c.stripe_len);
        }
        true
    }

    /// Maps `logical`: possible physical addresses (copies) and the length that is
    /// contiguous from there.
    pub fn map(&self, logical: u64) -> Result<(Vec<u64>, u64)> {
        let i = self.chunks.partition_point(|c| c.logical <= logical);
        let c = i
            .checked_sub(1)
            .and_then(|i| self.chunks.get(i))
            .filter(|c| logical - c.logical < c.length)
            .ok_or_else(|| {
                ImageError::corrupt(FMT, format!("logical address {logical} without chunk"))
            })?;
        let (p, len) = self.map_chunk(c, logical - c.logical)?;
        if p.is_empty() {
            return Err(ImageError::Unsupported(format!(
                "btrfs: logical address {logical} lies on another device \
                 (multiple devices are not supported)"
            )));
        }
        Ok((p, len))
    }

    fn map_chunk(&self, c: &Chunk, o: u64) -> Result<(Vec<u64>, u64)> {
        let profile = c.flags & PROFILES;
        if profile.count_ones() > 1 {
            return Err(ImageError::Unsupported(format!(
                "btrfs: unknown chunk profile {:#x}",
                c.flags
            )));
        }
        let sl = c.stripe_len;
        let n = c.stripes.len() as u64;
        let snr = o / sl;
        let within = o % sl;
        let rest = c.length - o;
        let at = |idx: u64, row: u64| -> Option<u64> {
            let &(dev, off) = c.stripes.get(usize::try_from(idx).ok()?)?;
            if !self.local(dev) {
                return None;
            }
            off.checked_add(row.checked_mul(sl)?)?.checked_add(within)
        };
        let (phys, len): (Vec<u64>, u64) = match profile {
            0 | BG_DUP | BG_RAID1 | BG_RAID1C3 | BG_RAID1C4 => {
                let v = c
                    .stripes
                    .iter()
                    .filter(|(d, _)| self.local(*d))
                    .filter_map(|(_, off)| off.checked_add(o))
                    .collect();
                (v, rest)
            }
            BG_RAID0 => (
                at(snr % n, snr / n).into_iter().collect(),
                (sl - within).min(rest),
            ),
            BG_RAID10 => {
                let s = c.sub_stripes.max(1);
                let factor = (n / s).max(1);
                let first = (snr % factor) * s;
                let row = snr / factor;
                let v = (first..first.saturating_add(s).min(n))
                    .filter_map(|i| at(i, row))
                    .collect();
                (v, (sl - within).min(rest))
            }
            _ => {
                // RAID5/6: data stripes rotate by one position per full stripe set.
                let parity = if profile == BG_RAID5 { 1 } else { 2 };
                let data = n.checked_sub(parity).filter(|&d| d > 0).ok_or_else(|| {
                    ImageError::corrupt(FMT, "RAID5/6 chunk with too few stripes")
                })?;
                let row = snr / data;
                let idx = (snr % data + row) % n;
                (at(idx, row).into_iter().collect(), (sl - within).min(rest))
            }
        };
        Ok((phys, len))
    }

    /// Reads from the logical address at most up to the end of the contiguous range.
    pub fn read_logical(&self, logical: u64, buf: &mut [u8]) -> io::Result<usize> {
        let (phys, len) = self.map(logical).map_err(io::Error::other)?;
        let n = buf.len().min(usize::try_from(len).unwrap_or(usize::MAX));
        let p = phys
            .first()
            .copied()
            .ok_or_else(|| io::Error::other("btrfs: no copy"))?;
        let got = self.dev.read_at(p, &mut buf[..n])?;
        if got == 0 && n > 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "data block outside the device",
            ));
        }
        Ok(got)
    }

    /// Reads exactly `len` bytes from `logical` (across chunk/stripe boundaries).
    pub fn read_logical_vec(&self, logical: u64, len: usize) -> Result<Vec<u8>> {
        crate::fs::util::check_size(len as u64, FMT)?;
        if len > crate::fs::util::MAX_META_READ {
            return Err(ImageError::corrupt(FMT, "range too large"));
        }
        let mut out = vec![0u8; len];
        let mut done = 0;
        while done < len {
            let pos = logical
                .checked_add(done as u64)
                .ok_or_else(|| ImageError::corrupt(FMT, "address overflow"))?;
            let n = self.read_logical(pos, &mut out[done..])?;
            done += n;
        }
        Ok(out)
    }

    /// Reads a node and checks the header (bytenr, fsid, level, generation, count).
    /// With DUP/RAID1 the next copy is tried if one does not match.
    pub fn read_node(
        &self,
        logical: u64,
        level: u8,
        generation: u64,
        max_gen: u64,
    ) -> Result<Vec<u8>> {
        let (phys, len) = self.map(logical)?;
        if len < self.nodesize as u64 {
            return Err(ImageError::corrupt(FMT, "node across chunk boundary"));
        }
        let mut err = ImageError::corrupt(FMT, "node not readable");
        for p in phys {
            match read_vec(self.dev.as_ref(), p, self.nodesize, FMT).and_then(|b| {
                self.check_header(&b, logical, level, generation, max_gen)
                    .map(|_| b)
            }) {
                Ok(b) => return Ok(b),
                Err(e) => err = e,
            }
        }
        Err(err)
    }

    fn check_header(
        &self,
        b: &[u8],
        logical: u64,
        level: u8,
        generation: u64,
        max_gen: u64,
    ) -> Result<()> {
        let bad = |what: &str| Err(ImageError::corrupt(FMT, format!("node {logical}: {what}")));
        if le64(b, 0x30) != logical {
            return bad("bytenr does not match");
        }
        if sub(b, 0x20, 16) != self.fsid {
            return bad("fsid does not match");
        }
        let g = le64(b, 0x50);
        if (generation != 0 && g != generation) || g > max_gen {
            return bad("generation does not match");
        }
        if u8_at(b, 0x64) != level || level > MAX_LEVEL {
            return bad("level does not match");
        }
        let n = le32(b, 0x60) as usize;
        let per = if level == 0 { LEAF_ITEM } else { KEY_PTR };
        if n.saturating_mul(per).saturating_add(HDR) > b.len() {
            return bad("too many entries");
        }
        Ok(())
    }

    /// Walks all leaf items with keys in `min..=max` (in key order).
    /// `budget` limits the number of nodes read across several walks.
    pub fn walk(
        &self,
        tree: Tree,
        min: Key,
        max: Key,
        budget: &mut u64,
        f: &mut dyn FnMut(Key, &[u8]) -> Result<()>,
    ) -> Result<()> {
        self.walk_filtered(tree, min, max, budget, &mut |_| true, f)
    }

    /// Like [`Geo::walk`]; `visit(bytenr)` decides before reading whether a node (with its
    /// subtree) is visited, and can record the visited nodes.
    pub fn walk_filtered(
        &self,
        tree: Tree,
        min: Key,
        max: Key,
        budget: &mut u64,
        visit: &mut dyn FnMut(u64) -> bool,
        f: &mut dyn FnMut(Key, &[u8]) -> Result<()>,
    ) -> Result<()> {
        let mut stack = vec![(tree.bytenr, tree.level, tree.generation)];
        let mut seen = HashSet::new();
        let skip = || {
            crate::fs::util::mapping_lost();
            self.skipped.fetch_add(1, Ordering::Relaxed)
        };
        while let Some((bytenr, level, generation)) = stack.pop() {
            let root = seen.is_empty();
            if !seen.insert(bytenr) {
                // Cycle or multiple reference: read the subtree only once.
                skip();
                continue;
            }
            if !visit(bytenr) {
                continue;
            }
            *budget = budget
                .checked_sub(1)
                .ok_or_else(|| ImageError::corrupt(FMT, "too many tree nodes"))?;
            // A broken subtree only costs its entries; only the root is mandatory.
            let node = match self.read_node(bytenr, level, generation, tree.max_gen) {
                Ok(n) => n,
                Err(e) if root => return Err(e),
                Err(_) => {
                    skip();
                    continue;
                }
            };
            let n = le32(&node, 0x60) as usize;
            if level == 0 {
                for i in 0..n {
                    let o = HDR + i * LEAF_ITEM;
                    let key = Key::at(&node, o);
                    if key < min {
                        continue;
                    }
                    if key > max {
                        break;
                    }
                    let off = le32(&node, o + 17) as usize;
                    let size = le32(&node, o + 21) as usize;
                    let data = sub(&node, HDR.saturating_add(off), size);
                    if data.len() != size {
                        // Leaf item outside the node.
                        skip();
                        continue;
                    }
                    f(key, data)?;
                }
            } else {
                let mut children = Vec::new();
                for i in 0..n {
                    let o = HDR + i * KEY_PTR;
                    let key = Key::at(&node, o);
                    if key > max {
                        break;
                    }
                    if i + 1 < n && Key::at(&node, o + KEY_PTR) <= min {
                        continue;
                    }
                    children.push((le64(&node, o + 17), level - 1, le64(&node, o + 25)));
                }
                stack.extend(children.into_iter().rev());
            }
        }
        Ok(())
    }
}
