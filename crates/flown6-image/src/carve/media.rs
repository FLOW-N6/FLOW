//! Media containers: RIFF (WebP, AVI, WAV), ISO BMFF, Matroska/WebM.

use super::{Outcome, Src};

/// RIFF (WebP, AVI, WAV): length from the header, checked by the chunk sequence.
pub(super) fn riff(s: &mut Src<'_>) -> (Outcome, &'static str) {
    let ext = match s.get(8, 4) {
        Some(b"WEBP") => "webp",
        Some(b"AVI ") => "avi",
        _ => "wav",
    };
    let Some(size) = s.le32(4) else {
        return (Outcome::No, ext);
    };
    let end = 8 + size;
    if size < 12 {
        return (Outcome::No, ext);
    }
    if ext == "webp" {
        // First chunk: VP8 (start code), VP8L (signature) or VP8X; the dimensions come from it.
        let Some(b) = s.get(12, 18.min(end.min(s.limit).saturating_sub(12)) as usize) else {
            return (Outcome::No, ext);
        };
        let le = |i: usize, n: usize| {
            b.get(i..i + n)
                .map(|v| v.iter().rev().fold(0u64, |a, &x| a << 8 | u64::from(x)))
        };
        let dims = match b.get(..4) {
            Some(b"VP8 ") if b.get(11..14) == Some(&[0x9D, 0x01, 0x2A]) => le(14, 2)
                .zip(le(16, 2))
                .map(|(w, h)| (w & 0x3FFF, h & 0x3FFF)),
            Some(b"VP8L") if b.get(8) == Some(&0x2F) => {
                le(9, 4).map(|v| ((v & 0x3FFF) + 1, ((v >> 14) & 0x3FFF) + 1))
            }
            Some(b"VP8X") => le(12, 3).zip(le(15, 3)).map(|(w, h)| (w + 1, h + 1)),
            _ => None,
        };
        if dims.is_none() {
            return (Outcome::No, ext);
        }
        s.dims = dims;
    }
    if end > s.limit {
        return (Outcome::Open, ext);
    }
    let mut off = 12u64;
    let mut chunks = 0u32;
    while off + 8 <= end {
        let Some(h) = s.get(off, 8) else {
            return (Outcome::Open, ext);
        };
        if !h[..4].iter().all(|b| b.is_ascii_graphic() || *b == b' ') {
            return (
                if chunks > 0 {
                    Outcome::Hard(off)
                } else {
                    Outcome::No
                },
                ext,
            );
        }
        let len = u64::from(u32::from_le_bytes([h[4], h[5], h[6], h[7]]));
        off += 8 + len + (len & 1);
        chunks += 1;
    }
    // A missing pad byte at the end is common.
    let ok = chunks > 0 && (off == end || off == end + 1);
    (
        if ok {
            Outcome::Complete(end)
        } else {
            Outcome::No
        },
        ext,
    )
}

/// Child boxes in the range `from..to` as (type, start of content, end). `None` if the
/// boxes do not exactly add up to the range.
fn boxes(s: &mut Src<'_>, from: u64, to: u64) -> Option<Vec<([u8; 4], u64, u64)>> {
    let mut out = Vec::new();
    let mut off = from;
    while off < to {
        if out.len() >= 4096 {
            return None;
        }
        let h = s.get(off, 8)?;
        let ty = [h[4], h[5], h[6], h[7]];
        let (mut size, mut header) = (u64::from(u32::from_be_bytes([h[0], h[1], h[2], h[3]])), 8);
        if size == 1 {
            (size, header) = (s.be64(off + 8)?, 16);
        } else if size == 0 {
            size = to - off;
        }
        if size < header || size > to - off {
            return None;
        }
        out.push((ty, off + header, off + size));
        off += size;
    }
    Some(out)
}

/// `moov` is usable if its boxes add up and an `mvhd` (version 0 or 1) is among them.
fn moov_ok(s: &mut Src<'_>, from: u64, to: u64) -> bool {
    boxes(s, from, to).is_some_and(|b| {
        b.iter()
            .any(|&(ty, a, e)| &ty == b"mvhd" && matches!(e - a, 100 | 112))
    })
}

