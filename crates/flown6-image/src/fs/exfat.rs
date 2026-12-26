//! exFAT following the Microsoft specification "exFAT file system specification".
//! Directory entry sets (File, Stream Extension, File Name), FAT chains and
//! contiguous files (NoFatChain), timestamps with UTC offset.
//!
//! Deleted files (`[deleted]/dirent/…`, ADR 0028): on deletion only the InUse bit
//! of a set's entries is cleared (0x85/0xC0/0xC1 → 0x05/0x40/0x41) and the space in the
//! allocation bitmap is freed; name, start cluster, size and times remain intact.
//! The content is only returned if all clusters are free according to the bitmap: with NoFatChain
//! contiguously from the start cluster; otherwise via the FAT chain if it is still complete
//! (exactly the required cluster count, end marker), otherwise also
//! contiguously (a file that was originally fragmented is then wrong from the first
//! gap on). If the space has been reallocated or the bitmap is missing, the file appears with name and
//! times but size 0. Deleted directories are searched if their clusters are free;
//! everything inside counts as deleted.

use super::fat::dos_time;
use super::util::{
    ChainSeen, Index, MAX_DEPTH, RunList, RunReader, check_count, component, gaps, join, le16,
    le32, le64, mapping_losses, mapping_lost, path_name, read_vec, u8_at, with_lost,
};
use super::{FileSystem, FreeSpace};
use crate::{BlockDevice, Entry, ImageError, ReadSeek, Result};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

const FMT: &str = "exfat";
const MAX_DIR_BYTES: u64 = 256 << 20;
/// State of the deleted files: entries with a cleared InUse bit.
const STATE: &str = "dirent";
/// Window in which the allocation bitmap is read.
const BITMAP_CHUNK: u64 = 64 * 1024;

/// Allocation bitmap (bit i = cluster i + 2 allocated), read window by window.
struct Bitmap {
    reader: RunReader,
    cache: Mutex<(u64, Vec<u8>)>,
}

impl Bitmap {
    /// Allocation of bit `i`; `None` if the bitmap is not readable there.
    fn used(&self, i: u64) -> Option<bool> {
        let byte = i / 8;
        if byte >= self.reader.size() {
            return None;
        }
        let chunk = byte / BITMAP_CHUNK;
        let mut c = self.cache.lock().ok()?;
        if c.0 != chunk {
            let start = chunk * BITMAP_CHUNK;
            let len = BITMAP_CHUNK.min(self.reader.size() - start) as usize;
            let mut buf = vec![0u8; len];
            c.0 = u64::MAX;
            self.reader.read_exact_at(start, &mut buf).ok()?;
            *c = (chunk, buf);
        }
        let b = *c.1.get((byte % BITMAP_CHUNK) as usize)?;
        Some(b >> (i % 8) & 1 != 0)
    }
}

pub(crate) fn detect(b: &[u8]) -> bool {
    b.get(3..11) == Some(b"EXFAT   ")
}

/// FAT entry of the last cluster of a chain.
const END_OF_CHAIN: u32 = 0xFFFF_FFFF;

/// Window in which the FAT is read while following a chain.
const FAT_WINDOW: u64 = 64 * 1024;

/// Last FAT window read while following a chain (`chunk` = window number).
#[derive(Default)]
struct FatWindow {
    chunk: Option<u64>,
    buf: Vec<u8>,
}

#[derive(Clone, Copy)]
struct Stream {
    first: u32,
    len: u64,
    valid: u64,
    contiguous: bool,
}

pub(crate) struct ExFat {
    dev: Arc<dyn BlockDevice>,
    fat_off: u64,
    heap_off: u64,
    cluster_size: u64,
    clusters: u32,
    bitmap: Option<Bitmap>,
    index: Index<Stream>,
    /// Notes on skipped damaged areas (grouped and bounded).
    warnings: super::util::Damage,
}

