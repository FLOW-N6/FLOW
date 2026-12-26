//! Thin provisioning (dm-thin): metadata LV with superblock in block 0 and B-trees of
//! 4 KiB nodes (little endian). Top level: key = thin device ID, value = root of the
//! device tree; inside it key = virtual block, value = `(data block << 24) | time`.
//! Format knowledge: kernel documentation `Documentation/admin-guide/device-mapper/thin-provisioning.rst`
//! and the public description of the persistent-data structures (thin-provisioning-tools).
//!
//! A damaged node only costs the virtual blocks below it. They are returned as lost, so that
//! they are not mistaken for blocks never written (which read as zeros).

use crate::fs::util::{le32, le64};
use crate::{BlockDevice, ImageError, Result};
use std::collections::HashSet;

const BLOCK: usize = 4096;
const MAGIC: u64 = 27_022_010;
const INTERNAL: u32 = 1;
const LEAF: u32 = 2;
const MAX_TREE_DEPTH: usize = 16;

/// Data block size (sectors) and mappings (virtual block, data block), sorted.
pub(crate) struct ThinMap {
    pub block_sectors: u64,
    pub mappings: Vec<(u64, u64)>,
    /// Virtual blocks (from, to) whose mapping could not be read, ascending.
    pub lost: Vec<(u64, u64)>,
}

/// Leaf entries below a node and the key ranges (from, to) of unreadable subtrees.
#[derive(Default)]
struct Found {
    entries: Vec<(u64, u64)>,
    lost: Vec<(u64, u64)>,
    /// Why the first of them was lost.
    why: Option<ImageError>,
}

fn corrupt(d: impl Into<String>) -> ImageError {
    ImageError::corrupt("lvm2-thin", d)
}

fn read_block(meta: &dyn BlockDevice, nr: u64) -> Result<Vec<u8>> {
    let off = nr
        .checked_mul(BLOCK as u64)
        .ok_or_else(|| corrupt("block number too large"))?;
    if off.saturating_add(BLOCK as u64) > meta.size() {
        return Err(corrupt(format!("metadata block {nr} out of range")));
    }
    let mut b = vec![0u8; BLOCK];
    meta.read_exact_at(off, &mut b)?;
    Ok(b)
}

/// Reads the mappings of thin device `dev_id`. `limit` caps their number.
pub(crate) fn read(meta: &dyn BlockDevice, dev_id: u64, limit: usize) -> Result<ThinMap> {
    let sb = read_block(meta, 0)?;
    if le64(&sb, 32) != MAGIC {
        return Err(corrupt("superblock magic missing"));
    }
    let mapping_root = le64(&sb, 320);
    let block_sectors = u64::from(le32(&sb, 336));
    if block_sectors == 0 {
        return Err(corrupt("data block size 0"));
    }
    let mut seen = HashSet::new();
    let mut top = Found::default();
    let all = (0, u64::MAX);
    let want = Some(dev_id);
    walk(
        meta,
        mapping_root,
        0,
        &mut seen,
        &mut top,
        1 << 20,
        want,
        all,
    )?;
    let Some(&(_, root)) = top.entries.iter().find(|(k, _)| *k == dev_id) else {
        // Only subtrees that could hold the device were visited.
        if let Some(e) = top.why {
            return Err(e);
        }
        return Ok(ThinMap {
            block_sectors,
            mappings: Vec::new(),
            lost: Vec::new(),
        });
    };
    let mut found = Found::default();
    walk(meta, root, 0, &mut seen, &mut found, limit, None, all)?;
    let entries = found.entries.into_iter();
    let mut mappings: Vec<(u64, u64)> = entries.map(|(k, v)| (k, v >> 24)).collect();
    mappings.sort_unstable();
    mappings.dedup_by_key(|m| m.0);
    found.lost.sort_unstable();
    Ok(ThinMap {
        block_sectors,
        mappings,
        lost: found.lost,
    })
}

