//! Shared helpers of the container readers: safe number parsing from byte slices,
//! positioned reads from files, bounded decompression, chunk cache, hashing.

use crate::{BlockDevice, ImageError, Result};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

// Option-returning byte readers, shared with the rest of the crate (`crate::bytes`).
pub(crate) use crate::bytes::opt::{be32, be64, le16, le32, le64};

/// Positioned reads: a host file or a block device (e.g. a file inside an
/// image, ADR 0038). The container readers for VM disks read through this trait.
pub(crate) trait PosRead {
    /// Reads at most `buf.len()` bytes from `off`; 0 means end.
    fn pos_read(&self, off: u64, buf: &mut [u8]) -> io::Result<usize>;
}

impl PosRead for File {
    fn pos_read(&self, off: u64, buf: &mut [u8]) -> io::Result<usize> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileExt;
            self.read_at(buf, off)
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileExt;
            self.seek_read(buf, off)
        }
    }
}

impl PosRead for Arc<dyn BlockDevice> {
    fn pos_read(&self, off: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.read_at(off, buf)
    }
}

/// Backbone of a container: the container file as a block device (host file or file inside
/// an image).
pub(crate) type Backing = Arc<dyn BlockDevice>;

/// Opens the extent files of a VMDK descriptor (name relative to the descriptor) and returns
/// the host file for each, if it is one.
pub(crate) type Siblings<'a> = &'a dyn Fn(&str) -> Result<(Backing, Option<PathBuf>)>;

/// Opens a host file as [`Backing`].
pub(crate) fn backing(path: &Path) -> io::Result<Backing> {
    Ok(Arc::new(crate::FileDevice::open(&[path.to_path_buf()])?))
}

/// Reads as much as possible from `off` (until `buf` is full or the end is reached).
pub(crate) fn pread<R: PosRead + ?Sized>(
    file: &R,
    mut off: u64,
    buf: &mut [u8],
) -> io::Result<usize> {
    let mut done = 0;
    while done < buf.len() {
        match file.pos_read(off, &mut buf[done..]) {
            Ok(0) => break,
            Ok(n) => {
                done += n;
                off += n as u64;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(done)
}

/// Reads exactly `buf.len()` bytes from `off`, otherwise `UnexpectedEof`.
pub(crate) fn pread_exact<R: PosRead + ?Sized>(
    file: &R,
    off: u64,
    buf: &mut [u8],
) -> io::Result<()> {
    if pread(file, off, buf)? != buf.len() {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("file too short (read at {off})"),
        ));
    }
    Ok(())
}

/// Reads `len` bytes from `off` into a new buffer; `len` is checked against `max`.
pub(crate) fn pread_vec<R: PosRead + ?Sized>(
    file: &R,
    off: u64,
    len: u64,
    max: u64,
) -> io::Result<Vec<u8>> {
    if len > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("implausible length {len}"),
        ));
    }
    let v = pread_avail(file, off, len, max)?;
    if (v.len() as u64) < len {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("file too short (read at {off})"),
        ));
    }
    Ok(v)
}

/// Reads up to `len` bytes from `off` (at most `max`); shorter if the file ends earlier.
/// The buffer grows in pieces with the data actually read: a falsified
/// length field does not lead to a huge allocation.
pub(crate) fn pread_avail<R: PosRead + ?Sized>(
    file: &R,
    off: u64,
    len: u64,
    max: u64,
) -> io::Result<Vec<u8>> {
    const STEP: u64 = 16 << 20;
    let len = len.min(max);
    let mut v: Vec<u8> = Vec::new();
    while (v.len() as u64) < len {
        let have = v.len();
        let step = (len - have as u64).min(STEP) as usize;
        v.resize(have + step, 0);
        let at = off
            .checked_add(have as u64)
            .ok_or_else(|| invalid("offset overflows"))?;
        let n = pread(file, at, &mut v[have..])?;
        v.truncate(have + n);
        if n < step {
            break;
        }
    }
    Ok(v)
}