impl ExFat {
    pub(crate) fn open(dev: Arc<dyn BlockDevice>) -> Result<ExFat> {
        let b = read_vec(dev.as_ref(), 0, 512, FMT)?;
        if !detect(&b) {
            return Err(ImageError::corrupt(FMT, "no exFAT boot sector"));
        }
        let bps_shift = u8_at(&b, 108) as u32;
        let spc_shift = u8_at(&b, 109) as u32;
        if !(9..=12).contains(&bps_shift) || bps_shift + spc_shift > 25 {
            return Err(ImageError::corrupt(FMT, "invalid sector/cluster size"));
        }
        let bps = 1u64 << bps_shift;
        let nfats = u8_at(&b, 110).max(1) as u64;
        let fat_len = le32(&b, 84) as u64;
        // the second FAT is active if VolumeFlags.ActiveFat is set
        let active = if le16(&b, 106) & 1 != 0 && nfats > 1 {
            1
        } else {
            0
        };
        let mut fs = ExFat {
            dev,
            fat_off: (le32(&b, 80) as u64 + active * fat_len) * bps,
            heap_off: le32(&b, 88) as u64 * bps,
            cluster_size: bps << spc_shift,
            clusters: le32(&b, 92).min(0xFFFF_FFF5),
            bitmap: None,
            index: Index::new(Vec::new()),
            warnings: crate::fs::util::Damage::default(),
        };
        if fat_len * bps / 4 < fs.clusters as u64 + 2 {
            fs.clusters = (fat_len * bps / 4).saturating_sub(2) as u32;
        }
        let root = Stream {
            first: le32(&b, 96),
            len: MAX_DIR_BYTES,
            valid: MAX_DIR_BYTES,
            contiguous: false,
        };
        let data = fs.read_stream(root)?;
        // Every exFAT root holds the allocation bitmap (0x81) and up-case table (0x82) entries.
        // Without them the root was zeroed or overwritten: it then reads as an empty directory,
        // and without this note the files would be missing without a word.
        let has = |t: u8| {
            data.as_chunks::<32>()
                .0
                .iter()
                .take_while(|e| e[0] != 0)
                .any(|e| e[0] == t)
        };
        if !has(0x81) || !has(0x82) {
            fs.warnings.plain(format!(
                "exFAT: root directory damaged (cluster {}: no allocation bitmap or up-case table entry) – files are missing",
                root.first
            ));
        }
        fs.bitmap = fs.find_bitmap(&data, active == 1);
        fs.index = Index::new(fs.walk(data)?);
        Ok(fs)
    }

    fn is_valid(&self, c: u32) -> bool {
        c >= 2 && (c as u64) < self.clusters as u64 + 2
    }

    fn runs(&self, s: Stream) -> Result<RunList> {
        let mut rl = RunList::new();
        if s.len == 0 || !self.is_valid(s.first) {
            return Ok(rl);
        }
        let n = s.len.div_ceil(self.cluster_size);
        if s.contiguous {
            let avail = self.clusters as u64 + 2 - s.first as u64;
            if n > avail {
                return Err(ImageError::corrupt(
                    FMT,
                    "contiguous file beyond the end of the clusters",
                ));
            }
            rl.push(
                0,
                n * self.cluster_size,
                Some(self.heap_off + (s.first as u64 - 2) * self.cluster_size),
            );
            return Ok(rl);
        }
        let max = n.min(self.clusters as u64);
        let mut c = s.first;
        let mut i = 0u64;
        let mut win = FatWindow::default();
        // Chain that loops back on itself: ends at the first known cluster.
        let mut seen = ChainSeen::default();
        while self.is_valid(c) && i < max && seen.insert(c) {
            rl.push(
                i * self.cluster_size,
                self.cluster_size,
                Some(self.heap_off + (c as u64 - 2) * self.cluster_size),
            );
            i += 1;
            // Unreadable FAT: the chain ends here (the rest reads zeros).
            let Some(next) = self.fat_next(&mut win, c) else {
                mapping_lost();
                return Ok(rl);
            };
            c = next;
        }
        // Loop, or a chain that ends in a free or invalid cluster.
        if i < max && c != END_OF_CHAIN {
            mapping_lost();
        }
        Ok(rl)
    }

