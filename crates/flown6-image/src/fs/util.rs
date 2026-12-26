//! Shared helpers of the file system readers: panic-free byte decoding, bounded reads,
//! run-based file streams and time conversions.

use crate::{BlockDevice, ImageError, Result};
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::Arc;

/// Maximum directory depth (protection against cycles and stack overflow).
pub(crate) const MAX_DEPTH: usize = 256;
/// Maximum size of a metadata structure read in one piece.
pub(crate) const MAX_META_READ: usize = 256 << 20;
/// Maximum number of entries a file system may return.
pub(crate) const MAX_ENTRIES: usize = 50_000_000;

// The byte readers live in `crate::bytes` (shared by the whole crate).
pub(crate) use crate::bytes::{be16, be32, be64, le16, le32, le64, u8_at};

/// Sub-range `off..off+len`, or an empty slice if outside.
pub(crate) fn sub(b: &[u8], off: usize, len: usize) -> &[u8] {
    off.checked_add(len)
        .and_then(|end| b.get(off..end))
        .unwrap_or(&[])
}

/// Reads `len` bytes from `off`; an error instead of a panic or unbounded allocation.
pub(crate) fn read_vec(
    dev: &dyn BlockDevice,
    off: u64,
    len: usize,
    fmt: &'static str,
) -> Result<Vec<u8>> {
    if len > MAX_META_READ {
        return Err(ImageError::corrupt(
            fmt,
            format!("read size {len} too large"),
        ));
    }
    let end = off
        .checked_add(len as u64)
        .ok_or_else(|| ImageError::corrupt(fmt, "offset overflow"))?;
    if end > dev.size() {
        return Err(ImageError::corrupt(
            fmt,
            format!(
                "read beyond the end of the device ({off}+{len} > {})",
                dev.size()
            ),
        ));
    }
    let mut buf = vec![0u8; len];
    dev.read_exact_at(off, &mut buf)?;
    Ok(buf)
}

/// UTF-16LE code units of `b` (a trailing odd byte is ignored).
pub(crate) fn utf16_units(b: &[u8]) -> Vec<u16> {
    b.as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect()
}

/// UTF-16LE to String (invalid surrogates are replaced).
pub(crate) fn utf16le(b: &[u8]) -> String {
    String::from_utf16_lossy(&utf16_units(b))
}

/// UTF-16BE to String.
pub(crate) fn utf16be(b: &[u8]) -> String {
    let units: Vec<u16> = b
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_be_bytes(*c))
        .collect();
    String::from_utf16_lossy(&units)
}

/// A name component is usable if it is not empty, not `.`/`..`, and contains no
/// separator or NUL characters.
pub(crate) fn valid_name(n: &str) -> bool {
    !n.is_empty() && n != "." && n != ".." && !n.contains(['/', '\\', '\0'])
}

/// A name from a directory as a path component: a `\` in it (allowed on every Unix file system)
/// would act as a separator further on, so such a name is percent-escaped as in ADR 0061
/// (`\` → `%5C`, `%` → `%25`). All other names are taken unchanged, also with `%`. `None` if the
/// name is not usable ([`valid_name`]).
pub(crate) fn component(name: String) -> Option<String> {
    let name = escaped(name);
    valid_name(&name).then_some(name)
}

/// [`component`] for the name of an alternate data stream: it never stands alone in a path, so
/// `[deleted]` is no reserved name there.
pub(crate) fn stream_component(name: String) -> Option<String> {
    let name = escaped_separator(name);
    valid_name(&name).then_some(name)
}

/// The escaping of [`component`] without checking the name; a real `[deleted]` becomes
/// `[[deleted]]` ([`crate::versions::real_name`]).
pub(crate) fn escaped(name: String) -> String {
    let name = escaped_separator(name);
    crate::versions::real_name(&name).unwrap_or(name)
}

fn escaped_separator(name: String) -> String {
    if name.contains('\\') {
        name.replace('%', "%25").replace('\\', "%5C")
    } else {
        name
    }
}

/// [`component`] for the name of an allocated entry: an unusable name (except empty, `.` and
/// `..`) means that the entry is not listed and is counted for [`take_rejected_names`].
pub(crate) fn path_name(name: String) -> Option<String> {
    let bad = !matches!(name.as_str(), "" | "." | "..") && name.contains(['/', '\0']);
    if bad {
        REJECTED.with(|r| {
            let mut r = r.borrow_mut();
            r.0 += 1;
            if r.1.is_none() {
                r.1 = Some(name.escape_debug().to_string());
            }
        });
    }
    component(name)
}