pub(crate) fn invalid(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

/// Decompresses a zlib stream (with header), at most `limit` bytes.
pub(crate) fn inflate_zlib(data: &[u8], limit: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(limit.min(1 << 24));
    // `bufread` straight on the slice: the `read` decoder would put a freshly allocated
    // 32 KiB `BufReader` in between and copy every chunk through it (E01/VMDK/AFF4 chunks).
    flate2::bufread::ZlibDecoder::new(data)
        .take(limit as u64)
        .read_to_end(&mut out)?;
    Ok(out)
}

/// Decompresses a raw deflate stream (without header), at most `limit` bytes.
pub(crate) fn inflate_raw(data: &[u8], limit: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(limit.min(1 << 24));
    flate2::bufread::DeflateDecoder::new(data)
        .take(limit as u64)
        .read_to_end(&mut out)?;
    Ok(out)
}

/// Slots in the cache of decompressed data chunks. When many files are read in parallel, all
/// threads share the cache; with too few slots they evict each other.
pub(crate) const CHUNK_CACHE_SLOTS: usize = 64;

/// Slots in the cache for metadata (E01 chunk tables, VMDK grain tables, QCOW2 L2,
/// AFF4 indexes). Every chunk access needs its table; if many threads read at different
/// places in the image, with few slots they evict each other's tables, and for
/// every chunk the whole table (E01: up to 64 KiB) is read again.
pub(crate) const META_CACHE_SLOTS: usize = 256;

/// Small cache of decompressed chunks (FIFO over a few entries).
pub(crate) struct ChunkCache {
    slots: Mutex<Vec<(u64, Arc<Vec<u8>>)>>,
    cap: usize,
}

impl ChunkCache {
    pub(crate) fn new(cap: usize) -> ChunkCache {
        ChunkCache {
            slots: Mutex::new(Vec::new()),
            cap: cap.max(1),
        }
    }

    pub(crate) fn get_or(
        &self,
        key: u64,
        load: impl FnOnce() -> io::Result<Vec<u8>>,
    ) -> io::Result<Arc<Vec<u8>>> {
        if let Ok(slots) = self.slots.lock()
            && let Some((_, v)) = slots.iter().find(|(k, _)| *k == key)
        {
            return Ok(v.clone());
        }
        let v = Arc::new(load()?);
        if let Ok(mut slots) = self.slots.lock() {
            // Two threads may have loaded the same chunk at the same time: store it only once,
            // otherwise duplicates occupy the few slots.
            if let Some((_, have)) = slots.iter().find(|(k, _)| *k == key) {
                return Ok(have.clone());
            }
            if slots.len() >= self.cap {
                slots.remove(0);
            }
            slots.push((key, v.clone()));
        }
        Ok(v)
    }
}

/// Read-ahead for chunked containers whose chunks lie one after the other in the file (E01):
/// when chunks are requested in order, the following [`READ_AHEAD`] bytes of the file are read
/// with the current chunk, so that a sequential read (hashing, verification, carving, large
/// files) needs one file access per span instead of one per chunk – on network, USB and WSL
/// drives that is the bulk of the time. Random access (file system metadata) reads only
/// the chunk itself.
pub(crate) struct ReadAhead {
    /// The oldest first.
    spans: Mutex<Vec<Span>>,
    /// Chunk number + 1 of the last request of up to [`READ_AHEAD_STREAMS`] request streams
    /// (sequential detection): several threads that each read sequentially (parallel hashing,
    /// read-ahead threads of [`crate::prefetch`]) each keep their own slot instead of resetting
    /// one shared value for each other (with a single "last request" their interleaved requests
    /// never looked sequential and every chunk was a separate file access).
    next: [std::sync::atomic::AtomicU64; READ_AHEAD_STREAMS],
    /// Slot that a request continuing no stream overwrites next (round robin).
    victim: std::sync::atomic::AtomicUsize,
}

/// (file number, file offset, data) of a read-ahead span.
type Span = (usize, u64, Arc<Vec<u8>>);

pub(crate) const READ_AHEAD: u64 = 1 << 20;
/// Sequential streams recognised at the same time.
const READ_AHEAD_STREAMS: usize = 32;
/// Spans kept (one per parallel sequential reader; fewer than streams would evict a span
/// before its reader got to it, and its 1 MiB would be read for nothing).
const READ_AHEAD_SPANS: usize = READ_AHEAD_STREAMS;

impl ReadAhead {
    pub(crate) fn new() -> ReadAhead {
        ReadAhead {
            spans: Mutex::new(Vec::new()),
            next: std::array::from_fn(|_| std::sync::atomic::AtomicU64::new(u64::MAX)),
            victim: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Reads `len` bytes at `off` of file `file_no` (`UnexpectedEof` if the file is shorter).
    /// `chunk` is the chunk number of the request; `end` bounds the read-ahead (end of the data
    /// in this file).
    pub(crate) fn read<R: PosRead + ?Sized>(
        &self,
        file_no: usize,
        file: &R,
        chunk: u64,
        off: u64,
        len: u64,
        end: u64,
    ) -> io::Result<Vec<u8>> {
        use std::sync::atomic::Ordering;
        let after = chunk.saturating_add(1);
        let sequential = self.next.iter().any(|n| {
            n.compare_exchange(chunk, after, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        });
        if !sequential {
            let v = self.victim.fetch_add(1, Ordering::Relaxed) % READ_AHEAD_STREAMS;
            self.next[v].store(after, Ordering::Relaxed);
        }
        if let Ok(spans) = self.spans.lock()
            && let Some(v) = spans.iter().rev().find_map(|(n, start, data)| {
                let rel = usize::try_from(off.checked_sub(*start)?).ok()?;
                let stop = rel.checked_add(usize::try_from(len).ok()?)?;
                (*n == file_no && stop <= data.len()).then(|| data[rel..stop].to_vec())
            })
        {
            return Ok(v);
        }
        if !sequential || len >= READ_AHEAD {
            return pread_vec(file, off, len, len);
        }
        let span = READ_AHEAD.max(len).min(end.saturating_sub(off).max(len));
        let data = pread_avail(file, off, span, span)?;
        if (data.len() as u64) < len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("file too short (read at {off})"),
            ));
        }
        let out = data[..len as usize].to_vec();
        if let Ok(mut spans) = self.spans.lock() {
            if spans.len() >= READ_AHEAD_SPANS {
                spans.remove(0);
            }
            spans.push((file_no, off, Arc::new(data)));
        }
        Ok(out)
    }
}

/// Unreadable ranges of a container (ADR 0028 hardening): damaged or missing chunks,
/// I/O errors, data beyond the end of the file. They are read as zeros and counted here;
/// [`crate::BlockDevice::warnings`] reports them compactly in the run report. Plus notes from
/// opening (missing segments, truncated tables).
pub(crate) struct Damage {
    what: &'static str,
    /// Set once a range is known: [`Damage::overlap`] runs after every read while a file is
    /// hashed and answers without locking as long as the container is intact.
    any: std::sync::atomic::AtomicBool,
    state: Mutex<DamageState>,
}

#[derive(Default)]
struct DamageState {
    notes: Vec<String>,
    /// Starts of the unreadable ranges (bounded; beyond that only counted).
    seen: std::collections::HashSet<u64>,
    /// The unreadable ranges themselves (start → length, adjacent ones merged; bounded to
    /// [`DAMAGE_RANGES`] entries), for the imager's map and report.
    ranges: std::collections::BTreeMap<u64, u64>,
    count: u64,
    bytes: u64,
    min: u64,
    max: u64,
    first: Option<String>,
    /// Ranges whose stored checksum did not match (start → length; data returned as stored).
    mismatches: std::collections::BTreeMap<u64, u64>,
    mismatch_count: u64,
}

/// Maximum number of remembered unreadable ranges (for counting without duplicates).
const DAMAGE_SEEN: usize = 1 << 20;
/// Maximum number of notes from opening.
const DAMAGE_NOTES: usize = 64;
/// Maximum number of remembered ranges with offset (beyond that only counted).
const DAMAGE_RANGES: usize = 100_000;

impl Damage {
    pub(crate) fn new(what: &'static str) -> Damage {
        Damage {
            what,
            any: std::sync::atomic::AtomicBool::new(false),
            state: Mutex::new(DamageState::default()),
        }
    }

    /// Note from opening (e.g. missing segment).
    pub(crate) fn note(&self, msg: impl Into<String>) {
        if let Ok(mut s) = self.state.lock() {
            let msg = msg.into();
            if s.notes.len() < DAMAGE_NOTES && !s.notes.contains(&msg) {
                s.notes.push(msg);
            }
        }
    }

    /// An unreadable range `start..start+len` (device offsets) that is read as zeros.
    pub(crate) fn bad(&self, start: u64, len: u64, err: &dyn std::fmt::Display) {
        let Ok(mut s) = self.state.lock() else { return };
        if s.seen.contains(&start) {
            return;
        }
        if s.seen.len() < DAMAGE_SEEN {
            s.seen.insert(start);
        }
        if len > 0 {
            add_range(&mut s.ranges, start, len);
            self.any.store(true, std::sync::atomic::Ordering::Release);
        }
        if s.count == 0 {
            s.min = start;
            s.first = Some(err.to_string());
        }
        s.count += 1;
        s.bytes = s.bytes.saturating_add(len);
        s.min = s.min.min(start);
        s.max = s.max.max(start.saturating_add(len));
    }

    /// A range `start..start+len` (device offsets) whose stored checksum does not match
    /// its data. The data is returned as stored (not zeroed, it may be largely intact),
    /// but the mismatch is reported with its offset so it never goes unnoticed.
    pub(crate) fn checksum_mismatch(&self, start: u64, len: u64) {
        let Ok(mut s) = self.state.lock() else { return };
        if s.mismatches.contains_key(&start) {
            return;
        }
        if s.mismatches.len() < DAMAGE_SEEN {
            s.mismatches.insert(start, len);
            self.any.store(true, std::sync::atomic::Ordering::Release);
        }
        s.mismatch_count += 1;
    }

    /// Damaged parts of `offset..offset+len`: unreadable ranges (read as zeros) and ranges
    /// that fail their stored checksum, clipped to the request (for [`crate::damage`]).
    pub(crate) fn overlap(
        &self,
        offset: u64,
        len: u64,
        out: &mut dyn FnMut(u64, u64, crate::damage::DamageKind),
    ) {
        if !self.any.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        let Ok(s) = self.state.lock() else { return };
        let end = offset.saturating_add(len);
        let mut clip = |map: &std::collections::BTreeMap<u64, u64>,
                        kind: crate::damage::DamageKind| {
            // The range starting at or before `offset` may reach into the request.
            let before = map.range(..offset).next_back();
            for (&a, &l) in before.into_iter().chain(map.range(offset..end)) {
                let (st, en) = (a.max(offset), a.saturating_add(l).min(end));
                if st < en {
                    out(st, en - st, kind);
                }
            }
        };
        clip(&s.ranges, crate::damage::DamageKind::Zeroed);
        clip(&s.mismatches, crate::damage::DamageKind::Checksum);
    }

    /// Unreadable ranges read as zeros (start, length), ascending and merged.
    pub(crate) fn ranges(&self) -> Vec<(u64, u64)> {
        let Ok(s) = self.state.lock() else {
            return Vec::new();
        };
        s.ranges.iter().map(|(a, b)| (*a, *b)).collect()
    }

    pub(crate) fn warnings(&self) -> Vec<String> {
        let Ok(s) = self.state.lock() else {
            return Vec::new();
        };
        let mut out: Vec<String> = s
            .notes
            .iter()
            .map(|n| format!("{}: {n}", self.what))
            .collect();
        if s.count > 0 {
            out.push(format!(
                "{}: {} unreadable ranges ({} bytes, between byte {} and {}) read as zeros; first error: {}",
                self.what,
                s.count,
                s.bytes,
                s.min,
                s.max,
                s.first.as_deref().unwrap_or("?")
            ));
        }
        if s.mismatch_count > 0 {
            let first: Vec<String> = s.mismatches.keys().take(10).map(u64::to_string).collect();
            out.push(format!(
                "{}: {} chunk(s) fail their stored checksum (data returned as stored, possibly corrupted); at byte {}{}",
                self.what,
                s.mismatch_count,
                first.join(", "),
                if s.mismatch_count > 10 { ", …" } else { "" }
            ));
        }
        out
    }
}

/// Inserts `[start, start+len)` into the range list and merges overlapping and adjacent
/// ranges. If the list is full, ranges are only appended to existing ones.
fn add_range(r: &mut std::collections::BTreeMap<u64, u64>, start: u64, len: u64) {
    let mut s = start;
    let mut e = start.saturating_add(len);
    if let Some((&ps, &pl)) = r.range(..=s).next_back()
        && ps.saturating_add(pl) >= s
    {
        s = ps;
        e = e.max(ps.saturating_add(pl));
    }
    let inside: Vec<(u64, u64)> = r.range(s..=e).map(|(a, b)| (*a, *b)).collect();
    let merged = !inside.is_empty() || s != start;
    if !merged && r.len() >= DAMAGE_RANGES {
        return;
    }
    for (a, l) in inside {
        e = e.max(a.saturating_add(l));
        r.remove(&a);
    }
    r.insert(s, e - s);
}

/// Reads from a device organized in chunks of fixed size. `chunk(i)` returns the
/// decompressed chunk `i`; shorter chunks are read padded with zeros.
/// With `damage`, an unreadable chunk is returned as zeros and counted (the rest of the
/// image stays readable); without it, the error is passed on.
pub(crate) fn read_chunked(
    size: u64,
    chunk_size: u64,
    offset: u64,
    buf: &mut [u8],
    damage: Option<&Damage>,
    chunk: impl FnMut(u64) -> io::Result<Arc<Vec<u8>>>,
) -> io::Result<usize> {
    let whole = Window {
        device: 0,
        source: 0,
        len: size,
    };
    read_chunked_in(
        size,
        chunk_size,
        offset,
        buf,
        damage.map(|d| (d, whole)),
        chunk,
    )
}

/// Part of a chunked source (AFF4 stream, VMDK extent) that a device shows: `len` bytes from
/// `source` lie at `device`. Damage is recorded with device offsets.
#[derive(Clone, Copy)]
pub(crate) struct Window {
    pub device: u64,
    pub source: u64,
    pub len: u64,
}

/// Like [`read_chunked`] for a source that the device shows only in part or shifted.
pub(crate) fn read_chunked_in(
    size: u64,
    chunk_size: u64,
    offset: u64,
    buf: &mut [u8],
    damage: Option<(&Damage, Window)>,
    mut chunk: impl FnMut(u64) -> io::Result<Arc<Vec<u8>>>,
) -> io::Result<usize> {
    if offset >= size || buf.is_empty() || chunk_size == 0 {
        return Ok(0);
    }
    let want = (buf.len() as u64).min(size - offset) as usize;
    let mut done = 0usize;
    while done < want {
        let pos = offset + done as u64;
        let idx = pos / chunk_size;
        let within = (pos % chunk_size) as usize;
        let n = (want - done).min(usize::try_from(chunk_size).unwrap_or(usize::MAX) - within);
        let dst = &mut buf[done..done + n];
        let data = match (chunk(idx), damage) {
            (Ok(d), _) => d,
            (Err(e), Some((dmg, w))) => {
                // The last chunk may be shorter: never report damage beyond the device end.
                let chunk_start = idx.saturating_mul(chunk_size);
                let start = chunk_start.max(w.source);
                let end = chunk_start
                    .saturating_add(chunk_size)
                    .min(size)
                    .min(w.source.saturating_add(w.len));
                dmg.bad(
                    w.device.saturating_add(start - w.source),
                    end.saturating_sub(start),
                    &e,
                );
                dst.fill(0);
                done += n;
                continue;
            }
            (Err(e), None) => return Err(e),
        };
        let avail = data.len().saturating_sub(within).min(n);
        if avail > 0 {
            dst[..avail].copy_from_slice(&data[within..within + avail]);
        }
        dst[avail..].fill(0);
        done += n;
    }
    Ok(done)
}

/// Reads from a device divided into blocks of fixed size whose blocks are stored unchanged
/// in `file`. `locate(i)` returns the file offset of block `i` or None (zeros).
/// Only the needed range is read, never the whole block. Blocks that cannot be found,
/// I/O errors and data beyond the end of the file are read as zeros and counted in `damage`.
pub(crate) fn read_mapped<R: PosRead + ?Sized>(
    file: &R,
    size: u64,
    block: u64,
    offset: u64,
    buf: &mut [u8],
    damage: &Damage,
    mut locate: impl FnMut(u64) -> io::Result<Option<u64>>,
) -> io::Result<usize> {
    if offset >= size || buf.is_empty() || block == 0 {
        return Ok(0);
    }
    let want = (buf.len() as u64).min(size - offset) as usize;
    let mut done = 0usize;
    while done < want {
        let pos = offset + done as u64;
        let within = pos % block;
        let n = usize::try_from(block - within)
            .unwrap_or(usize::MAX)
            .min(want - done);
        let dst = &mut buf[done..done + n];
        let r = locate(pos / block).and_then(|loc| match loc {
            None => {
                dst.fill(0);
                Ok(())
            }
            Some(base) => {
                let at = base
                    .checked_add(within)
                    .ok_or_else(|| invalid("block offset overflows"))?;
                let got = pread(file, at, dst)?;
                if got < dst.len() {
                    dst[got..].fill(0);
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        format!("block beyond the end of the file (file offset {at})"),
                    ));
                }
                Ok(())
            }
        });
        if let Err(e) = r {
            if e.kind() != io::ErrorKind::UnexpectedEof {
                dst.fill(0);
            }
            let start = pos - within;
            damage.bad(start, block.min(size - start), &e);
        }
        done += n;
    }
    Ok(done)
}

