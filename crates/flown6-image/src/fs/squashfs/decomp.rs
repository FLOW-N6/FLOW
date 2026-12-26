//! Shared decompression for SquashFS and EROFS: zlib/raw deflate (`flate2`), LZMA-alone,
//! MicroLZMA and xz (`lzma-rs`), LZO1X (`fs::lzo`), LZ4 block (own decoder, which can also
//! unpack partially) and zstd (`ruzstd`).
//!
//! Every function limits the output to `max_out` bytes (protection against decompression bombs);
//! the caller checks whether the returned length fits the format.
//!
//! Format knowledge: LZ4 Block Format (lz4/lz4, `doc/lz4_Block_format.md`), xz file format 1.2.1
//! (tukaani.org, block header and LZMA2 chunk header), MicroLZMA description from the
//! liblzma documentation (`lzma_microlzma_decoder`: the first range coder byte carries the
//! inverted properties).

use crate::{ImageError, Result};
// `bufread` decoders straight on the input slice: no extra buffer and copy per block.
use flate2::bufread::{DeflateDecoder, ZlibDecoder};
use std::io::{self, Read, Write};

/// Method of a compressed block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Codec {
    /// zlib stream (RFC 1950), SquashFS "gzip".
    Zlib,
    /// Raw deflate (RFC 1951), EROFS "deflate".
    Deflate,
    /// LZMA-alone with a 13-byte header (SquashFS "lzma").
    LzmaAlone,
    /// MicroLZMA without header (EROFS "lzma").
    MicroLzma,
    /// xz container with exactly one LZMA2 filter (SquashFS "xz").
    Xz,
    /// LZO1X (SquashFS "lzo").
    Lzo,
    /// LZ4 block without frame (SquashFS "lz4", EROFS "lz4").
    Lz4,
    /// zstd frame (SquashFS and EROFS "zstd").
    Zstd,
}

impl Codec {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Codec::Zlib => "gzip",
            Codec::Deflate => "deflate",
            Codec::LzmaAlone => "lzma",
            Codec::MicroLzma => "lzma (MicroLZMA)",
            Codec::Xz => "xz",
            Codec::Lzo => "lzo",
            Codec::Lz4 => "lz4",
            Codec::Zstd => "zstd",
        }
    }
}

/// Largest dictionary size for MicroLZMA (EROFS: 8 MiB).
const MICROLZMA_DICT: u32 = 8 << 20;

/// Unpacks `input` with `codec`. Returns at most `max_out` bytes; if the stream is longer, it is
/// truncated (`partial`) or an error is reported (`!partial`).
pub(crate) fn decompress(
    codec: Codec,
    input: &[u8],
    max_out: usize,
    partial: bool,
    fmt: &'static str,
) -> Result<Vec<u8>> {
    let bad = |e: &dyn std::fmt::Display| {
        ImageError::corrupt(fmt, format!("{} data broken: {e}", codec.name()))
    };
    // Request one byte more than allowed in order to detect streams that are too long.
    let limit = if partial {
        max_out
    } else {
        max_out.saturating_add(1)
    };
    let mut out = match codec {
        Codec::Zlib => read_limited(ZlibDecoder::new(input), limit).map_err(|e| bad(&e))?,
        Codec::Deflate => read_limited(DeflateDecoder::new(input), limit).map_err(|e| bad(&e))?,
        Codec::Zstd => {
            let mut src = input;
            let dec = ruzstd::decoding::StreamingDecoder::new(&mut src).map_err(|e| bad(&e))?;
            read_limited(dec, limit).map_err(|e| bad(&e))?
        }
        Codec::Lzo => {
            // LZO aborts when the limit is exceeded; not used for partial unpacking.
            super::super::lzo::decompress(input, max_out)
                .ok_or_else(|| bad(&"invalid LZO1X stream"))?
        }
        Codec::Lz4 => lz4_partial(input, limit).map_err(|e| bad(&e))?,
        Codec::LzmaAlone => lzma_alone(input, limit).map_err(|e| bad(&e))?,
        Codec::MicroLzma => microlzma(input, limit).map_err(|e| bad(&e))?,
        Codec::Xz => xz(input, limit, fmt)?,
    };
    if out.len() > max_out {
        if partial {
            out.truncate(max_out);
        } else {
            return Err(ImageError::corrupt(
                fmt,
                format!("{} block unpacks larger than {max_out} bytes", codec.name()),
            ));
        }
    }
    Ok(out)
}