    /// FAT entry of cluster `c` via a window of [`FAT_WINDOW`] bytes (long chains
    /// would otherwise cost one device access per cluster). If the window is not readable in one piece,
    /// only the single entry is read; `None` if that is unreadable too.
    fn fat_next(&self, win: &mut FatWindow, c: u32) -> Option<u32> {
        let off = c as u64 * 4;
        let chunk = off / FAT_WINDOW;
        if win.chunk != Some(chunk) {
            let start = self.fat_off.checked_add(chunk * FAT_WINDOW)?;
            let len = FAT_WINDOW.min(self.dev.size().saturating_sub(start)) as usize;
            win.buf.resize(len, 0);
            win.chunk = self
                .dev
                .read_exact_at(start, &mut win.buf)
                .is_ok()
                .then_some(chunk);
        }
        if win.chunk == Some(chunk) {
            let rel = (off % FAT_WINDOW) as usize;
            return win.buf.get(rel..rel + 4).map(|b| le32(b, 0));
        }
        let mut buf = [0u8; 4];
        self.dev
            .read_exact_at(self.fat_off.checked_add(off)?, &mut buf)
            .ok()?;
        Some(u32::from_le_bytes(buf))
    }

    /// Allocation bitmap from the root directory (entry 0x81; bit 0 of the BitmapFlags selects
    /// the bitmap of the second FAT).
    fn find_bitmap(&self, root: &[u8], second: bool) -> Option<Bitmap> {
        let e = root
            .as_chunks::<32>()
            .0
            .iter()
            .take_while(|e| e[0] != 0)
            .find(|e| e[0] == 0x81 && (e[1] & 1 != 0) == second)?;
        let need = (self.clusters as u64).div_ceil(8);
        let s = Stream {
            first: le32(e, 20),
            len: le64(e, 24).min(need),
            valid: 0,
            contiguous: false,
        };
        let runs = self.runs(s).ok()?.finish(s.len);
        let size = runs.last().map_or(0, |r| r.logical + r.len);
        Some(Bitmap {
            reader: RunReader::new(self.dev.clone(), runs, size),
            cache: Mutex::new((u64::MAX, Vec::new())),
        })
    }

    /// Are `n` clusters from `first` valid and free according to the bitmap?
    fn free_run(&self, first: u32, n: u64) -> bool {
        let Some(bm) = &self.bitmap else {
            return false;
        };
        self.is_valid(first)
            && n <= self.clusters as u64 + 2 - first as u64
            && (0..n).all(|i| bm.used(first as u64 - 2 + i) == Some(false))
    }

    /// Is the FAT chain from `first` still complete: exactly `n` free clusters, then the
    /// end marker?
    fn free_chain(&self, first: u32, n: u64) -> bool {
        let Some(bm) = &self.bitmap else {
            return false;
        };
        if n > self.clusters as u64 {
            return false;
        }
        let mut c = first;
        let mut win = FatWindow::default();
        for _ in 0..n {
            if !self.is_valid(c) || bm.used(c as u64 - 2) != Some(false) {
                return false;
            }
            let Some(next) = self.fat_next(&mut win, c) else {
                return false;
            };
            c = next;
        }
        c == 0xFFFF_FFFF
    }

    /// Stream of a deleted file as it is still readable today; `None` if the space
    /// has been reallocated.
    fn recoverable(&self, s: Stream) -> Option<Stream> {
        if s.len == 0 {
            return Some(s);
        }
        let n = s.len.div_ceil(self.cluster_size);
        if !s.contiguous && n > 1 && self.free_chain(s.first, n) {
            return Some(s);
        }
        self.free_run(s.first, n).then_some(Stream {
            contiguous: true,
            ..s
        })
    }