/// SHA-256 over the concatenation of the files (streamed).
pub(crate) fn hash_files(paths: &[PathBuf]) -> Result<String> {
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    for p in paths {
        let mut f = File::open(p)?;
        loop {
            let n = match f.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            };
            h.update(&buf[..n]);
        }
    }
    Ok(crate::hash::hex(&h.finalize()))
}

/// `Read + Seek` over a range of a file.
///
/// Small reads go through a read-ahead buffer: the zip library reads the
/// central directory in pieces of a few dozen bytes, which costs a round trip per access on network
/// and USB drives (and under WSL via 9p). Large
/// accesses (≥ buffer size) read directly.
pub(crate) struct FileRange {
    file: crate::hostfile::HostFile,
    start: u64,
    len: u64,
    pos: u64,
    /// Buffered bytes from `buf_pos` (relative to `start`); empty as long as nothing is buffered.
    buf: Vec<u8>,
    buf_pos: u64,
}

const RANGE_BUF: usize = 256 << 10;
/// Buffer for a read that does not continue the previous one.
const RANGE_FIRST: usize = 16 << 10;

impl FileRange {
    pub(crate) fn new(
        file: impl Into<crate::hostfile::HostFile>,
        start: u64,
        len: u64,
    ) -> FileRange {
        FileRange {
            file: file.into(),
            start,
            len,
            pos: 0,
            buf: Vec::new(),
            buf_pos: 0,
        }
    }
}

