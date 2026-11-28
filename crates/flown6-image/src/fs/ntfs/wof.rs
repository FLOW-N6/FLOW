//! WOF compression (Windows Overlay Filter, "CompactOS", `compact /c /exe:…`), ADR 0038.
//!
//! A file compressed this way has a reparse point with tag `IO_REPARSE_TAG_WOF`
//! (0x8000_0017), an empty sparse main stream of the original size, and the data in the named
//! stream `WofCompressedData`. The reparse header (8 bytes) is followed by `WOF_EXTERNAL_INFO`
//! (version, provider) and, for the file provider (2), `FILE_PROVIDER_EXTERNAL_INFO_V1`
//! (version, algorithm, flags). Algorithms: 0 XPRESS 4K, 1 LZX 32K, 2 XPRESS 8K,
//! 3 XPRESS 16K.
//!
//! `WofCompressedData`: table with the end offsets of chunks 0 … n−2 (4 bytes each, 8 bytes
//! each if the original size exceeds 4 GiB), relative to the end of the table; then the chunks.
//! A chunk whose compressed length equals its original length is stored uncompressed.
//! The WIM provider (1, data in a WIM file outside the volume) is not read.

use crate::ReadSeek;
use crate::fs::mscomp;
use crate::fs::util::seek_pos;
use std::io::{self, Read, Seek, SeekFrom};

pub(super) const TAG_WOF: u32 = 0x8000_0017;
pub(super) const STREAM: &str = "WofCompressedData";
const PROVIDER_FILE: u32 = 2;
/// Upper limit for the chunk table (with 4 KiB chunks this covers files up to ~ 256 GiB).
const MAX_TABLE: u64 = 256 << 20;

/// Algorithm from the reparse data (`v` = whole value of the `$REPARSE_POINT` attribute).
pub(super) fn algorithm(v: &[u8]) -> Option<u32> {
    let le = |o: usize| {
        v.get(o..o + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    if le(0)? != TAG_WOF || le(12)? != PROVIDER_FILE {
        return None;
    }
    let alg = le(20)?;
    (alg <= 3).then_some(alg)
}

fn chunk_size(alg: u32) -> u64 {
    match alg {
        0 => 4096,
        1 => 32768,
        2 => 8192,
        _ => 16384,
    }
}

/// `Read + Seek` over the decompressed data.
pub(super) struct WofReader<'a> {
    src: Box<dyn ReadSeek + 'a>,
    alg: u32,
    chunk: u64,
    size: u64,
    /// Start of the chunks in the stream (start + table length) and end offsets of all chunks.
    base: u64,
    ends: Vec<u64>,
    pos: u64,
    cache: Option<(u64, Vec<u8>)>,
    /// Read-ahead of the compressed stream (stream offset, bytes): chunks are only a few KiB
    /// compressed, one device access each would be far too many small reads.
    ahead: (u64, Vec<u8>),
}

/// Size of the read-ahead of the compressed stream.
const READ_AHEAD: u64 = 1 << 20;

impl<'a> WofReader<'a> {
    pub(super) fn new(mut src: Box<dyn ReadSeek + 'a>, alg: u32, size: u64) -> io::Result<Self> {
        let chunk = chunk_size(alg);
        let n = size.div_ceil(chunk);
        let width: u64 = if size > u64::from(u32::MAX) { 8 } else { 4 };
        let table = n.saturating_sub(1) * width;
        if table > MAX_TABLE {
            return Err(io::Error::other("WOF: chunk table too large"));
        }
        let total = src.seek(SeekFrom::End(0))?;
        src.seek(SeekFrom::Start(0))?;
        let mut t = vec![0u8; table as usize];
        src.read_exact(&mut t)?;
        let mut ends: Vec<u64> = t
            .chunks_exact(width as usize)
            .map(|c| {
                if width == 8 {
                    u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]])
                } else {
                    u64::from(u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                }
            })
            .collect();
        if n > 0 {
            ends.push(total.saturating_sub(table));
        }
        if ends.windows(2).any(|w| w[0] > w[1]) {
            return Err(io::Error::other("WOF: chunk table not ascending"));
        }
        Ok(WofReader {
            src,
            alg,
            chunk,
            size,
            base: table,
            ends,
            pos: 0,
            cache: None,
            ahead: (0, Vec::new()),
        })
    }

    /// `len` bytes of the compressed stream from `off`, through the read-ahead window. If the
    /// window cannot be read (damaged or short stream), exactly the range is read as before.
    fn compressed(&mut self, off: u64, len: usize) -> io::Result<Vec<u8>> {
        let rel = off.checked_sub(self.ahead.0).map(|r| r as usize);
        if let Some(r) = rel
            && let Some(b) = self.ahead.1.get(r..r.saturating_add(len))
        {
            return Ok(b.to_vec());
        }
        let stream_end = self.base + self.ends.last().copied().unwrap_or(0);
        let want = READ_AHEAD.min(stream_end.saturating_sub(off));
        if want > len as u64 {
            let mut buf = vec![0u8; want as usize];
            self.src.seek(SeekFrom::Start(off))?;
            if self.src.read_exact(&mut buf).is_ok() {
                let raw = buf[..len].to_vec();
                self.ahead = (off, buf);
                return Ok(raw);
            }
        }
        let mut raw = vec![0u8; len];
        self.src.seek(SeekFrom::Start(off))?;
        self.src.read_exact(&mut raw)?;
        Ok(raw)
    }

    fn load(&mut self, i: u64) -> io::Result<()> {
        if self.cache.as_ref().is_some_and(|c| c.0 == i) {
            return Ok(());
        }
        let idx = i as usize;
        let start = if idx == 0 { 0 } else { self.ends[idx - 1] };
        let end = self.ends[idx];
        let out_len = self.chunk.min(self.size - i * self.chunk) as usize;
        let clen = end - start;
        if clen > self.chunk {
            return Err(io::Error::other("WOF: chunk larger than uncompressed"));
        }
        let raw = self.compressed(self.base + start, clen as usize)?;
        let data = if clen as usize == out_len {
            raw
        } else if self.alg == 1 {
            mscomp::lzx(&raw, out_len)?
        } else {
            mscomp::xpress_huffman(&raw, out_len)?
        };
        if data.len() != out_len {
            return Err(io::Error::other("WOF: chunk with wrong length"));
        }
        self.cache = Some((i, data));
        Ok(())
    }
}

