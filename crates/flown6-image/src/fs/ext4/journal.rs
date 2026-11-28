//! jbd2 journal of ext3/ext4 (read-only), following the kernel documentation
//! (Documentation/filesystems/ext4/journal.rst). The journal is a ring buffer: even after a
//! clean unmount it holds older copies of metadata blocks (inode tables, directories, extent
//! leaves) until the space is overwritten. [`Journal::scan`] reads all descriptor blocks –
//! regardless of `s_start`, i.e. also long-completed transactions – and records for each file
//! system block where its copies are.
//!
//! # Revoke blocks
//!
//! A revoke entry in transaction *r* says: the block was freed as a metadata block in *r*;
//! copies from transactions ≤ *r* must no longer be written during replay. Nothing is replayed
//! here – the revoked copies in particular (directory blocks of deleted directories, extent
//! leaves and indirect blocks of deleted files) are the finding. But the entries divide a
//! block's copies into generations: before and after a revoke the block belonged to different
//! owners. [`Journal::copies_at`] therefore only returns copies from the same generation as the
//! state that refers to the block (e.g. the inode copy from transaction *s*), and
//! [`Journal::device_ok`] says whether the block on the device can still belong to that state.
//! This way an allocated directory gets no names from a time when its block belonged to another
//! directory, and an old inode gets no extent leaf of a later owner.
//!
//! # Fast-commit area and external journal
//!
//! With the jbd2 feature `FAST_COMMIT` (or the ext4 feature `fast_commit`) the last
//! `s_num_fc_blks` blocks (0 = 256) are not part of the ring buffer; [`Journal::fast_commit_block`]
//! reads them for [`super::fast_commit`]. With an external journal the journal superblock is not
//! in block 0 but behind the ext superblock of the journal device (`sb_blk`); all block numbers
//! there count from the start of the device.

use super::super::util::{RunReader, be32};
use std::collections::HashMap;

const MAGIC: u32 = 0xC03B_3998;
const BT_DESCRIPTOR: u32 = 1;
const BT_SUPER_V1: u32 = 3;
const BT_SUPER_V2: u32 = 4;
const BT_REVOKE: u32 = 5;

const INCOMPAT_64BIT: u32 = 0x2;
const INCOMPAT_CSUM_V2: u32 = 0x8;
const INCOMPAT_CSUM_V3: u32 = 0x10;
const INCOMPAT_FAST_COMMIT: u32 = 0x20;

const TAG_ESCAPE: u32 = 1;
const TAG_SAME_UUID: u32 = 2;
const TAG_LAST: u32 = 8;

/// At most this many bytes of the journal are scanned.
const MAX_SCAN: u64 = 1 << 30;
/// At most this many copies per block are kept (the newest).
const MAX_COPIES: usize = 16;
/// Blocks per read step.
const CHUNK: u64 = 256;
/// At most this many revoke entries are kept.
const MAX_REVOKES: usize = 1 << 22;
/// Fast-commit blocks when `s_num_fc_blks` is 0.
const DEFAULT_FC_BLOCKS: u64 = 256;
/// At most this many fast-commit blocks are read.
const MAX_FC_BLOCKS: u64 = 1 << 14;
/// Minimum ring buffer size for a fast-commit area to be split off.
const MIN_LOG_BLOCKS: u64 = 1024;
/// "Now" as a transaction number: the state on the device.
pub(super) const NOW: u32 = u32::MAX;

/// A copy of a file system block in the journal.
#[derive(Clone, Copy)]
struct Stored {
    /// Transaction number of the descriptor block.
    seq: u32,
    /// Block number in the journal.
    jblk: u32,
    /// The first four bytes were the journal magic and are zeroed in the journal.
    escaped: bool,
}

pub(super) struct Journal {
    reader: RunReader,
    bs: u64,
    map: HashMap<u64, Vec<Stored>>,
    /// Per file system block the transactions with a revoke entry, ascending.
    revokes: HashMap<u64, Vec<u32>>,
    /// Fast-commit area: first journal block and count.
    fc: Option<(u64, u64)>,
}

/// Size of a descriptor block tag (`journal_tag_bytes` in the kernel documentation): tag3 with
/// `csum_v3` (16 bytes), otherwise the classic tag of 12 bytes plus 2 with `csum_v2`, minus the
/// high block number (4 bytes) without `64bit`.
fn tag_bytes(incompat: u32) -> usize {
    if incompat & INCOMPAT_CSUM_V3 != 0 {
        return 16;
    }
    let mut n = 12;
    if incompat & INCOMPAT_CSUM_V2 != 0 {
        n += 2;
    }
    if incompat & INCOMPAT_64BIT == 0 {
        n -= 4;
    }
    n
}

