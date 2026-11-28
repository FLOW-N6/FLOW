//! Nero `.nrg`: data at the front, description as a chunk sequence at the back. Footer `NERO` + u32 BE
//! (version 1, last 8 bytes) or `NER5` + u64 BE (version 2, last 12 bytes) points to the
//! first chunk. Chunk = ID (4) + length u32 BE + content; ends at `END!`.
//!
//! * `CUES`/`CUEX` (per session): 8-byte entries ADR/CTL, track (BCD, 0xAA = lead-out),
//!   index (BCD), 0, address (CUES: binary MSF in the last 3 bytes; CUEX: LBA i32 BE).
//! * `DAOI`/`DAOX` (per session): 22-byte header (…, first/last track), then per track 30 or
//!   42 bytes: ISRC (12), sector size u16 BE, mode code, 3 bytes, offsets pregap/INDEX 01/
//!   end (u32 or u64 BE) in the file.
//! * `ETNF`/`ETN2` (TAO, per session): 20 or 32 bytes: offset, length in bytes, mode code
//!   (byte 11 or 19), start LBA (u32 BE at 12 or 20).
//! * `SINF`, `MTYP`, `CDTX`, `DINF`, `TOCT`, `RELO` are not evaluated.
//!
//! Mode codes: 0x00 Mode 1/2048, 0x02 Mode 2 Form 1/2048, 0x03 Mode 2/2336, 0x05 Mode 1/2352,
//! 0x06 Mode 2/2352, 0x07 audio/2352, 0x0F Mode 1/2448, 0x10 audio/2448, 0x11 Mode 2/2448.
//! The LBA of a DAO track comes from the CUE entry (track, index 1), for TAO from the
//! ETN entry.

use super::{CdDevice, MAX_DESC, Track, bcd};
use crate::container::util::{be32, be64, pread, pread_vec};
use crate::{ImageError, Result};
use std::fs::File;
use std::path::Path;

const FMT: &str = "nrg";

fn corrupt(d: impl Into<String>) -> ImageError {
    ImageError::corrupt(FMT, d)
}

const CHUNKS: [&[u8; 4]; 14] = [
    b"CUES", b"CUEX", b"DAOI", b"DAOX", b"ETNF", b"ETN2", b"SINF", b"MTYP", b"CDTX", b"END!",
    b"DINF", b"TOCT", b"RELO", b"AFNM",
];

/// Footer: (version 2?, description offset, description end).
fn footer(file: &File, len: u64) -> Option<(bool, u64, u64)> {
    if len >= 12 {
        let mut b = [0u8; 12];
        if pread(file, len - 12, &mut b).ok()? == 12 && &b[..4] == b"NER5" {
            let off = be64(&b, 4)?;
            return (off < len - 12).then_some((true, off, len - 12));
        }
    }
    if len >= 8 {
        let mut b = [0u8; 8];
        if pread(file, len - 8, &mut b).ok()? == 8 && &b[..4] == b"NERO" {
            let off = u64::from(be32(&b, 4)?);
            return (off < len - 8).then_some((false, off, len - 8));
        }
    }
    None
}

/// Footer present and first chunk with a known ID.
pub(crate) fn is_nrg(file: &File, len: u64) -> bool {
    let Some((_, off, _)) = footer(file, len) else {
        return false;
    };
    let mut id = [0u8; 4];
    pread(file, off, &mut id).ok() == Some(4) && CHUNKS.contains(&&id)
}

/// Mode code → (audio, sector size, Mode 2).
fn mode(code: u8) -> Option<(bool, u32, bool)> {
    Some(match code {
        0x00 => (false, 2048, false),
        0x02 => (false, 2048, true),
        0x03 => (false, 2336, true),
        0x05 => (false, 2352, false),
        0x06 => (false, 2352, true),
        0x07 => (true, 2352, false),
        0x0F => (false, 2448, false),
        0x10 => (true, 2448, false),
        0x11 => (false, 2448, true),
        _ => return None,
    })
}

struct Chunk<'a> {
    id: [u8; 4],
    data: &'a [u8],
}

fn chunks(desc: &[u8]) -> Result<Vec<Chunk<'_>>> {
    let mut out = Vec::new();
    let mut off = 0usize;
    while off + 8 <= desc.len() {
        let mut id = [0u8; 4];
        id.copy_from_slice(&desc[off..off + 4]);
        let len = be32(desc, off + 4).unwrap_or(0) as usize;
        if &id == b"END!" {
            return Ok(out);
        }
        let data = desc
            .get(off + 8..)
            .and_then(|d| d.get(..len))
            .ok_or_else(|| corrupt(format!("chunk {} truncated", String::from_utf8_lossy(&id))))?;
        if out.len() >= 10_000 {
            return Err(corrupt("too many chunks"));
        }
        out.push(Chunk { id, data });
        off = off + 8 + len;
    }
    if out.is_empty() {
        return Err(corrupt("no chunks"));
    }
    Ok(out)
}