/// Returns and resets the names rejected by [`path_name`] on this thread: count and first name.
/// Reported per file system like [`take_dropped_duplicates`].
pub(crate) fn take_rejected_names() -> Option<(usize, String)> {
    REJECTED.with(|r| {
        let (n, first) = std::mem::take(&mut *r.borrow_mut());
        (n > 0).then(|| (n, first.unwrap_or_default()))
    })
}

/// Appends a name to a parent path (`""` = root).
pub(crate) fn join(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_string()
    } else {
        // Allocated to fit exactly: `format!` could leave up to double the length as capacity,
        // and these paths stay in memory by the million.
        let mut s = String::with_capacity(parent.len() + 1 + name.len());
        s.push_str(parent);
        s.push('/');
        s.push_str(name);
        s
    }
}

/// Windows FILETIME (100 ns since 1601) to Unix seconds.
pub(crate) fn filetime(ft: u64) -> Option<i64> {
    if ft == 0 {
        return None;
    }
    Some((ft / 10_000_000) as i64 - 11_644_473_600)
}

/// A contiguous range of a file: `len` bytes from file offset `logical`, on the
/// device from `phys` (None = hole, reads zeros).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Run {
    pub logical: u64,
    pub len: u64,
    pub phys: Option<u64>,
}

/// Collects runs, merges adjacent ones and drops overlaps.
#[derive(Debug, Default)]
pub(crate) struct RunList {
    runs: Vec<Run>,
}

impl RunList {
    pub fn new() -> RunList {
        RunList::default()
    }

    pub fn push(&mut self, logical: u64, len: u64, phys: Option<u64>) {
        if len == 0 {
            return;
        }
        if let Some(last) = self.runs.last_mut() {
            let contiguous_phys = match (last.phys, phys) {
                (Some(a), Some(b)) => a.checked_add(last.len) == Some(b),
                (None, None) => true,
                _ => false,
            };
            // Merge without overflow; otherwise the run stays separate.
            if contiguous_phys
                && last.logical.checked_add(last.len) == Some(logical)
                && let Some(sum) = last.len.checked_add(len)
            {
                last.len = sum;
                return;
            }
        }
        self.runs.push(Run { logical, len, phys });
    }

    /// Sorts, cuts off at `size` and removes overlaps.
    pub fn finish(mut self, size: u64) -> Vec<Run> {
        self.runs.sort_by_key(|r| r.logical);
        let mut out: Vec<Run> = Vec::with_capacity(self.runs.len());
        let mut next = 0u64;
        for mut r in self.runs {
            if r.logical >= size {
                break;
            }
            if r.logical < next {
                let skip = next - r.logical;
                if skip >= r.len {
                    continue;
                }
                r.logical = next;
                r.len -= skip;
                r.phys = r.phys.map(|p| p.saturating_add(skip));
            }
            r.len = r.len.min(size - r.logical);
            next = r.logical + r.len;
            out.push(r);
        }
        out
    }
}

/// Ranges `(offset, length)` below `size` that no run covers (explicit holes count as covered);
/// `runs` from [`RunList::finish`].
pub(crate) fn gaps(runs: &[Run], size: u64) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    let mut next = 0u64;
    for r in runs.iter().filter(|r| r.logical < size) {
        if r.logical > next {
            out.push((next, r.logical - next));
        }
        next = next.max(r.logical.saturating_add(r.len));
    }
    if next < size {
        out.push((next, size - next));
    }
    out
}

/// Counts a tree node or block of the block mapping that could not be read. Whoever builds the
/// runs of a file compares [`mapping_losses`] before and after: if it grew, gaps in the runs are
/// lost data, not holes.
pub(crate) fn mapping_lost() {
    LOSSES.with(|l| l.set(l.get().wrapping_add(1)));
}

/// Count of [`mapping_lost`] calls on this thread.
pub(crate) fn mapping_losses() -> u64 {
    LOSSES.with(std::cell::Cell::get)
}

