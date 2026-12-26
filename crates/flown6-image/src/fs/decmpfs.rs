//! Transparent compression of APFS and HFS+ (`com.apple.decmpfs`), following the public
//! format descriptions (libyal "Apple File System (APFS)" / "HFS+", section
//! "Compressed data"). Supported: types 1 and 9 (uncompressed in the attribute), type 3 (zlib in the
//! attribute), type 4 (zlib in the resource fork, 64 KiB blocks), types 7/8 (LZVN in the attribute or in the
//! resource fork respectively, ADR 0058; own decoder based on the public LZVN description), type 10
//! (uncompressed in the resource fork) and types 11/12 (LZFSE in the attribute or in the resource
//! fork, [`super::lzfse`]). Other types yield `Unsupported`.

use super::util::{MAX_META_READ, RunReader, gaps, le32, le64, seek_pos};
use crate::{ImageError, ReadSeek, Result};
use flate2::bufread::ZlibDecoder;
use std::io::{self, Cursor, Read, Seek, SeekFrom};

pub(crate) const XATTR_NAME: &str = "com.apple.decmpfs";
pub(crate) const RSRC_NAME: &str = "com.apple.ResourceFork";
/// BSD flag UF_COMPRESSED.
pub(crate) const UF_COMPRESSED: u32 = 0x20;

const MAGIC: u32 = 0x636D_7066; // "fpmc"
const BLOCK: u64 = 65536;
/// Upper limit for data decompressed in one piece in memory (types 1, 3, 7 and 9).
const MAX_INLINE: u64 = 64 << 20;

/// (compression type, uncompressed size) from the decmpfs header.
pub(crate) fn header(x: &[u8]) -> Option<(u32, u64)> {
    (x.len() >= 16 && le32(x, 0) == MAGIC).then(|| (le32(x, 4), le64(x, 8)))
}

/// Does this type need the resource fork?
pub(crate) fn needs_rsrc(x: &[u8]) -> bool {
    matches!(header(x), Some((4 | 8 | 10 | 12 | 14, _)))
}

/// Opens the decompressed data; `rsrc` is the resource fork (if present).
pub(crate) fn open(
    x: &[u8],
    rsrc: Option<RunReader>,
    fmt: &'static str,
) -> Result<Box<dyn ReadSeek + 'static>> {
    let (ty, size) = header(x).ok_or_else(|| ImageError::corrupt(fmt, "invalid decmpfs header"))?;
    let payload = x.get(16..).unwrap_or(&[]);
    match ty {
        1 | 3 | 7 | 9 | 11 => {
            if size > MAX_INLINE {
                return Err(ImageError::corrupt(fmt, "decmpfs inline data too large"));
            }
            let data = match ty {
                1 => payload.to_vec(),
                // Type 9: raw data preceded by the marker byte 0xCC.
                9 => payload.strip_prefix(&[0xCC]).unwrap_or(payload).to_vec(),
                3 => inflate_block(payload, size, fmt)?,
                11 => lzfse_block(payload, size).map_err(|e| ImageError::corrupt(fmt, e))?,
                _ => lzvn_block(payload, size).map_err(|e| ImageError::corrupt(fmt, e))?,
            };
            let mut data = data;
            if (data.len() as u64) < size {
                return Err(ImageError::corrupt(
                    fmt,
                    format!("decmpfs data incomplete ({} of {size} bytes)", data.len()),
                ));
            }
            data.truncate(size as usize);
            Ok(Box::new(Cursor::new(data)))
        }
        4 | 10 => {
            let rsrc =
                rsrc.ok_or_else(|| ImageError::corrupt(fmt, "resource fork for decmpfs missing"))?;
            if ty == 10 {
                if !gaps(rsrc.runs(), size.min(rsrc.size())).is_empty() {
                    return Err(ImageError::corrupt(
                        fmt,
                        "resource fork for decmpfs incomplete",
                    ));
                }
                return Ok(Box::new(Truncated {
                    inner: rsrc,
                    size,
                    pos: 0,
                }));
            }
            Ok(Box::new(ZlibFork::new(rsrc, size, fmt)?))
        }
        8 | 12 => {
            let rsrc =
                rsrc.ok_or_else(|| ImageError::corrupt(fmt, "resource fork for decmpfs missing"))?;
            let codec = if ty == 8 { Codec::Lzvn } else { Codec::Lzfse };
            Ok(Box::new(ZlibFork::new_table(rsrc, size, fmt, codec)?))
        }
        t => Err(ImageError::Unsupported(format!(
            "APFS/HFS+ compression decmpfs type {t}"
        ))),
    }
}