/// CUE entries (track, index, LBA).
fn cue_entries(c: &Chunk) -> Vec<(u8, u8, i64)> {
    let v2 = &c.id == b"CUEX";
    c.data
        .as_chunks::<8>()
        .0
        .iter()
        .map(|e| {
            let lba = if v2 {
                i64::from(i32::from_be_bytes([e[4], e[5], e[6], e[7]]))
            } else {
                (i64::from(e[5]) * 60 + i64::from(e[6])) * 75 + i64::from(e[7]) - 150
            };
            (bcd(e[1]), bcd(e[2]), lba)
        })
        .collect()
}

pub(crate) fn open(path: &Path) -> Result<CdDevice> {
    let file = File::open(path)?;
    let len = file.metadata()?.len();
    let (v2, off, end) = footer(&file, len).ok_or_else(|| corrupt("no NRG footer"))?;
    let desc = pread_vec(&file, off, end - off, MAX_DESC)
        .map_err(|_| corrupt("description too large or truncated"))?;
    let chunks = chunks(&desc)?;
    let (cue_id, dao_id, etn_id): (&[u8; 4], &[u8; 4], &[u8; 4]) = if v2 {
        (b"CUEX", b"DAOX", b"ETN2")
    } else {
        (b"CUES", b"DAOI", b"ETNF")
    };
    let cues: Vec<&Chunk> = chunks.iter().filter(|c| &c.id == cue_id).collect();
    let daos: Vec<&Chunk> = chunks.iter().filter(|c| &c.id == dao_id).collect();
    let etns: Vec<&Chunk> = chunks.iter().filter(|c| &c.id == etn_id).collect();
    let mut tracks = Vec::new();
    let mut session = 0u32;
    for (i, dao) in daos.iter().enumerate() {
        session += 1;
        let cue = cue_entries(
            cues.get(i)
                .ok_or_else(|| corrupt(format!("session {session}: CUE chunk missing")))?,
        );
        let first = *dao
            .data
            .get(20)
            .ok_or_else(|| corrupt("DAO header truncated"))?;
        let esize = if v2 { 42 } else { 30 };
        let body = &dao.data[22.min(dao.data.len())..];
        for (k, e) in body.chunks_exact(esize).enumerate() {
            let tno = u32::from(first) + k as u32;
            let ss = u32::from(u16::from_be_bytes([e[12], e[13]]));
            let (audio, msize, mode2) = mode(e[14])
                .ok_or_else(|| ImageError::Unsupported(format!("NRG mode 0x{:02x}", e[14])))?;
            let ss = if ss == 0 { msize } else { ss };
            let (start, stop) = if v2 {
                (be64(e, 26).unwrap_or(0), be64(e, 34).unwrap_or(0))
            } else {
                (
                    u64::from(be32(e, 22).unwrap_or(0)),
                    u64::from(be32(e, 26).unwrap_or(0)),
                )
            };
            if stop < start || ss == 0 {
                return Err(corrupt(format!("track {tno}: end before start")));
            }
            let lba = cue
                .iter()
                .find(|(t, x, _)| u32::from(*t) == tno && *x == 1)
                .map(|(_, _, l)| *l)
                .ok_or_else(|| corrupt(format!("track {tno}: no address in the CUE chunk")))?;
            tracks.push(Track {
                session,
                audio,
                lba,
                sectors: (stop - start) / u64::from(ss),
                file: 0,
                offset: start,
                sector_size: ss,
                mode2,
            });
        }
    }
    for etn in &etns {
        session += 1;
        let esize = if v2 { 32 } else { 20 };
        for e in etn.data.chunks_exact(esize) {
            let (offset, size, code, lba) = if v2 {
                (be64(e, 0), be64(e, 8), e[19], be32(e, 20))
            } else {
                (
                    be32(e, 0).map(u64::from),
                    be32(e, 4).map(u64::from),
                    e[11],
                    be32(e, 12),
                )
            };
            let (offset, size, lba) = (offset.unwrap_or(0), size.unwrap_or(0), lba.unwrap_or(0));
            let (audio, ss, mode2) = mode(code)
                .ok_or_else(|| ImageError::Unsupported(format!("NRG mode 0x{code:02x}")))?;
            tracks.push(Track {
                session,
                audio,
                lba: i64::from(lba),
                sectors: size / u64::from(ss),
                file: 0,
                offset,
                sector_size: ss,
                mode2,
            });
        }
    }
    if tracks.is_empty() {
        return Err(corrupt("no tracks (DAO/ETN chunk missing)"));
    }
    CdDevice::build(FMT, vec![file], vec![path.to_path_buf()], &tracks)
}
