//! FAT32 without a boot sector (ADR 0065): if the boot sector and its copy (sector 6) are
//! destroyed – e.g. because the start of the disk has been zeroed – the geometry is derived
//! from the data itself:
//!
//! 1. **Cluster and data area** from subdirectories: each one starts with `.` (its own
//!    cluster *c*) and `..`. If such a cluster lies at byte *o*, then
//!    `o = data start + (c − 2) · cluster size`; two hits with different *c* yield both
//!    unknowns, further hits confirm them.
//! 2. **FAT size** from the FAT: most files are contiguous, their entry *i* contains
//!    *i + 1*. Each such entry at byte *a* fixes the start of its FAT (`a − 4·i`); the second
//!    FAT ends at the data start, the first one FAT length before it. The length with the most
//!    votes wins; the copy with more votes is read (the first one is usually destroyed when
//!    the start is zeroed).
//!
//! This yields a replacement boot sector (FAT32, root in cluster 2) that takes the place of
//! sector 0 via [`crate::block::PatchedHead`]. FAT32 only: FAT12/16 have a fixed root
//! directory whose location cannot be determined this way.
//!
//! Limited: only when sector 0 is zeroed or unreadable; the search covers the first
//! [`SCAN_LIMIT`] bytes and at most [`SCAN_TIME`].

use crate::BlockDevice;
use crate::fs::util::{le16, le32};
use std::collections::HashMap;
use std::time::{Duration, Instant};

const SCAN_LIMIT: u64 = 256 << 20;
const SCAN_TIME: Duration = Duration::from_secs(3);
const SCAN_CHUNK: usize = 1 << 20;
/// Enough directory hits for a reliable geometry.
const ENOUGH_DIRS: usize = 32;
/// Minimum number of matching FAT entries.
const MIN_VOTES: u64 = 16;
const SECTOR: u64 = 512;

/// Replacement boot sector and note for the run report.
pub(crate) struct Rebuilt {
    pub boot: Vec<u8>,
    pub note: String,
}

/// Searches for subdirectory starts: (byte offset, own cluster).
fn dot_dirs(dev: &dyn BlockDevice) -> Vec<(u64, u64)> {
    let t0 = Instant::now();
    let end = dev.size().min(SCAN_LIMIT);
    let mut out = Vec::new();
    let mut buf = vec![0u8; SCAN_CHUNK];
    let mut pos = 0u64;
    while pos < end && out.len() < ENOUGH_DIRS && t0.elapsed() < SCAN_TIME {
        let n = (end - pos).min(SCAN_CHUNK as u64) as usize;
        if dev.read_exact_at(pos, &mut buf[..n]).is_ok() {
            for (i, s) in buf[..n]
                .as_chunks::<{ SECTOR as usize }>()
                .0
                .iter()
                .enumerate()
            {
                let dot = &s[..32];
                let dotdot = &s[32..64];
                if &dot[..11] == b".          "
                    && dot[11] & 0x10 != 0
                    && &dotdot[..11] == b"..         "
                    && dotdot[11] & 0x10 != 0
                {
                    let c = (u64::from(le16(dot, 20)) << 16) | u64::from(le16(dot, 26));
                    if c >= 2 {
                        out.push((pos + i as u64 * SECTOR, c));
                    }
                }
            }
        }
        pos += n as u64;
    }
    out
}

/// Cluster size and data start with the most confirming hits.
fn geometry(dirs: &[(u64, u64)]) -> Option<(u64, u64, usize)> {
    let mut best: Option<(u64, u64, usize)> = None;
    for (i, &(o1, c1)) in dirs.iter().enumerate() {
        for &(o2, c2) in &dirs[i + 1..] {
            if c1 == c2 {
                continue;
            }
            let (dc, d_o) = if c2 > c1 {
                (c2 - c1, o2.checked_sub(o1))
            } else {
                (c1 - c2, o1.checked_sub(o2))
            };
            let Some(d_o) = d_o else { continue };
            if d_o == 0 || d_o % dc != 0 {
                continue;
            }
            let cs = d_o / dc;
            if !cs.is_power_of_two() || !(SECTOR..=(256 << 10)).contains(&cs) {
                continue;
            }
            let Some(ds) = o1.checked_sub((c1 - 2) * cs) else {
                continue;
            };
            if ds % SECTOR != 0 {
                continue;
            }
            let fits = dirs
                .iter()
                .filter(|&&(o, c)| o.checked_sub(ds) == Some((c - 2) * cs))
                .count();
            if best.is_none_or(|b| fits > b.2) {
                best = Some((cs, ds, fits));
            }
        }
    }
    best.filter(|b| b.2 >= 2)
}