    /// Reads a directory into memory.
    fn read_stream(&self, s: Stream) -> Result<Vec<u8>> {
        let before = mapping_losses();
        let rl = self.runs(s)?;
        if mapping_losses() != before {
            self.warnings.note(
                "directories with a damaged cluster chain, files may be missing",
                || format!("cluster {}", s.first),
            );
        }
        let runs = rl.finish(s.len.min(MAX_DIR_BYTES));
        let size = runs.last().map_or(0, |r| r.logical + r.len);
        if size > self.dev.size() {
            return Err(ImageError::corrupt(FMT, "directory larger than the device"));
        }
        let r = RunReader::new(self.dev.clone(), runs, size);
        let mut buf = vec![0u8; size as usize];
        // Unreadable clusters stay zeros (end of directory); the rest of the directory counts.
        if r.read_lossy(0, &mut buf) > 0 {
            self.warnings.note("directories partly unreadable", || {
                format!("cluster {}", s.first)
            });
        }
        Ok(buf)
    }

    fn walk(&self, root: Vec<u8>) -> Result<Vec<(Entry, Stream)>> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        // Paths of deleted files (several deleted versions of the same name are common).
        let mut taken: HashSet<String> = HashSet::new();
        // Deleted entries (index in `out`, start cluster, length) and allocated files.
        let mut moved: Vec<(usize, u32, u64)> = Vec::new();
        let mut live: HashSet<(u32, u64)> = HashSet::new();
        // Subdirectories are only read when processed, otherwise the data of all
        // siblings would be in memory at the same time (at least one cluster each, up to 256 MiB).
        // (stream, path, depth, deleted)
        let mut stack: Vec<(Stream, String, usize, bool)> = Vec::new();
        let mut next = Some((root, String::new(), 0usize, false));
        loop {
            let (data, path, depth, gone) = match next.take() {
                Some(n) => n,
                None => {
                    let Some((stream, path, depth, gone)) = stack.pop() else {
                        break;
                    };
                    let data = match self.read_stream(stream) {
                        Ok(d) => d,
                        Err(e) => {
                            if !gone {
                                self.warnings.note(
                                    "directory not readable, the files in it are missing",
                                    || format!("/{path}: {e}"),
                                );
                            }
                            continue;
                        }
                    };
                    (data, path, depth, gone)
                }
            };
            // In a deleted directory a set with the InUse bit also counts as deleted.
            for (f, deleted) in parse_dir(&data, false)
                .into_iter()
                .map(|f| (f, gone))
                .chain(parse_dir(&data, true).into_iter().map(|f| (f, true)))
            {
                let p = join(&path, &f.name);
                if f.attrs & 0x10 != 0 {
                    let stream = if deleted {
                        // only read if the directory's space has not been reallocated
                        match self.recoverable(f.stream) {
                            Some(s) if s.len > 0 && s.len <= MAX_DIR_BYTES => s,
                            _ => continue,
                        }
                    } else {
                        f.stream
                    };
                    if depth < MAX_DEPTH && seen.insert(stream.first) {
                        stack.push((stream, p, depth + 1, deleted));
                    }
                    continue;
                }
                if deleted {
                    moved.push((out.len(), f.stream.first, f.stream.len));
                } else {
                    live.insert((f.stream.first, f.stream.len));
                }
                let (mut e, stream) = if deleted {
                    let stream = self.recoverable(f.stream).unwrap_or(Stream {
                        len: 0,
                        valid: 0,
                        ..f.stream
                    });
                    let mut e = Entry::deleted(STATE, &p, stream.len);
                    if !taken.insert(e.path.clone()) {
                        // Same name deleted several times: the start cluster (then a counter)
                        // goes into the state (`[deleted]/dirent#<cluster>/…`), the path stays.
                        let base = stream.first.to_string();
                        let mut k = 1usize;
                        e = Entry::deleted_in(STATE, Some(&base), &p, stream.len);
                        while !taken.insert(e.path.clone()) {
                            k += 1;
                            e = Entry::deleted_in(
                                STATE,
                                Some(&format!("{base}.{k}")),
                                &p,
                                stream.len,
                            );
                        }
                    }
                    // Content not recoverable: keep the size from the directory entry.
                    e.recorded_size =
                        (stream.len != f.stream.len && f.stream.len > 0).then_some(f.stream.len);
                    (e, stream)
                } else {
                    (Entry::new(p, f.stream.len), f.stream)
                };
                // Create and modify times carry 10 ms increments; the access time only seconds.
                e.set_unix_ms(crate::T_M, f.mtime);
                e.set_unix_ms(crate::T_B, f.btime);
                e.atime = f.atime.map(|ms| ms.div_euclid(1000));
                e.local_times = f.local & e.present_times();
                e.inode = Some(stream.first.to_string());
                // exFAT file attributes: the same bits as FILE_ATTRIBUTE_* (without directory).
                e.attributes = Some(u32::from(f.attrs & 0x27));
                out.push((e, stream));
                check_count(out.len(), FMT)?;
            }
        }
        // Remainder of a move (also into the recycle bin): the same start cluster and the same
        // size as an allocated file; the content belongs to it, nothing was deleted here.
        let gone: HashSet<usize> = moved
            .iter()
            .filter(|&&(_, first, len)| first >= 2 && len > 0 && live.contains(&(first, len)))
            .map(|m| m.0)
            .collect();
        Ok(out
            .into_iter()
            .enumerate()
            .filter(|(i, _)| !gone.contains(i))
            .map(|(_, x)| x)
            .collect())
    }
}