impl Read for FileRange {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.len || buf.is_empty() {
            return Ok(0);
        }
        let n = (buf.len() as u64).min(self.len - self.pos) as usize;
        let buf_end = self.buf_pos + self.buf.len() as u64;
        let in_buf = self.pos >= self.buf_pos && self.pos < buf_end;
        if !in_buf {
            // Read-ahead only when the reads go on forwards from the last buffer (directory
            // scans, streaming); a jump (random access, e.g. SQLite pages in a zip entry, or the
            // first read of a freshly opened entry) only reads a small block: 256 KiB per 4 KiB
            // page read was 64-fold read amplification.
            let forward = !self.buf.is_empty()
                && self.pos >= buf_end
                && self.pos - buf_end < RANGE_BUF as u64;
            let size = if forward { RANGE_BUF } else { RANGE_FIRST };
            if n >= size {
                let got = pread(&self.file, self.start + self.pos, &mut buf[..n])?;
                self.pos += got as u64;
                return Ok(got);
            }
            let want = (size as u64).min(self.len - self.pos) as usize;
            self.buf.resize(want, 0);
            let got = pread(&self.file, self.start + self.pos, &mut self.buf)?;
            self.buf.truncate(got);
            self.buf_pos = self.pos;
            if got == 0 {
                return Ok(0);
            }
        }
        let off = (self.pos - self.buf_pos) as usize;
        let take = n.min(self.buf.len() - off);
        buf[..take].copy_from_slice(&self.buf[off..off + take]);
        self.pos += take as u64;
        Ok(take)
    }

    /// The remaining length is known: reserve it once, so that reading a whole entry
    /// (`read_to_end` on the opened file) reads straight into the target in large pieces instead
    /// of growing the vector step by step from a small probe read.
    fn read_to_end(&mut self, out: &mut Vec<u8>) -> io::Result<usize> {
        let rest = usize::try_from(self.len.saturating_sub(self.pos)).unwrap_or(usize::MAX);
        // Only a hint: if the memory is not available, the vector grows as usual.
        let _ = out.try_reserve_exact(rest);
        // `Take` uses the default implementation (no recursion into this method).
        Read::read_to_end(&mut Read::by_ref(self).take(u64::MAX), out)
    }
}