/// An LZFSE block: an LZFSE stream (`bvx…`); if it starts with 0xFF instead, raw data follows.
fn lzfse_block(data: &[u8], max: u64) -> std::result::Result<Vec<u8>, String> {
    if data.first() == Some(&0xFF) {
        return Ok(data[1..].iter().take(max as usize).copied().collect());
    }
    super::lzfse::decode(data, max as usize)
}

/// An LZVN block; if it starts with 0x06, raw data follows.
fn lzvn_block(data: &[u8], max: u64) -> std::result::Result<Vec<u8>, String> {
    if data.first() == Some(&0x06) {
        return Ok(data[1..].iter().take(max as usize).copied().collect());
    }
    lzvn_decode(data, max as usize)
}

/// LZVN decoder based on the public description (Apple, `lzvn_decode_base.c`, BSD licence):
/// opcodes with literal length (L), match length (M) and distance (D):
/// `sml_d LLMMMDDD D8`, `med_d 101LLMMM w16 (M=(MMM<<2|w&3)+3, D=w>>2)`, `lrg_d LLMMM111 D16`,
/// `pre_d LLMMM110` (last distance), `sml_m 1111MMMM`, `lrg_m 0xF0 M8+16`, `sml_l 1110LLLL`,
/// `lrg_l 0xE0 L8+16`, `eos 0x06`, `nop 0x0E/0x16`; literals follow the opcode, then the match.
pub(crate) fn lzvn_decode(src: &[u8], max: usize) -> std::result::Result<Vec<u8>, String> {
    let mut out: Vec<u8> = Vec::with_capacity(max.min(1 << 20));
    lzvn_decode_into(src, &mut out, max)?;
    Ok(out)
}

/// Like [`lzvn_decode`], appending to `out` until it holds `max` bytes; distances may reach back
/// into what `out` already holds (LZVN blocks inside an LZFSE stream, [`super::lzfse`]).
pub(crate) fn lzvn_decode_into(
    src: &[u8],
    out: &mut Vec<u8>,
    max: usize,
) -> std::result::Result<(), String> {
    let mut p = 0usize;
    let mut d_prev = 0usize;
    let bad = |m: &str| format!("LZVN: {m}");
    while p < src.len() && out.len() < max {
        let op = src[p];
        let (lit, mlen, dist, used): (usize, usize, Option<usize>, usize);
        match op {
            0x06 => break, // eos
            0x0E | 0x16 => {
                p += 1;
                continue;
            }
            0x1E | 0x26 | 0x2E | 0x36 | 0x3E | 0x70..=0x7F | 0xD0..=0xDF => {
                return Err(bad("invalid opcode"));
            }
            0xE0 => {
                let n = *src.get(p + 1).ok_or_else(|| bad("truncated"))? as usize;
                (lit, mlen, dist, used) = (n + 16, 0, None, 2);
            }
            0xE1..=0xEF => (lit, mlen, dist, used) = ((op & 0x0F) as usize, 0, None, 1),
            0xF0 => {
                let n = *src.get(p + 1).ok_or_else(|| bad("truncated"))? as usize;
                (lit, mlen, dist, used) = (0, n + 16, Some(d_prev), 2);
            }
            0xF1..=0xFF => (lit, mlen, dist, used) = (0, (op & 0x0F) as usize, Some(d_prev), 1),
            0xA0..=0xBF => {
                let w = u16::from_le_bytes([
                    *src.get(p + 1).ok_or_else(|| bad("truncated"))?,
                    *src.get(p + 2).ok_or_else(|| bad("truncated"))?,
                ]) as usize;
                let l = ((op >> 3) & 3) as usize;
                let m = ((((op & 7) as usize) << 2) | (w & 3)) + 3;
                (lit, mlen, dist, used) = (l, m, Some(w >> 2), 3);
            }
            _ => {
                let l = (op >> 6) as usize;
                let m = ((op >> 3) & 7) as usize + 3;
                match op & 7 {
                    6 => (lit, mlen, dist, used) = (l, m, Some(d_prev), 1),
                    7 => {
                        let d = u16::from_le_bytes([
                            *src.get(p + 1).ok_or_else(|| bad("truncated"))?,
                            *src.get(p + 2).ok_or_else(|| bad("truncated"))?,
                        ]) as usize;
                        (lit, mlen, dist, used) = (l, m, Some(d), 3);
                    }
                    _ => {
                        let d = (((op & 7) as usize) << 8)
                            | *src.get(p + 1).ok_or_else(|| bad("truncated"))? as usize;
                        (lit, mlen, dist, used) = (l, m, Some(d), 2);
                    }
                }
            }
        }
        p += used;
        if lit > 0 {
            let l = src
                .get(p..p + lit)
                .ok_or_else(|| bad("literals truncated"))?;
            out.extend_from_slice(l);
            p += lit;
        }
        if mlen > 0 {
            let d = dist.unwrap_or(d_prev);
            if d == 0 || d > out.len() {
                return Err(bad("distance out of range"));
            }
            d_prev = d;
            let start = out.len() - d;
            if d >= mlen {
                out.extend_from_within(start..start + mlen);
            } else {
                // Overlapping match (repeats the last `d` bytes): byte by byte.
                for i in 0..mlen {
                    let b = out[start + i];
                    out.push(b);
                }
            }
        }
    }
    out.truncate(max);
    Ok(())
}

