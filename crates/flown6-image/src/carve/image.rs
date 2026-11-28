//! Image formats: JPEG (including MPF follow-up images and motion photo attachment), PNG, GIF, BMP, TIFF.

use super::{Outcome, Src};

// ------------------------------------------------------------------ JPEG

/// Frame of a JPEG: SOF marker and (component ID, quantization table) per component.
type Frame = (u8, Vec<(u8, u8)>);

/// What the main image says about attachments after its EOI.
#[derive(Default)]
struct JpegTrailer {
    /// MPF segment (APP2 `MPF\0`): offset of the TIFF header in it and length from there.
    mpf: Option<(u64, u64)>,
    /// XMP names a motion photo (`MotionPhoto` or `MicroVideo`).
    motion: bool,
}

/// JPEG (ITU T.81) including attachments: follow-up images according to MPF and the MP4 of a motion photo
/// belong to the file if they lie directly after the EOI and their structure is valid. Without this
/// extension the main image would be stored truncated.
pub(super) fn jpeg(s: &mut Src<'_>) -> Outcome {
    let mut trailer = JpegTrailer::default();
    let out = jpeg_stream(s, Some(&mut trailer));
    let Outcome::Complete(mut end) = out else {
        return out;
    };
    if let Some(e) = mpf_end(s, &trailer, end) {
        end = e;
    }
    if let Some(e) = motion_end(s, &trailer, end) {
        end = e;
    }
    Outcome::Complete(end)
}

/// A JPEG data stream from offset 0: segments up to SOS, entropy-coded data up to the next
/// marker, EOI. "Complete" requires what a decoder needs: exactly one frame (SOF) with
/// plausible dimensions and components, well-formed DQT/DHT, and every scan refers only to
/// components of the frame and to tables that were defined before.
fn jpeg_stream(s: &mut Src<'_>, mut trailer: Option<&mut JpegTrailer>) -> Outcome {
    const MAX: u64 = 256 << 20;
    const XMP: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
    let mut off = 2u64;
    let mut scans = 0u32;
    let mut frame: Option<Frame> = None;
    let (mut dqt, mut dht) = ([false; 4], [[false; 4]; 2]);
    let stop = |off: u64, scans: u32| {
        if scans > 0 {
            Outcome::Hard(off)
        } else {
            Outcome::No
        }
    };
    loop {
        if off > MAX {
            return stop(off, scans);
        }
        let Some(b) = s.get(off, 2) else {
            return stop(off, scans);
        };
        let m = b[1];
        if b[0] != 0xFF {
            return stop(off, scans);
        }
        match m {
            0xFF => {
                off += 1;
                continue;
            }
            0xD9 => {
                return if frame.is_some() && scans > 0 {
                    Outcome::Complete(off + 2)
                } else {
                    Outcome::No
                };
            }
            0x01 | 0xD0..=0xD7 => {
                off += 2;
                continue;
            }
            0x00 | 0x02..=0xBF | 0xD8 => return stop(off, scans),
            _ => {}
        }
        let Some(len) = s.be16(off + 2) else {
            return stop(off, scans);
        };
        if len < 2 {
            return stop(off, scans);
        }
        let ok = match m {
            0xDB | 0xC4 | 0xDA | 0xC0..=0xCF => {
                let Some(body) = s.get(off + 4, len as usize - 2) else {
                    return stop(off, scans);
                };
                match m {
                    0xDB => jpeg_dqt(body, &mut dqt),
                    0xC4 => jpeg_dht(body, &mut dht),
                    0xDA => frame
                        .as_ref()
                        .is_some_and(|f| jpeg_sos(body, f, &dqt, &dht)),
                    // JPG extension and arithmetic conditioning: just skip.
                    0xC8 | 0xCC => true,
                    _ if frame.is_some() => false,
                    _ => match jpeg_sof(m, body) {
                        Some((w, h, f)) => {
                            s.dims = Some((w, h));
                            frame = Some(f);
                            true
                        }
                        None => false,
                    },
                }
            }
            0xE1 | 0xE2 if scans == 0 => {
                if let Some(t) = trailer.as_deref_mut() {
                    let body = s.get(off + 4, len as usize - 2).unwrap_or_default();
                    if m == 0xE2 && body.starts_with(b"MPF\0") && t.mpf.is_none() {
                        t.mpf = Some((off + 8, len - 6));
                    } else if m == 0xE1 && body.starts_with(XMP) {
                        let has = |p: &[u8]| body.windows(p.len()).any(|w| w == p);
                        t.motion |= has(b"MotionPhoto") || has(b"MicroVideo");
                    }
                }
                true
            }
            _ => true,
        };
        if !ok {
            return stop(off, scans);
        }
        off += 2 + len;
        if m == 0xDA {
            scans += 1;
            // Entropy data: 0xFF followed by 0x00 (stuffed) or RSTn belongs to it.
            loop {
                let Some(c) = s.chunk(off) else {
                    return Outcome::Hard(off);
                };
                let Some(i) = c.iter().position(|&x| x == 0xFF) else {
                    off += c.len() as u64;
                    continue;
                };
                let next = match c.get(i + 1) {
                    Some(&n) => Some(n),
                    None => s.u8(off + i as u64 + 1),
                };
                match next {
                    None => return Outcome::Hard(off + i as u64),
                    Some(0x00 | 0xD0..=0xD7) => off += i as u64 + 2,
                    Some(0xFF) => off += i as u64 + 1,
                    Some(_) => {
                        off += i as u64;
                        break;
                    }
                }
                if off > MAX {
                    return Outcome::Hard(off);
                }
            }
        }
    }
}

