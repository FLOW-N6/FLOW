//! Block layer: a device with random read access. Containers (raw, E01, AFF4, VMDK, …)
//! implement [`BlockDevice`]; file systems read exclusively through it.

use std::io::{self, Read, Seek, SeekFrom};
use std::sync::Arc;

pub trait BlockDevice: Send + Sync {
    /// Size in bytes.
    fn size(&self) -> u64;
    /// Reads at most `buf.len()` bytes from `offset`; 0 means end.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize>;

    /// Start sectors (2048-byte LBAs, absolute) of the data sessions of an optical disc,
    /// ascending. Only CD/DVD containers with a table of contents (cue, nrg, mds, cdi) know them;
    /// empty means unknown (ISO 9660 then searches itself, ADR 0026).
    fn session_starts(&self) -> Vec<u64> {
        Vec::new()
    }

    /// Notes from the container: missing segments, truncated tables and ranges that were
    /// read as zeros because of damage or I/O errors. Grows while reading; the
    /// run report queries it again at the end.
    fn warnings(&self) -> Vec<String> {
        Vec::new()
    }

    /// Unreadable ranges read as zeros so far (device offset, length), ascending and
    /// merged, as far as the container knows them (for the imager's map and report).
    fn damaged_ranges(&self) -> Vec<(u64, u64)> {
        Vec::new()
    }

    /// Damaged parts of `offset..offset+len` known so far, as `(offset, length, kind)`: ranges
    /// read as zeros and chunks whose stored checksum does not match (ADR 0065 addendum
    /// 2026-11-27, [`crate::damage`]). Called after every read while a file's damage is tracked,
    /// so containers with damage bookkeeping answer it without copying their range list.
    fn damage_in(
        &self,
        offset: u64,
        len: u64,
        out: &mut dyn FnMut(u64, u64, crate::damage::DamageKind),
    ) {
        let end = offset.saturating_add(len);
        for (o, l) in self.damaged_ranges() {
            let (s, e) = (o.max(offset), o.saturating_add(l).min(end));
            if s < e {
                out(s, e - s, crate::damage::DamageKind::Zeroed);
            }
        }
    }

    /// Ranges the acquiring tool could not read on the original medium (E01 `error2`), as
    /// (offset, length), ascending. Not damage of the image itself: it holds filler (usually
    /// zeros) there and its hashes match, so [`BlockDevice::damaged_ranges`] does not list them.
    fn recorded_errors(&self) -> Vec<(u64, u64)> {
        Vec::new()
    }

    /// Sector size of the imaged medium, if the container records it (E01).
    fn sector_size(&self) -> Option<u32> {
        None
    }

    /// Reads exactly `buf.len()` bytes or returns `UnexpectedEof`.
    fn read_exact_at(&self, mut offset: u64, mut buf: &mut [u8]) -> io::Result<()> {
        while !buf.is_empty() {
            let n = self.read_at(offset, buf)?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("read past the end of the device at {offset}"),
                ));
            }
            offset += n as u64;
            buf = &mut buf[n..];
        }
        Ok(())
    }
}

/// A (split) file as a block device; segments are concatenated without gaps.
/// Reads are positional (pread), without a lock: several threads read at the same time.
/// I/O errors (bad sectors on the exhibit's storage medium) and ranges missing on read
/// (file shrank) are read as zeros and reported in [`BlockDevice::warnings`].
pub struct FileDevice {
    segments: Vec<(u64, crate::hostfile::HostFile, u64)>, // (start, file, length)
    size: u64,
    damage: crate::container::util::Damage,
}

impl FileDevice {
    pub fn open(paths: &[std::path::PathBuf]) -> io::Result<FileDevice> {
        let mut segments = Vec::new();
        let mut start = 0u64;
        for p in paths {
            let f = crate::hostfile::HostFile::open(p)?;
            let len = f.len()?;
            segments.push((start, f, len));
            start = start.saturating_add(len);
        }
        Ok(FileDevice {
            segments,
            size: start,
            damage: crate::container::util::Damage::new("image file"),
        })
    }

    /// Note from opening (e.g. a gap in a segment series).
    pub(crate) fn note(&self, msg: impl Into<String>) {
        self.damage.note(msg);
    }
}

