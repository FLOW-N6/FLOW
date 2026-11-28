//! zisofs (Rock Ridge entry ZF, method `pz`): block-wise zlib-compressed files.
//!
//! Layout following the zisofs documentation (zisofs-tools, libisofs `doc/zisofs_format.txt`):
//! 16-byte header (magic, uncompressed size LE32, header size/4, log2 block size), then
//! `n + 1` block pointers (LE32, from the start of the file); equal neighbouring pointers = block of zeros.

use super::{FMT, Zf};
use crate::fs::util::{MAX_META_READ, RunReader, check_count, le32, seek_pos, u8_at};
use crate::{ImageError, Result};
use flate2::bufread::ZlibDecoder;
use std::io::{self, Read, Seek, SeekFrom};

const MAGIC: [u8; 8] = [0x37, 0xE4, 0x53, 0x96, 0xC9, 0xDB, 0xD6, 0x07];

pub(super) struct ZisoReader {
    raw: RunReader,
    size: u64,
    shift: u32,
    ptrs: Vec<u64>,
    pos: u64,
    cache: Option<(u64, Vec<u8>)>,
}

impl ZisoReader {
    pub(super) fn new(raw: RunReader, zf: Zf) -> Result<ZisoReader> {
        if zf.algo != *b"pz" {
            return Err(ImageError::Unsupported(format!(
                "zisofs method {:?} is not read",
                String::from_utf8_lossy(&zf.algo)
            )));
        }
        let mut hdr = [0u8; 16];
        raw.read_exact_at(0, &mut hdr)?;
        if hdr[..8] != MAGIC {
            return Err(ImageError::corrupt(FMT, "zisofs: magic missing"));
        }
        let size = le32(&hdr, 8) as u64;
        let hsize = u8_at(&hdr, 12) as u64 * 4;
        let shift = u8_at(&hdr, 13) as u32;
        if size != zf.size || !(15..=17).contains(&shift) || hsize < 16 {
            return Err(ImageError::corrupt(FMT, "zisofs: invalid header"));
        }
        let n = size.div_ceil(1 << shift);
        check_count(usize::try_from(n).unwrap_or(usize::MAX), FMT)?;
        let table = (n + 1) * 4;
        if hsize + table > raw.size() || table > MAX_META_READ as u64 {
            return Err(ImageError::corrupt(FMT, "zisofs: block table too large"));
        }
        let mut t = vec![0u8; table as usize];
        raw.read_exact_at(hsize, &mut t)?;
        let ptrs = t
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c) as u64)
            .collect();
        Ok(ZisoReader {
            raw,
            size,
            shift,
            ptrs,
            pos: 0,
            cache: None,
        })
    }

    fn block(&mut self, i: u64) -> io::Result<&[u8]> {
        if self.cache.as_ref().is_none_or(|(c, _)| *c != i) {
            let bad = |m: &str| io::Error::new(io::ErrorKind::InvalidData, format!("zisofs: {m}"));
            let bs = 1u64 << self.shift;
            let idx = usize::try_from(i).map_err(|_| bad("block index"))?;
            let (a, b) = match (self.ptrs.get(idx), self.ptrs.get(idx + 1)) {
                (Some(&a), Some(&b)) => (a, b),
                _ => return Err(bad("block index")),
            };
            let want = bs.min(self.size - i * bs) as usize;
            let out = if a == b {
                vec![0u8; want]
            } else {
                if b < a || b > self.raw.size() || b - a > bs * 2 + 1024 {
                    return Err(bad("invalid block pointer"));
                }
                let mut c = vec![0u8; (b - a) as usize];
                self.raw.read_exact_at(a, &mut c)?;
                let mut out = Vec::with_capacity(want);
                ZlibDecoder::new(&c[..])
                    .take(want as u64)
                    .read_to_end(&mut out)?;
                if out.len() != want {
                    return Err(bad("block too short"));
                }
                out
            };
            self.cache = Some((i, out));
        }
        Ok(self
            .cache
            .as_ref()
            .map(|(_, b)| b.as_slice())
            .unwrap_or(&[]))
    }
}

impl Read for ZisoReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.size || buf.is_empty() {
            return Ok(0);
        }
        let i = self.pos >> self.shift;
        let rel = (self.pos - (i << self.shift)) as usize;
        let blk = self.block(i)?;
        let n = buf.len().min(blk.len().saturating_sub(rel));
        if n == 0 {
            return Ok(0);
        }
        buf[..n].copy_from_slice(&blk[rel..rel + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for ZisoReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.pos = seek_pos(self.pos, self.size, pos)?;
        Ok(self.pos)
    }
}