/// DQT: sequence of tables (precision 0/1, destination 0–3, 64 values) that adds up to the length.
fn jpeg_dqt(body: &[u8], dqt: &mut [bool; 4]) -> bool {
    let mut i = 0;
    while let Some(&b) = body.get(i) {
        let (pq, tq) = (usize::from(b >> 4), usize::from(b & 15));
        i += 1 + 64 * (pq + 1);
        if pq > 1 || tq > 3 || i > body.len() {
            return false;
        }
        dqt[tq] = true;
    }
    i > 0
}

/// DHT: sequence of tables (class 0/1, destination 0–3, 16 counts, at most 256 symbols).
fn jpeg_dht(body: &[u8], dht: &mut [[bool; 4]; 2]) -> bool {
    let mut i = 0;
    while let Some(&b) = body.get(i) {
        let (tc, th) = (usize::from(b >> 4), usize::from(b & 15));
        let Some(counts) = body.get(i + 1..i + 17) else {
            return false;
        };
        let symbols: usize = counts.iter().map(|&c| usize::from(c)).sum();
        i += 17 + symbols;
        if tc > 1 || th > 3 || symbols > 256 || i > body.len() {
            return false;
        }
        dht[tc][th] = true;
    }
    i > 0
}

/// SOF: (width, height, frame). Differential frames (hierarchical mode) do not count.
fn jpeg_sof(m: u8, body: &[u8]) -> Option<(u64, u64, Frame)> {
    let precision = *body.first()?;
    let depth_ok = match m {
        0xC0 => precision == 8,
        0xC1 | 0xC2 | 0xC9 | 0xCA => matches!(precision, 8 | 12),
        0xC3 | 0xCB => (2..=16).contains(&precision),
        _ => false,
    };
    let n = usize::from(*body.get(5)?);
    if !depth_ok || !(1..=4).contains(&n) || body.len() != 6 + 3 * n {
        return None;
    }
    let h = u64::from(u16::from_be_bytes([body[1], body[2]]));
    let w = u64::from(u16::from_be_bytes([body[3], body[4]]));
    // Height 0 (defined later via DNL) practically never occurs in files.
    if w == 0 || h == 0 {
        return None;
    }
    let mut comps = Vec::with_capacity(n);
    for c in body[6..].as_chunks::<3>().0 {
        let (hs, vs) = (c[1] >> 4, c[1] & 15);
        if !(1..=4).contains(&hs)
            || !(1..=4).contains(&vs)
            || c[2] > 3
            || comps.iter().any(|&(id, _)| id == c[0])
        {
            return None;
        }
        comps.push((c[0], c[2]));
    }
    Some((w, h, (m, comps)))
}