struct FileSet {
    name: String,
    attrs: u16,
    stream: Stream,
    /// Unix milliseconds (all three; only mtime and btime have sub-second increments).
    mtime: Option<i64>,
    btime: Option<i64>,
    atime: Option<i64>,
    /// [`crate::Entry::local_times`] of the three times (entries without the UTC-offset flag).
    local: u8,
}

/// Is a timestamp local time with an unknown zone? Without the "OffsetValid" bit (0x80) of its
/// UTC-offset byte exFAT stores local wall-clock time (exFAT specification 7.4.10).
fn is_local(utc: u8) -> bool {
    utc & 0x80 == 0
}

/// Timestamp: DOS date/time, 10 ms increment and UTC offset in 15-minute steps.
/// exFAT timestamp in Unix milliseconds: DOS date and time (2 s), the 10 ms increment (0–199)
/// and the UTC offset byte.
fn ts(raw: u32, ms10: u8, utc: u8) -> Option<i64> {
    let t = dos_time((raw >> 16) as u16, raw as u16, 0)? * 1000 + i64::from(ms10.min(199)) * 10;
    if utc & 0x80 != 0 {
        let v = (utc & 0x7F) as i64;
        let off = if v & 0x40 != 0 { v - 128 } else { v }; // 7-bit two's complement
        return Some(t - off * 15 * 60 * 1000);
    }
    Some(t)
}