/// Collects (key, value) of all leaves under `nr`, which holds the keys `lo..hi`. Values are 64
/// bits; `want` restricts the search at the top level to one key. An error means that `nr`
/// itself is unusable (or `limit` is reached); unusable subtrees end up in `out.lost`.
#[allow(clippy::too_many_arguments)]
fn walk(
    meta: &dyn BlockDevice,
    nr: u64,
    depth: usize,
    seen: &mut HashSet<u64>,
    out: &mut Found,
    limit: usize,
    want: Option<u64>,
    (lo, hi): (u64, u64),
) -> Result<()> {
    if depth > MAX_TREE_DEPTH {
        return Err(corrupt("B-tree too deep"));
    }
    if !seen.insert(nr) {
        return Err(corrupt(format!("cycle in B-tree at block {nr}")));
    }
    let b = read_block(meta, nr)?;
    let flags = le32(&b, 4);
    let n = le32(&b, 16) as usize;
    let max = le32(&b, 20) as usize;
    let vsize = le32(&b, 24) as usize;
    if le64(&b, 8) != nr || n > max || vsize != 8 || 32 + max * 16 > BLOCK {
        return Err(corrupt(format!("invalid B-tree node {nr}")));
    }
    let key = |i: usize| le64(&b, 32 + 8 * i);
    let val = |i: usize| le64(&b, 32 + 8 * max + 8 * i);
    if (1..n).any(|i| key(i - 1) >= key(i)) {
        return Err(corrupt(format!("keys of B-tree node {nr} not ascending")));
    }
    if flags & LEAF != 0 {
        for i in 0..n {
            if want.is_none_or(|w| w == key(i)) {
                if out.entries.len() >= limit {
                    return Err(corrupt("too many thin mappings"));
                }
                out.entries.push((key(i), val(i)));
            }
        }
    } else if flags & INTERNAL != 0 {
        for i in 0..n {
            // Child i covers keys from key(i) up to before key(i+1).
            if let Some(w) = want
                && (key(i) > w || (i + 1 < n && key(i + 1) <= w))
            {
                continue;
            }
            let from = if i == 0 { lo } else { key(i).max(lo) };
            let to = if i + 1 < n { key(i + 1).min(hi) } else { hi };
            if let Err(e) = walk(meta, val(i), depth + 1, seen, out, limit, want, (from, to)) {
                if out.entries.len() >= limit {
                    return Err(e);
                }
                if from < to {
                    out.lost.push((from, to));
                }
                out.why.get_or_insert(e);
            }
        }
    } else {
        return Err(corrupt(format!("node {nr} without type")));
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) mod tests {
    use super::*;
    use crate::MemDevice;

    fn node(nr: u64, leaf: bool, entries: &[(u64, u64)]) -> Vec<u8> {
        let mut b = vec![0u8; BLOCK];
        let max = 252usize;
        b[4..8].copy_from_slice(&(if leaf { LEAF } else { INTERNAL }).to_le_bytes());
        b[8..16].copy_from_slice(&nr.to_le_bytes());
        b[16..20].copy_from_slice(&(entries.len() as u32).to_le_bytes());
        b[20..24].copy_from_slice(&(max as u32).to_le_bytes());
        b[24..28].copy_from_slice(&8u32.to_le_bytes());
        for (i, (k, v)) in entries.iter().enumerate() {
            b[32 + 8 * i..40 + 8 * i].copy_from_slice(&k.to_le_bytes());
            b[32 + 8 * max + 8 * i..40 + 8 * max + 8 * i].copy_from_slice(&v.to_le_bytes());
        }
        b
    }

    /// Metadata with device 1: virtual blocks 0→5, 2→6 (via an inner node).
    pub(crate) fn sample(block_sectors: u32) -> Vec<u8> {
        let mut m = vec![0u8; BLOCK * 5];
        m[32..40].copy_from_slice(&MAGIC.to_le_bytes());
        m[320..328].copy_from_slice(&1u64.to_le_bytes());
        m[336..340].copy_from_slice(&block_sectors.to_le_bytes());
        m[BLOCK..2 * BLOCK].copy_from_slice(&node(1, true, &[(1, 2)]));
        m[2 * BLOCK..3 * BLOCK].copy_from_slice(&node(2, false, &[(0, 3), (2, 4)]));
        m[3 * BLOCK..4 * BLOCK].copy_from_slice(&node(3, true, &[(0, 5 << 24 | 7)]));
        m[4 * BLOCK..5 * BLOCK].copy_from_slice(&node(4, true, &[(2, 6 << 24)]));
        m
    }

    #[test]
    fn reads_two_level_tree() {
        let m = read(&MemDevice(sample(128)), 1, 100).unwrap();
        assert_eq!(m.block_sectors, 128);
        assert_eq!(m.mappings, vec![(0, 5), (2, 6)]);
        assert_eq!(m.lost, []);
        assert!(
            read(&MemDevice(sample(128)), 9, 100)
                .unwrap()
                .mappings
                .is_empty()
        );
    }

    #[test]
    fn cycle_and_garbage() {
        let mut m = sample(128);
        // Leaf 4 becomes an inner node pointing to block 2.
        m[4 * BLOCK..5 * BLOCK].copy_from_slice(&node(4, false, &[(2, 2)]));
        let got = read(&MemDevice(m), 1, 100).unwrap();
        assert_eq!(got.mappings, [(0, 5)]);
        assert_eq!(got.lost, [(2, u64::MAX)]);
        // Unreadable first leaf; unreadable root of the device or of the top level.
        let mut m = sample(128);
        m[3 * BLOCK..4 * BLOCK].fill(0);
        let got = read(&MemDevice(m), 1, 100).unwrap();
        assert_eq!((got.mappings, got.lost), (vec![(2, 6)], vec![(0, 2)]));
        for block in [1, 2] {
            let mut m = sample(128);
            m[block * BLOCK..(block + 1) * BLOCK].fill(0);
            assert!(read(&MemDevice(m), 1, 100).is_err());
        }
        let s = sample(128);
        for cut in (0..s.len()).step_by(1001) {
            let _ = read(&MemDevice(s[..cut].to_vec()), 1, 100);
        }
        let mut s = sample(128);
        for i in (0..s.len()).step_by(37) {
            s[i] ^= 0x5A;
            let _ = read(&MemDevice(s.clone()), 1, 100);
        }
    }
}