/// SOS: components belong to the frame, and the tables this scan needs are present.
fn jpeg_sos(body: &[u8], (sof, comps): &Frame, dqt: &[bool; 4], dht: &[[bool; 4]; 2]) -> bool {
    let Some(&n) = body.first() else { return false };
    let n = usize::from(n);
    if !(1..=4).contains(&n) || body.len() != 4 + 2 * n {
        return false;
    }
    let (ss, ah) = (body[1 + 2 * n], body[3 + 2 * n] >> 4);
    body[1..1 + 2 * n].as_chunks::<2>().0.iter().all(|c| {
        let Some(&(_, tq)) = comps.iter().find(|&&(id, _)| id == c[0]) else {
            return false;
        };
        let (td, ta) = (usize::from(c[1] >> 4), usize::from(c[1] & 15));
        if td > 3 || ta > 3 {
            return false;
        }
        let quant = dqt[usize::from(tq)];
        match sof {
            // Baseline and extended sequential: DC and AC per scan.
            0xC0 | 0xC1 => quant && dht[0][td] && dht[1][ta],
            // Progressive: DC (the first stage needs the table) or AC.
            0xC2 if ss == 0 => quant && (ah != 0 || dht[0][td]),
            0xC2 => quant && dht[1][ta],
            // Lossless: only the DC table, no quantization.
            0xC3 => dht[0][td],
            // Arithmetic coding: no Huffman tables.
            0xC9 | 0xCA => quant,
            _ => true,
        }
    })
}

/// End of the follow-up images according to MPF (CIPA DC-007): the MP index names size and offset of every
/// further image relative to the TIFF header in the MPF segment. Only applies if the images follow
/// the EOI without gaps (except padding bytes) and each one is itself a complete JPEG.
fn mpf_end(s: &mut Src<'_>, trailer: &JpegTrailer, eoi_end: u64) -> Option<u64> {
    /// Largest gap (padding bytes) before a follow-up image.
    const MAX_GAP: u64 = 64 << 10;
    const MAX_IMAGES: u64 = 32;
    let (base, len) = trailer.mpf?;
    let le = match s.get(base, 4)? {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return None,
    };
    let r16 = |s: &mut Src<'_>, o: u64| if le { s.le16(o) } else { s.be16(o) };
    let r32 = |s: &mut Src<'_>, o: u64| if le { s.le32(o) } else { s.be32(o) };
    let inside = |o: u64, n: u64| o.checked_add(n).is_some_and(|e| e <= len);
    let ifd = r32(s, base + 4)?;
    if !inside(ifd, 2) {
        return None;
    }
    let n = r16(s, base + ifd)?;
    if !inside(ifd + 2, 12 * n) {
        return None;
    }
    // MP entry (0xB002): 16 bytes per image.
    let mut entries = None;
    for i in 0..n {
        let e = base + ifd + 2 + 12 * i;
        if r16(s, e)? == 0xB002 {
            entries = Some((r32(s, e + 4)?, r32(s, e + 8)?));
        }
    }
    let (bytes, at) = entries?;
    let count = bytes / 16;
    if !(2..=MAX_IMAGES).contains(&count) || bytes % 16 != 0 || !inside(at, bytes) {
        return None;
    }
    let mut images = Vec::new();
    for i in 0..count {
        let e = base + at + 16 * i;
        let (size, off) = (r32(s, e + 4)?, r32(s, e + 8)?);
        // Offset 0 is the main image itself.
        if off != 0 {
            images.push((base + off, size));
        }
    }
    images.sort_unstable();
    let mut end = eoi_end;
    for &(at, size) in &images {
        if at < end || at - end > MAX_GAP || at.checked_add(size)? > s.limit {
            return None;
        }
        let mut sub = s.sub(at, size);
        let whole = sub.starts(0, &[0xFF, 0xD8, 0xFF])
            && matches!(jpeg_stream(&mut sub, None), Outcome::Complete(_));
        if !whole {
            return None;
        }
        end = at + size;
    }
    (end > eoi_end).then_some(end)
}