/// Reads at most `limit` bytes from a decoder.
fn read_limited(r: impl Read, limit: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(limit.min(1 << 20));
    r.take(limit as u64).read_to_end(&mut out)?;
    Ok(out)
}

/// Write target with a hard upper limit.
struct Capped {
    out: Vec<u8>,
    limit: usize,
}

impl Write for Capped {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let room = self.limit.saturating_sub(self.out.len());
        if room == 0 && !buf.is_empty() {
            return Err(io::Error::other("output too large"));
        }
        let n = buf.len().min(room);
        self.out.extend_from_slice(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn lzma_err(e: lzma_rs::error::Error) -> io::Error {
    io::Error::other(format!("{e:?}"))
}

/// LZMA-alone: 1 byte properties, 4 bytes dictionary, 8 bytes uncompressed size.
fn lzma_alone(input: &[u8], limit: usize) -> io::Result<Vec<u8>> {
    let size = input
        .get(5..13)
        .and_then(|s| <[u8; 8]>::try_from(s).ok())
        .map(u64::from_le_bytes)
        .ok_or_else(|| io::Error::other("LZMA header truncated"))?;
    if size != u64::MAX && size > limit as u64 {
        return Err(io::Error::other(format!("LZMA size {size} too large")));
    }
    run_lzma(input, limit).map_err(|(e, _)| e)
}

/// Decodes an LZMA-alone stream with bounded memory; on an error also what was already written.
fn run_lzma(stream: &[u8], limit: usize) -> std::result::Result<Vec<u8>, (io::Error, Vec<u8>)> {
    let opts = lzma_rs::decompress::Options {
        unpacked_size: lzma_rs::decompress::UnpackedSize::ReadFromHeader,
        // Window at most as large as the allowed output (+ longest match).
        memlimit: Some(limit.saturating_add(4096)),
        allow_incomplete: false,
    };
    let mut w = Capped {
        out: Vec::with_capacity(limit.min(1 << 20)),
        limit: limit.saturating_add(512),
    };
    let mut rd = stream;
    match lzma_rs::lzma_decompress_with_options(&mut rd, &mut w, &opts) {
        Ok(()) => Ok(w.out),
        Err(e) => Err((lzma_err(e), w.out)),
    }
}

/// MicroLZMA (EROFS): the first byte is `!properties`, followed by the range coder stream
/// without its first (always 0) byte. From it we build an LZMA-alone stream with a known
/// output length `limit`.
///
/// If the stream is longer (partial unpacking) and a match crosses `limit`, `lzma-rs` reports an
/// error. The window size makes it write the first `limit` bytes before that; below the
/// smallest window (4 KiB) the end of that match is searched for instead.
fn microlzma(input: &[u8], limit: usize) -> io::Result<Vec<u8>> {
    let (&first, rest) = input
        .split_first()
        .ok_or_else(|| io::Error::other("MicroLZMA empty"))?;
    let props = !first;
    if props >= 225 {
        return Err(io::Error::other("MicroLZMA properties invalid"));
    }
    /// Smallest window of `lzma-rs`.
    const MIN_WINDOW: usize = 4096;
    /// Longest match.
    const MAX_MATCH: usize = 273;
    let window = u32::try_from(limit.max(MIN_WINDOW)).unwrap_or(MICROLZMA_DICT);
    let mut s = Vec::with_capacity(input.len() + 13);
    s.push(props);
    s.extend_from_slice(&window.to_le_bytes());
    s.extend_from_slice(&(limit as u64).to_le_bytes());
    s.push(0);
    s.extend_from_slice(rest);
    let err = match run_lzma(&s, limit) {
        Ok(out) => return Ok(out),
        Err((_, mut out)) if limit > 0 && out.len() >= limit => {
            out.truncate(limit);
            return Ok(out);
        }
        Err((e, _)) => e,
    };
    if limit < MIN_WINDOW {
        for size in limit + 1..limit + MAX_MATCH {
            s[5..13].copy_from_slice(&(size as u64).to_le_bytes());
            if let Ok(mut out) = run_lzma(&s, size) {
                out.truncate(limit);
                return Ok(out);
            }
        }
    }
    Err(err)
}

/// xz stream with one block and only the LZMA2 filter. Before decoding, the sum of the
/// LZMA2 chunk sizes is checked (protection against bombs, `lzma-rs` buffers LZMA2 completely).
fn xz(input: &[u8], limit: usize, fmt: &'static str) -> Result<Vec<u8>> {
    let corrupt = |d: &str| ImageError::corrupt(fmt, format!("xz data broken: {d}"));
    if input.get(..6) != Some(&[0xFD, b'7', b'z', b'X', b'Z', 0][..]) {
        return Err(corrupt("magic missing"));
    }
    let mut pos = 12usize;
    let hsize = (*input.get(pos).ok_or_else(|| corrupt("no block"))? as usize + 1) * 4;
    let hdr = input
        .get(pos..pos + hsize)
        .ok_or_else(|| corrupt("block header truncated"))?;
    let flags = *hdr.get(1).unwrap_or(&0);
    let nfilters = (flags & 3) as usize + 1;
    let mut p = 2usize;
    if flags & 0x40 != 0 {
        varint(hdr, &mut p).ok_or_else(|| corrupt("block header"))?;
    }
    if flags & 0x80 != 0 {
        varint(hdr, &mut p).ok_or_else(|| corrupt("block header"))?;
    }
    let id = varint(hdr, &mut p).ok_or_else(|| corrupt("filter"))?;
    if nfilters != 1 || id != 0x21 {
        let fid = if id == 0x21 { 0 } else { id };
        return Err(ImageError::Unsupported(format!(
            "xz with filter {} (BCJ/delta) is not supported",
            filter_name(fid)
        )));
    }
    // Walk the LZMA2 chunks and sum up the uncompressed size.
    pos += hsize;
    let mut total = 0u64;
    loop {
        let ctrl = *input.get(pos).ok_or_else(|| corrupt("LZMA2 truncated"))?;
        if ctrl == 0 {
            break;
        }
        let b = |i: usize| input.get(pos + i).copied().map(u64::from);
        let (unp, packed, hdr_len) = match ctrl {
            1 | 2 => {
                let n = (b(1).zip(b(2)).map(|(h, l)| (h << 8 | l) + 1))
                    .ok_or_else(|| corrupt("LZMA2 chunk"))?;
                (n, n, 3)
            }
            0x80..=0xFF => {
                let unp = b(1)
                    .zip(b(2))
                    .map(|(h, l)| ((u64::from(ctrl) & 0x1F) << 16 | h << 8 | l) + 1)
                    .ok_or_else(|| corrupt("LZMA2 chunk"))?;
                let packed = b(3)
                    .zip(b(4))
                    .map(|(h, l)| (h << 8 | l) + 1)
                    .ok_or_else(|| corrupt("LZMA2 chunk"))?;
                (unp, packed, if ctrl >= 0xC0 { 6 } else { 5 })
            }
            _ => return Err(corrupt("LZMA2 control byte invalid")),
        };
        total = total.saturating_add(unp);
        if total > limit as u64 {
            return Err(ImageError::corrupt(
                fmt,
                format!("xz block unpacks larger than {limit} bytes"),
            ));
        }
        pos = pos
            .checked_add(hdr_len + packed as usize)
            .ok_or_else(|| corrupt("LZMA2 chunk"))?;
    }
    // Only one block is checked: after the padding and checksum the index must follow
    // (indicator 0). A second block would be unpacked unchecked and entirely in memory.
    let check = match input.get(7).map(|f| f & 0x0F) {
        Some(0) => 0usize,
        Some(t) => 4usize << ((t as usize - 1) / 3),
        None => return Err(corrupt("stream flags missing")),
    };
    let block_end = (pos + 1).next_multiple_of(4).saturating_add(check);
    if input.get(block_end).copied() != Some(0) {
        return Err(corrupt("more than one block or index missing"));
    }
    // Skip the index and check the footer's backward size: `lzma-rs` computes `+ 1` with it
    // unchecked (overflow at u32::MAX).
    let mut p = block_end + 1;
    let records = varint(input, &mut p).ok_or_else(|| corrupt("index"))?;
    if records != 1 {
        return Err(corrupt("index does not match a single block"));
    }
    for _ in 0..2 {
        varint(input, &mut p).ok_or_else(|| corrupt("index"))?;
    }
    // Index (padded to 4) with CRC32, then footer: CRC32, backward size.
    let backward = (p - block_end)
        .next_multiple_of(4)
        .saturating_add(block_end + 8);
    let bsize = input
        .get(backward..backward.saturating_add(4))
        .ok_or_else(|| corrupt("footer missing"))?;
    if bsize == [0xFF; 4] {
        return Err(corrupt("Backward Size invalid"));
    }
    let mut w = Capped {
        out: Vec::with_capacity(limit.min(1 << 20)),
        limit,
    };
    let mut rd = input;
    lzma_rs::xz_decompress(&mut rd, &mut w).map_err(|e| corrupt(&format!("{:?}", lzma_err(e))))?;
    Ok(w.out)
}

fn filter_name(id: u64) -> String {
    match id {
        0x03 => "Delta".into(),
        0x04 => "x86".into(),
        0x05 => "PowerPC".into(),
        0x06 => "IA-64".into(),
        0x07 => "ARM".into(),
        0x08 => "ARM-Thumb".into(),
        0x09 => "SPARC".into(),
        0x0A => "ARM64".into(),
        0x0B => "RISC-V".into(),
        0 => "chain".into(),
        n => format!("0x{n:x}"),
    }
}

/// Variable-length integer (xz, 7 bits per byte, at most 9 bytes).
fn varint(b: &[u8], pos: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    for i in 0..9 {
        let x = *b.get(*pos)?;
        *pos += 1;
        v |= u64::from(x & 0x7F) << (7 * i);
        if x & 0x80 == 0 {
            return Some(v);
        }
    }
    None
}

/// LZ4 block decoder that stops after `limit` output bytes (EROFS unpacks partially).
pub(crate) fn lz4_partial(input: &[u8], limit: usize) -> io::Result<Vec<u8>> {
    let err = |m: &str| io::Error::other(m.to_string());
    let mut out: Vec<u8> = Vec::with_capacity(limit.min(1 << 20));
    let mut ip = 0usize;
    let len_ext = |ip: &mut usize, mut n: usize| -> io::Result<usize> {
        if n == 15 {
            loop {
                let b = *input.get(*ip).ok_or_else(|| err("LZ4 length truncated"))?;
                *ip += 1;
                n = n.checked_add(b as usize).ok_or_else(|| err("LZ4 length"))?;
                if b != 255 {
                    break;
                }
            }
        }
        Ok(n)
    };
    while ip < input.len() && out.len() < limit {
        let token = input[ip];
        ip += 1;
        let lit = len_ext(&mut ip, (token >> 4) as usize)?;
        let end = ip.checked_add(lit).ok_or_else(|| err("LZ4 literal"))?;
        let src = input
            .get(ip..end)
            .ok_or_else(|| err("LZ4 literal truncated"))?;
        let take = src.len().min(limit - out.len());
        out.extend_from_slice(&src[..take]);
        ip = end;
        if ip >= input.len() || out.len() >= limit {
            break;
        }
        let off = input
            .get(ip..ip + 2)
            .map(|s| u16::from_le_bytes([s[0], s[1]]) as usize)
            .ok_or_else(|| err("LZ4 offset truncated"))?;
        ip += 2;
        if off == 0 || off > out.len() {
            return Err(err("LZ4 offset invalid"));
        }
        let mlen = len_ext(&mut ip, (token & 15) as usize)?
            .checked_add(4)
            .ok_or_else(|| err("LZ4 length"))?;
        let mlen = mlen.min(limit - out.len());
        let start = out.len() - off;
        if off >= mlen {
            out.extend_from_within(start..start + mlen);
        } else {
            for k in 0..mlen {
                let b = out[start + k];
                out.push(b);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn lz4_roundtrip_and_partial() {
        let data: Vec<u8> = (0..50_000u32)
            .map(|i| (i % 251) as u8 ^ (i / 777) as u8)
            .collect();
        let c = lz4_flex::block::compress(&data);
        assert_eq!(lz4_partial(&c, data.len()).unwrap(), data);
        assert_eq!(lz4_partial(&c, 1000).unwrap(), &data[..1000]);
        let out = decompress(Codec::Lz4, &c, data.len(), false, "t").unwrap();
        assert_eq!(out, data);
        assert!(decompress(Codec::Lz4, &c, 100, false, "t").is_err());
    }

    #[test]
    fn xz_with_bcj_filter_is_unsupported() {
        // Stream header, then block header with two filters: x86 BCJ (0x04) and LZMA2 (0x21)
        let mut s = vec![0xFD, b'7', b'z', b'X', b'Z', 0, 0, 4, 0, 0, 0, 0];
        s.extend_from_slice(&[2, 0x01, 0x04, 0x00, 0x21, 0x01, 0x16, 0, 0, 0, 0, 0]);
        s.extend_from_slice(&[0; 16]);
        match decompress(Codec::Xz, &s, 4096, false, "t") {
            Err(ImageError::Unsupported(m)) => assert!(m.contains("x86"), "{m}"),
            other => panic!("expected Unsupported, got {other:?}"),
        }
    }

    /// An xz stream with two blocks is rejected: only the first is checked against the limit,
    /// a second could be a bomb.
    #[test]
    fn xz_second_block_is_rejected() {
        let data: Vec<u8> = (0..5000u32).map(|i| (i % 13) as u8).collect();
        let mut one = Vec::new();
        lzma_rs::xz_compress(&mut &data[..], &mut one).unwrap();
        assert_eq!(
            decompress(Codec::Xz, &one, data.len(), false, "t").unwrap(),
            data
        );
        // Index starts before the 12-byte footer; backward size gives its length.
        let n = one.len();
        let bsize = (u32::from_le_bytes(one[n - 8..n - 4].try_into().unwrap()) as usize + 1) * 4;
        let index = n - 12 - bsize;
        let mut two = one[..index].to_vec();
        two.extend_from_slice(&one[12..index]);
        two.extend_from_slice(&one[index..]);
        let e = decompress(Codec::Xz, &two, 1 << 20, false, "t").unwrap_err();
        assert!(e.to_string().contains("more than one block"), "{e}");
    }

    /// Backward size u32::MAX in the footer: `lzma-rs` would run into an overflow.
    #[test]
    fn xz_footer_backward_size_max_is_rejected() {
        let data = b"hallo hallo hallo".repeat(50);
        let mut s = Vec::new();
        lzma_rs::xz_compress(&mut &data[..], &mut s).unwrap();
        let n = s.len();
        s[n - 8..n - 4].fill(0xFF);
        let e = decompress(Codec::Xz, &s, 1 << 20, false, "t").unwrap_err();
        assert!(e.to_string().contains("Backward Size"), "{e}");
    }

    #[test]
    fn microlzma_matches_lzma_alone() {
        // Turn an LZMA-alone stream (lzma-rs encoder) into MicroLZMA: drop the header, replace
        // the first range coder byte (0) with !properties.
        let data: Vec<u8> = (0..20_000u32)
            .map(|i| (i % 97) as u8 ^ (i / 300) as u8)
            .collect();
        let mut alone = Vec::new();
        lzma_rs::lzma_compress(&mut &data[..], &mut alone).unwrap();
        assert_eq!(alone[13], 0);
        let mut micro = vec![!alone[0]];
        micro.extend_from_slice(&alone[14..]);
        let out = decompress(Codec::MicroLzma, &micro, data.len(), true, "t").unwrap();
        assert_eq!(out, data);
        let out = decompress(Codec::MicroLzma, &micro, 777, true, "t").unwrap();
        assert_eq!(out, &data[..777]);
    }

    /// Partial unpacking that ends inside a match (5000 × `a`, encoded by liblzma).
    #[test]
    fn microlzma_partial_inside_a_match() {
        let micro = [
            !93u8, 48, 239, 251, 191, 254, 163, 177, 94, 229, 248, 63, 178, 170, 38, 85, 248, 104,
            112, 65, 112, 21, 15, 141, 253, 30, 53, 208, 144, 128, 223, 255, 253, 132, 16, 0,
        ];
        for n in [1usize, 2, 100, 777, 4095, 4096, 4097, 4999, 5000] {
            let out = decompress(Codec::MicroLzma, &micro, n, true, "t").unwrap();
            assert!(out == vec![b'a'; n], "{n}");
        }
        assert!(decompress(Codec::MicroLzma, &micro[..12], 4999, true, "t").is_err());
    }

    #[test]
    fn hostile_inputs_do_not_panic() {
        let mut seed = 0x1234_5678_9abc_def0u64;
        for n in 0..2000usize {
            let len = n % 300;
            let buf: Vec<u8> = (0..len)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    seed as u8
                })
                .collect();
            for c in [
                Codec::Zlib,
                Codec::Deflate,
                Codec::LzmaAlone,
                Codec::MicroLzma,
                Codec::Xz,
                Codec::Lzo,
                Codec::Lz4,
                Codec::Zstd,
            ] {
                let _ = decompress(c, &buf, 8192, n % 2 == 0, "t");
            }
        }
        // LZMA-alone with a huge alleged size and a huge dictionary
        let mut bomb = vec![0x5D, 0xFF, 0xFF, 0xFF, 0xFF];
        bomb.extend_from_slice(&u64::MAX.to_le_bytes());
        bomb.extend(std::iter::repeat_n(0u8, 64));
        let _ = decompress(Codec::LzmaAlone, &bomb, 8192, false, "t");
    }
}