/// File sets of a directory; with `deleted` only those with a cleared InUse bit
/// (0x05/0x40/0x41 instead of 0x85/0xC0/0xC1).
fn parse_dir(data: &[u8], deleted: bool) -> Vec<FileSet> {
    let (t_file, t_stream, t_name) = if deleted {
        (0x05, 0x40, 0x41)
    } else {
        (0x85, 0xC0, 0xC1)
    };
    let mut out = Vec::new();
    let ents: Vec<&[u8]> = data.as_chunks::<32>().0.iter().map(|e| &e[..]).collect();
    let mut i = 0;
    while i < ents.len() {
        let e = ents[i];
        match e[0] {
            0x00 => break,
            t if t == t_file => {}
            _ => {
                i += 1;
                continue;
            }
        }
        let secondary = e[1] as usize;
        if secondary < 2 || i + secondary >= ents.len() {
            i += 1;
            continue;
        }
        let set = &ents[i..=i + secondary];
        let s = set[1];
        if deleted {
            // A deleted set may be partly overwritten by a new one: all
            // following entries must still carry the deleted types, otherwise advance by just one.
            if s[0] != t_stream || set[2..].iter().any(|n| n[0] != t_name) {
                i += 1;
                continue;
            }
        }
        i += secondary + 1;
        if s[0] != t_stream {
            continue;
        }
        let name_len = s[3] as usize;
        let mut units = Vec::with_capacity(name_len);
        for n in set[2..].iter().filter(|n| n[0] == t_name) {
            for k in 0..15 {
                units.push(le16(n, 2 + k * 2));
            }
        }
        if units.len() < name_len {
            continue;
        }
        let name = String::from_utf16_lossy(&units[..name_len]);
        let name = if deleted {
            component(name)
        } else {
            path_name(name)
        };
        let Some(name) = name else {
            continue;
        };
        let len = le64(s, 24);
        out.push(FileSet {
            name,
            attrs: le16(e, 4),
            stream: Stream {
                first: le32(s, 20),
                len,
                valid: le64(s, 8).min(len),
                contiguous: s[1] & 0x02 != 0,
            },
            btime: ts(le32(e, 8), e[20], e[22]),
            mtime: ts(le32(e, 12), e[21], e[23]),
            atime: ts(le32(e, 16), 0, e[24]),
            local: [
                (e[22], crate::LOCAL_BTIME),
                (e[23], crate::LOCAL_MTIME),
                (e[24], crate::LOCAL_ATIME),
            ]
            .iter()
            .filter(|(utc, _)| is_local(*utc))
            .fold(0, |m, (_, bit)| m | bit),
        });
    }
    out
}

impl FileSystem for ExFat {
    fn warnings(&self) -> Vec<String> {
        self.warnings.list()
    }

