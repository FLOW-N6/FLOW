//! Expert Witness Format: E01/S01 (EWF1) and Ex01 (EWF2), own implementation following
//! the public format description (libyal "Expert Witness Compression Format").
//!
//! EWF1: file header (13 bytes), followed by sections with a 76-byte descriptor (type, offset of the
//! next section, size). `volume`/`disk`/`data` provide the geometry, `table`
//! the chunk offsets (bit 31 = compressed, zlib); the chunk data is in `sectors`.
//!
//! EWF2: file header (32 bytes), sections with a 64-byte descriptor *after* the data,
//! linked backwards. `device information` (UTF-16 text, zlib) provides the geometry,
//! `sector table` entries with offset, size and flags (compressed, checksum, pattern).
//!
//! Segments (`.E01`, `.E02`, … `.E99`, `.EAA`, …; `.Ex01`, `.Ex02`, …) are found via the
//! extension. Logical Evidence Files (L01/Lx01) are detected but not read.
//! Tables are loaded only on access; only per-table metadata stays in memory.

use crate::container::util::{
    CHUNK_CACHE_SLOTS, ChunkCache, Damage, META_CACHE_SLOTS, ReadAhead, inflate_zlib, invalid,
    le16, le32, le64, pread, pread_avail, pread_exact, pread_vec, read_chunked,
};
use crate::hostfile::HostFile;
use crate::{BlockDevice, ImageError, Result};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const SIG_EWF1: &[u8] = b"EVF\x09\x0d\x0a\xff\x00";
pub const SIG_LEF1: &[u8] = b"LVF\x09\x0d\x0a\xff\x00";
pub const SIG_EWF2: &[u8] = b"EVF2\x0d\x0a\x81\x00";
pub const SIG_LEF2: &[u8] = b"LEF2\x0d\x0a\x81\x00";

const FMT: &str = "ewf";
const MAX_CHUNK: u64 = 64 << 20;
const MAX_SEGMENTS: usize = 26 * 26 * 26 + 100;

pub fn is_ewf(head: &[u8]) -> bool {
    head.starts_with(SIG_EWF1) || head.starts_with(SIG_EWF2)
}

pub fn is_logical(head: &[u8]) -> bool {
    head.starts_with(SIG_LEF1) || head.starts_with(SIG_LEF2)
}

pub fn logical_unsupported(path: &Path) -> ImageError {
    ImageError::Unsupported(format!(
        "EWF Logical Evidence File (L01/Lx01) is not read yet: {} – please export the files with another tool (`ewfexport`, for example, is not suitable for this; use e.g. the file export function of the creating tool) and open the directory",
        path.display()
    ))
}

/// Extension of segment `n` (1-based) for the extension of the first segment.
fn segment_ext(first: &str, n: usize) -> Option<String> {
    // Scheme as in libewf (libewf_filename_set_extension): 01..99, then two letters
    // (base 26, from AA); the overflow is added to the character before the digits –
    // for E01 to the first character (E99, EAA..EZZ, FAA..), for Ex01 to the 'x'
    // (Ex99, ExAA..ExZZ, EyAA..EzZZ).
    let b = first.as_bytes();
    let (prefix, carry) = match b.len() {
        3 => ("", b[0]),
        4 => (std::str::from_utf8(&b[..1]).ok()?, b[1]),
        _ => return None,
    };
    if n < 100 {
        return Some(format!("{prefix}{}{n:02}", carry as char));
    }
    let x = n - 100;
    // Letters follow the case of the first character (E → A, e → a).
    let base = if b[0].is_ascii_lowercase() {
        b'a'
    } else {
        b'A'
    };
    let lead = carry.checked_add(u8::try_from(x / 676).ok()?)?;
    if !lead.is_ascii_alphabetic() || lead.is_ascii_lowercase() != carry.is_ascii_lowercase() {
        return None;
    }
    let s = [lead, base + ((x / 26) % 26) as u8, base + (x % 26) as u8];
    Some(format!("{prefix}{}", std::str::from_utf8(&s).ok()?))
}

/// All segment files of an EWF series, starting at `path`.
pub fn segments(path: &Path) -> Vec<PathBuf> {
    let mut out = vec![path.to_path_buf()];
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return out;
    };
    for n in 2..MAX_SEGMENTS {
        let Some(e) = segment_ext(ext, n) else { break };
        let p = path.with_extension(e);
        if !p.is_file() {
            break;
        }
        out.push(p);
    }
    out
}

struct Segment {
    file: HostFile,
    /// Sorted start offsets of all sections + file length (bounds for chunk ends).
    bounds: Vec<u64>,
}

/// A chunk table (loaded lazily).
struct Table {
    first_chunk: u64,
    count: u64,
    seg: usize,
    /// File offset of the entries.
    entries_off: u64,
    /// EWF1: base offset; EWF2: unused.
    base: u64,
    /// EWF1: the entries are followed by their Adler-32.
    summed: bool,
    /// EWF1: file offset of the entries of the copy (`table2`).
    copy: Option<u64>,
    /// Entries recovered from the chunk data (EWF1 format) when the table is missing.
    rebuilt: Option<Arc<Vec<u8>>>,
}

pub struct EwfDevice {
    v2: bool,
    segs: Vec<Segment>,
    tables: Vec<Table>,
    chunk_size: u64,
    size: u64,
    table_cache: ChunkCache,
    chunk_cache: ChunkCache,
    read_ahead: ReadAhead,
    files: Vec<PathBuf>,
    /// Notes from opening and unreadable chunks (read as zeros).
    damage: Damage,
    /// Hashes of the media data stored by the acquiring tool (`hash`/`digest` sections,
    /// EWF2 `MD5 hash`/`SHA1 hash`).
    stored: StoredHashes,
    bytes_per_sector: u64,
    /// Ranges the acquiring tool could not read on the original medium (EWF1 `error2`), as
    /// (offset, length), ascending and merged. The image holds filler there, usually zeros.
    recorded: Vec<(u64, u64)>,
}

/// Hashes of the media data that the acquiring tool stored in the image (lowercase hex):
/// E01/Ex01 and AFF4.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StoredHashes {
    pub md5: Option<String>,
    pub sha1: Option<String>,
    /// Only AFF4 stores SHA-256 (EWF has none).
    pub sha256: Option<String>,
}

impl StoredHashes {
    pub fn is_empty(&self) -> bool {
        self.md5.is_none() && self.sha1.is_none() && self.sha256.is_none()
    }

    /// Takes over a hash from the image; all-zero values mean "not computed".
    fn set(slot: &mut Option<String>, b: Option<&[u8]>) {
        if let Some(b) = b
            && b.iter().any(|x| *x != 0)
        {
            *slot = Some(crate::hash::hex(b));
        }
    }
}