/// File whose block mapping is partly lost (damaged metadata): the lost ranges read as zeros so
/// that the rest stays usable, and every read of one is reported as damage of the file
/// ([`crate::damage`]), so that the zeros are never taken for its content. Holes do not belong
/// in `lost`.
struct LostRanges<'a> {
    inner: Box<dyn crate::ReadSeek + 'a>,
    pos: u64,
    /// File offset and length, ascending.
    lost: Vec<(u64, u64)>,
    label: Arc<str>,
}

/// Wraps `inner` if ranges of the file are `lost` (see [`LostRanges`]).
pub(crate) fn with_lost<'a>(
    inner: Box<dyn crate::ReadSeek + 'a>,
    fmt: &str,
    lost: Vec<(u64, u64)>,
) -> Box<dyn crate::ReadSeek + 'a> {
    if lost.is_empty() {
        return inner;
    }
    Box::new(LostRanges {
        inner,
        pos: 0,
        lost,
        label: Arc::from(format!("{fmt} file (block mapping lost)")),
    })
}

impl Read for LostRanges<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        let (start, end) = (self.pos, self.pos + n as u64);
        let first = self.lost.partition_point(|&(o, l)| o + l <= start);
        for &(o, l) in self.lost[first..].iter().take_while(|&&(o, _)| o < end) {
            let (a, b) = (o.max(start), (o + l).min(end));
            crate::damage::report(&self.label, crate::damage::DamageKind::Zeroed, a, b - a);
        }
        self.pos = end;
        Ok(n)
    }
}

impl Seek for LostRanges<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.pos = self.inner.seek(pos)?;
        Ok(self.pos)
    }
}

/// Bytes actually stored on the device (without holes); `runs` from [`RunList::finish`].
pub(crate) fn allocated_bytes(runs: &[Run]) -> u64 {
    runs.iter()
        .filter(|r| r.phys.is_some())
        .fold(0u64, |s, r| s.saturating_add(r.len))
}

/// Size of one window in [`MetaWindows`].
const META_WINDOW: u64 = 64 << 10;
/// Number of windows kept (round robin).
const META_WINDOWS: usize = 8;

/// Small read cache for many tiny metadata reads close to each other (inodes of a directory
/// while walking the tree): a few aligned 64 KiB windows of the device instead of one device
/// access per inode. Returns the same bytes as [`read_vec`]; if a window is not readable
/// (end of the device, I/O error), the range is read directly.
#[derive(Default)]
pub(crate) struct MetaWindows {
    slots: Vec<(u64, Vec<u8>)>,
    next: usize,
}

impl MetaWindows {
    pub fn read(
        &mut self,
        dev: &dyn BlockDevice,
        off: u64,
        len: usize,
        fmt: &'static str,
    ) -> Result<Vec<u8>> {
        let start = off - off % META_WINDOW;
        let rel = (off - start) as usize;
        if let Some(w) = self.slots.iter().find(|w| w.0 == start)
            && let Some(raw) = w.1.get(rel..rel.saturating_add(len))
        {
            return Ok(raw.to_vec());
        }
        let wlen = META_WINDOW.min(dev.size().saturating_sub(start)) as usize;
        if rel.saturating_add(len) <= wlen
            && let Ok(data) = read_vec(dev, start, wlen, fmt)
        {
            let raw = data[rel..rel + len].to_vec();
            if self.slots.len() < META_WINDOWS {
                self.slots.push((start, data));
            } else {
                self.slots[self.next] = (start, data);
                self.next = (self.next + 1) % META_WINDOWS;
            }
            return Ok(raw);
        }
        read_vec(dev, off, len, fmt)
    }
}

/// Visited clusters of a cluster chain (FAT, exFAT): detects chains that loop back
/// on themselves. Short chains linearly, long ones in a hash set (memory grows only with the
/// actual chain length).
#[derive(Default)]
pub(crate) struct ChainSeen {
    few: Vec<u32>,
    many: std::collections::HashSet<u32>,
}

impl ChainSeen {
    /// `false` if `c` was already visited.
    pub fn insert(&mut self, c: u32) -> bool {
        if self.many.is_empty() {
            if self.few.contains(&c) {
                return false;
            }
            if self.few.len() < 64 {
                self.few.push(c);
                return true;
            }
            self.many.extend(self.few.drain(..));
        }
        self.many.insert(c)
    }
}

/// `Read + Seek` over a list of runs; gaps and holes read zeros.
pub(crate) struct RunReader {
    dev: Arc<dyn BlockDevice>,
    runs: Vec<Run>,
    size: u64,
    pos: u64,
}