/// `meta` of an image (HEIF): boxes add up, `hdlr` and `iloc` are present. Returns the dimensions
/// from the largest `ispe` (`iprp` › `ipco`), if present.
fn meta_ok(s: &mut Src<'_>, from: u64, to: u64) -> Option<Option<(u64, u64)>> {
    let top = boxes(s, from.checked_add(4)?, to)?;
    let has = |ty: &[u8; 4]| top.iter().any(|b| &b.0 == ty);
    if !has(b"hdlr") || !has(b"iloc") {
        return None;
    }
    let mut dims: Option<(u64, u64)> = None;
    for &(_, a, e) in top.iter().filter(|b| &b.0 == b"iprp") {
        for (_, a, e) in boxes(s, a, e)?.into_iter().filter(|b| &b.0 == b"ipco") {
            for (_, a, _) in boxes(s, a, e)?.into_iter().filter(|b| &b.0 == b"ispe") {
                let (w, h) = (s.be32(a + 4)?, s.be32(a + 8)?);
                if dims.is_none_or(|(x, y)| x * y < w * h) {
                    dims = Some((w, h));
                }
            }
        }
    }
    Some(dims)
}

/// ISO Base Media File Format: sequence of known boxes from `ftyp`. Complete is a movie with
/// `moov` (including `mvhd`) and a non-empty `mdat` (or `moof`), an image with a valid `meta`.
pub(super) fn bmff(s: &mut Src<'_>) -> (Outcome, &'static str) {
    const KNOWN: &[&[u8; 4]] = &[
        b"ftyp", b"moov", b"mdat", b"free", b"skip", b"wide", b"meta", b"uuid", b"moof", b"mfra",
        b"sidx", b"styp", b"pnot", b"udta", b"pdin", b"emsg", b"prft", b"ssix", b"meco", b"idat",
    ];
    let brand = s.get(8, 4).map(<[u8]>::to_vec).unwrap_or_default();
    let (ext, image) = match brand.as_slice() {
        b"heic" | b"heix" | b"hevc" | b"hevx" | b"heim" | b"heis" | b"mif1" | b"msf1" => {
            ("heic", true)
        }
        b"avif" | b"avis" => ("avif", true),
        b"qt  " => ("mov", false),
        b"M4A " | b"M4B " => ("m4a", false),
        b"M4V " => ("m4v", false),
        b"crx " => ("cr3", false),
        b if b.starts_with(b"3g") => ("3gp", false),
        _ => ("mp4", false),
    };
    let (mut moov, mut mdat, mut meta, mut moof) = (false, false, false, false);
    let (mut off, mut boxes, mut open) = (0u64, 0u32, false);
    while boxes < 100_000 {
        let Some(h) = s.get(off, 8) else { break };
        let ty = [h[4], h[5], h[6], h[7]];
        let mut size = u64::from(u32::from_be_bytes([h[0], h[1], h[2], h[3]]));
        if !KNOWN.contains(&&ty) {
            break;
        }
        let mut header = 8;
        if size == 1 {
            let Some(large) = s.be64(off + 8) else { break };
            (size, header) = (large, 16);
        } else if size == 0 {
            // Box up to the end of file: the end cannot be determined.
            open = true;
            break;
        }
        if size < header {
            break;
        }
        if off.saturating_add(size) > s.limit {
            open = true;
            break;
        }
        match &ty {
            b"moov" if !moov_ok(s, off + header, off + size) => break,
            b"moov" => moov = true,
            b"mdat" => mdat |= size > header,
            b"meta" if image => match meta_ok(s, off + header, off + size) {
                Some(dims) => {
                    meta = true;
                    s.dims = dims;
                }
                None => break,
            },
            b"moof" => moof = true,
            _ => {}
        }
        off += size;
        boxes += 1;
    }
    let whole = (moov && (mdat || moof)) || (image && meta);
    let out = match (open, whole, boxes) {
        (false, true, _) => Outcome::Complete(off),
        (true, _, _) => Outcome::Open,
        (false, false, n) if n >= 2 => Outcome::Hard(off),
        _ => Outcome::No,
    };
    (out, ext)
}

// ------------------------------------------------------------------ Matroska

/// EBML element ID (1–4 bytes, including the length marker): (ID, length).
fn ebml_id(s: &mut Src<'_>, off: u64) -> Option<(u32, u64)> {
    let n = s.u8(off)?.leading_zeros() as usize + 1;
    if n > 4 {
        return None;
    }
    let b = s.get(off, n)?;
    Some((b.iter().fold(0, |a, &x| a << 8 | u32::from(x)), n as u64))
}

