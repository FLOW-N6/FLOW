//! DiscJuggler `.cdi` (versions 2.0, 3.0, 3.5). Data at the front (tracks without gaps, each with its
//! pregap), description at the back. Last 8 bytes: version u32 LE (0x80000004 = 2.0,
//! 0x80000005 = 3.0, 0x80000006 = 3.5) and offset u32 LE of the description (for 3.5 counted
//! backwards from the end of the file, otherwise absolute).
//!
//! Description: number of sessions u16, per session number of tracks u16 and the track blocks. Each
//! track block contains the start marker `00 00 01 00 00 00 FF FF FF FF` twice; 3 bytes after it
//! comes the total number of tracks. From the marker on (all numbers LE): 4 bytes, length of the file name
//! u8 + name, 19 bytes, u32 (0x80000000 = 8 more bytes from DiscJuggler 4 on), number of indexes u16,
//! each u32 (index 0 = pregap, index 1 = length), number of CD-Text blocks u32 (each 18 fields length
//! u8 + text), 2 bytes, mode u32 (0 audio, 1 Mode 1, 2 Mode 2), 4 bytes, session and
//! track index u32, start LBA u32, total length u32 (pregap + length, sectors), 16 bytes,
//! read mode u32 (0 → 2048, 1 → 2336, 2 → 2352, 3 → 2368, 4 → 2448 bytes per sector).
//! The track blocks are located via the start marker; this makes the reader independent of the
//! version-dependent padding bytes between the blocks.

use super::{CdDevice, MAX_DESC, Track, header_lba};
use crate::container::util::{le16, le32, pread, pread_vec};
use crate::{ImageError, Result};
use std::fs::File;
use std::path::Path;

const FMT: &str = "cdi";
const MARK: [u8; 20] = [
    0, 0, 1, 0, 0, 0, 255, 255, 255, 255, 0, 0, 1, 0, 0, 0, 255, 255, 255, 255,
];

fn corrupt(d: impl Into<String>) -> ImageError {
    ImageError::corrupt(FMT, d)
}

/// Checks the last 8 bytes; returns the start of the description.
pub(crate) fn footer(file: &File, len: u64) -> Option<u64> {
    if len < 8 + 20 {
        return None;
    }
    let mut b = [0u8; 8];
    if pread(file, len - 8, &mut b).ok()? != 8 {
        return None;
    }
    let version = le32(&b, 0)?;
    let off = u64::from(le32(&b, 4)?);
    let start = match version {
        0x8000_0004 | 0x8000_0005 => off,
        0x8000_0006 => len.checked_sub(off)?,
        _ => return None,
    };
    (start < len - 8 && len - 8 - start <= MAX_DESC).then_some(start)
}

struct Rec {
    session: u32,
    pregap: u64,
    length: u64,
    total: u64,
    mode: u32,
    lba: i64,
    sector_size: u32,
}

/// Reads a track block starting at the start marker `m`.
fn record(d: &[u8], m: usize) -> Option<Rec> {
    let mut p = m.checked_add(24)?;
    let flen = *d.get(p)? as usize;
    p += 1 + flen + 19;
    if le32(d, p)? == 0x8000_0000 {
        p += 8;
    }
    p += 4;
    let nidx = le16(d, p)? as usize;
    p += 2;
    if nidx == 0 || nidx > 99 {
        return None;
    }
    let mut idx = Vec::with_capacity(nidx);
    for i in 0..nidx {
        idx.push(u64::from(le32(d, p + i * 4)?));
    }
    p += nidx * 4;
    let ntext = le32(d, p)? as usize;
    p += 4;
    if ntext > 99 {
        return None;
    }
    for _ in 0..ntext * 18 {
        p += 1 + *d.get(p)? as usize;
    }
    p += 2;
    let mode = le32(d, p)?;
    p += 8;
    let session = le32(d, p)?;
    let lba = i64::from(le32(d, p + 8)? as i32);
    let total = u64::from(le32(d, p + 12)?);
    p += 32;
    let sector_size = match le32(d, p)? {
        0 => 2048,
        1 => 2336,
        2 => 2352,
        3 => 2368,
        4 => 2448,
        _ => return None,
    };
    if mode > 2 || session > 99 {
        return None;
    }
    let pregap = idx[0];
    let length = idx.get(1).copied().unwrap_or(total.saturating_sub(pregap));
    Some(Rec {
        session,
        pregap,
        length,
        total: total.max(pregap.saturating_add(length)),
        mode,
        lba,
        sector_size,
    })
}

pub(crate) fn open(path: &Path, start: u64) -> Result<CdDevice> {
    let file = File::open(path)?;
    let len = file.metadata()?.len();
    let desc = pread_vec(&file, start, len - 8 - start, MAX_DESC)
        .map_err(|_| corrupt("description truncated"))?;
    let nsess = le16(&desc, 0).unwrap_or(0);
    if nsess == 0 || nsess > 99 {
        return Err(corrupt(format!("implausible session count {nsess}")));
    }
    let marks: Vec<usize> = desc
        .windows(MARK.len())
        .enumerate()
        .filter(|(_, w)| *w == MARK)
        .map(|(i, _)| i)
        .take(10_000)
        .collect();
    let total_tracks = marks
        .first()
        .and_then(|m| desc.get(m + 23))
        .copied()
        .unwrap_or(0) as usize;
    if total_tracks == 0 {
        return Err(corrupt("no track blocks"));
    }
    let recs: Vec<Rec> = marks
        .iter()
        .filter_map(|&m| record(&desc, m))
        .take(total_tracks)
        .collect();
    if recs.len() < total_tracks {
        return Err(corrupt(format!(
            "only {} of {total_tracks} track blocks readable",
            recs.len()
        )));
    }
    let mut tracks = Vec::new();
    let mut pos: u64 = 0;
    let mut session = 0u32;
    let mut last_idx = None;
    for r in recs {
        if last_idx != Some(r.session) {
            session += 1;
            last_idx = Some(r.session);
        }
        let ss = u64::from(r.sector_size);
        let offset = r
            .pregap
            .checked_mul(ss)
            .and_then(|b| b.checked_add(pos))
            .ok_or_else(|| corrupt("offset overflows"))?;
        // Start LBA means INDEX 01; if the sector header points to pregap start + pregap, that applies.
        let mut lba = r.lba;
        if r.mode != 0 && ss >= 2352 && header_lba(&file, offset) == Some(r.lba + r.pregap as i64) {
            lba = r.lba + r.pregap as i64;
        }
        tracks.push(Track {
            session,
            audio: r.mode == 0,
            lba,
            sectors: r.length,
            file: 0,
            offset,
            sector_size: r.sector_size,
            mode2: r.mode == 2,
        });
        pos = r
            .total
            .checked_mul(ss)
            .and_then(|b| b.checked_add(pos))
            .ok_or_else(|| corrupt("offset overflows"))?;
    }
    CdDevice::build(FMT, vec![file], vec![path.to_path_buf()], &tracks)
}