impl RunReader {
    /// `runs` must come from [`RunList::finish`] (sorted, non-overlapping, ≤ size).
    pub fn new(dev: Arc<dyn BlockDevice>, runs: Vec<Run>, size: u64) -> RunReader {
        RunReader {
            dev,
            runs,
            size,
            pos: 0,
        }
    }

    /// Reads at an absolute file position (for internal metadata files).
    pub fn read_at(&self, mut pos: u64, buf: &mut [u8]) -> io::Result<usize> {
        let mut done = 0;
        while done < buf.len() && pos < self.size {
            let n = self.read_one(pos, &mut buf[done..])?;
            if n == 0 {
                break;
            }
            done += n;
            pos += n as u64;
        }
        Ok(done)
    }

    /// Reads exactly `buf.len()` bytes from `pos`.
    pub fn read_exact_at(&self, pos: u64, buf: &mut [u8]) -> io::Result<()> {
        if self.read_at(pos, buf)? != buf.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "read beyond the end of the file",
            ));
        }
        Ok(())
    }

    /// Like [`RunReader::read_exact_at`], but unreadable spots (I/O errors, runs beyond the
    /// end of the device) stay zeros instead of discarding the whole buffer: first in chunks of
    /// 64 KiB, a faulty chunk then sector by sector (512 bytes). Returns the number of
    /// unreadable bytes (0 = everything read); bytes beyond the end of the file count too.
    pub fn read_lossy(&self, pos: u64, buf: &mut [u8]) -> u64 {
        const CHUNK: usize = 64 << 10;
        const SECTOR: usize = 512;
        let mut bad = 0u64;
        for (i, chunk) in buf.chunks_mut(CHUNK).enumerate() {
            let at = pos.saturating_add((i * CHUNK) as u64);
            if self.read_exact_at(at, chunk).is_ok() {
                continue;
            }
            for (k, s) in chunk.chunks_mut(SECTOR).enumerate() {
                if self
                    .read_exact_at(at.saturating_add((k * SECTOR) as u64), s)
                    .is_err()
                {
                    s.fill(0);
                    bad += s.len() as u64;
                }
            }
        }
        bad
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn runs(&self) -> &[Run] {
        &self.runs
    }

    fn read_one(&self, pos: u64, buf: &mut [u8]) -> io::Result<usize> {
        let remaining = self.size - pos;
        let want = (buf.len() as u64).min(remaining) as usize;
        let idx = self.runs.partition_point(|r| r.logical <= pos);
        if idx > 0 {
            let r = self.runs[idx - 1];
            if pos < r.logical + r.len {
                let rel = pos - r.logical;
                let n = want.min((r.len - rel) as usize);
                return match r.phys {
                    None => {
                        buf[..n].fill(0);
                        Ok(n)
                    }
                    Some(p) => {
                        let off = p
                            .checked_add(rel)
                            .ok_or_else(|| io::Error::other("offset overflow"))?;
                        let got = self.dev.read_at(off, &mut buf[..n])?;
                        if got == 0 {
                            return Err(io::Error::new(
                                io::ErrorKind::UnexpectedEof,
                                "data block outside the device",
                            ));
                        }
                        Ok(got)
                    }
                };
            }
        }
        // Gap up to the next run: zeros.
        let gap_end = self
            .runs
            .get(idx)
            .map_or(self.size, |r| r.logical.min(self.size));
        let n = want.min((gap_end - pos) as usize);
        buf[..n].fill(0);
        Ok(n)
    }
}

impl Read for RunReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.size || buf.is_empty() {
            return Ok(0);
        }
        let n = self.read_one(self.pos, buf)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for RunReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.pos = seek_pos(self.pos, self.size, pos)?;
        Ok(self.pos)
    }
}

/// Computes a new position for `Seek`.
pub(crate) fn seek_pos(cur: u64, size: u64, pos: SeekFrom) -> io::Result<u64> {
    let new = match pos {
        SeekFrom::Start(p) => p as i128,
        SeekFrom::End(d) => size as i128 + d as i128,
        SeekFrom::Current(d) => cur as i128 + d as i128,
    };
    if new < 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "seek before the start",
        ));
    }
    u64::try_from(new).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "seek overflow"))
}

