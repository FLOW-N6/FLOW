//! btrfs: file extents (inline, regular, prealloc, holes, compressed) and file stream.

use super::FMT;
use super::tree::Geo;
use crate::fs::util::{le16, le32, le64, seek_pos, u8_at};
use crate::{ImageError, Result};
use std::io::{self, Read, Seek, SeekFrom};

/// Largest unpacked extent length accepted (btrfs itself: 128 KiB).
const MAX_RAM: u64 = 1 << 20;
/// Largest compressed extent length (btrfs itself: 128 KiB).
const MAX_DISK: u64 = 1 << 20;

const COMP_NONE: u8 = 0;
const COMP_ZLIB: u8 = 1;
const COMP_LZO: u8 = 2;
const COMP_ZSTD: u8 = 3;

const EXT_INLINE: u8 = 0;
const EXT_PREALLOC: u8 = 2;

#[derive(Debug, Clone)]
pub(super) enum Kind {
    /// Uncompressed from a logical address.
    Plain(u64),
    /// Compressed extent: (logical address, length on disk, method, unpacked length,
    /// offset into the unpacked data).
    Comp {
        disk: u64,
        disk_len: u64,
        alg: u8,
        ram: u64,
        off: u64,
    },
    Inline(Vec<u8>),
    /// Hole or prealloc (reads zeros); `true` = prealloc (allocated).
    Zero(bool),
    /// Not readable (e.g. encrypted): error message.
    Bad(String),
}

#[derive(Debug, Clone)]
pub(super) struct Piece {
    pub start: u64,
    pub len: u64,
    pub kind: Kind,
}

/// Builds a piece from an `EXTENT_DATA` item (file offset `fo`).
pub(super) fn piece(fo: u64, d: &[u8], sectorsize: usize) -> Result<Piece> {
    if d.len() < 21 {
        return Err(ImageError::corrupt(FMT, "file extent truncated"));
    }
    let ram = le64(d, 8);
    let comp = u8_at(d, 16);
    let enc = u8_at(d, 17);
    let other = le16(d, 18);
    let ty = u8_at(d, 20);
    let bad = |m: String| Piece {
        start: fo,
        len: 0,
        kind: Kind::Bad(m),
    };
    if ty == EXT_INLINE {
        let raw = d.get(21..).unwrap_or_default();
        if enc != 0 || other != 0 {
            return Ok(Piece {
                len: ram.min(MAX_RAM),
                ..bad("btrfs: encrypted inline extent".into())
            });
        }
        let data = if comp == COMP_NONE {
            raw.to_vec()
        } else {
            if ram > MAX_RAM {
                return Err(ImageError::corrupt(FMT, "inline extent too large"));
            }
            match decompress(comp, raw, ram, sectorsize) {
                Ok(v) => v,
                Err(e) => {
                    return Ok(Piece {
                        len: ram,
                        ..bad(e.to_string())
                    });
                }
            }
        };
        return Ok(Piece {
            start: fo,
            len: data.len() as u64,
            kind: Kind::Inline(data),
        });
    }
    if d.len() < 53 {
        return Err(ImageError::corrupt(FMT, "file extent truncated"));
    }
    let disk = le64(d, 21);
    let disk_len = le64(d, 29);
    let off = le64(d, 37);
    let num = le64(d, 45);
    crate::fs::util::check_size(num, FMT)?;
    let kind = if ty == EXT_PREALLOC {
        Kind::Zero(true)
    } else if disk == 0 {
        Kind::Zero(false)
    } else if enc != 0 || other != 0 {
        Kind::Bad("btrfs: encrypted extent is not read".into())
    } else if comp == COMP_NONE {
        Kind::Plain(
            disk.checked_add(off)
                .ok_or_else(|| ImageError::corrupt(FMT, "extent address overflows"))?,
        )
    } else if ram > MAX_RAM || disk_len > MAX_DISK || disk_len == 0 {
        Kind::Bad(format!(
            "btrfs: implausible compressed extent ({disk_len} → {ram} bytes)"
        ))
    } else {
        Kind::Comp {
            disk,
            disk_len,
            alg: comp,
            ram,
            off,
        }
    };
    Ok(Piece {
        start: fo,
        len: num,
        kind,
    })
}

/// Sorts, removes overlaps and cuts off at `size`.
pub(super) fn finish(mut pieces: Vec<Piece>, size: u64) -> Vec<Piece> {
    pieces.sort_by_key(|p| p.start);
    let mut out: Vec<Piece> = Vec::with_capacity(pieces.len());
    let mut next = 0u64;
    for mut p in pieces {
        if p.start >= size {
            break;
        }
        if p.start < next || p.len == 0 {
            continue;
        }
        p.len = p.len.min(size - p.start);
        next = p.start + p.len;
        out.push(p);
    }
    out
}

/// Allocated bytes (inline data, regular, prealloc; compressed proportionally to the disk size).
pub(super) fn allocated(pieces: &[Piece]) -> u64 {
    pieces.iter().fold(0u64, |s, p| {
        let n = match &p.kind {
            Kind::Plain(_) | Kind::Inline(_) | Kind::Zero(true) => p.len,
            Kind::Comp { disk_len, ram, .. } => {
                (u128::from(*disk_len) * u128::from(p.len) / u128::from((*ram).max(1))) as u64
            }
            Kind::Zero(false) | Kind::Bad(_) => 0,
        };
        s.saturating_add(n)
    })
}