/// FAT size in sectors and the copy used (0 = first, 1 = second) from the votes of the
/// entries *i* → *i + 1* before the data start `ds`.
fn fat_size(dev: &dyn BlockDevice, ds: u64, clusters: u64) -> Option<(u64, u64, u64)> {
    // Minimum FAT size for the cluster count (device = volume assumed); the search extends
    // up to twice that before it (data start after both FATs).
    let f_min = ((clusters + 2) * 4).div_ceil(SECTOR);
    let region = (2 * f_min * SECTOR + (1 << 20)).min(ds);
    let from = ds - region;
    let t0 = Instant::now();
    // Votes per (FAT size, copy).
    let mut votes: HashMap<(u64, u64), u64> = HashMap::new();
    let mut buf = vec![0u8; SCAN_CHUNK];
    // Samples: 64 windows of 64 KiB spread over the range (do not read everything).
    const WIN: u64 = 64 << 10;
    let windows = (region / WIN).max(1);
    let step = (windows / 64).max(1);
    let mut w = 0;
    while w < windows && t0.elapsed() < SCAN_TIME {
        let at = from + w * WIN;
        let n = WIN.min(ds - at) as usize;
        w += step;
        if dev.read_exact_at(at, &mut buf[..n]).is_err() {
            continue;
        }
        for (k, e) in buf[..n].as_chunks::<4>().0.iter().enumerate() {
            let v = u64::from(le32(e, 0) & 0x0FFF_FFFF);
            if v < 3 || v >= clusters + 2 {
                continue;
            }
            let a = at + k as u64 * 4;
            let Some(base) = a.checked_sub(4 * (v - 1)) else {
                continue;
            };
            let back = ds - base.min(ds);
            if base >= ds || !back.is_multiple_of(SECTOR) {
                continue;
            }
            let secs = back / SECTOR;
            // Second FAT: ends at the data start. First: one FAT length before it.
            *votes.entry((secs, 1)).or_default() += 1;
            if secs.is_multiple_of(2) {
                *votes.entry((secs / 2, 0)).or_default() += 1;
            }
        }
    }
    // Per size both copies together; plausible only near the minimum size.
    let mut per_size: HashMap<u64, u64> = HashMap::new();
    for (&(f, _), &n) in &votes {
        if f >= f_min.saturating_sub(f_min / 8 + 8) && f <= f_min + f_min / 8 + 64 {
            *per_size.entry(f).or_default() += n;
        }
    }
    let (&f, &n) = per_size
        .iter()
        .max_by_key(|&(&f, &n)| (n, std::cmp::Reverse(f.abs_diff(f_min))))?;
    if n < MIN_VOTES {
        return None;
    }
    let first = votes.get(&(f, 0)).copied().unwrap_or(0);
    let second = votes.get(&(f, 1)).copied().unwrap_or(0);
    Some((f, u64::from(second > first), n))
}

/// Reconstructs a FAT32 boot sector for `dev`; `None` if the data is not unambiguous
/// enough.
pub(crate) fn rebuild(dev: &dyn BlockDevice) -> Option<Rebuilt> {
    // Only when sector 0 is zeroed or unreadable: other content there is not a destroyed
    // FAT boot sector, and the search must not slow down unknown volumes.
    let mut s0 = [0u8; 512];
    if dev.read_exact_at(0, &mut s0).is_ok() && s0.iter().any(|&b| b != 0) {
        return None;
    }
    let dirs = dot_dirs(dev);
    let (cs, ds, fits) = geometry(&dirs)?;
    let tot = dev.size() / SECTOR;
    let spc = cs / SECTOR;
    let ds_sec = ds / SECTOR;
    let clusters = tot.checked_sub(ds_sec)? / spc;
    if clusters < 65_525 || spc > 128 {
        return None;
    }
    let (f, copy, votes) = fat_size(dev, ds, clusters)?;
    // Two FATs if there is room before; otherwise one (reserved = everything before the FAT).
    let (nfats, rsvd) = if ds_sec > 2 * f {
        (2u8, ds_sec - 2 * f)
    } else {
        (1u8, ds_sec.checked_sub(f)?)
    };
    let rsvd = u16::try_from(rsvd).ok().filter(|&r| r > 0)?;
    let tot32 = u32::try_from(tot).ok()?;
    let mut b = vec![0u8; 512];
    b[..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
    b[3..11].copy_from_slice(b"REBUILT ");
    b[11..13].copy_from_slice(&512u16.to_le_bytes());
    b[13] = spc as u8;
    b[14..16].copy_from_slice(&rsvd.to_le_bytes());
    b[16] = nfats;
    b[21] = 0xF8;
    b[32..36].copy_from_slice(&tot32.to_le_bytes());
    b[36..40].copy_from_slice(&u32::try_from(f).ok()?.to_le_bytes());
    // Active FAT: the copy with more votes (mirroring "off", copy 1 = second FAT).
    let flags: u16 = if nfats == 2 && copy == 1 { 0x81 } else { 0 };
    b[40..42].copy_from_slice(&flags.to_le_bytes());
    b[44..48].copy_from_slice(&2u32.to_le_bytes());
    b[48..50].copy_from_slice(&1u16.to_le_bytes());
    b[50..52].copy_from_slice(&6u16.to_le_bytes());
    b[64] = 0x80;
    b[66] = 0x29;
    b[71..82].copy_from_slice(b"NO NAME    ");
    b[82..90].copy_from_slice(b"FAT32   ");
    b[510] = 0x55;
    b[511] = 0xAA;
    let which = if flags != 0 { "second" } else { "first" };
    let note = format!(
        "FAT32 boot sector and copy destroyed; geometry reconstructed from {fits} directories and \
         {votes} FAT entries (cluster {} KiB, data from sector {ds_sec}, FAT {f} sectors, \
         {which} FAT used); broken cluster chains are read as contiguous",
        cs / 1024
    );
    Some(Rebuilt { boot: b, note })
}