thread_local! {
    /// Entries dropped by [`Index::new`]/[`Index::merge`] because their path occurred more than
    /// once, on this thread since the last [`take_dropped_duplicates`]: (count, first path).
    static DROPPED: std::cell::RefCell<(usize, Option<String>)> =
        const { std::cell::RefCell::new((0, None)) };
    /// Names rejected by [`path_name`] since the last [`take_rejected_names`].
    static REJECTED: std::cell::RefCell<(usize, Option<String>)> =
        const { std::cell::RefCell::new((0, None)) };
    /// See [`mapping_lost`].
    static LOSSES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Sorts `items` by path (stable) and drops later entries with the same path; counts them for
/// [`take_dropped_duplicates`].
pub(crate) fn sort_dedup_counted<L>(items: &mut Vec<(crate::Entry, L)>) {
    items.sort_by(|a, b| a.0.path.cmp(&b.0.path));
    let before = items.len();
    let mut first: Option<String> = None;
    items.dedup_by(|a, b| {
        let dup = a.0.path == b.0.path;
        if dup && first.is_none() {
            first = Some(b.0.path.clone());
        }
        dup
    });
    let n = before - items.len();
    if n > 0 {
        DROPPED.with(|d| {
            let mut d = d.borrow_mut();
            d.0 += n;
            if d.1.is_none() {
                d.1 = first;
            }
        });
    }
}

/// Returns and resets the entries dropped as duplicate paths on this thread (see
/// [`Index::new`]). The file system probe ([`crate::fs::probe`]) reports them as a note per file
/// system. Duplicates in a file system are damaged or crafted directory structures (two entries
/// with the same name in one folder); unlike duplicate archive members they are not earlier
/// versions, so they are not moved under `[deleted]/` (ADR 0064) – only reported.
pub(crate) fn take_dropped_duplicates() -> Option<(usize, String)> {
    DROPPED.with(|d| {
        let (n, first) = std::mem::take(&mut *d.borrow_mut());
        (n > 0).then(|| (n, first.unwrap_or_default()))
    })
}

/// Path → file locator; shared by all file systems.
///
/// The locators sit next to the entries sorted by path (`locs[i]` belongs to
/// `entries[i]`) and are found by binary search. A hash table path → locator
/// would keep every path in memory a second time – with millions of files more than the
/// entries themselves.
pub(crate) struct Index<L> {
    pub entries: Vec<crate::Entry>,
    locs: Vec<L>,
}

impl<L> Index<L> {
    /// Builds the index; with duplicate paths the first one wins (like [`crate::finalize_entries`]);
    /// the dropped ones are counted for [`take_dropped_duplicates`].
    pub fn new(mut items: Vec<(crate::Entry, L)>) -> Index<L> {
        // Stable sort: of equal paths the first stays in front and is kept.
        sort_dedup_counted(&mut items);
        // Move over in chunks from the back while shrinking `items`, so that entries and
        // locators are not temporarily held twice in memory.
        let n = items.len();
        let step = (n / 16).max(4096);
        let mut entries = Vec::new();
        let mut locs = Vec::new();
        while !items.is_empty() {
            let from = items.len().saturating_sub(step);
            entries.reserve_exact(items.len() - from);
            locs.reserve_exact(items.len() - from);
            for (e, l) in items.drain(from..).rev() {
                entries.push(e);
                locs.push(l);
            }
            items.shrink_to_fit();
        }
        entries.reverse();
        locs.reverse();
        Index { entries, locs }
    }

    fn position(&self, path: &str) -> Option<usize> {
        self.entries
            .binary_search_by(|e| e.path.as_str().cmp(path))
            .ok()
            .filter(|&i| i < self.locs.len())
    }

    pub fn get(&self, path: &str) -> Result<&L> {
        self.position(path)
            .map(|i| &self.locs[i])
            .ok_or_else(|| ImageError::NoSuchFile(path.to_string()))
    }

    /// Entry and locator for a path.
    pub fn find(&self, path: &str) -> Option<(&crate::Entry, &L)> {
        self.position(path)
            .map(|i| (&self.entries[i], &self.locs[i]))
    }

    /// Dissolves the index back into pairs (sorted by path).
    pub fn into_items(self) -> Vec<(crate::Entry, L)> {
        self.entries.into_iter().zip(self.locs).collect()
    }

    /// Removes the entries for which `remove` returns `true` and returns them with their
    /// locators (in their order).
    pub fn remove(
        &mut self,
        mut remove: impl FnMut(&crate::Entry) -> bool,
    ) -> Vec<(crate::Entry, L)> {
        let mask: Vec<bool> = self.entries.iter().map(&mut remove).collect();
        if !mask.contains(&true) {
            return Vec::new();
        }
        let mut it = mask.iter();
        let entries: Vec<_> = self
            .entries
            .extract_if(.., |_| it.next().copied().unwrap_or(false))
            .collect();
        let mut it = mask.iter();
        let locs: Vec<_> = self
            .locs
            .extract_if(.., |_| it.next().copied().unwrap_or(false))
            .collect();
        entries.into_iter().zip(locs).collect()
    }

    /// Adds further entries; the result equals [`Index::new`] over the previous ones and
    /// then the new ones (with equal paths the previous one wins). If the new ones all lie in one
    /// gap of the previous ones – e.g. under a folder of their own – they are inserted in one
    /// piece without re-sorting the existing ones.
    pub fn merge(mut self, mut added: Vec<(crate::Entry, L)>) -> Index<L> {
        sort_dedup_counted(&mut added);
        let (Some(first), Some(last)) = (added.first(), added.last()) else {
            return self;
        };
        let at = self.entries.partition_point(|e| e.path < first.0.path);
        if self.entries.get(at).is_none_or(|e| e.path > last.0.path) {
            // Exactly as much space as needed: `splice` would otherwise double the capacity.
            self.entries.reserve_exact(added.len());
            self.locs.reserve_exact(added.len());
            let (e, l): (Vec<_>, Vec<_>) = added.into_iter().unzip();
            self.entries.splice(at..at, e);
            self.locs.splice(at..at, l);
            return self;
        }
        let mut items = self.into_items();
        items.extend(added);
        Index::new(items)
    }
}

/// Largest plausible file size (64 PiB); larger values come from broken metadata.
pub(crate) const MAX_FILE_SIZE: u64 = 1 << 56;

/// Error on an implausible file size (prevents overflows in block arithmetic).
pub(crate) fn check_size(size: u64, fmt: &'static str) -> Result<()> {
    if size > MAX_FILE_SIZE {
        return Err(ImageError::corrupt(
            fmt,
            format!("implausible file size {size}"),
        ));
    }
    Ok(())
}

/// Error on too many entries.
pub(crate) fn check_count(n: usize, fmt: &'static str) -> Result<()> {
    if n > MAX_ENTRIES {
        return Err(ImageError::corrupt(fmt, "too many entries"));
    }
    Ok(())
}

/// Examples per kind in [`Damage`].
const DAMAGE_EXAMPLES: usize = 3;
/// At most this many different kinds in [`Damage`].
const DAMAGE_KINDS: usize = 32;

/// Compact notes on skipped damaged parts (ADR 0065): per kind (e.g.
/// "directory skipped") the count and the first [`DAMAGE_EXAMPLES`] examples.
/// Thread-safe so that readers with `&self` (when opening files) can report too.
#[derive(Default)]
pub(crate) struct Damage {
    kinds: std::sync::Mutex<Vec<(String, u64, Vec<String>)>>,
    /// One-off notes shown verbatim (deduplicated, at most [`DAMAGE_KINDS`]).
    plain: std::sync::Mutex<Vec<String>>,
}

impl Damage {
    /// A one-off note (e.g. "$MFT record 0 damaged, $MFTMirr used"), listed as it is.
    pub(crate) fn plain(&self, msg: String) {
        if let Ok(mut p) = self.plain.lock()
            && p.len() < DAMAGE_KINDS
            && !p.contains(&msg)
        {
            p.push(msg);
        }
    }

    /// A damaged part of kind `kind`; `example` names it (inode, path, block, reason).
    pub(crate) fn note(&self, kind: &str, example: impl FnOnce() -> String) {
        let Ok(mut k) = self.kinds.lock() else { return };
        if let Some(e) = k.iter_mut().find(|e| e.0 == kind) {
            e.1 += 1;
            if e.2.len() < DAMAGE_EXAMPLES {
                e.2.push(example());
            }
        } else if k.len() < DAMAGE_KINDS {
            k.push((kind.to_string(), 1, vec![example()]));
        }
    }

    /// The one-off notes, then one sentence per kind:
    /// `<count>× <kind> (e.g. <example>; <example>)`.
    pub(crate) fn list(&self) -> Vec<String> {
        let mut out = self.plain.lock().map(|p| p.clone()).unwrap_or_default();
        let Ok(k) = self.kinds.lock() else {
            return out;
        };
        out.extend(k.iter().map(|(kind, n, ex)| {
            let more = if *n > ex.len() as u64 { "; …" } else { "" };
            format!("{n}× {kind} (e.g. {}{more})", ex.join("; "))
        }));
        out
    }
}

/// Days since 1970-01-01 for a date in the proleptic Gregorian calendar.
pub(crate) fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn backslash_in_a_name_is_escaped() {
        let c = |s: &str| component(s.to_string());
        assert_eq!(c("x\\y%z").as_deref(), Some("x%5Cy%25z"));
        assert_eq!(c("100% sure").as_deref(), Some("100% sure"));
        assert_eq!(c("\\").as_deref(), Some("%5C"));
        for bad in ["", ".", "..", "a/b", "a\0"] {
            assert_eq!(c(bad), None, "{bad:?}");
        }
        let _ = take_rejected_names();
        assert_eq!(path_name("..".into()), None);
        assert_eq!(take_rejected_names(), None);
        assert_eq!(path_name("a/b".into()), None);
        assert_eq!(path_name("c\0".into()), None);
        assert_eq!(take_rejected_names(), Some((2, "a/b".into())));
    }
    use crate::MemDevice;

    /// Duplicate paths: the first one stays, the dropped ones are counted (also via `merge`).
    #[test]
    fn index_counts_dropped_duplicates() {
        let _ = take_dropped_duplicates();
        let e = |p: &str, n: u64| (crate::Entry::new(p, n), n);
        let idx = Index::new(vec![e("b", 1), e("a", 2), e("b", 3)]);
        assert_eq!(*idx.get("b").expect("b"), 1);
        assert_eq!(take_dropped_duplicates(), Some((1, "b".into())));
        assert_eq!(take_dropped_duplicates(), None);
        let idx = idx.merge(vec![e("c", 4), e("c", 5)]);
        assert_eq!(*idx.get("c").expect("c"), 4);
        assert_eq!(take_dropped_duplicates(), Some((1, "c".into())));
    }

    #[test]
    fn damage_is_compact() {
        let d = Damage::default();
        for i in 0..10 {
            d.note("directory skipped", || format!("Inode {i}"));
        }
        d.note("block unreadable", || "Block 7".into());
        let l = d.list();
        assert_eq!(l.len(), 2);
        assert_eq!(
            l[0],
            "10× directory skipped (e.g. Inode 0; Inode 1; Inode 2; …)"
        );
        assert_eq!(l[1], "1× block unreadable (e.g. Block 7)");
    }

    #[test]
    fn ints_out_of_bounds_are_zero() {
        let b = [1u8, 2, 3];
        assert_eq!(le16(&b, 0), 0x0201);
        assert_eq!(le16(&b, 2), 0);
        assert_eq!(le32(&b, usize::MAX), 0);
        assert_eq!(be16(&b, 1), 0x0203);
    }

    /// Adjacent holes whose sum exceeds u64 (NTFS: 8 sparse runs of 2^61 bytes each) must
    /// not overflow when merged.
    #[test]
    fn run_merge_does_not_overflow() {
        let mut rl = RunList::new();
        for i in 0..8u64 {
            rl.push(i << 61, 1 << 61, None);
        }
        let runs = rl.finish(u64::MAX);
        assert_eq!(runs.iter().map(|r| r.len).sum::<u64>(), u64::MAX);
        assert_eq!(allocated_bytes(&runs), 0);
    }

    #[test]
    fn runs_merge_and_holes() {
        let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice((0u8..=255).collect()));
        let mut rl = RunList::new();
        rl.push(0, 4, Some(10));
        rl.push(4, 4, Some(14));
        rl.push(12, 4, Some(100));
        let runs = rl.finish(18);
        let mut r = RunReader::new(dev, runs, 18);
        let mut out = Vec::new();
        r.read_to_end(&mut out).unwrap();
        assert_eq!(
            out,
            vec![
                10, 11, 12, 13, 14, 15, 16, 17, 0, 0, 0, 0, 100, 101, 102, 103, 0, 0
            ]
        );
        r.seek(SeekFrom::Start(13)).unwrap();
        let mut b = [0u8; 2];
        r.read_exact(&mut b).unwrap();
        assert_eq!(b, [101, 102]);
    }
}