impl Journal {
    /// Scans the journal (`reader` = content of the journal inode or the external journal
    /// device, journal superblock in block `sb_blk`). `fc`: the file system has the
    /// `fast_commit` feature. `None` if there is no valid journal superblock with block
    /// size `bs`.
    pub(super) fn scan(
        reader: RunReader,
        bs: u64,
        fs_blocks: u64,
        sb_blk: u64,
        fc: bool,
    ) -> Option<Journal> {
        let mut sb = vec![0u8; 1024];
        reader
            .read_exact_at(sb_blk.checked_mul(bs)?, &mut sb)
            .ok()?;
        let kind = be32(&sb, 4);
        if be32(&sb, 0) != MAGIC
            || !(kind == BT_SUPER_V1 || kind == BT_SUPER_V2)
            || u64::from(be32(&sb, 12)) != bs
        {
            return None;
        }
        let incompat = if kind == BT_SUPER_V2 {
            be32(&sb, 40)
        } else {
            0
        };
        let total = u64::from(be32(&sb, 16)).min(reader.size() / bs);
        let first = u64::from(be32(&sb, 20)).max(sb_blk + 1);
        // Fast-commit area: the last blocks, provided the ring buffer stays large enough
        // (same rule as the driver).
        let mut fc_area = None;
        let mut log_end = total;
        if kind == BT_SUPER_V2 && (fc || incompat & INCOMPAT_FAST_COMMIT != 0) {
            let n = match u64::from(be32(&sb, 0x54)) {
                0 => DEFAULT_FC_BLOCKS,
                n => n,
            };
            if total >= n && total - n >= MIN_LOG_BLOCKS {
                log_end = total - n;
                fc_area = Some((log_end, n.min(MAX_FC_BLOCKS)));
            }
        }
        let maxlen = log_end.min(first.saturating_add(MAX_SCAN / bs));
        let v3 = incompat & INCOMPAT_CSUM_V3 != 0;
        let wide = incompat & INCOMPAT_64BIT != 0;
        let tag_len = tag_bytes(incompat);
        let tail = if incompat & (INCOMPAT_CSUM_V2 | INCOMPAT_CSUM_V3) != 0 {
            4
        } else {
            0
        };
        let span = log_end.saturating_sub(first).max(1);
        // Every tag stands for one data block behind its descriptor: more tags than journal
        // blocks only come from garbage that happens to look like a descriptor.
        let mut tags_left = span;
        let mut map: HashMap<u64, Vec<Stored>> = HashMap::new();
        let mut revokes: HashMap<u64, Vec<u32>> = HashMap::new();
        let mut revoke_count = 0usize;
        let mut buf = vec![0u8; (CHUNK * bs) as usize];
        let mut at = first;
        while at < maxlen {
            let n = CHUNK.min(maxlen - at);
            let chunk = &mut buf[..(n * bs) as usize];
            // Unreadable blocks stay zeros (no magic) and drop out; the rest of the
            // chunk counts.
            reader.read_lossy(at * bs, chunk);
            for (k, blk) in chunk.chunks_exact(bs as usize).enumerate() {
                if be32(blk, 0) != MAGIC {
                    continue;
                }
                let here = at + k as u64;
                let seq = be32(blk, 8);
                let limit = bs as usize - tail;
                if be32(blk, 4) == BT_REVOKE {
                    // r_count: used bytes including the 16-byte header.
                    let end = (be32(blk, 12) as usize).min(limit);
                    let step = if wide { 8 } else { 4 };
                    let mut p = 16;
                    while p + step <= end && revoke_count < MAX_REVOKES {
                        let fs_blk = if wide {
                            u64::from(be32(blk, p)) << 32 | u64::from(be32(blk, p + 4))
                        } else {
                            u64::from(be32(blk, p))
                        };
                        if fs_blk == 0 || fs_blk >= fs_blocks {
                            break; // not a real revoke block
                        }
                        revokes.entry(fs_blk).or_default().push(seq);
                        revoke_count += 1;
                        p += step;
                    }
                    continue;
                }
                if be32(blk, 4) != BT_DESCRIPTOR {
                    continue;
                }
                let mut p = 12;
                let mut nth = 0u64;
                while p + tag_len <= limit {
                    let lo = u64::from(be32(blk, p));
                    // tag3: blocknr, flags (32 bit), blocknr_high, checksum; classic tag:
                    // blocknr, checksum (16 bit), flags (16 bit), blocknr_high.
                    let flags = if v3 {
                        be32(blk, p + 4)
                    } else {
                        be32(blk, p + 4) & 0xFFFF
                    };
                    let hi = if wide { u64::from(be32(blk, p + 8)) } else { 0 };
                    let fs_blk = hi << 32 | lo;
                    if fs_blk >= fs_blocks || tags_left == 0 {
                        break; // not a real descriptor block
                    }
                    tags_left -= 1;
                    nth += 1;
                    // Data blocks follow the descriptor; at the journal end it wraps to `first`.
                    let jblk = first + (here - first + nth) % span;
                    let copies = map.entry(fs_blk).or_default();
                    copies.push(Stored {
                        seq,
                        jblk: jblk as u32,
                        escaped: flags & TAG_ESCAPE != 0,
                    });
                    p += tag_len;
                    if flags & TAG_SAME_UUID == 0 {
                        p += 16;
                    }
                    if flags & TAG_LAST != 0 {
                        break;
                    }
                }
            }
            at += n;
        }
        for copies in map.values_mut() {
            copies.sort_by(|a, b| b.seq.cmp(&a.seq).then(b.jblk.cmp(&a.jblk)));
            copies.dedup_by_key(|c| c.jblk);
            copies.truncate(MAX_COPIES);
        }
        for list in revokes.values_mut() {
            list.sort_unstable();
            list.dedup();
        }
        Some(Journal {
            reader,
            bs,
            map,
            revokes,
            fc: fc_area,
        })
    }