impl BlockDevice for FileDevice {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if offset >= self.size || buf.is_empty() {
            return Ok(0);
        }
        let idx = self
            .segments
            .partition_point(|(s, _, _)| *s <= offset)
            .saturating_sub(1);
        let Some((start, file, len)) = self.segments.get(idx) else {
            return Ok(0);
        };
        let rel = offset - start;
        let want = buf
            .len()
            .min(usize::try_from(len.saturating_sub(rel)).unwrap_or(usize::MAX));
        if want == 0 {
            return Ok(0);
        }
        let dst = &mut buf[..want];
        match crate::container::util::pread(file, rel, dst) {
            Ok(n) if n == want => Ok(n),
            Ok(n) => {
                // File shorter than at opening: rest as zeros.
                dst[n..].fill(0);
                self.damage.bad(
                    offset + n as u64,
                    (want - n) as u64,
                    &"file shorter than at opening",
                );
                Ok(want)
            }
            Err(e) => {
                // Unreadable range: narrow it down sector by sector so that readable data
                // next to it is not lost.
                let mut done = 0usize;
                while done < want {
                    let n = (want - done).min(4096);
                    let part = &mut dst[done..done + n];
                    // Bytes read before an error or the file end are kept; only the rest is
                    // zeros (and reported).
                    let got = crate::container::util::pread(file, rel + done as u64, part)
                        .unwrap_or(0)
                        .min(n);
                    if got < n {
                        part[got..].fill(0);
                        self.damage
                            .bad(offset + (done + got) as u64, (n - got) as u64, &e);
                    }
                    done += n;
                }
                Ok(want)
            }
        }
    }

    fn warnings(&self) -> Vec<String> {
        self.damage.warnings()
    }

    fn damaged_ranges(&self) -> Vec<(u64, u64)> {
        self.damage.ranges()
    }

    fn damage_in(
        &self,
        offset: u64,
        len: u64,
        out: &mut dyn FnMut(u64, u64, crate::damage::DamageKind),
    ) {
        self.damage.overlap(offset, len, out)
    }
}

/// A slice of a device (partition).
pub struct SliceDevice {
    inner: Arc<dyn BlockDevice>,
    start: u64,
    len: u64,
}

impl SliceDevice {
    pub fn new(inner: Arc<dyn BlockDevice>, start: u64, len: u64) -> SliceDevice {
        let len = len.min(inner.size().saturating_sub(start));
        SliceDevice { inner, start, len }
    }
}

impl BlockDevice for SliceDevice {
    fn size(&self) -> u64 {
        self.len
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if offset >= self.len {
            return Ok(0);
        }
        let n = buf.len().min((self.len - offset) as usize);
        self.inner.read_at(self.start + offset, &mut buf[..n])
    }
}

/// Device with a replaced start: reads in `0..patch.len()` return `patch` (e.g. the substitute
/// boot sector of a file system whose own one is destroyed; ADR 0065), otherwise `inner`.
pub struct PatchedHead {
    pub inner: Arc<dyn BlockDevice>,
    pub patch: Vec<u8>,
    pub note: String,
}

impl BlockDevice for PatchedHead {
    fn size(&self) -> u64 {
        self.inner.size()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let plen = self.patch.len() as u64;
        if offset < plen {
            let start = usize::try_from(offset).unwrap_or(0);
            let n = buf.len().min(self.patch.len() - start);
            buf[..n].copy_from_slice(&self.patch[start..start + n]);
            return Ok(n);
        }
        self.inner.read_at(offset, buf)
    }

    fn session_starts(&self) -> Vec<u64> {
        self.inner.session_starts()
    }

    fn warnings(&self) -> Vec<String> {
        let mut w = self.inner.warnings();
        w.push(self.note.clone());
        w
    }
}

/// Bytes in memory as a block device (for tests and small embedded volumes).
pub struct MemDevice(pub Vec<u8>);

impl BlockDevice for MemDevice {
    fn size(&self) -> u64 {
        self.0.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let Ok(off) = usize::try_from(offset) else {
            return Ok(0);
        };
        if off >= self.0.len() {
            return Ok(0);
        }
        let n = buf.len().min(self.0.len() - off);
        buf[..n].copy_from_slice(&self.0[off..off + n]);
        Ok(n)
    }
}

/// `Read + Seek` over a slice of a block device (for files from extents etc.).
pub struct BlockReader {
    dev: Arc<dyn BlockDevice>,
    pos: u64,
}

impl BlockReader {
    pub fn new(dev: Arc<dyn BlockDevice>) -> BlockReader {
        BlockReader { dev, pos: 0 }
    }
}

impl Read for BlockReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.dev.read_at(self.pos, buf)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for BlockReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let size = self.dev.size() as i128;
        let new = match pos {
            SeekFrom::Start(p) => p as i128,
            SeekFrom::End(d) => size + d as i128,
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
        };
        if new < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before the start",
            ));
        }
        self.pos = u64::try_from(new).unwrap_or(u64::MAX);
        Ok(self.pos)
    }
}