/// Entries of an EWF1 `error2` section as (first sector, sector count): 520 bytes with the
/// number of entries, the entries (8 bytes each), Adler-32. `None` if damaged.
fn parse_error2(file: &HostFile, off: u64, len: u64) -> Option<Vec<(u64, u64)>> {
    const HEAD: u64 = 520;
    const MAX_ENTRIES: u64 = 1 << 20;
    let mut h = [0u8; 4];
    pread_exact(file, off, &mut h).ok()?;
    let count = u64::from(u32::from_le_bytes(h));
    if count > MAX_ENTRIES || HEAD + count * 8 + 4 > len {
        return None;
    }
    let mut v = vec![0u8; count as usize * 8 + 4];
    pread_exact(file, off + HEAD, &mut v).ok()?;
    let sum = le32(&v, v.len() - 4)?;
    v.truncate(v.len() - 4);
    if sum != adler32(&v) {
        return None;
    }
    (0..count as usize)
        .map(|i| Some((u64::from(le32(&v, i * 8)?), u64::from(le32(&v, i * 8 + 4)?))))
        .collect()
}

/// Sorts ranges and merges overlapping and adjacent ones.
fn merge_ranges(mut v: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    v.sort_unstable();
    let mut out: Vec<(u64, u64)> = Vec::with_capacity(v.len());
    for (o, l) in v {
        match out.last_mut() {
            Some(last) if last.0.saturating_add(last.1) >= o => {
                last.1 = last.1.max(o.saturating_add(l) - last.0);
            }
            _ => out.push((o, l)),
        }
    }
    out
}

fn corrupt(d: impl Into<String>) -> ImageError {
    ImageError::corrupt(FMT, d)
}

#[derive(Default)]
struct Geometry {
    sectors_per_chunk: u64,
    bytes_per_sector: u64,
    sector_count: u64,
}

impl Geometry {
    fn chunk(&self) -> u64 {
        self.sectors_per_chunk.saturating_mul(self.bytes_per_sector)
    }
}

impl EwfDevice {
    /// Opens an EWF series. Damage only aborts if the geometry is missing: missing
    /// or truncated segments, destroyed section chains and tables are reported
    /// ([`BlockDevice::warnings`]), the affected chunks read as zeros.
    pub fn open(path: &Path) -> Result<EwfDevice> {
        let files = segments(path);
        let head = crate::container::util::head(path, 8)?;
        if head.starts_with(SIG_EWF2) {
            return EwfDevice::open_v2(files);
        }
        // Destroyed file header (ADR 0065): with the extension `.E01` read it as EWF anyway, starting at the
        // first section with a valid checksum.
        let lenient = !head.starts_with(SIG_EWF1);
        if lenient && !has_e01_extension(path) {
            return Err(corrupt("no EWF signature"));
        }
        let damage = Damage::new("E01");
        if lenient {
            damage.note(
                "EWF file header destroyed; reading from the first intact section".to_string(),
            );
        }
        let mut segs = Vec::new();
        let mut tables = Vec::new();
        let mut geo = Geometry::default();
        let mut next_chunk = 0u64;
        let mut done = false;
        // From an uncertain point on (table lost) the implicit chunk numbers of
        // later tables are no longer right: then take over no further tables.
        let mut numbering_lost = false;
        let mut used_files = Vec::new();
        let mut stored = StoredHashes::default();
        // Unreadable sectors of the original medium (first sector, count).
        let mut errors: Vec<(u64, u64)> = Vec::new();
        for (si, p) in files.iter().enumerate() {
            if done || numbering_lost {
                break;
            }
            let file = HostFile::open(p)?;
            let flen = file.len()?;
            let mut hdr = [0u8; 13];
            let mut start = 13u64;
            // Header not read (first section searched for): the segment number is then not in `hdr`.
            let mut scanned = false;
            if si == 0
                && lenient
                && let Some(first) = scan_section(&file, flen)
            {
                start = first;
                scanned = true;
            } else if pread_exact(&file, 0, &mut hdr).is_err() || !hdr.starts_with(SIG_EWF1) {
                damage.note(format!(
                    "Segment {} ({}) without valid file header, series ends here",
                    si + 1,
                    p.display()
                ));
                break;
            }
            let segno = if scanned {
                si + 1
            } else {
                le16(&hdr, 9).unwrap_or(0) as usize
            };
            if segno != si + 1 {
                damage.note(format!(
                    "Segment number {segno} instead of {} in {}, series ends here",
                    si + 1,
                    p.display()
                ));
                break;
            }
            let mut bounds = vec![flen];
            let mut off = start;
            let mut last_kind = String::new();
            let mut steps = 0u64;
            // Table of this section discarded: the following `table2` (copy) replaces it.
            let mut table_lost = false;
            // Its data if only the checksum of the header is wrong: used if the copy is no better.
            let mut suspect: Option<TableHead> = None;
            // Length of the table just taken over (`table2` directly behind it is its copy).
            let mut taken: Option<u64> = None;
            // `sectors` section without a table read (yet): (data start, data length).
            let mut sectors: Option<(u64, u64)> = None;
            loop {
                steps += 1;
                if steps > flen / 76 + 2 {
                    damage.note(format!("Section chain in segment {} is cyclic", si + 1));
                    break;
                }
                let mut d = [0u8; 76];
                if pread_exact(&file, off, &mut d).is_err() {
                    damage.note(format!("Segment {} truncated at byte {off}", si + 1));
                    break;
                }
                let kind = String::from_utf8_lossy(&d[..16])
                    .trim_end_matches('\0')
                    .to_string();
                let next = le64(&d, 16).unwrap_or(0);
                let size = le64(&d, 24).unwrap_or(0);
                bounds.push(off);
                let data_off = off + 76;
                let data_len = size.saturating_sub(76);
                if kind == "hash" || kind == "digest" {
                    // hash: MD5 (16); digest: MD5 (16) + SHA-1 (20).
                    let mut h = [0u8; 36];
                    let n = if kind == "hash" { 16 } else { 36 };
                    if data_len >= n as u64 && pread_exact(&file, data_off, &mut h[..n]).is_ok() {
                        StoredHashes::set(&mut stored.md5, h.get(..16));
                        if n == 36 {
                            StoredHashes::set(&mut stored.sha1, h.get(16..36));
                        }
                    }
                }
                if kind == "error2" {
                    match parse_error2(&file, data_off, data_len) {
                        Some(e) => errors.extend(e),
                        None => damage.note(
                            "list of the unreadable sectors (error2) damaged, not evaluated"
                                .to_string(),
                        ),
                    }
                }
                if table_lost && kind != "table2" {
                    // No copy behind the lost table.
                    table_lost = false;
                    let ok = recover(
                        &file,
                        flen,
                        sectors.take(),
                        suspect.take(),
                        geo.chunk(),
                        si,
                        &mut tables,
                        &mut next_chunk,
                        &damage,
                    );
                    numbering_lost |= !ok;
                }
                match kind.as_str() {
                    "volume" | "disk" | "data" if geo.sectors_per_chunk == 0 => {
                        if let Ok(v) = pread_vec(&file, data_off, data_len.min(1052), 1052) {
                            geo.sectors_per_chunk = le32(&v, 8).unwrap_or(0) as u64;
                            geo.bytes_per_sector = le32(&v, 12).unwrap_or(0) as u64;
                            geo.sector_count = if data_len >= 1052 {
                                le64(&v, 16).unwrap_or(0)
                            } else {
                                le32(&v, 16).unwrap_or(0) as u64
                            };
                        }
                    }
                    // Without the numbers of the lost chunks every further table would put its
                    // chunks in the wrong place.
                    _ if numbering_lost => {}
                    "sectors" => {
                        sectors = Some((data_off, data_len));
                        taken = None;
                    }
                    "table2" if taken == Some(data_len) => {
                        if let Some(t) = tables.last_mut() {
                            t.copy = Some(data_off + 24);
                        }
                        taken = None;
                    }
                    "table" | "table2" if kind == "table" || table_lost => {
                        let backup = kind == "table2";
                        table_lost = false;
                        let mut head = parse_table(&file, flen, data_off, data_len);
                        match &head {
                            Ok(h) if h.sum_ok => {}
                            // The copy behind it decides.
                            Ok(h) if !backup => {
                                suspect = Some(*h);
                                head = Err(invalid("checksum of the table header"));
                            }
                            _ => {
                                if let Some(h) = suspect.take() {
                                    head = Ok(h);
                                }
                            }
                        }
                        match head {
                            Ok(h) => {
                                suspect = None;
                                if !h.sum_ok {
                                    damage.note(unsummed(si));
                                } else if backup {
                                    damage.note(format!(
                                        "Chunk table in segment {} damaged, using the copy (table2)",
                                        si + 1
                                    ));
                                }
                                if !h.complete {
                                    damage.note(format!(
                                        "Chunk table in segment {} incomplete, following chunks missing",
                                        si + 1
                                    ));
                                    numbering_lost = true;
                                }
                                h.push(si, &mut tables, &mut next_chunk);
                                taken = (!backup && h.count > 0).then_some(data_len);
                                sectors = None;
                            }
                            Err(_) if !backup => table_lost = true,
                            Err(_) => {
                                let ok = recover(
                                    &file,
                                    flen,
                                    sectors.take(),
                                    None,
                                    geo.chunk(),
                                    si,
                                    &mut tables,
                                    &mut next_chunk,
                                    &damage,
                                );
                                numbering_lost |= !ok;
                            }
                        }
                    }
                    _ => {}
                }
                last_kind = kind.clone();
                if kind == "done" || kind == "next" || next == off {
                    break;
                }
                if next <= off || next >= flen {
                    damage.note(format!(
                        "invalid section reference {next} at {off} (segment {})",
                        si + 1
                    ));
                    break;
                }
                off = next;
            }
            if !numbering_lost && (table_lost || sectors.is_some()) {
                // Table missing (falsified or beyond the truncated end): recover it from the
                // chunk data.
                let ok = recover(
                    &file,
                    flen,
                    sectors.take(),
                    suspect.take(),
                    geo.chunk(),
                    si,
                    &mut tables,
                    &mut next_chunk,
                    &damage,
                );
                numbering_lost |= !ok;
            }
            if last_kind != "done" && last_kind != "next" {
                // Section chain broken off: tables of further segments are not reliably
                // numbered.
                numbering_lost = true;
            }
            bounds.sort_unstable();
            bounds.dedup();
            segs.push(Segment { file, bounds });
            used_files.push(p.clone());
            if last_kind == "done" {
                done = true;
            }
        }
        if !done {
            damage.note(format!(
                "Series incomplete (no `done` section; {} segment(s) read) – missing parts read as zeros",
                segs.len()
            ));
        }
        if segs.is_empty() {
            return Err(corrupt("no readable segment"));
        }
        let mut dev = EwfDevice::finish(false, segs, tables, geo, files, damage, stored)?;
        let bps = dev.bytes_per_sector;
        dev.recorded = merge_ranges(
            errors
                .into_iter()
                .map(|(s, n)| (s.saturating_mul(bps), n.saturating_mul(bps)))
                .filter(|(o, l)| *o < dev.size && *l > 0)
                .map(|(o, l)| (o, l.min(dev.size - o)))
                .collect(),
        );
        Ok(dev)
    }