/// A zlib block; if the low nibble of the first byte is 0xF, raw data follows.
fn inflate_block(data: &[u8], max: u64, fmt: &'static str) -> Result<Vec<u8>> {
    if data.first().is_some_and(|b| b & 0x0F == 0x0F) {
        return Ok(data[1..].iter().take(max as usize).copied().collect());
    }
    // `bufread` decoder straight on the slice: no extra 32 KiB buffer and copy per block.
    let mut out = Vec::with_capacity(max.min(BLOCK) as usize);
    ZlibDecoder::new(data)
        .take(max)
        .read_to_end(&mut out)
        .map_err(|e| ImageError::corrupt(fmt, format!("zlib error in decmpfs: {e}")))?;
    Ok(out)
}

/// Resource fork with block table (type 4), decompressed block by block.
struct ZlibFork {
    rsrc: RunReader,
    blocks: Vec<(u64, u32)>,
    size: u64,
    pos: u64,
    cache: Option<(usize, Vec<u8>)>,
    fmt: &'static str,
    codec: Codec,
}

/// Compression of the blocks in the resource fork.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Codec {
    /// Type 4.
    Zlib,
    /// Type 8.
    Lzvn,
    /// Type 12.
    Lzfse,
}

impl ZlibFork {
    fn new(rsrc: RunReader, size: u64, fmt: &'static str) -> Result<ZlibFork> {
        // Resource fork header (big endian): data offset; there length (BE), then block table (LE)
        let mut hdr = [0u8; 16];
        rsrc.read_exact_at(0, &mut hdr)?;
        let data_off = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as u64;
        let base = data_off + 4;
        let mut n = [0u8; 4];
        rsrc.read_exact_at(base, &mut n)?;
        let count = u32::from_le_bytes(n) as u64;
        if count != size.div_ceil(BLOCK)
            || count > rsrc.size() / 8
            || count * 8 > MAX_META_READ as u64
        {
            return Err(ImageError::corrupt(
                fmt,
                "decmpfs block table does not match the size",
            ));
        }
        let mut table = vec![0u8; (count * 8) as usize];
        rsrc.read_exact_at(base + 4, &mut table)?;
        let blocks = table
            .as_chunks::<8>()
            .0
            .iter()
            .map(|e| (base + le32(e, 0) as u64, le32(e, 4)))
            .collect();
        Ok(ZlibFork {
            rsrc,
            blocks,
            size,
            pos: 0,
            cache: None,
            fmt,
            codec: Codec::Zlib,
        })
    }