impl Seek for FileRange {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let new = match pos {
            SeekFrom::Start(p) => p as i128,
            SeekFrom::End(d) => self.len as i128 + d as i128,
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

/// Bytes in memory shared between readers (`Cursor<SharedBytes>` reads a cached buffer without
/// copying it).
pub(crate) struct SharedBytes(pub(crate) Arc<Vec<u8>>);

impl AsRef<[u8]> for SharedBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

/// Resolves a path from an image description (VMDK extent etc.) relative to `base`.
/// Only relative paths without `..` are allowed: a description must not point to arbitrary
/// host files.
pub(crate) fn resolve_sibling(base: &Path, name: &str, format: &'static str) -> Result<PathBuf> {
    let norm = crate::normalize_path(name)
        .filter(|_| !name.starts_with('/') && !name.starts_with('\\') && !name.contains(':'))
        .ok_or_else(|| {
            ImageError::corrupt(format, format!("invalid reference to file {name:?}"))
        })?;
    let dir = base.parent().unwrap_or_else(|| Path::new("."));
    let p = dir.join(norm);
    if !p.is_file() {
        return Err(ImageError::NotFound(p.display().to_string()));
    }
    Ok(p)
}

/// First `n`-byte header of a file (shorter if the file is shorter).
pub(crate) fn head(path: &Path, n: usize) -> Result<Vec<u8>> {
    let f = File::open(path)?;
    let mut v = vec![0u8; n];
    let got = pread(&f, 0, &mut v)?;
    v.truncate(got);
    Ok(v)
}

#[cfg(test)]
mod range_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn file_range_buffered_reads_match_file() {
        let dir = tempfile::tempdir().expect("tmp");
        let p = dir.path().join("d.bin");
        let data: Vec<u8> = (0..(RANGE_BUF * 3 + 777))
            .map(|i| (i * 31 % 251) as u8)
            .collect();
        File::create(&p).expect("c").write_all(&data).expect("w");
        let start = 1000u64;
        let len = data.len() as u64 - start - 500;
        let mut r = FileRange::new(File::open(&p).expect("o"), start, len);
        let want = |a: u64, n: usize| data[(start + a) as usize..(start + a) as usize + n].to_vec();
        // small reads, jumps back, jump beyond the buffer, large access, end
        for &(at, n) in &[
            (0u64, 46usize),
            (46, 20),
            (10, 5),
            (RANGE_BUF as u64 - 10, 30),
            (5, RANGE_BUF + 100),
            (len - 7, 7),
        ] {
            r.seek(SeekFrom::Start(at)).expect("s");
            let mut b = vec![0u8; n];
            r.read_exact(&mut b).expect("r");
            assert_eq!(b, want(at, n), "at {at}+{n}");
        }
        let mut b = [0u8; 4];
        assert_eq!(r.read(&mut b).expect("eof"), 0);
        // Streaming in small pieces (the buffer grows after the first read) and forward skips.
        r.seek(SeekFrom::Start(3)).expect("s");
        let mut got = Vec::new();
        let mut b = vec![0u8; 4000];
        loop {
            let n = r.read(&mut b).expect("r");
            if n == 0 {
                break;
            }
            got.extend_from_slice(&b[..n]);
        }
        assert_eq!(got, want(3, len as usize - 3));
        // Whole rest at once (exact reservation), also after a buffered small read.
        r.seek(SeekFrom::Start(5)).expect("s");
        let mut v = vec![0u8; 7];
        r.read_exact(&mut v).expect("r");
        assert_eq!(r.read_to_end(&mut v).expect("all"), len as usize - 12);
        assert_eq!(v, want(5, len as usize - 5));
        for at in [0u64, 100, 20_000, 20_100, 300_000, 300_001] {
            r.seek(SeekFrom::Start(at)).expect("s");
            let mut b = [0u8; 99];
            r.read_exact(&mut b).expect("r");
            assert_eq!(b.to_vec(), want(at, 99), "at {at}");
        }
    }
}

#[cfg(test)]
mod read_ahead_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn read_ahead_serves_sequential_chunks_from_the_span() {
        let dir = tempfile::tempdir().expect("tmp");
        let p = dir.path().join("d.bin");
        let data: Vec<u8> = (0..3_000_000u32).map(|i| (i * 7 % 253) as u8).collect();
        File::create(&p).expect("c").write_all(&data).expect("w");
        let f = File::open(&p).expect("o");
        let ra = ReadAhead::new();
        let end = data.len() as u64;
        // Random access: no span is kept.
        let v = ra.read(0, &f, 10, 5000, 300, end).expect("r");
        assert_eq!(v, data[5000..5300]);
        assert!(ra.spans.lock().expect("l").is_empty());
        // Sequential: chunk 11 follows 10 → span read, later chunks come from it.
        let v = ra.read(0, &f, 11, 5300, 300, end).expect("r");
        assert_eq!(v, data[5300..5600]);
        assert_eq!(ra.spans.lock().expect("l").len(), 1);
        for (k, at) in (12u64..20).zip((5600u64..).step_by(1000)) {
            let v = ra.read(0, &f, k, at, 1000, end).expect("r");
            assert_eq!(v, data[at as usize..at as usize + 1000]);
        }
        assert_eq!(ra.spans.lock().expect("l").len(), 1);
        // Another file number never uses the span of file 0.
        let v = ra.read(1, &f, 20, 5600, 10, end).expect("r");
        assert_eq!(v, data[5600..5610]);
        // `end` bounds the span; a request beyond the file end is an error.
        let v = ra.read(0, &f, 21, end - 100, 100, end).expect("r");
        assert_eq!(v, data[data.len() - 100..]);
        assert!(ra.read(0, &f, 22, end - 50, 100, end).is_err());
        // Two interleaved sequential readers (parallel hashing) are both recognised.
        let ra = ReadAhead::new();
        for (k, (a, b)) in [(100u64, 1_000_000u64), (101, 1_000_300)]
            .into_iter()
            .zip([(200u64, 2_500_000u64), (201, 2_500_300)])
            .enumerate()
        {
            ra.read(0, &f, a.0, a.1, 300, end).expect("r");
            ra.read(0, &f, b.0, b.1, 300, end).expect("r");
            assert_eq!(ra.spans.lock().expect("l").len(), 2 * k, "round {k}");
        }
    }
    /// Two interleaved sequential readers are both recognised as sequential.
    #[test]
    fn parallel_sequential_readers_keep_their_streams() {
        let dir = tempfile::tempdir().expect("tmp");
        let p = dir.path().join("d.bin");
        let data: Vec<u8> = (0..3_000_000u32).map(|i| (i * 7 % 253) as u8).collect();
        File::create(&p).expect("c").write_all(&data).expect("w");
        let f = File::open(&p).expect("o");
        let ra = ReadAhead::new();
        let end = data.len() as u64;
        // Stream A: chunks 0.. at 0; stream B: chunks 1000.. at 2_000_000 (100 bytes each).
        for k in 0..3u64 {
            let a = k * 100;
            assert_eq!(
                ra.read(0, &f, k, a, 100, end).expect("a"),
                data[a as usize..][..100]
            );
            let b = 2_000_000 + k * 100;
            let v = ra.read(0, &f, 1000 + k, b, 100, end).expect("b");
            assert_eq!(v, data[b as usize..][..100]);
        }
        // One span per stream, read when each stream's second chunk arrived.
        assert_eq!(ra.spans.lock().expect("l").len(), 2);
    }
}