    fn finish(
        v2: bool,
        segs: Vec<Segment>,
        tables: Vec<Table>,
        geo: Geometry,
        files: Vec<PathBuf>,
        damage: Damage,
        stored: StoredHashes,
    ) -> Result<EwfDevice> {
        let mut geo = geo;
        if !v2 && geo.sectors_per_chunk == 0 && !tables.is_empty() {
            // Volume section lost (destroyed start): assume the E01 default.
            let chunks: u64 = tables.iter().map(|t| t.count).fold(0, u64::saturating_add);
            geo = Geometry {
                sectors_per_chunk: 64,
                bytes_per_sector: 512,
                sector_count: chunks.saturating_mul(64),
            };
            damage.note(format!(
                "Geometry lost; assuming 64 sectors of 512 bytes per chunk, {chunks} chunks"
            ));
        }
        let chunk_size = geo
            .sectors_per_chunk
            .checked_mul(geo.bytes_per_sector)
            .filter(|c| *c > 0 && *c <= MAX_CHUNK);
        let Some(chunk_size) = chunk_size else {
            return Err(corrupt("geometry missing or implausible"));
        };
        let size = geo
            .sector_count
            .checked_mul(geo.bytes_per_sector)
            .ok_or_else(|| corrupt("media size overflows"))?;
        let needed = size.div_ceil(chunk_size);
        let have: u64 = tables.iter().map(|t| t.count).fold(0, u64::saturating_add);
        if have < needed {
            damage.note(format!(
                "{needed} chunks expected, only {have} in tables (missing segment?) – zeros from byte {}",
                have.saturating_mul(chunk_size)
            ));
        }
        Ok(EwfDevice {
            v2,
            segs,
            tables,
            chunk_size,
            size,
            table_cache: ChunkCache::new(META_CACHE_SLOTS),
            chunk_cache: ChunkCache::new(CHUNK_CACHE_SLOTS),
            read_ahead: ReadAhead::new(),
            files,
            damage,
            stored,
            bytes_per_sector: geo.bytes_per_sector,
            recorded: Vec::new(),
        })
    }

    /// Hashes of the media data stored in the image by the acquiring tool.
    pub fn stored_hashes(&self) -> &StoredHashes {
        &self.stored
    }

    /// Container files in order (for `image_hash`).
    pub fn files(&self) -> Vec<PathBuf> {
        self.files.clone()
    }

    /// Entries of an EWF1 table with checksum. If it does not match (or the table is unreadable),
    /// the copy counts; if that is no better, the entries are used as they are, with a note:
    /// the chunks themselves are checked again when they are read.
    fn summed_entries(&self, t: &Table) -> io::Result<Vec<u8>> {
        let len = t.count.saturating_mul(4);
        let load = |off: u64| -> io::Result<(Vec<u8>, bool)> {
            let mut v = pread_avail(&self.segs[t.seg].file, off, len + 4, 64 << 20)?;
            let at = usize::try_from(len).unwrap_or(usize::MAX);
            let stored = le32(&v, at);
            v.truncate(at);
            // 0: the writer did not compute it.
            let ok = stored.is_some_and(|s| s == 0 || s == adler32(&v));
            Ok((v, ok))
        };
        let first = load(t.entries_off);
        if let Ok((v, true)) = first {
            return Ok(v);
        }
        if let Some(Ok((v, true))) = t.copy.map(load) {
            self.damage.note(format!(
                "Chunk table in segment {} damaged, using the copy (table2)",
                t.seg + 1
            ));
            return Ok(v);
        }
        let (v, _) = first?;
        self.damage.note(unsummed(t.seg));
        Ok(v)
    }