/// End of the attached video of a motion photo: a complete MP4 directly after the
/// image if the image's XMP names a motion photo or the attachment starts with the marker
/// `MotionPhoto_Data`.
fn motion_end(s: &mut Src<'_>, trailer: &JpegTrailer, end: u64) -> Option<u64> {
    let mut at = end;
    let marked = s.limit >= end + 24
        && s.starts(end, &[0, 0, 0x30, 0x0A])
        && s.starts(end + 8, b"MotionPhoto_Data");
    if marked {
        at += 24;
    } else if !trailer.motion {
        return None;
    }
    if at + 12 > s.limit || !s.starts(at + 4, b"ftyp") {
        return None;
    }
    let mut sub = s.sub(at, u64::MAX);
    match super::media::bmff(&mut sub) {
        (Outcome::Complete(n), "mp4" | "mov" | "3gp" | "m4v") => Some(at + n),
        _ => None,
    }
}

// ------------------------------------------------------------------ PNG

/// PNG: valid IHDR, chunks with CRC-32 up to IEND, at least one IDAT whose data starts with a
/// zlib header (for palette images PLTE before it).
pub(super) fn png(s: &mut Src<'_>) -> Outcome {
    const MAX: u64 = 512 << 20;
    let mut off = 8u64;
    let mut first = true;
    let (mut palette, mut need_palette) = (false, false);
    // The first two bytes of the IDAT stream (zlib: CMF, FLG).
    let mut zlib: Vec<u8> = Vec::with_capacity(2);
    loop {
        let fail = if first { Outcome::No } else { Outcome::Open };
        let Some(h) = s.get(off, 8) else { return fail };
        let len = u64::from(u32::from_be_bytes([h[0], h[1], h[2], h[3]]));
        let ty = [h[4], h[5], h[6], h[7]];
        if !ty.iter().all(u8::is_ascii_alphabetic) || len > 0x7FFF_FFFF || off + len > MAX {
            return fail;
        }
        if first {
            if &ty != b"IHDR" || len != 13 {
                return Outcome::No;
            }
            let Some(d) = s.get(off + 8, 13) else {
                return Outcome::No;
            };
            let w = u64::from(u32::from_be_bytes([d[0], d[1], d[2], d[3]]));
            let h = u64::from(u32::from_be_bytes([d[4], d[5], d[6], d[7]]));
            let depth_ok = match d[9] {
                0 => matches!(d[8], 1 | 2 | 4 | 8 | 16),
                3 => matches!(d[8], 1 | 2 | 4 | 8),
                2 | 4 | 6 => matches!(d[8], 8 | 16),
                _ => false,
            };
            let max = 0x7FFF_FFFF;
            if w == 0 || h == 0 || w > max || h > max || !depth_ok || d[10] != 0 || d[11] != 0 {
                return Outcome::No;
            }
            if d[12] > 1 {
                return Outcome::No;
            }
            need_palette = d[9] == 3;
            s.dims = Some((w, h));
        }
        match &ty {
            b"PLTE" => palette = true,
            b"IDAT" if need_palette && !palette => return Outcome::No,
            b"IEND" if len != 0 || zlib.len() < 2 => return Outcome::No,
            _ => {}
        }
        let idat = &ty == b"IDAT";
        let mut crc = crc32fast::Hasher::new();
        crc.update(&ty);
        let (mut p, end) = (off + 8, off + 8 + len);
        while p < end {
            let Some(c) = s.chunk(p) else { return fail };
            let n = c.len().min((end - p) as usize);
            crc.update(&c[..n]);
            if idat && zlib.len() < 2 {
                zlib.extend(c[..n].iter().take(2 - zlib.len()));
                // Deflate, window at most 32 KiB, check bits match, no dictionary.
                if let [cmf, flg] = zlib[..] {
                    let check = (u16::from(cmf) << 8 | u16::from(flg)) % 31 == 0;
                    if cmf & 15 != 8 || cmf >> 4 > 7 || !check || flg & 0x20 != 0 {
                        return Outcome::No;
                    }
                }
            }
            p += n as u64;
        }
        if s.be32(end) != Some(u64::from(crc.finalize())) {
            return fail;
        }
        off = end + 4;
        first = false;
        if &ty == b"IEND" {
            return Outcome::Complete(off);
        }
    }
}