    /// Types 8 and 12: the resource fork starts directly with `n+1` offsets (u32 LE) of the
    /// LZVN or LZFSE blocks.
    fn new_table(rsrc: RunReader, size: u64, fmt: &'static str, codec: Codec) -> Result<ZlibFork> {
        let count = size.div_ceil(BLOCK);
        if (count + 1) * 4 > MAX_META_READ as u64 || (count + 1) * 4 > rsrc.size() {
            return Err(ImageError::corrupt(
                fmt,
                "decmpfs block table does not match the size",
            ));
        }
        let mut table = vec![0u8; ((count + 1) * 4) as usize];
        rsrc.read_exact_at(0, &mut table)?;
        let offs: Vec<u64> = table
            .as_chunks::<4>()
            .0
            .iter()
            .map(|e| u64::from(le32(e, 0)))
            .collect();
        if offs[0] != (count + 1) * 4 || offs.windows(2).any(|w| w[1] < w[0]) {
            return Err(ImageError::corrupt(fmt, "invalid decmpfs block table"));
        }
        let blocks = offs
            .windows(2)
            .map(|w| (w[0], (w[1] - w[0]) as u32))
            .collect();
        Ok(ZlibFork {
            rsrc,
            blocks,
            size,
            pos: 0,
            cache: None,
            fmt,
            codec,
        })
    }

    fn load(&mut self, i: usize) -> io::Result<()> {
        if self.cache.as_ref().is_some_and(|c| c.0 == i) {
            return Ok(());
        }
        let &(off, len) = self
            .blocks
            .get(i)
            .ok_or_else(|| io::Error::other("decmpfs block missing"))?;
        if len as u64 > 2 * BLOCK {
            return Err(io::Error::other("decmpfs block too large"));
        }
        let mut raw = vec![0u8; len as usize];
        self.rsrc.read_exact_at(off, &mut raw)?;
        let want = BLOCK.min(self.size - i as u64 * BLOCK);
        let mut data = match self.codec {
            Codec::Lzvn => lzvn_block(&raw, want).map_err(io::Error::other)?,
            Codec::Lzfse => lzfse_block(&raw, want).map_err(io::Error::other)?,
            Codec::Zlib => inflate_block(&raw, want, self.fmt).map_err(io::Error::other)?,
        };
        if (data.len() as u64) < want {
            return Err(io::Error::other(format!(
                "decmpfs block {i} incomplete ({} of {want} bytes)",
                data.len()
            )));
        }
        data.truncate(want as usize);
        self.cache = Some((i, data));
        Ok(())
    }
}

impl Read for ZlibFork {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.size || buf.is_empty() {
            return Ok(0);
        }
        let i = (self.pos / BLOCK) as usize;
        self.load(i)?;
        let rel = (self.pos % BLOCK) as usize;
        let data = self.cache.as_ref().map_or(&[][..], |c| &c.1[..]);
        let n = buf.len().min(data.len().saturating_sub(rel));
        if n == 0 {
            return Ok(0);
        }
        buf[..n].copy_from_slice(&data[rel..rel + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for ZlibFork {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.pos = seek_pos(self.pos, self.size, pos)?;
        Ok(self.pos)
    }
}

/// Resource fork with raw data (type 10) from offset 0, limited to `size`.
struct Truncated {
    inner: RunReader,
    size: u64,
    pos: u64,
}

impl Read for Truncated {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.size {
            return Ok(0);
        }
        let n = (buf.len() as u64).min(self.size - self.pos) as usize;
        let got = self.inner.read_at(self.pos, &mut buf[..n])?;
        self.pos += got as u64;
        Ok(got)
    }
}

impl Seek for Truncated {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.pos = seek_pos(self.pos, self.size, pos)?;
        Ok(self.pos)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::{BlockDevice, MemDevice};
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write;
    use std::sync::Arc;

    fn hdr(ty: u32, size: u64) -> Vec<u8> {
        let mut h = MAGIC.to_le_bytes().to_vec();
        h.extend_from_slice(&ty.to_le_bytes());
        h.extend_from_slice(&size.to_le_bytes());
        h
    }

    fn zlib(d: &[u8]) -> Vec<u8> {
        let mut e = ZlibEncoder::new(Vec::new(), Compression::default());
        e.write_all(d).unwrap();
        e.finish().unwrap()
    }

    fn read(mut r: Box<dyn ReadSeek>) -> Vec<u8> {
        let mut v = Vec::new();
        r.read_to_end(&mut v).unwrap();
        v
    }