    fn table_entries(&self, ti: usize) -> io::Result<Arc<Vec<u8>>> {
        let t = &self.tables[ti];
        if let Some(r) = &t.rebuilt {
            return Ok(r.clone());
        }
        let esize = if self.v2 { 16 } else { 4 };
        // Truncated table: use the entries present, missing chunks read as
        // zeros.
        self.table_cache.get_or(ti as u64, || {
            if t.summed {
                return self.summed_entries(t);
            }
            pread_avail(
                &self.segs[t.seg].file,
                t.entries_off,
                t.count.saturating_mul(esize),
                64 << 20,
            )
        })
    }

    fn load_chunk(&self, idx: u64) -> io::Result<Vec<u8>> {
        let ti = self
            .tables
            .partition_point(|t| t.first_chunk <= idx)
            .checked_sub(1)
            .ok_or_else(|| invalid("chunk without table"))?;
        let t = &self.tables[ti];
        let i = idx - t.first_chunk;
        if i >= t.count {
            return Err(invalid(format!("chunk {idx} missing from the tables")));
        }
        let ents = self.table_entries(ti)?;
        let seg = &self.segs[t.seg];
        let want = self.chunk_size.min(
            self.size
                .saturating_sub(idx.saturating_mul(self.chunk_size)),
        ) as usize;
        let (off, len, compressed, pattern, checksum) = if self.v2 {
            let e = usize::try_from(i * 16).map_err(|_| invalid("table entry"))?;
            let off = le64(&ents, e).ok_or_else(|| invalid("table entry"))?;
            let len = le32(&ents, e + 8).ok_or_else(|| invalid("table entry"))? as u64;
            let flags = le32(&ents, e + 12).ok_or_else(|| invalid("table entry"))?;
            // 0x02: uncompressed data followed by an Adler-32 checksum.
            (off, len, flags & 1 != 0, flags & 4 != 0, flags & 2 != 0)
        } else {
            let raw =
                le32(&ents, usize::try_from(i * 4).unwrap_or(usize::MAX)).ok_or_else(|| {
                    invalid(format!("entry for chunk {idx} missing (table truncated)"))
                })?;
            let off = t
                .base
                .checked_add((raw & 0x7fff_ffff) as u64)
                .ok_or_else(|| invalid("chunk offset overflows"))?;
            let bound = seg
                .bounds
                .get(
                    seg.bounds
                        .partition_point(|b| *b <= off)
                        .min(seg.bounds.len().saturating_sub(1)),
                )
                .copied()
                .unwrap_or(0);
            let mut end = bound;
            if i + 1 < t.count
                && let Some(n) = le32(&ents, usize::try_from((i + 1) * 4).unwrap_or(usize::MAX))
                && let Some(n) = t.base.checked_add((n & 0x7fff_ffff) as u64)
                && n > off
                && n <= bound
            {
                end = n;
            }
            // EWF1: uncompressed chunks are always followed by an Adler-32 checksum.
            (
                off,
                end.saturating_sub(off),
                raw & 0x8000_0000 != 0,
                false,
                true,
            )
        };
        if pattern {
            // EWF2 pattern fill: the offset field contains the 8-byte pattern.
            return Ok(off
                .to_le_bytes()
                .iter()
                .copied()
                .cycle()
                .take(want)
                .collect());
        }
        // End of the chunk data for the read-ahead: the next section (table) or the file end.
        let end = seg
            .bounds
            .get(seg.bounds.partition_point(|b| *b <= off))
            .copied()
            .unwrap_or(off);
        if compressed {
            if len > MAX_CHUNK * 2 {
                return Err(invalid(format!("chunk {idx}: implausible length {len}")));
            }
            let data = self
                .read_ahead
                .read(t.seg, &seg.file, idx, off, len, end)
                .map_err(|e| invalid(format!("Chunk {idx}: {e}")))?;
            let out = inflate_zlib(&data, self.chunk_size as usize)
                .map_err(|e| invalid(format!("chunk {idx} cannot be decompressed: {e}")))?;
            if out.len() < want {
                return Err(invalid(format!("chunk {idx} decompressed too short")));
            }
            Ok(out)
        } else {
            // Verify the trailing Adler-32 when it is there; a mismatch is reported with the
            // chunk offset (the data is returned as stored).
            let with_sum = checksum && len >= want as u64 + 4;
            let n = want as u64 + if with_sum { 4 } else { 0 };
            let mut data = self
                .read_ahead
                .read(t.seg, &seg.file, idx, off, n, end)
                .map_err(|e| invalid(format!("Chunk {idx}: {e}")))?;
            if with_sum {
                let stored = le32(&data, want);
                data.truncate(want);
                if stored != Some(adler32(&data)) {
                    self.damage
                        .checksum_mismatch(idx.saturating_mul(self.chunk_size), want as u64);
                }
            }
            Ok(data)
        }
    }