    /// Number of blocks in the fast-commit area (0 if none).
    pub(super) fn fast_commit_blocks(&self) -> u64 {
        self.fc.map_or(0, |f| f.1)
    }

    /// Block `i` of the fast-commit area.
    pub(super) fn fast_commit_block(&self, i: u64) -> Option<Vec<u8>> {
        let (first, n) = self.fc?;
        if i >= n {
            return None;
        }
        let mut b = vec![0u8; self.bs as usize];
        self.reader
            .read_exact_at((first + i).checked_mul(self.bs)?, &mut b)
            .ok()?;
        Some(b)
    }

    /// Does a revoke entry separate transactions `a` and `b`? Then the block belonged to
    /// different owners in the two.
    fn split(&self, fs_blk: u64, a: u32, b: u32) -> bool {
        let (lo, hi) = (a.min(b), a.max(b));
        self.revokes
            .get(&fs_blk)
            .is_some_and(|r| r.iter().any(|&x| lo <= x && x < hi))
    }

    /// Copies of block `fs_blk` from the same generation as state `seq` (transaction of the
    /// inode copy that refers to the block; [`NOW`] for the current owner), newest first,
    /// with their transaction number.
    pub(super) fn copies_at(&self, fs_blk: u64, seq: u32) -> Vec<(u32, Vec<u8>)> {
        let mut v = self.copies(fs_blk);
        v.retain(|c| !self.split(fs_blk, c.0, seq));
        v
    }

    /// Can the block on the device still belong to state `seq`? No if it has since been
    /// revoked (freed) and afterwards written to the journal again.
    pub(super) fn device_ok(&self, fs_blk: u64, seq: u32) -> bool {
        let Some(r) = self
            .revokes
            .get(&fs_blk)
            .and_then(|r| r.iter().find(|&&x| x >= seq))
        else {
            return true;
        };
        !self
            .map
            .get(&fs_blk)
            .is_some_and(|c| c.iter().any(|c| c.seq > *r))
    }

    pub(super) fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub(super) fn has(&self, fs_blk: u64) -> bool {
        self.map.contains_key(&fs_blk)
    }

    /// All file system blocks with at least one copy, ascending.
    pub(super) fn blocks(&self) -> Vec<u64> {
        let mut v: Vec<u64> = self.map.keys().copied().collect();
        v.sort_unstable();
        v
    }