    #[test]
    fn lzvn_med_d() {
        // "abcdefgh" literal, then med_d: L=0, M = (1<<2 | 1) + 3 = 8, D = 8 → repetition.
        let w: u16 = (8 << 2) | 1;
        let mut s = vec![0xE8];
        s.extend_from_slice(b"abcdefgh");
        s.push(0xA0 | 1);
        s.extend_from_slice(&w.to_le_bytes());
        s.push(0x06);
        assert_eq!(lzvn_decode(&s, 100).unwrap(), b"abcdefghabcdefgh");
    }

    #[test]
    fn lzvn_streams() {
        // Literals "abcd" (sml_l), then match length 4 from distance 4 (sml_d L=0 M=1 D=4), eos.
        let s = [
            0xE4, b'a', b'b', b'c', b'd', 0x08, 0x04, 0x06, 0, 0, 0, 0, 0, 0, 0,
        ];
        assert_eq!(lzvn_decode(&s, 100).unwrap(), b"abcdabcd");
        // pre_d with literal: L=1 'x', M=3 with last distance.
        let s2 = [0xE4, b'a', b'b', b'c', b'd', 0x08, 0x04, 0x46, b'x', 0x06];
        assert_eq!(lzvn_decode(&s2, 100).unwrap(), b"abcdabcdxbcd");
        // sml_m: 0xF2 = match 2 with last distance.
        let s3 = [0xE2, b'z', b'y', 0x00, 0x02, 0xF2, 0x06];
        assert_eq!(lzvn_decode(&s3, 100).unwrap(), b"zyzyzyz");
        assert!(lzvn_decode(&[0x08, 0x05], 10).is_err());
        let mut x = hdr(7, 8);
        x.extend_from_slice(&s);
        assert_eq!(read(open(&x, None, "t").unwrap()), b"abcdabcd");
        let mut x = hdr(9, 3);
        x.extend_from_slice(b"\xCCraw");
        assert_eq!(read(open(&x, None, "t").unwrap()), b"raw");
    }

    #[test]
    fn inline_types() {
        let mut x = hdr(1, 5);
        x.extend_from_slice(b"hello");
        assert_eq!(read(open(&x, None, "t").unwrap()), b"hello");
        let mut x = hdr(3, 11);
        x.extend_from_slice(&zlib(b"hello world"));
        assert_eq!(read(open(&x, None, "t").unwrap()), b"hello world");
        let mut x = hdr(3, 3);
        x.extend_from_slice(b"\xFFabc");
        assert_eq!(read(open(&x, None, "t").unwrap()), b"abc");
        assert!(matches!(
            open(&hdr(99, 3), None, "t"),
            Err(ImageError::Unsupported(_))
        ));
        assert!(open(b"short", None, "t").is_err());
    }

    /// Data that unpacks to less than the stated size is an error, not a file padded with zeros.
    #[test]
    fn short_data_is_an_error() {
        let fails = |x: &[u8]| match open(x, None, "t") {
            Err(_) => true,
            Ok(mut r) => r.read_to_end(&mut Vec::new()).is_err(),
        };
        for (ty, data) in [(3, zlib(b"short")), (9, b"\xCCshort".to_vec())] {
            let mut x = hdr(ty, 5);
            x.extend_from_slice(&data);
            assert!(!fails(&x), "type {ty}");
            let mut x = hdr(ty, 500);
            x.extend_from_slice(&data);
            assert!(fails(&x), "type {ty}");
        }
    }

    #[test]
    fn resource_fork_type4() {
        // 70 000 bytes → two blocks; second block raw (0xFF prefix)
        let content: Vec<u8> = (0..70_000u32).map(|i| (i % 251) as u8).collect();
        let b0 = zlib(&content[..65536]);
        let mut b1 = vec![0xFF];
        b1.extend_from_slice(&content[65536..]);
        let data_off = 256u32;
        let table_len = 4 + 2 * 8;
        let mut fork = vec![0u8; 256];
        fork[..4].copy_from_slice(&data_off.to_be_bytes());
        let body_len = (table_len + b0.len() + b1.len()) as u32;
        fork.extend_from_slice(&body_len.to_be_bytes());
        fork.extend_from_slice(&2u32.to_le_bytes());
        fork.extend_from_slice(&(table_len as u32).to_le_bytes());
        fork.extend_from_slice(&(b0.len() as u32).to_le_bytes());
        fork.extend_from_slice(&((table_len + b0.len()) as u32).to_le_bytes());
        fork.extend_from_slice(&(b1.len() as u32).to_le_bytes());
        fork.extend_from_slice(&b0);
        fork.extend_from_slice(&b1);
        let len = fork.len() as u64;
        let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(fork));
        let runs = vec![super::super::util::Run {
            logical: 0,
            len,
            phys: Some(0),
        }];
        let rsrc = RunReader::new(dev, runs, len);
        let mut r = open(&hdr(4, 70_000), Some(rsrc), "t").unwrap();
        r.seek(SeekFrom::Start(65530)).unwrap();
        let mut b = [0u8; 12];
        r.read_exact(&mut b).unwrap();
        assert_eq!(&b[..], &content[65530..65542]);
        r.seek(SeekFrom::Start(0)).unwrap();
        assert_eq!(read(r), content);
    }