    fn open_v2(files: Vec<PathBuf>) -> Result<EwfDevice> {
        let damage = Damage::new("Ex01");
        let mut segs = Vec::new();
        let mut tables = Vec::new();
        let mut geo = Geometry::default();
        let mut done = false;
        // EWF2 tables state their first chunk number themselves: a lost part does not shift
        // the others.
        let mut raw_tables: Vec<Table> = Vec::new();
        let mut stored = StoredHashes::default();
        for (si, p) in files.iter().enumerate() {
            if done {
                break;
            }
            let file = HostFile::open(p)?;
            let flen = file.len()?;
            let mut hdr = [0u8; 32];
            if pread_exact(&file, 0, &mut hdr).is_err() || !hdr.starts_with(SIG_EWF2) {
                damage.note(format!(
                    "Segment {} ({}) without valid file header, series ends here",
                    si + 1,
                    p.display()
                ));
                break;
            }
            if le16(&hdr, 10) == Some(2) {
                return Err(ImageError::Unsupported(
                    "EWF2 with bzip2 compression".into(),
                ));
            }
            if le16(&hdr, 12).unwrap_or(0) as usize != si + 1 {
                damage.note(format!(
                    "wrong segment number in {}, series ends here",
                    p.display()
                ));
                break;
            }
            // Descriptors backwards from the end of the file; each carries an Adler-32 checksum.
            let mut found_done = false;
            let mut handled = std::collections::HashSet::new();
            // Processes the descriptor `d` at `off`; returns its back reference.
            let mut handle = |off: u64, d: &[u8; 64]| -> Result<Option<u64>> {
                let kind = le32(d, 0).unwrap_or(0);
                let flags = le32(d, 4).unwrap_or(0);
                let prev = le64(d, 8).unwrap_or(0);
                let data_size = le64(d, 16).unwrap_or(0);
                let Some(data_off) = off.checked_sub(data_size) else {
                    damage.note(format!(
                        "Segment {}: section size at byte {off} implausible",
                        si + 1
                    ));
                    return Ok(None);
                };
                if flags & 2 != 0 {
                    return Err(ImageError::Encrypted("EWF2 with encrypted sections".into()));
                }
                match kind {
                    0x01 | 0x02 => {
                        let r = pread_vec(&file, data_off, data_size, 16 << 20)
                            .map_err(ImageError::from)
                            .and_then(|data| parse_device_info(&data, &mut geo));
                        if let Err(e) = r {
                            damage.note(format!("device information in segment {}: {e}", si + 1));
                        }
                    }
                    0x04 => {
                        let mut th = [0u8; 20];
                        if pread_exact(&file, data_off, &mut th).is_ok() {
                            let first = le64(&th, 0).unwrap_or(0);
                            let count = le32(&th, 8).unwrap_or(0) as u64;
                            if 32 + count.saturating_mul(16) > data_size {
                                damage.note(format!(
                                    "Segment {}: sector table at byte {data_off} too short for its entries",
                                    si + 1
                                ));
                            } else if count > 0 {
                                raw_tables.push(Table {
                                    first_chunk: first,
                                    count,
                                    seg: si,
                                    entries_off: data_off + 32,
                                    summed: false,
                                    copy: None,
                                    base: 0,
                                    rebuilt: None,
                                });
                            }
                        }
                    }
                    // MD5 hash (16 bytes) / SHA1 hash (20 bytes), each followed by a checksum.
                    0x08 | 0x09 => {
                        let n = if kind == 0x08 { 16 } else { 20 };
                        let mut h = [0u8; 20];
                        if data_size >= n as u64
                            && pread_exact(&file, data_off, &mut h[..n]).is_ok()
                        {
                            let slot = if kind == 0x08 {
                                &mut stored.md5
                            } else {
                                &mut stored.sha1
                            };
                            StoredHashes::set(slot, h.get(..n));
                        }
                    }
                    0x0f => found_done = true,
                    _ => {}
                }
                Ok(Some(prev))
            };
            let mut off = flen.saturating_sub(64);
            let mut steps = 0u64;
            // The chain broke off at this offset (truncated or damaged segment): the sections
            // before it are searched for forwards.
            let mut broken: Option<u64> = None;
            loop {
                steps += 1;
                if steps > flen / 64 + 2 {
                    damage.note(format!("Section chain in segment {} is cyclic", si + 1));
                    break;
                }
                let mut d = [0u8; 64];
                if off < 32 || pread_exact(&file, off, &mut d).is_err() {
                    damage.note(format!("Segment {} too short", si + 1));
                    break;
                }
                if le32(&d, 60) != Some(adler32(&d[..60])) {
                    broken = Some(off.saturating_add(64).min(flen));
                    break;
                }
                handled.insert(off);
                let Some(prev) = handle(off, &d)? else {
                    broken = Some(off);
                    break;
                };
                if prev == 0 || prev >= off {
                    break;
                }
                off = prev;
            }
            if let Some(end) = broken {
                // Like the E01 recovery: a truncated Ex01 keeps the sections before the cut.
                let found = scan_v2_descriptors(&file, end);
                let n = found.iter().filter(|(o, _)| !handled.contains(o)).count();
                damage.note(format!(
                    "Segment {}: section chain broken at byte {end} (truncated or damaged segment); {n} section(s) found by searching forwards",
                    si + 1
                ));
                for (o, d) in found {
                    if handled.insert(o) {
                        handle(o, &d)?;
                    }
                }
            }
            segs.push(Segment {
                file,
                bounds: vec![flen],
            });
            if found_done {
                done = true;
            }
        }
        if !done {
            damage.note(format!(
                "Series incomplete (no `done` section; {} segment(s) read) – missing parts read as zeros",
                segs.len()
            ));
        }
        if segs.is_empty() {
            return Err(corrupt("no readable segment"));
        }
        raw_tables.sort_by_key(|t| t.first_chunk);
        // Skip duplicate tables (copies); gaps are reported and read as
        // zeros.
        let mut next = 0u64;
        for t in raw_tables {
            if t.first_chunk < next {
                continue;
            }
            if t.first_chunk > next {
                damage.note(format!(
                    "Chunks {next}..{} missing from the tables",
                    t.first_chunk
                ));
            }
            next = t.first_chunk.saturating_add(t.count);
            tables.push(t);
        }
        // Count the chunks present, not the highest number: gaps are already reported.
        EwfDevice::finish(true, segs, tables, geo, files, damage, stored)
    }
}

/// Section descriptors of an EWF2 segment found by searching forwards from the file header up
/// to `end` (for a segment whose backward chain is broken, e.g. truncated): every position whose
/// 64 bytes carry a known section type, plausible sizes and a valid Adler-32. In file order.
fn scan_v2_descriptors(file: &HostFile, end: u64) -> Vec<(u64, [u8; 64])> {
    const BLOCK: usize = 4 << 20;
    let mut out = Vec::new();
    let mut buf = vec![0u8; BLOCK + 64];
    let mut base = 32u64;
    while base + 64 <= end {
        let want = usize::try_from(end - base)
            .unwrap_or(usize::MAX)
            .min(BLOCK + 64);
        let Ok(n) = pread(file, base, &mut buf[..want]) else {
            break;
        };
        if n < 64 {
            break;
        }
        for i in 0..=n - 64 {
            let d = &buf[i..i + 64];
            // Cheap checks first: type, flags, then the checksum.
            let kind = u32::from_le_bytes([d[0], d[1], d[2], d[3]]);
            if !(1..=0x20).contains(&kind) || d[5..8] != [0, 0, 0] || d[4] > 7 {
                continue;
            }
            let off = base + i as u64;
            let prev = le64(d, 8).unwrap_or(u64::MAX);
            let size = le64(d, 16).unwrap_or(u64::MAX);
            if prev >= off || size > off.saturating_sub(32) {
                continue;
            }
            if le32(d, 60) == Some(adler32(&d[..60])) {
                let mut a = [0u8; 64];
                a.copy_from_slice(d);
                out.push((off, a));
            }
        }
        if n < want {
            break;
        }
        base += BLOCK as u64;
    }
    out
}

/// Extension `.E01` (also `.e01`).
pub fn has_e01_extension(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("e01"))
}

/// First EWF1 section with a valid Adler-32 checksum from byte 13 on (destroyed start).
fn scan_section(file: &HostFile, flen: u64) -> Option<u64> {
    const NAMES: [&[u8]; 9] = [
        b"header", b"volume", b"disk", b"data", b"sectors", b"table", b"next", b"done", b"digest",
    ];
    let mut buf = vec![0u8; 4 << 20];
    let mut pos = 13u64;
    while pos < flen {
        let n = match pread(file, pos, &mut buf) {
            Ok(n) if n > 0 => n,
            _ => return None,
        };
        let mut i = 0;
        while i + 76 <= n {
            let d = &buf[i..i + 76];
            if NAMES.iter().any(|nm| d.starts_with(nm) && d[nm.len()] == 0)
                && le32(d, 72) == Some(adler32(&d[..72]))
            {
                return Some(pos + i as u64);
            }
            i += 1;
        }
        if n < 76 {
            return None;
        }
        pos += (n - 75) as u64;
    }
    None
}