    fn kind(&self) -> &'static str {
        "exfat"
    }

    fn volume_info(&self) -> super::VolumeInfo {
        // Serial number: boot sector 0x64. Label: entry 0x83 in the first cluster of the
        // root directory (cluster from 0x60): character count +1, UTF-16 from +2 (at most 11).
        let mut b = [0u8; 512];
        if self.dev.read_exact_at(0, &mut b).is_err() {
            return super::VolumeInfo::default();
        }
        let serial = super::serial32(&b[0x64..0x68]);
        let root = u64::from(u32::from_le_bytes([b[0x60], b[0x61], b[0x62], b[0x63]]));
        let label = (root >= 2)
            .then(|| {
                let mut d = vec![0u8; self.cluster_size.min(64 << 10) as usize];
                self.dev
                    .read_exact_at(self.heap_off + (root - 2) * self.cluster_size, &mut d)
                    .ok()?;
                d.as_chunks::<32>()
                    .0
                    .iter()
                    .take_while(|e| e[0] != 0)
                    .find(|e| e[0] == 0x83)
                    .and_then(|e| {
                        let n = usize::from(e[1]).min(11);
                        let u: Vec<u16> = e[2..2 + 2 * n]
                            .as_chunks::<2>()
                            .0
                            .iter()
                            .map(|c| u16::from_le_bytes(*c))
                            .collect();
                        let t = String::from_utf16_lossy(&u).trim().to_string();
                        (!t.is_empty()).then_some(t)
                    })
            })
            .flatten();
        super::VolumeInfo {
            label,
            serial,
            uuid: None,
        }
    }

    fn entries(&self) -> &[Entry] {
        &self.index.entries
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        let s = *self.index.get(path)?;
        // exFAT has no sparse files: more than the cluster heap holds is broken (and
        // would otherwise read up to 2^64 zeros).
        if s.len > self.clusters as u64 * self.cluster_size {
            return Err(ImageError::corrupt(
                FMT,
                format!("file larger than the cluster heap ({} bytes)", s.len),
            ));
        }
        // Bytes beyond ValidDataLength read as zeros.
        let runs = self.runs(s)?.finish(s.valid);
        // Up to there exFAT has no holes: a chain that is too short means a damaged FAT.
        let lost = gaps(&runs, s.valid);
        let r = RunReader::new(self.dev.clone(), runs, s.len);
        Ok(with_lost(Box::new(r), "exfat", lost))
    }

    /// Only for deleted files whose content can be recovered (ADR 0028).
    fn data_offset(&self, path: &str) -> Option<u64> {
        let (e, s) = self.index.find(path)?;
        (e.deleted.is_some() && s.len > 0 && self.is_valid(s.first))
            .then(|| self.heap_off + (s.first as u64 - 2) * self.cluster_size)
    }

    /// Clusters whose bit in the allocation bitmap is cleared; without a readable bitmap `None`.
    fn unallocated(&self) -> Option<FreeSpace> {
        let bm = self.bitmap.as_ref()?;
        let block = u32::try_from(self.cluster_size).ok()?;
        Some(FreeSpace::from_units(
            block,
            self.heap_off,
            self.clusters as u64,
            self.dev.size(),
            |i| bm.used(i) == Some(false),
        ))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::MemDevice;

    /// A FAT chain that jumps back and forth between several 64 KiB windows of the FAT (also
    /// into the last, shorter window) yields the same runs as reading entry by entry.
    #[test]
    fn chain_across_fat_windows() {
        let clusters = 40_000u32;
        let heap_off = 163_840u64;
        let mut fat = vec![0u8; heap_off as usize];
        let chain = [2u32, 20_000, 3, 39_999, 16_384, 16_383];
        for (i, &c) in chain.iter().enumerate() {
            let next = chain.get(i + 1).copied().unwrap_or(0xFFFF_FFFF);
            fat[c as usize * 4..c as usize * 4 + 4].copy_from_slice(&next.to_le_bytes());
        }
        let fs = ExFat {
            dev: Arc::new(MemDevice(fat)),
            fat_off: 0,
            heap_off,
            cluster_size: 512,
            clusters,
            bitmap: None,
            index: Index::new(Vec::new()),
            warnings: crate::fs::util::Damage::default(),
        };
        let len = chain.len() as u64 * 512;
        let s = Stream {
            first: chain[0],
            len,
            valid: len,
            contiguous: false,
        };
        let runs = fs.runs(s).unwrap().finish(len);
        let got: Vec<(u64, Option<u64>)> = runs.iter().map(|r| (r.logical, r.phys)).collect();
        let want: Vec<(u64, Option<u64>)> = chain
            .iter()
            .enumerate()
            .map(|(i, &c)| (i as u64 * 512, Some(heap_off + (c as u64 - 2) * 512)))
            .collect();
        assert_eq!(got, want);
        // Requested longer than the chain carries: it ends at the end marker.
        let longer = Stream { len: len * 4, ..s };
        assert_eq!(fs.runs(longer).unwrap().finish(len * 4).len(), chain.len());
    }

    #[test]
    fn timestamps_without_offset_flag_are_local() {
        assert!(is_local(0x00));
        assert!(is_local(0x08));
        assert!(!is_local(0x80));
        assert!(!is_local(0x80 | 8));
    }

    #[test]
    fn timestamps_with_offset() {
        let date = ((2021u32 - 1980) << 9) | (3 << 5) | 4;
        let time = (7u32 << 11) | (6 << 5) | 3;
        // 07:06:06 local time at UTC+2 (8 × 15 min) = 05:06:06 UTC
        assert_eq!(ts(date << 16 | time, 0, 0x80 | 8), Some(1_614_834_366_000));
        // 10 ms increments: 157 = 1.57 s on top of the 2-second DOS time.
        assert_eq!(
            ts(date << 16 | time, 157, 0x80 | 8),
            Some(1_614_834_367_570)
        );
        // UTC-1 (−4 × 15 min)
        let time = (4u32 << 11) | (6 << 5) | 3;
        assert_eq!(
            ts(date << 16 | time, 0, 0x80 | (0x80 - 4)),
            Some(1_614_834_366_000)
        );
    }
}