    #[test]
    fn lzfse_inline_and_resource_fork() {
        use super::super::lzfse::tests::{reference, sample};
        // Type 11: LZFSE stream in the attribute; also the raw form (0xFF prefix).
        let mut x = hdr(11, 3000);
        x.extend_from_slice(&reference("small.lzfse"));
        assert_eq!(read(open(&x, None, "t").unwrap()), sample(3000, 1));
        let mut x = hdr(11, 3);
        x.extend_from_slice(&[0xFF, 1, 2, 3]);
        assert_eq!(read(open(&x, None, "t").unwrap()), vec![1, 2, 3]);
        // Type 12: block table (little endian) at the start of the fork; first block LZFSE,
        // second block raw.
        let b0 = reference("block.lzfse");
        let tail: Vec<u8> = (0..4_464u32).map(|i| (i % 249) as u8).collect();
        let mut b1 = vec![0xFF];
        b1.extend_from_slice(&tail);
        let table = 3 * 4;
        let mut fork = Vec::new();
        for off in [table, table + b0.len(), table + b0.len() + b1.len()] {
            fork.extend_from_slice(&(off as u32).to_le_bytes());
        }
        fork.extend_from_slice(&b0);
        fork.extend_from_slice(&b1);
        let len = fork.len() as u64;
        let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(fork));
        let runs = vec![super::super::util::Run {
            logical: 0,
            len,
            phys: Some(0),
        }];
        let rsrc = RunReader::new(dev, runs, len);
        let mut want = sample(65_536, 2);
        want.extend_from_slice(&tail);
        let mut r = open(&hdr(12, want.len() as u64), Some(rsrc), "t").unwrap();
        r.seek(SeekFrom::Start(65_530)).unwrap();
        let mut b = [0u8; 12];
        r.read_exact(&mut b).unwrap();
        assert_eq!(&b[..], &want[65_530..65_542]);
        r.seek(SeekFrom::Start(0)).unwrap();
        assert_eq!(read(r), want);
    }

    /// Hardening: random and malicious LZVN streams do not panic, the output stays within the
    /// given size; type 3/4 headers with absurd sizes are rejected.
    #[test]
    fn hostile_lzvn_and_headers() {
        let mut x: u64 = 0x2545_F491_4F6C_DD1D;
        for n in 0..3000usize {
            let v: Vec<u8> = (0..n % 512)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    x as u8
                })
                .collect();
            if let Ok(out) = lzvn_decode(&v, 4096) {
                assert!(out.len() <= 4096);
            }
        }
        // Lots of large matches on one byte: at most `max`.
        // 1 literal, match length 3 distance 1 (sets the last distance), then lrg_m.
        let mut bomb = vec![0xE1, b'a', 0x00, 0x01];
        bomb.extend(std::iter::repeat_n([0xF0, 0xFF], 100_000).flatten());
        assert_eq!(lzvn_decode(&bomb, 10_000).unwrap().len(), 10_000);
        // Inline type with huge size.
        assert!(open(&hdr(1, u64::MAX), None, "t").is_err());
        assert!(open(&hdr(3, 1 << 40), None, "t").is_err());
        // Type 4/8 with size u64::MAX and small fork: table does not fit.
        let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(vec![0xFF; 64]));
        for ty in [4, 8] {
            let runs = vec![super::super::util::Run {
                logical: 0,
                len: 64,
                phys: Some(0),
            }];
            let rsrc = RunReader::new(dev.clone(), runs, 64);
            assert!(open(&hdr(ty, u64::MAX), Some(rsrc), "t").is_err());
        }
    }
}