// ------------------------------------------------------------------ GIF, BMP, TIFF

/// GIF: blocks up to the trailer `;`.
pub(super) fn gif(s: &mut Src<'_>) -> Outcome {
    const MAX: u64 = 256 << 20;
    fn table(flags: u8) -> u64 {
        if flags & 0x80 != 0 {
            3 << ((flags & 7) + 1)
        } else {
            0
        }
    }
    fn sub_blocks(s: &mut Src<'_>, off: &mut u64) -> Option<()> {
        loop {
            let n = u64::from(s.u8(*off)?);
            *off += 1 + n;
            if n == 0 {
                return Some(());
            }
        }
    }
    let (Some(w), Some(h), Some(flags)) = (s.le16(6), s.le16(8), s.u8(10)) else {
        return Outcome::No;
    };
    s.dims = Some((w, h));
    let mut off = 13 + table(flags);
    let mut images = 0u32;
    loop {
        let stop = if images > 0 {
            Outcome::Hard(off)
        } else {
            Outcome::No
        };
        if off > MAX {
            return stop;
        }
        let ok = match s.u8(off) {
            Some(0x3B) if images > 0 => return Outcome::Complete(off + 1),
            Some(0x2C) => (|| {
                let flags = s.get(off, 10)?[9];
                off += 10 + table(flags);
                if !(1..=11).contains(&s.u8(off)?) {
                    return None;
                }
                off += 1;
                sub_blocks(s, &mut off)?;
                images += 1;
                Some(())
            })(),
            Some(0x21) => {
                off += 2;
                sub_blocks(s, &mut off)
            }
            _ => None,
        };
        if ok.is_none() {
            return stop;
        }
    }
}

/// BMP: length from the header, checked against dimensions and bit depth.
pub(super) fn bmp(s: &mut Src<'_>) -> Outcome {
    let (Some(size), Some(data), Some(dib)) = (s.le32(2), s.le32(10), s.le32(14)) else {
        return Outcome::No;
    };
    let (w, h, planes, bpp, comp) = if dib == 12 {
        (s.le16(18), s.le16(20), s.le16(22), s.le16(24), Some(0))
    } else {
        let h = s
            .le32(22)
            .map(|v| u64::from((v as u32 as i32).unsigned_abs()));
        (s.le32(18), h, s.le16(26), s.le16(28), s.le32(30))
    };
    let (Some(w), Some(h), Some(1), Some(bpp), Some(comp)) = (w, h, planes, bpp, comp) else {
        return Outcome::No;
    };
    if w == 0 || h == 0 || w > 65_535 || h > 65_535 || !matches!(bpp, 1 | 4 | 8 | 16 | 24 | 32) {
        return Outcome::No;
    }
    if data < 14 + dib || data > 14 + dib + 1024 + 16 {
        return Outcome::No;
    }
    s.dims = Some((w, h));
    let pixels = (w * bpp).div_ceil(32) * 4 * h;
    let len = match comp {
        // Uncompressed (also BITFIELDS): the size follows from the dimensions.
        0 | 3 if size == 0 || size >= data + pixels && size <= data + pixels + 4096 => {
            size.max(data + pixels)
        }
        1 | 2 | 4 | 5 if size > data && size <= 512 << 20 => size,
        _ => return Outcome::No,
    };
    if len <= s.limit {
        Outcome::Complete(len)
    } else {
        Outcome::Open
    }
}

