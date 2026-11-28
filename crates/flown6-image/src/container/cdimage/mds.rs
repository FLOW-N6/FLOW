//! Alcohol `.mds` (description) + `.mdf` (data), version 1.x (little endian).
//!
//! Header (88 bytes): `MEDIA DESCRIPTOR`, version (2 bytes), medium type u16 (0x00–0x02 CD,
//! 0x10/0x12 DVD), number of sessions u16 (0x14), offset of the session blocks u32 (0x50).
//! Session block (24 bytes): start i32, end i32, number u16, number of blocks u8, of which
//! non-track blocks u8, first/last track u16, 4 bytes, offset of the track blocks u32.
//! Track block (80 bytes): mode (0xA9 audio, 0xAA Mode 1, 0xAB Mode 2, 0xAC/0xAD Mode 2
//! Form 1/2), subchannel (0x08 = 96 bytes interleaved), ADR/CTL, TNO, point (1–99 = track),
//! MSF, …, offset of extra block u32 (12), sector size u16 (16, incl. subchannel), start LBA u32
//! (36), file offset u64 (40, INDEX 01), number of file names u32 (48), offset of file name block u32
//! (52). Extra block: pregap u32, length u32 (sectors; the pregap is not in the file).
//! File name block (16 bytes): offset of the name u32, wide-char flag; `*.mdf` = same
//! name as the `.mds`. Version 2 (encryptable) is rejected.

use super::{CdDevice, Track, add_file, find_sibling, read_desc, sibling_ext};
use crate::container::util::{le16, le32, le64};
use crate::{ImageError, Result};
use std::path::{Path, PathBuf};

const FMT: &str = "mds";
pub(crate) const MAGIC: &[u8] = b"MEDIA DESCRIPTOR";

fn corrupt(d: impl Into<String>) -> ImageError {
    ImageError::corrupt(FMT, d)
}

pub(crate) fn is_mds(head: &[u8]) -> bool {
    head.starts_with(MAGIC)
}

/// Null-terminated string (8 bit or UTF-16LE) starting at `off`.
fn cstring(b: &[u8], off: usize, wide: bool) -> Option<String> {
    let rest = b.get(off..)?;
    if wide {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .take_while(|u| *u != 0)
            .take(4096)
            .collect();
        Some(String::from_utf16_lossy(&units))
    } else {
        let end = rest
            .iter()
            .position(|c| *c == 0)
            .unwrap_or(rest.len())
            .min(4096);
        Some(rest[..end].iter().map(|&c| c as char).collect())
    }
}

/// Data file of a track block.
fn data_file(mds_path: &Path, b: &[u8], tb: &[u8]) -> Result<PathBuf> {
    let nfiles = le32(tb, 48).unwrap_or(0);
    let foot = le32(tb, 52).unwrap_or(0) as usize;
    if nfiles == 0 || foot == 0 {
        return sibling_ext(mds_path, "mdf").ok_or_else(|| {
            ImageError::NotFound(mds_path.with_extension("mdf").display().to_string())
        });
    }
    if nfiles > 1 {
        return Err(ImageError::Unsupported(
            "MDS with several data files per track".into(),
        ));
    }
    let name_off = le32(b, foot).ok_or_else(|| corrupt("file name block out of range"))? as usize;
    let wide = le32(b, foot + 4).unwrap_or(0) != 0;
    let name = cstring(b, name_off, wide).ok_or_else(|| corrupt("file name out of range"))?;
    if let Some(ext) = name.strip_prefix("*.") {
        return sibling_ext(mds_path, ext).ok_or_else(|| {
            ImageError::NotFound(mds_path.with_extension(ext).display().to_string())
        });
    }
    find_sibling(mds_path, &name, FMT)
}

/// Opens `.mds`; if `.mdf` is passed, the caller looks for the `.mds` next to it.
pub(crate) fn open(path: &Path) -> Result<CdDevice> {
    let b = read_desc(path, FMT)?;
    if !is_mds(&b) || b.len() < 88 {
        return Err(corrupt("no MDS header"));
    }
    if b[16] != 1 {
        return Err(ImageError::Unsupported(format!(
            "MDS version {}.{} (only 1.x)",
            b[16], b[17]
        )));
    }
    let nsess = le16(&b, 0x14).unwrap_or(0) as usize;
    if nsess == 0 || nsess > 99 {
        return Err(corrupt(format!("implausible session count {nsess}")));
    }
    let sess_off = le32(&b, 0x50).unwrap_or(0) as usize;
    let mut paths = vec![path.to_path_buf()];
    let mut files = vec![std::fs::File::open(path)?];
    let mut tracks = Vec::new();
    for s in 0..nsess {
        let sb = b
            .get(sess_off + s * 24..sess_off + s * 24 + 24)
            .ok_or_else(|| corrupt("session block out of range"))?;
        let session_end = i64::from(le32(sb, 4).unwrap_or(0) as i32);
        let session_no = u32::from(le16(sb, 8).unwrap_or(0)).max(1);
        let nblocks = sb[10] as usize;
        let tb_off = le32(sb, 20).unwrap_or(0) as usize;
        let mut sess_tracks: Vec<(Track, Option<u64>)> = Vec::new();
        for k in 0..nblocks {
            let tb = b
                .get(tb_off + k * 80..tb_off + k * 80 + 80)
                .ok_or_else(|| corrupt("track block out of range"))?;
            let point = tb[4];
            if !(1..=99).contains(&point) {
                continue;
            }
            let mode = tb[0] & 0x0F;
            let audio = mode == 0x09;
            let mut ss = u32::from(le16(tb, 16).unwrap_or(0));
            if tb[1] != 0 && ss == 2352 {
                ss = 2448;
            }
            let extra = le32(tb, 12).unwrap_or(0) as usize;
            let length = if extra != 0 {
                Some(u64::from(
                    le32(&b, extra + 4).ok_or_else(|| corrupt("extra block out of range"))?,
                ))
            } else {
                None
            };
            let lba = i64::from(le32(tb, 36).unwrap_or(0) as i32);
            let offset = le64(tb, 40).unwrap_or(0);
            let p = data_file(path, &b, tb)?;
            let file = add_file(&mut paths, &mut files, p)?;
            sess_tracks.push((
                Track {
                    session: session_no,
                    audio,
                    lba,
                    sectors: 0,
                    file,
                    offset,
                    sector_size: ss,
                    mode2: matches!(mode, 0x0B..=0x0D),
                },
                length,
            ));
        }
        // Length without extra block (DVD): up to the next track or end of session/file.
        for k in 0..sess_tracks.len() {
            let next = sess_tracks.get(k + 1).map(|(t, _)| t.lba);
            let (t, length) = &sess_tracks[k];
            let sectors = match (length, next) {
                (Some(l), _) if *l > 0 => *l,
                (_, Some(n)) => n.saturating_sub(t.lba).max(0) as u64,
                _ => {
                    let flen = files
                        .get(t.file)
                        .map_or(Ok(0), |f| f.metadata().map(|m| m.len()))?;
                    let by_file = flen.saturating_sub(t.offset) / u64::from(t.sector_size.max(1));
                    let by_sess = (session_end - t.lba).max(0) as u64;
                    if by_sess > 0 {
                        by_sess.min(by_file)
                    } else {
                        by_file
                    }
                }
            };
            let mut t = t.clone();
            t.sectors = sectors;
            tracks.push(t);
        }
    }
    if tracks.is_empty() {
        return Err(corrupt("no tracks"));
    }
    CdDevice::build(FMT, files, paths, &tracks)
}
