//! Backup superblocks (ADR 0065): if the primary superblock (byte 1024) is destroyed, copies
//! together with the group descriptors sit at the start of further block groups – with
//! `sparse_super` in group 1 and the powers of 3, 5 and 7, otherwise in every group. Each copy
//! carries its group number (`s_block_group_nr`), from which the start of the file system follows.
//!
//! [`find`] first searches the standard locations (block size 1/2/4 KiB, 8 × block size blocks
//! per group), then a 1 MiB grid (other group sizes) – bounded in length and time so that large
//! devices without ext do not become noticeably slower. [`patch`] builds from it a head region
//! with superblock and descriptor table, as [`super::Ext4::open`] expects it.

use super::{INCOMPAT_64BIT, INCOMPAT_META_BG, MAGIC};
use crate::BlockDevice;
use crate::fs::util::{le16, le32};
use std::time::{Duration, Instant};

/// Groups holding a copy with `sparse_super` (ascending, bounded).
const SPARSE_GROUPS: &[u64] = &[1, 3, 5, 7, 9, 25, 27, 49, 81, 125, 243, 343, 625, 729];
/// Grid and range of the search for copies with a different group size.
const GRID: u64 = 1 << 20;
const GRID_LIMIT: u64 = 2 << 30;
const GRID_TIME: Duration = Duration::from_secs(2);
/// At most this many bytes of group descriptors are taken from the copy.
const MAX_GDT: u64 = 64 << 20;

/// Found copy: superblock (1024 bytes) and group.
pub(crate) struct Backup {
    pub sb: Vec<u8>,
    pub group: u64,
}

/// Key figures of a superblock: (block size, blocks per group, first data block, blocks).
fn geometry(sb: &[u8]) -> Option<(u64, u64, u64, u64)> {
    if sb.len() < 1024 || le16(sb, 56) != MAGIC || le32(sb, 76) == 0 {
        return None;
    }
    let log = le32(sb, 24);
    if log > 6 {
        return None;
    }
    let bs = 1024u64 << log;
    let bpg = le32(sb, 32) as u64;
    let fdb = le32(sb, 20) as u64;
    let mut blocks = le32(sb, 4) as u64;
    if le32(sb, 96) & INCOMPAT_64BIT != 0 {
        blocks |= (le32(sb, 0x150) as u64) << 32;
    }
    let ok = bpg > 0
        && bpg <= 1 << 28
        && fdb == u64::from(bs == 1024)
        && blocks > fdb
        && le32(sb, 0) > 0
        && le32(sb, 40) > 0;
    ok.then_some((bs, bpg, fdb, blocks.min(1 << 48)))
}

/// Is `sb`, read at byte `off` of a device, the copy of a group > 0? Then
/// `(start of the file system, group, size in bytes)`.
pub(crate) fn origin(sb: &[u8], off: u64) -> Option<(u64, u64, u64)> {
    let (bs, bpg, fdb, blocks) = geometry(sb)?;
    let g = le16(sb, 0x5A) as u64;
    let groups = (blocks - fdb).div_ceil(bpg);
    if g == 0 || g >= groups {
        return None;
    }
    let at = g.checked_mul(bpg)?.checked_add(fdb)?.checked_mul(bs)?;
    let start = off.checked_sub(at)?;
    Some((start, g, blocks.saturating_mul(bs)))
}

/// Searches a superblock copy for a file system that begins at the start of `dev`.
pub(crate) fn find(dev: &dyn BlockDevice) -> Option<Backup> {
    let size = dev.size();
    let mut sb = vec![0u8; 1024];
    let check = |off: u64, sb: &mut Vec<u8>| -> Option<Backup> {
        if off.checked_add(1024)? > size || dev.read_exact_at(off, sb).is_err() {
            return None;
        }
        let (start, group, _) = origin(sb, off)?;
        (start == 0).then(|| Backup {
            sb: sb.clone(),
            group,
        })
    };
    // 1. Standard locations, smallest group first.
    for &g in SPARSE_GROUPS {
        for log in 0..=2u32 {
            let bs = 1024u64 << log;
            let fdb = u64::from(bs == 1024);
            if let Some(b) = check((g * 8 * bs + fdb) * bs, &mut sb) {
                return Some(b);
            }
        }
    }
    // 2. Grid: copy at the grid point (block size ≥ 2 KiB) or 1024 behind it (1 KiB).
    let t0 = Instant::now();
    let mut pos = GRID;
    while pos < size.min(GRID_LIMIT) && t0.elapsed() < GRID_TIME {
        for off in [pos, pos + 1024] {
            if let Some(b) = check(off, &mut sb) {
                return Some(b);
            }
        }
        pos += GRID;
    }
    None
}

/// Head region for [`crate::block::PatchedHead`]: bytes 0..1024 from the device, the copy as
/// primary superblock (group 0), followed by the copy's descriptor table.
pub(crate) fn patch(dev: &dyn BlockDevice, b: &Backup) -> Option<Vec<u8>> {
    let (bs, bpg, fdb, blocks) = geometry(&b.sb)?;
    let desc_size = if le32(&b.sb, 96) & INCOMPAT_64BIT != 0 {
        (le16(&b.sb, 0xFE) as u64).max(32)
    } else {
        32
    };
    if desc_size > bs || !desc_size.is_power_of_two() {
        return None;
    }
    let groups = (blocks - fdb).div_ceil(bpg);
    let mut gdt_blocks = groups.div_ceil(bs / desc_size);
    if le32(&b.sb, 96) & INCOMPAT_META_BG != 0 {
        // From `s_first_meta_bg` on, the descriptors are spread over their meta groups.
        gdt_blocks = gdt_blocks.min(le32(&b.sb, 0x104) as u64);
    }
    let gdt_blocks = gdt_blocks.min(MAX_GDT / bs);
    let gdt_at = (fdb + 1) * bs;
    let len = usize::try_from(gdt_at + gdt_blocks * bs).ok()?;
    let mut out = vec![0u8; len];
    let _ = dev.read_exact_at(0, &mut out[..1024]);
    out[1024..2048].copy_from_slice(&b.sb[..1024]);
    // The copy now counts as group 0.
    out[1024 + 0x5A..1024 + 0x5C].fill(0);
    let src = (b.group * bpg + fdb + 1) * bs;
    let gdt = &mut out[gdt_at as usize..];
    if dev.read_exact_at(src, gdt).is_err() {
        // Block by block: an unreadable block stays zeros (its groups without inode table).
        for (i, c) in gdt.chunks_mut(bs as usize).enumerate() {
            if dev.read_exact_at(src + i as u64 * bs, c).is_err() {
                c.fill(0);
            }
        }
    }
    Some(out)
}