/// Unpacks a btrfs extent (zlib, LZO with the btrfs segment format, zstd) to `ram` bytes.
pub(super) fn decompress(alg: u8, input: &[u8], ram: u64, sectorsize: usize) -> Result<Vec<u8>> {
    let cap = usize::try_from(ram.min(MAX_RAM)).unwrap_or(0);
    let mut out = Vec::with_capacity(cap);
    match alg {
        COMP_ZLIB => {
            flate2::bufread::ZlibDecoder::new(input)
                .take(cap as u64)
                .read_to_end(&mut out)
                .map_err(|e| ImageError::corrupt(FMT, format!("zlib: {e}")))?;
        }
        COMP_ZSTD => {
            let mut rest = input;
            // An extent is one zstd frame; further frames are appended.
            while out.len() < cap && rest.len() >= 4 {
                let before = rest.len();
                let mut d = ruzstd::decoding::StreamingDecoder::new(&mut rest)
                    .map_err(|e| ImageError::corrupt(FMT, format!("zstd: {e}")))?;
                (&mut d)
                    .take((cap - out.len()) as u64)
                    .read_to_end(&mut out)
                    .map_err(|e| ImageError::corrupt(FMT, format!("zstd: {e}")))?;
                drop(d);
                if rest.len() == before || rest.iter().all(|&b| b == 0) {
                    break;
                }
            }
        }
        COMP_LZO => lzo(input, cap, sectorsize, &mut out)?,
        a => {
            return Err(ImageError::Unsupported(format!(
                "btrfs: compression {a} not supported"
            )));
        }
    }
    // Shorter output: the rest is zeros (as in the kernel).
    out.resize(cap, 0);
    Ok(out)
}

/// btrfs LZO: 4 bytes total length, then segments of 4 bytes length + LZO1X data; a
/// segment header never spans a sector boundary (otherwise padding up to the next sector).
fn lzo(input: &[u8], cap: usize, sectorsize: usize, out: &mut Vec<u8>) -> Result<()> {
    let sector = sectorsize.max(4096);
    let total = (le32(input, 0) as usize).min(input.len());
    let mut p = 4usize;
    while out.len() < cap {
        let rem = sector - p % sector;
        if rem < 4 {
            p += rem;
        }
        if p + 4 > total {
            break;
        }
        let seg_len = le32(input, p) as usize;
        p += 4;
        let seg = p
            .checked_add(seg_len)
            .and_then(|e| input.get(p..e.min(total)))
            .filter(|s| s.len() == seg_len)
            .ok_or_else(|| ImageError::corrupt(FMT, "LZO segment outside"))?;
        let max = (cap - out.len()).min(sector.max(128 << 10));
        let d = crate::fs::lzo::decompress(seg, max)
            .ok_or_else(|| ImageError::corrupt(FMT, "LZO segment broken"))?;
        if d.is_empty() {
            break;
        }
        out.extend_from_slice(&d);
        p += seg_len;
    }
    Ok(())
}

/// Readable file stream over the pieces of a file.
pub(super) struct FileReader<'a> {
    pub geo: &'a Geo,
    pub pieces: Vec<Piece>,
    pub size: u64,
    pub pos: u64,
    pub sectorsize: usize,
    /// Last unpacked extent: (logical address, data).
    pub cache: Option<(u64, Vec<u8>)>,
}

impl FileReader<'_> {
    fn read_one(&mut self, pos: u64, buf: &mut [u8]) -> io::Result<usize> {
        let want = (buf.len() as u64).min(self.size - pos) as usize;
        let idx = self.pieces.partition_point(|p| p.start <= pos);
        if let Some(p) = idx.checked_sub(1).and_then(|i| self.pieces.get(i))
            && pos < p.start + p.len
        {
            let rel = pos - p.start;
            let n = want.min(usize::try_from(p.len - rel).unwrap_or(usize::MAX));
            let buf = &mut buf[..n];
            match &p.kind {
                Kind::Zero(_) => buf.fill(0),
                Kind::Inline(d) => {
                    let s = usize::try_from(rel).unwrap_or(usize::MAX);
                    buf.fill(0);
                    if let Some(src) = d.get(s..) {
                        let k = src.len().min(n);
                        buf[..k].copy_from_slice(&src[..k]);
                    }
                }
                Kind::Plain(l) => {
                    let at = l
                        .checked_add(rel)
                        .ok_or_else(|| io::Error::other("address overflow"))?;
                    return self.geo.read_logical(at, buf);
                }
                Kind::Comp {
                    disk,
                    disk_len,
                    alg,
                    ram,
                    off,
                } => {
                    let (disk, off) = (*disk, *off);
                    if self.cache.as_ref().map(|c| c.0) != Some(disk) {
                        let raw = self
                            .geo
                            .read_logical_vec(disk, *disk_len as usize)
                            .map_err(io::Error::other)?;
                        let d = decompress(*alg, &raw, *ram, self.sectorsize)
                            .map_err(io::Error::other)?;
                        self.cache = Some((disk, d));
                    }
                    buf.fill(0);
                    if let Some((_, d)) = &self.cache
                        && let Some(src) = off
                            .checked_add(rel)
                            .and_then(|s| usize::try_from(s).ok())
                            .and_then(|s| d.get(s..))
                    {
                        let k = src.len().min(n);
                        buf[..k].copy_from_slice(&src[..k]);
                    }
                }
                Kind::Bad(m) => return Err(io::Error::other(m.clone())),
            }
            return Ok(n);
        }
        let gap_end = self
            .pieces
            .get(idx)
            .map_or(self.size, |p| p.start.min(self.size));
        let n = want.min(usize::try_from(gap_end - pos).unwrap_or(usize::MAX));
        buf[..n].fill(0);
        Ok(n)
    }
}

impl Read for FileReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.size || buf.is_empty() {
            return Ok(0);
        }
        let n = self.read_one(self.pos, buf)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for FileReader<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.pos = seek_pos(self.pos, self.size, pos)?;
        Ok(self.pos)
    }
}