    /// All copies of block `fs_blk` with their transaction number, newest first.
    pub(super) fn copies(&self, fs_blk: u64) -> Vec<(u32, Vec<u8>)> {
        let Some(list) = self.map.get(&fs_blk) else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(list.len());
        for c in list {
            let mut b = vec![0u8; self.bs as usize];
            if self
                .reader
                .read_exact_at(u64::from(c.jblk) * self.bs, &mut b)
                .is_err()
            {
                continue;
            }
            if c.escaped {
                b[..4].copy_from_slice(&MAGIC.to_be_bytes());
            }
            out.push((c.seq, b));
        }
        out
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::super::super::util::Run;
    use super::*;
    use crate::MemDevice;
    use std::sync::Arc;

    const BS: usize = 1024;

    fn header(kind: u32, seq: u32) -> Vec<u8> {
        let mut b = vec![0u8; BS];
        b[..4].copy_from_slice(&MAGIC.to_be_bytes());
        b[4..8].copy_from_slice(&kind.to_be_bytes());
        b[8..12].copy_from_slice(&seq.to_be_bytes());
        b
    }

    /// Descriptor with one tag (no UUID, last) for `fs_blk`.
    fn descriptor(seq: u32, fs_blk: u32) -> Vec<u8> {
        let mut b = header(BT_DESCRIPTOR, seq);
        b[12..16].copy_from_slice(&fs_blk.to_be_bytes());
        b[16..20].copy_from_slice(&(TAG_SAME_UUID | TAG_LAST).to_be_bytes());
        b
    }

    fn revoke(seq: u32, blocks: &[u32]) -> Vec<u8> {
        let mut b = header(BT_REVOKE, seq);
        b[12..16].copy_from_slice(&(16 + 4 * blocks.len() as u32).to_be_bytes());
        for (i, x) in blocks.iter().enumerate() {
            b[16 + 4 * i..20 + 4 * i].copy_from_slice(&x.to_be_bytes());
        }
        b
    }

    /// Copies before and after a revoke belong to different owners.
    #[test]
    fn revoke_splits_generations() {
        let mut sb = header(BT_SUPER_V2, 0);
        sb[12..16].copy_from_slice(&(BS as u32).to_be_bytes());
        sb[16..20].copy_from_slice(&16u32.to_be_bytes());
        sb[20..24].copy_from_slice(&1u32.to_be_bytes());
        let blocks = [
            sb,
            descriptor(5, 100),
            vec![b'A'; BS],
            revoke(6, &[100, 200]),
            descriptor(8, 100),
            vec![b'B'; BS],
            descriptor(5, 200),
            vec![b'C'; BS],
        ];
        let mut img = blocks.concat();
        img.resize(16 * BS, 0);
        let size = img.len() as u64;
        let runs = vec![Run {
            logical: 0,
            len: size,
            phys: Some(0),
        }];
        let reader = RunReader::new(Arc::new(MemDevice(img)), runs, size);
        let j = Journal::scan(reader, BS as u64, 1000, 0, false).unwrap();
        let first = |seq: u32| -> Vec<(u32, u8)> {
            j.copies_at(100, seq)
                .iter()
                .map(|c| (c.0, c.1[0]))
                .collect()
        };
        assert_eq!(j.copies(100).len(), 2);
        assert_eq!(first(5), [(5, b'A')]);
        assert_eq!(first(4), [(5, b'A')]);
        assert_eq!(first(7), [(8, b'B')]);
        assert_eq!(first(NOW), [(8, b'B')]);
        // Block 100: written to the journal again after the revoke → the device no longer shows
        // state 5. Block 200: only revoked, the device may still hold the old content.
        assert!(!j.device_ok(100, 5));
        assert!(j.device_ok(100, 7));
        assert!(j.device_ok(200, 5));
        assert!(j.copies_at(200, NOW).is_empty());
        assert_eq!(j.fast_commit_blocks(), 0);
    }
    #[test]
    fn tag_sizes_follow_the_features() {
        assert_eq!(tag_bytes(0), 8);
        assert_eq!(tag_bytes(INCOMPAT_64BIT), 12);
        assert_eq!(tag_bytes(INCOMPAT_CSUM_V2), 10);
        assert_eq!(tag_bytes(INCOMPAT_CSUM_V2 | INCOMPAT_64BIT), 14);
        assert_eq!(tag_bytes(INCOMPAT_CSUM_V3), 16);
        assert_eq!(tag_bytes(INCOMPAT_CSUM_V3 | INCOMPAT_64BIT), 16);
    }

    /// `csum_v2` (without 64bit): 10-byte tags; the second tag must be found at offset 22.
    #[test]
    fn csum_v2_descriptor_with_two_tags() {
        let mut sb = header(BT_SUPER_V2, 0);
        sb[12..16].copy_from_slice(&(BS as u32).to_be_bytes());
        sb[16..20].copy_from_slice(&16u32.to_be_bytes());
        sb[20..24].copy_from_slice(&1u32.to_be_bytes());
        sb[40..44].copy_from_slice(&INCOMPAT_CSUM_V2.to_be_bytes());
        let mut d = header(BT_DESCRIPTOR, 3);
        // tag: blocknr (4), checksum (2), flags (2) – 2 bytes padding to 10.
        d[12..16].copy_from_slice(&100u32.to_be_bytes());
        d[18..20].copy_from_slice(&(TAG_SAME_UUID as u16).to_be_bytes());
        d[22..26].copy_from_slice(&200u32.to_be_bytes());
        d[28..30].copy_from_slice(&((TAG_SAME_UUID | TAG_LAST) as u16).to_be_bytes());
        let mut img = [sb, d, vec![b'A'; BS], vec![b'B'; BS]].concat();
        img.resize(16 * BS, 0);
        let size = img.len() as u64;
        let runs = vec![Run {
            logical: 0,
            len: size,
            phys: Some(0),
        }];
        let reader = RunReader::new(Arc::new(MemDevice(img)), runs, size);
        let j = Journal::scan(reader, BS as u64, 1000, 0, false).unwrap();
        assert_eq!(j.blocks(), [100, 200]);
        assert_eq!(j.copies(200)[0].1[0], b'B');
    }
}