/// EBML size (1–8 bytes): (size or `None` for "unknown", length).
fn ebml_size(s: &mut Src<'_>, off: u64) -> Option<(Option<u64>, u64)> {
    let n = s.u8(off)?.leading_zeros() as usize + 1;
    if n > 8 {
        return None;
    }
    let b = s.get(off, n)?;
    let v = b.iter().enumerate().fold(0u64, |a, (i, &x)| {
        a << 8 | u64::from(if i == 0 { x & (0xFFu16 >> n) as u8 } else { x })
    });
    let unknown = v == (1u64 << (7 * n)) - 1;
    Some(((!unknown).then_some(v), n as u64))
}

/// Matroska/WebM (RFC 8794, RFC 9559): EBML header with DocType, then a segment of known
/// size whose top-level elements (SeekHead, Info, Tracks, Cluster, Cues …) add up exactly to
/// this size. A segment of unknown size (recording without finalisation, stream)
/// is at most a fragment.
pub(super) fn matroska(s: &mut Src<'_>) -> (Outcome, &'static str) {
    const EBML_VOID: u32 = 0xEC;
    const SEGMENT: u32 = 0x1853_8067;
    const INFO: u32 = 0x1549_A966;
    const TRACKS: u32 = 0x1654_AE6B;
    /// SeekHead, Info, Tracks, Cluster, Cues, Attachments, Chapters, Tags, Void, CRC-32.
    const LEVEL1: &[u32] = &[
        0x114D_9B74,
        INFO,
        TRACKS,
        0x1F43_B675,
        0x1C53_BB6B,
        0x1941_A469,
        0x1043_A770,
        0x1254_C367,
        EBML_VOID,
        0xBF,
    ];
    const MAX_ELEMENTS: u32 = 1 << 22;
    // EBML header: its elements add up, DocType decides the extension.
    let head = |s: &mut Src<'_>| -> Option<(u64, &'static str)> {
        let (size, n) = ebml_size(s, 4)?;
        let size = size.filter(|&v| v <= 4096)?;
        let end = 4 + n + size;
        let (mut p, mut ext) = (4 + n, None);
        while p < end {
            let (id, a) = ebml_id(s, p)?;
            let (len, b) = ebml_size(s, p + a)?;
            let len = len.filter(|&v| v <= end - p)?;
            if id == 0x4282 {
                let name = s.get(p + a + b, len.min(16) as usize)?;
                ext = match name.split(|&c| c == 0).next()? {
                    b"webm" => Some("webm"),
                    b"matroska" => Some("mkv"),
                    _ => return None,
                };
            }
            p += a + b + len;
        }
        (p == end).then_some((end, ext?))
    };
    let Some((mut off, ext)) = head(s) else {
        return (Outcome::No, "mkv");
    };
    let segment = |s: &mut Src<'_>, off: &mut u64| -> Option<Option<u64>> {
        loop {
            let (id, a) = ebml_id(s, *off)?;
            let (size, b) = ebml_size(s, *off + a)?;
            *off += a + b;
            match id {
                SEGMENT => return Some(size),
                // Void element between header and segment.
                EBML_VOID => *off = off.checked_add(size?)?,
                _ => return None,
            }
        }
    };
    let size = match segment(s, &mut off) {
        Some(Some(size)) => size,
        // Unknown size: the end does not follow from the structure.
        Some(None) => return (Outcome::Open, ext),
        None if s.short => return (Outcome::Open, ext),
        None => return (Outcome::No, ext),
    };
    let Some(end) = off.checked_add(size).filter(|&e| e <= s.limit) else {
        return (Outcome::Open, ext);
    };
    let (mut info, mut tracks, mut elements) = (false, false, 0u32);
    while off < end && elements < MAX_ELEMENTS {
        let next = (|| {
            let (id, a) = ebml_id(s, off)?;
            let (len, b) = ebml_size(s, off + a)?;
            let next = (off + a + b).checked_add(len?)?;
            (LEVEL1.contains(&id) && next <= end).then_some((id, next))
        })();
        let Some((id, next)) = next else { break };
        info |= id == INFO;
        tracks |= id == TRACKS;
        off = next;
        elements += 1;
    }
    let out = if off == end && info && tracks {
        Outcome::Complete(end)
    } else if elements > 0 {
        Outcome::Checked(off)
    } else {
        Outcome::Open
    };
    (out, ext)
}