/// Adler-32 (RFC 1950), checksum of the EWF1/EWF2 section descriptors.
fn adler32(b: &[u8]) -> u32 {
    let (mut a, mut s) = (1u32, 0u32);
    for c in b {
        a = (a + u32::from(*c)) % 65521;
        s = (s + a) % 65521;
    }
    (s << 16) | a
}

/// Recovers the missing EWF1 chunk table of a segment from the `sectors` section and
/// appends it. `true` if the numbering of later tables stays reliable (all chunks of the
/// section recognized).
#[allow(clippy::too_many_arguments)]
fn recover(
    file: &HostFile,
    flen: u64,
    sectors: Option<(u64, u64)>,
    suspect: Option<TableHead>,
    chunk: u64,
    si: usize,
    tables: &mut Vec<Table>,
    next_chunk: &mut u64,
    damage: &Damage,
) -> bool {
    if let Some(h) = suspect {
        // Only the checksum is wrong and there is no copy: better this table than none.
        damage.note(unsummed(si));
        h.push(si, tables, next_chunk);
        return h.complete;
    }
    let Some((start, len)) = sectors.filter(|_| chunk > 0 && chunk <= MAX_CHUNK) else {
        damage.note(format!(
            "Chunk table in segment {} unreadable, following chunks missing",
            si + 1
        ));
        return false;
    };
    let end = if len == 0 {
        flen
    } else {
        start.saturating_add(len).min(flen)
    };
    let (entries, complete) = rebuild_table(file, start, end, chunk);
    let count = (entries.len() / 4) as u64;
    damage.note(format!(
        "Chunk table in segment {} missing, {count} chunks recovered from the data{}",
        si + 1,
        if complete {
            ""
        } else {
            " (rest unreadable, following chunks missing)"
        }
    ));
    if count > 0 {
        tables.push(Table {
            first_chunk: *next_chunk,
            count,
            seg: si,
            entries_off: 0,
            summed: false,
            copy: None,
            base: start,
            rebuilt: Some(Arc::new(entries)),
        });
        *next_chunk = next_chunk.saturating_add(count);
    }
    complete
}

/// Walks through the chunks of a `sectors` section in order: zlib stream (compressed) or
/// raw data followed by Adler-32. Returns entries in the EWF1 table format (offset relative to
/// `start`, bit 31 = compressed) and whether the end was reached cleanly.
fn rebuild_table(file: &HostFile, start: u64, end: u64, chunk: u64) -> (Vec<u8>, bool) {
    let mut out = Vec::new();
    let mut pos = start;
    let window = (chunk + chunk / 2 + 1024) as usize;
    let mut inb = vec![0u8; window];
    let mut outb = vec![0u8; chunk as usize];
    while pos < end {
        let rel = pos - start;
        if rel > 0x7fff_ffff {
            return (out, false);
        }
        let want = usize::try_from(end - pos).unwrap_or(usize::MAX).min(window);
        let Ok(n) = pread(file, pos, &mut inb[..want]) else {
            return (out, false);
        };
        let data = &inb[..n];
        if data.first() == Some(&0x78) {
            let mut d = flate2::Decompress::new(true);
            if let Ok(flate2::Status::StreamEnd) =
                d.decompress(data, &mut outb, flate2::FlushDecompress::Finish)
                && d.total_out() > 0
            {
                out.extend_from_slice(&((rel as u32) | 0x8000_0000).to_le_bytes());
                pos += d.total_in();
                continue;
            }
        }
        // Uncompressed: chunk and Adler-32; the last chunk of the medium may be shorter.
        let full = chunk as usize;
        let size = if n >= full + 4 {
            full
        } else {
            n.saturating_sub(4)
        };
        if size > 0
            && (size == full || pos + n as u64 >= end)
            && le32(data, size) == Some(adler32(&data[..size]))
        {
            out.extend_from_slice(&(rel as u32).to_le_bytes());
            pos += size as u64 + 4;
            continue;
        }
        return (out, false);
    }
    (out, true)
}

/// Note for a table that fails its checksum and has no intact copy.
fn unsummed(seg: usize) -> String {
    format!(
        "Chunk table in segment {} fails its checksum, no intact copy: chunks may be missing or in the wrong place",
        seg + 1
    )
}

/// Header of an EWF1 table.
#[derive(Clone, Copy)]
struct TableHead {
    count: u64,
    base: u64,
    entries_off: u64,
    /// The section has room for the checksum behind the entries, and for nothing else.
    summed: bool,
    /// Completely in the file.
    complete: bool,
    /// The checksum of the header matches (or the writer left it empty).
    sum_ok: bool,
}

impl TableHead {
    fn push(&self, seg: usize, tables: &mut Vec<Table>, next_chunk: &mut u64) {
        if self.count == 0 {
            return;
        }
        tables.push(Table {
            first_chunk: *next_chunk,
            count: self.count,
            seg,
            entries_off: self.entries_off,
            base: self.base,
            summed: self.summed && self.complete,
            copy: None,
            rebuilt: None,
        });
        *next_chunk = next_chunk.saturating_add(self.count);
    }
}

/// Reads the header of an EWF1 table.
fn parse_table(file: &HostFile, flen: u64, data_off: u64, data_len: u64) -> io::Result<TableHead> {
    let mut th = [0u8; 24];
    pread_exact(file, data_off, &mut th)?;
    let count = le32(&th, 0).unwrap_or(0) as u64;
    let base = le64(&th, 8).unwrap_or(0);
    if count.saturating_mul(4) > data_len.saturating_sub(24) {
        return Err(invalid("table section too short for its entries"));
    }
    let entries_off = data_off.saturating_add(24);
    let sum = le32(&th, 20).unwrap_or(0);
    Ok(TableHead {
        count,
        base,
        entries_off,
        summed: data_len == 24 + count * 4 + 4,
        complete: entries_off.saturating_add(count * 4) <= flen,
        sum_ok: sum == 0 || sum == adler32(&th[..20]),
    })
}

/// Reads `bytes per sector` and `number of sectors` from the device information
/// (UTF-16LE text, possibly zlib-compressed; lines: category count, category, key, values).
fn parse_device_info(data: &[u8], geo: &mut Geometry) -> Result<()> {
    let plain = if data.first() == Some(&0x78) {
        inflate_zlib(data, 16 << 20).map_err(|e| corrupt(format!("device information: {e}")))?
    } else {
        data.to_vec()
    };
    let units: Vec<u16> = plain
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    let text = String::from_utf16_lossy(&units);
    let text = text.trim_start_matches('\u{feff}');
    let lines: Vec<&str> = text.split('\n').map(|l| l.trim_end_matches('\r')).collect();
    for w in lines.windows(2) {
        let keys: Vec<&str> = w[0].split('\t').collect();
        let vals: Vec<&str> = w[1].split('\t').collect();
        if keys.len() < 2 || keys.len() != vals.len() {
            continue;
        }
        for (k, v) in keys.iter().zip(vals) {
            let n = v.trim().parse::<u64>().ok();
            match *k {
                "sb" => geo.sectors_per_chunk = n.unwrap_or(geo.sectors_per_chunk),
                "bp" => geo.bytes_per_sector = n.unwrap_or(geo.bytes_per_sector),
                "ts" => geo.sector_count = n.unwrap_or(geo.sector_count),
                _ => {}
            }
        }
    }
    Ok(())
}