impl Read for WofReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.size || buf.is_empty() {
            return Ok(0);
        }
        let i = self.pos / self.chunk;
        self.load(i)?;
        let rel = (self.pos % self.chunk) as usize;
        let data = self.cache.as_ref().map(|c| &c.1[..]).unwrap_or(&[]);
        let n = buf.len().min(data.len().saturating_sub(rel));
        buf[..n].copy_from_slice(&data[rel..rel + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for WofReader<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.pos = seek_pos(self.pos, self.size, pos)?;
        Ok(self.pos)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn reparse_algorithm() {
        let mut v = vec![0u8; 24];
        v[0..4].copy_from_slice(&TAG_WOF.to_le_bytes());
        v[8..12].copy_from_slice(&1u32.to_le_bytes());
        v[12..16].copy_from_slice(&2u32.to_le_bytes());
        v[16..20].copy_from_slice(&1u32.to_le_bytes());
        v[20..24].copy_from_slice(&1u32.to_le_bytes());
        assert_eq!(algorithm(&v), Some(1));
        v[12..16].copy_from_slice(&1u32.to_le_bytes()); // WIM provider
        assert_eq!(algorithm(&v), None);
    }

    #[test]
    fn stored_chunks() {
        // Two uncompressed 4 KiB chunks plus a remainder of 10 bytes.
        let size = 4096 * 2 + 10;
        let data: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
        let mut s = Vec::new();
        s.extend_from_slice(&4096u32.to_le_bytes());
        s.extend_from_slice(&8192u32.to_le_bytes());
        s.extend_from_slice(&data);
        let mut r = WofReader::new(Box::new(Cursor::new(s)), 0, size as u64).unwrap();
        let mut out = Vec::new();
        r.read_to_end(&mut out).unwrap();
        assert_eq!(out, data);
        r.seek(SeekFrom::Start(4100)).unwrap();
        let mut b = [0u8; 3];
        r.read_exact(&mut b).unwrap();
        assert_eq!(b, data[4100..4103]);
    }
}