#[cfg(test)]
mod damage_tests {
    use super::*;

    /// Unreadable ranges are remembered with offset and adjacent ones merged.
    #[test]
    fn damage_ranges_merge() {
        let d = Damage::new("test");
        d.bad(4096, 512, &"x");
        d.bad(0, 512, &"x");
        d.bad(512, 512, &"x");
        d.bad(8192, 100, &"x");
        d.bad(4000, 200, &"x");
        assert_eq!(d.ranges(), vec![(0, 1024), (4000, 608), (8192, 100)]);
        // The parts touching a request, clipped to it, with checksum mismatches.
        d.checksum_mismatch(16384, 4096);
        let mut hits = Vec::new();
        d.overlap(500, 17000, &mut |o, l, k| hits.push((o, l, k)));
        use crate::damage::DamageKind::{Checksum, Zeroed};
        assert_eq!(
            hits,
            [
                (500, 524, Zeroed),
                (4000, 608, Zeroed),
                (8192, 100, Zeroed),
                (16384, 1116, Checksum)
            ]
        );
        hits.clear();
        d.overlap(1024, 2976, &mut |o, l, k| hits.push((o, l, k)));
        assert!(hits.is_empty(), "{hits:?}");
    }

    /// An unreadable last chunk or block is reported only up to the device end.
    #[test]
    fn damage_of_the_last_chunk_ends_at_the_device_end() {
        let d = Damage::new("test");
        let mut buf = vec![0xAAu8; 100];
        let n =
            read_chunked(1000, 512, 900, &mut buf, Some(&d), |_| Err(invalid("x"))).expect("read");
        assert_eq!(n, 100);
        assert!(buf.iter().all(|b| *b == 0));
        assert_eq!(d.ranges(), vec![(512, 488)]);
        let d = Damage::new("test");
        let file: Arc<dyn BlockDevice> = Arc::new(crate::MemDevice(Vec::new()));
        read_mapped(&file, 1000, 512, 900, &mut buf, &d, |_| Err(invalid("x"))).expect("read");
        assert_eq!(d.ranges(), vec![(512, 488)]);
    }
}

#[cfg(test)]
mod inflate_tests {
    use super::*;
    use std::io::Write;

    fn zlib(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).expect("w");
        e.finish().expect("f")
    }

    /// A damaged Adler-32 trailer is reported even when the output fills the limit exactly
    /// (E01/VMDK/AFF4 chunks decompress to exactly the chunk size).
    #[test]
    fn inflate_zlib_checks_adler_at_exact_limit() {
        let data: Vec<u8> = (0..32768u32).map(|i| (i * 13 % 251) as u8).collect();
        let mut z = zlib(&data);
        assert_eq!(inflate_zlib(&z, data.len()).expect("ok"), data);
        let n = z.len();
        z[n - 1] ^= 0xff;
        assert!(inflate_zlib(&z, data.len()).is_err());
    }
}