impl BlockDevice for EwfDevice {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        read_chunked(
            self.size,
            self.chunk_size,
            offset,
            buf,
            Some(&self.damage),
            |i| self.chunk_cache.get_or(i, || self.load_chunk(i)),
        )
    }

    fn sector_size(&self) -> Option<u32> {
        u32::try_from(self.bytes_per_sector).ok()
    }

    fn recorded_errors(&self) -> Vec<(u64, u64)> {
        self.recorded.clone()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segment_names() {
        assert_eq!(segment_ext("E01", 2).as_deref(), Some("E02"));
        assert_eq!(segment_ext("E01", 99).as_deref(), Some("E99"));
        assert_eq!(segment_ext("E01", 100).as_deref(), Some("EAA"));
        assert_eq!(segment_ext("E01", 101).as_deref(), Some("EAB"));
        assert_eq!(segment_ext("E01", 100 + 676).as_deref(), Some("FAA"));
        assert_eq!(segment_ext("e01", 100).as_deref(), Some("eaa"));
        assert_eq!(segment_ext("Ex01", 2).as_deref(), Some("Ex02"));
        assert_eq!(segment_ext("Ex01", 99).as_deref(), Some("Ex99"));
        assert_eq!(segment_ext("Ex01", 100).as_deref(), Some("ExAA"));
        assert_eq!(segment_ext("Ex01", 101).as_deref(), Some("ExAB"));
        assert_eq!(segment_ext("Ex01", 100 + 675).as_deref(), Some("ExZZ"));
        assert_eq!(segment_ext("Ex01", 100 + 676).as_deref(), Some("EyAA"));
        assert_eq!(segment_ext("Lx01", 100 + 2 * 676).as_deref(), Some("LzAA"));
        assert_eq!(segment_ext("Ex01", 100 + 3 * 676), None);
        assert_eq!(segment_ext("Z01", 100 + 676), None);
    }

    /// Minimal single-segment EWF1 image with uncompressed chunks (data + Adler-32).
    fn e01_uncompressed(media: &[u8], chunk: usize) -> Vec<u8> {
        fn section(out: &mut Vec<u8>, kind: &str, data: &[u8], last: bool) {
            let off = out.len() as u64;
            let size = 76 + data.len() as u64;
            let mut d = [0u8; 76];
            d[..kind.len()].copy_from_slice(kind.as_bytes());
            let next = if last { off } else { off + size };
            d[16..24].copy_from_slice(&next.to_le_bytes());
            d[24..32].copy_from_slice(&size.to_le_bytes());
            let sum = adler32(&d[..72]);
            d[72..].copy_from_slice(&sum.to_le_bytes());
            out.extend_from_slice(&d);
            out.extend_from_slice(data);
        }
        let mut out = SIG_EWF1.to_vec();
        out.extend_from_slice(&[1, 1, 0, 0, 0]);
        let mut vol = vec![0u8; 1052];
        vol[8..12].copy_from_slice(&((chunk / 512) as u32).to_le_bytes());
        vol[12..16].copy_from_slice(&512u32.to_le_bytes());
        vol[16..24].copy_from_slice(&((media.len() / 512) as u64).to_le_bytes());
        section(&mut out, "volume", &vol, false);
        let sectors_start = out.len() as u64;
        let mut data = Vec::new();
        let mut entries = Vec::new();
        for c in media.chunks(chunk) {
            entries.push((76 + data.len()) as u32);
            data.extend_from_slice(c);
            data.extend_from_slice(&adler32(c).to_le_bytes());
        }
        section(&mut out, "sectors", &data, false);
        let mut table = vec![0u8; 24];
        table[..4].copy_from_slice(&(entries.len() as u32).to_le_bytes());
        table[8..16].copy_from_slice(&sectors_start.to_le_bytes());
        for e in entries {
            table.extend_from_slice(&e.to_le_bytes());
        }
        table.extend_from_slice(&[0; 4]);
        section(&mut out, "table", &table, false);
        section(&mut out, "done", &[], true);
        out
    }

    /// E01 from sections (kind, data), chained one after another.
    fn e01_sections(parts: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut out = SIG_EWF1.to_vec();
        out.extend_from_slice(&[1, 1, 0, 0, 0]);
        for (i, (kind, data)) in parts.iter().enumerate() {
            let size = 76 + data.len() as u64;
            let next = out.len() as u64 + if i + 1 == parts.len() { 0 } else { size };
            let mut d = [0u8; 76];
            d[..kind.len()].copy_from_slice(kind.as_bytes());
            d[16..24].copy_from_slice(&next.to_le_bytes());
            d[24..32].copy_from_slice(&size.to_le_bytes());
            let sum = adler32(&d[..72]);
            d[72..].copy_from_slice(&sum.to_le_bytes());
            out.extend_from_slice(&d);
            out.extend_from_slice(data);
        }
        out
    }

    /// Table with checksums for uncompressed chunks of `size` bytes from file offset `base`.
    fn table(base: u64, count: usize, size: usize) -> Vec<u8> {
        let mut t = vec![0u8; 24];
        t[..4].copy_from_slice(&(count as u32).to_le_bytes());
        t[8..16].copy_from_slice(&base.to_le_bytes());
        let sum = adler32(&t[..20]);
        t[20..].copy_from_slice(&sum.to_le_bytes());
        for i in 0..count {
            t.extend_from_slice(&((i * (size + 4)) as u32).to_le_bytes());
        }
        let sum = adler32(&t[24..]);
        t.extend_from_slice(&sum.to_le_bytes());
        t
    }

    /// Two groups of `sectors`/`table`/`table2` with two chunks each: damage in a table costs
    /// nothing while its copy is intact, and never puts later chunks in the wrong place.
    #[test]
    fn damaged_tables_use_the_copy() {
        const C: usize = 4096;
        let media: Vec<u8> = (0..4 * C).map(|i| (i / C + 1) as u8).collect();
        let chunks = |r: std::ops::Range<usize>| -> Vec<u8> {
            media[r.start * C..r.end * C]
                .chunks(C)
                .flat_map(|c| [c, &adler32(c).to_le_bytes()].concat())
                .collect()
        };
        let mut vol = vec![0u8; 1052];
        vol[8..12].copy_from_slice(&((C / 512) as u32).to_le_bytes());
        vol[12..16].copy_from_slice(&512u32.to_le_bytes());
        vol[16..24].copy_from_slice(&((media.len() / 512) as u64).to_le_bytes());
        // File offsets of the chunk data of both groups.
        let first = (13 + 76 + 1052 + 76) as u64;
        let len = chunks(0..2).len() as u64;
        let second = first + len + 2 * (76 + 36) + 76;
        let good = vec![
            ("volume", vol),
            ("sectors", chunks(0..2)),
            ("table", table(first, 2, C)),
            ("table2", table(first, 2, C)),
            ("sectors", chunks(2..4)),
            ("table", table(second, 2, C)),
            ("table2", table(second, 2, C)),
            ("done", Vec::new()),
        ];
        let dir = tempfile::tempdir().expect("tmp");
        let p = dir.path().join("t.E01");
        let read = |parts: &[(&str, Vec<u8>)]| -> (Vec<u8>, Vec<String>) {
            std::fs::write(&p, e01_sections(parts)).expect("w");
            let dev = EwfDevice::open(&p).expect("open");
            let mut b = vec![0u8; media.len()];
            dev.read_exact_at(0, &mut b).expect("read");
            (b, dev.warnings())
        };
        let (b, w) = read(&good);
        assert!(b == media && w.is_empty(), "{w:?}");

        // Entry, count or base of the first table wrong: the copy is used.
        for at in [28, 0, 9] {
            let mut x = good.clone();
            x[2].1[at] ^= 1;
            let (b, w) = read(&x);
            assert!(b == media, "byte {at}");
            assert!(w.len() == 1 && w[0].contains("using the copy"), "{w:?}");
        }
        // Both copies with a wrong checksum but right entries (odd writer): readable, with a note.
        for at in [20, 32] {
            let mut x = good.clone();
            x[2].1[at] ^= 1;
            x[3].1[at] ^= 1;
            let (b, w) = read(&x);
            assert!(b == media, "byte {at}");
            assert!(w.len() == 1 && w[0].contains("no intact copy"), "{w:?}");
        }
        // Both tables and a chunk of the first group destroyed: the number of its chunks is
        // unknown, so the second group must not move up into the gap.
        let mut x = good.clone();
        x[1].1[C + 100] ^= 0xFF;
        x[2].1[..4].fill(0xFF);
        x[3].1[..4].fill(0xFF);
        let (b, w) = read(&x);
        assert!(b[..C] == media[..C]);
        assert!(b[C..].iter().all(|b| *b == 0));
        assert!(
            w.iter().any(|w| w.contains("following chunks missing")),
            "{w:?}"
        );
    }

    /// The `error2` list of the acquiring tool is available, without calling the
    /// (intact) image itself damaged.
    #[test]
    fn error2_ranges_are_read() {
        let media = vec![0u8; 4096 * 3];
        let mut img = e01_uncompressed(&media, 4096);
        // Replace the closing `done` section by `error2` + `done`.
        let at = img.len() - 76;
        img.truncate(at);
        let mut data = vec![0u8; 520];
        data[..4].copy_from_slice(&3u32.to_le_bytes());
        let mut list = Vec::new();
        for (s, n) in [(9u32, 1u32), (1, 2), (3, 1)] {
            list.extend_from_slice(&s.to_le_bytes());
            list.extend_from_slice(&n.to_le_bytes());
        }
        data.extend_from_slice(&list);
        data.extend_from_slice(&adler32(&list).to_le_bytes());
        for (kind, data, next) in [
            ("error2", &data[..], (at + 76 + data.len()) as u64),
            ("done", &[][..], (at + 76 + data.len()) as u64),
        ] {
            let mut d = [0u8; 76];
            d[..kind.len()].copy_from_slice(kind.as_bytes());
            d[16..24].copy_from_slice(&next.to_le_bytes());
            d[24..32].copy_from_slice(&(76 + data.len() as u64).to_le_bytes());
            let sum = adler32(&d[..72]);
            d[72..].copy_from_slice(&sum.to_le_bytes());
            img.extend_from_slice(&d);
            img.extend_from_slice(data);
        }
        let dir = tempfile::tempdir().expect("tmp");
        let p = dir.path().join("e.E01");
        std::fs::write(&p, &img).expect("w");
        let dev = EwfDevice::open(&p).expect("open");
        assert_eq!(dev.sector_size(), Some(512));
        assert_eq!(dev.recorded_errors(), vec![(512, 1536), (9 * 512, 512)]);
        assert!(dev.warnings().is_empty(), "{:?}", dev.warnings());
        assert!(dev.damaged_ranges().is_empty());
    }

    /// Uncompressed EWF1 chunks are checked against their Adler-32: intact chunks read
    /// without warning, a flipped bit is reported with the chunk offset and the stored data
    /// is still returned (not silently zeroed, not silently accepted).
    #[test]
    fn uncompressed_chunk_checksum_is_verified() {
        let chunk = 4096;
        let media: Vec<u8> = (0..chunk * 3).map(|i| (i * 7 % 253) as u8).collect();
        let img = e01_uncompressed(&media, chunk);
        let dir = tempfile::tempdir().expect("tmp");
        let p = dir.path().join("u.E01");
        std::fs::write(&p, &img).expect("w");
        let dev = EwfDevice::open(&p).expect("open");
        let mut got = vec![0u8; media.len()];
        assert_eq!(dev.read_at(0, &mut got).expect("r"), media.len());
        assert_eq!(got, media);
        assert!(dev.warnings().is_empty(), "{:?}", dev.warnings());

        // Flip one byte in the second chunk.
        let mut bad = img.clone();
        // file header + volume section + `sectors` descriptor + chunk 0 + its checksum
        let pos = 13 + 76 + 1052 + 76 + chunk + 4 + 100;
        assert_eq!(bad[pos], media[chunk + 100]);
        bad[pos] ^= 0x01;
        std::fs::write(&p, &bad).expect("w");
        let dev = EwfDevice::open(&p).expect("open");
        let mut got = vec![0u8; media.len()];
        dev.read_at(0, &mut got).expect("r");
        assert_eq!(got[..chunk], media[..chunk]);
        assert_eq!(got[chunk + 100], media[chunk + 100] ^ 0x01);
        let w = dev.warnings();
        assert!(
            w.iter()
                .any(|x| x.contains("fail their stored checksum") && x.contains("4096")),
            "{w:?}"
        );
        assert!(dev.damaged_ranges().is_empty());
        // The mismatching chunk is a damaged range of kind `checksum` for the file read from
        // it (ADR 0065 addendum 2026-11-27); reads of the other chunks touch nothing.
        let mut hits = Vec::new();
        dev.damage_in(0, media.len() as u64, &mut |o, l, k| hits.push((o, l, k)));
        assert_eq!(
            hits,
            [(
                chunk as u64,
                chunk as u64,
                crate::damage::DamageKind::Checksum
            )]
        );
        let tracked = crate::damage::DamageTracking::new(Arc::new(dev), "e01");
        let ((), d) = crate::damage::track(|| {
            let mut b = vec![0u8; 512];
            tracked.read_at(0, &mut b).expect("r");
            tracked.read_at(chunk as u64 + 1000, &mut b).expect("r");
        });
        assert_eq!((d.checksum_bytes, d.zeroed_bytes), (512, 0));
        assert_eq!(
            (d.ranges[0].offset, d.ranges[0].len),
            (chunk as u64 + 1000, 512)
        );
    }
}