/// TIFF 6.0: extent from the IFDs (values, strips, tiles, sub-IFDs).
pub(super) fn tiff(s: &mut Src<'_>) -> (Outcome, &'static str) {
    const MAX_IFDS: usize = 64;
    const MAX_VALUES: u64 = 1 << 20;
    let le = s.starts(0, b"II");
    let ext = if s.starts(8, b"CR\x02\0") {
        "cr2"
    } else {
        "tif"
    };
    let r16 = |s: &mut Src<'_>, o: u64| if le { s.le16(o) } else { s.be16(o) };
    let r32 = |s: &mut Src<'_>, o: u64| if le { s.le32(o) } else { s.be32(o) };
    let values = |s: &mut Src<'_>, at: u64, ty: u64, n: u64| -> Option<Vec<u64>> {
        (0..n.min(MAX_VALUES))
            .map(|i| match ty {
                3 => r16(s, at + 2 * i),
                4 | 13 => r32(s, at + 4 * i),
                _ => None,
            })
            .collect()
    };
    // Largest image across all IFDs (thumbnails are smaller).
    let mut dims: Option<(u64, u64)> = None;
    let mut walk = |s: &mut Src<'_>| -> Option<(u64, bool)> {
        let mut queue = vec![r32(s, 4)?];
        let (mut extent, mut data, mut seen) = (8u64, false, 0usize);
        while let Some(ifd) = queue.pop() {
            seen += 1;
            if ifd < 8 || seen > MAX_IFDS {
                return None;
            }
            let n = r16(s, ifd)?;
            if n == 0 || n > 1024 {
                return None;
            }
            let (mut prev, mut offs, mut lens) = (0u64, Vec::new(), Vec::new());
            let (mut width, mut height) = (0u64, 0u64);
            for i in 0..n {
                let e = ifd + 2 + 12 * i;
                let (tag, ty, count) = (r16(s, e)?, r16(s, e + 2)?, r32(s, e + 4)?);
                let unit = match ty {
                    1 | 2 | 6 | 7 => 1,
                    3 | 8 => 2,
                    4 | 9 | 11 | 13 => 4,
                    5 | 10 | 12 | 16..=18 => 8,
                    _ => return None,
                };
                if tag < prev {
                    return None;
                }
                prev = tag;
                let bytes = count * unit;
                let at = if bytes <= 4 { e + 8 } else { r32(s, e + 8)? };
                if bytes > 4 {
                    extent = extent.max(at + bytes);
                }
                match tag {
                    256 | 257 if count == 1 && matches!(ty, 3 | 4) => {
                        let v = values(s, at, ty, 1)?[0];
                        if tag == 256 { width = v } else { height = v }
                    }
                    273 | 324 | 513 => offs = values(s, at, ty, count)?,
                    279 | 325 | 514 => lens = values(s, at, ty, count)?,
                    330 | 34665 | 34853 => queue.extend(values(s, at, ty, count.min(16))?),
                    _ => {}
                }
            }
            if width > 0
                && height > 0
                && dims.is_none_or(|(w, h)| w.saturating_mul(h) < width.saturating_mul(height))
            {
                dims = Some((width, height));
            }
            for (o, l) in offs.iter().zip(&lens) {
                extent = extent.max(o + l);
                data = true;
            }
            let next_at = ifd + 2 + 12 * n;
            extent = extent.max(next_at + 4);
            match r32(s, next_at)? {
                0 => {}
                next => queue.push(next),
            }
        }
        Some((extent, data))
    };
    let walked = walk(s);
    s.dims = dims;
    let out = match walked {
        Some((extent, true)) if extent <= s.limit => Outcome::Complete(extent),
        Some(_) => Outcome::Open,
        None if s.short => Outcome::Open,
        None => Outcome::No,
    };
    (out, ext)
}
