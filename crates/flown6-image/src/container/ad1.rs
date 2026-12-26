//! AD1 (logical image), ADR 0047.
//!
//! AD1 is a logical image: a file tree with metadata and zlib-compressed contents, not a
//! disk image. The format was never published; the structure here comes from
//! our own reverse engineering of a real AD1v4 and was cross-checked against the open-source implementation
//! in dissect.evidence (Fox-IT, AGPL-3.0) as a format reference. The code is an independent
//! implementation; the MD5 that the acquisition tool stores per file is available via
//! [`Ad1Source::acquisition_md5`] (`examples/ad1_verify.rs` compares it with the content read).
//!
//! Layout:
//! - Every segment (`.ad1`, `.ad2`, …) starts with a 512-byte header `ADSEGMENTEDFILE`
//!   (segment number, segment count, offset of the logical header). The payload follows; all
//!   offsets in the image are counted **globally** over the payload of all segments.
//! - Logical header `ADLOGICALIMAGE`: version (3/4), chunk size (usually 64 KiB), offset of the first
//!   entry.
//! - Entry: `next` (sibling), `child` (first child), `meta` (first metadata), `zlib_meta`
//!   (chunk table), `size` (unpacked), `type` (0/1 file, 2 deleted, 5 directory), name.
//! - Metadata: chained records `next, category, type, len, data` (times as
//!   `YYYYMMDDThhmmss[.ffffff]` in UTC, sizes and hashes as ASCII).
//! - Content: chunk table `count, offsets[]`; chunk i runs from `offsets[i]` to `offsets[i+1]`
//!   (the last one up to the metadata of the entry) and is a separate zlib stream.
//!
//! Mapping to FLOW paths: a volume entry (`E:\:OS [NTFS]`) and its `[root]` are
//! transparent; paths start as on a disk with `Windows/…`, `Users/…`; with
//! several sources in the image the drive letter or name comes first. Children of a file are
//! its named NTFS data streams (`file:Zone.Identifier`, `$UsnJrnl:$J`); internal NTFS attributes
//! (`$I30`, `$TXF_DATA` …) do not appear. Deleted entries are under `[deleted]/ad1/…`.
//! Encrypted AD1 (`ADCRYPT`) are recognised but not read.

use super::util::{hash_files, pread_exact};
use crate::{Entry, ImageError, ImageSource, ReadSeek, Result};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const SIGNATURE: &[u8] = b"ADSEGMENTEDFILE\x00";
pub const SIGNATURE_ENCRYPTED: &[u8] = b"ADCRYPT";
const LOGICAL_MAGIC: &[u8] = b"ADLOGICALIMAGE";
/// Length of the segment header; the payload of each segment starts after it.
const SEG_HEADER: u64 = 512;

const TYPE_FILE: u32 = 0;
const TYPE_UNKNOWN_FILE: u32 = 1;
const TYPE_DELETED: u32 = 2;
const TYPE_DIR: u32 = 5;

// Metadata types (excerpt).
const META_FILE_CLASS: u32 = 0x2;
const META_ACCESSED: u32 = 0x7;
const META_CREATED: u32 = 0x8;
const META_MODIFIED: u32 = 0x9;
const META_HIDDEN: u32 = 0x1002;
const META_SYSTEM: u32 = 0x1003;
const META_READONLY: u32 = 0x1004;
const META_ARCHIVE: u32 = 0x1005;
const META_MFT_RECORD: u32 = 0xa001;
const META_MFT_CHANGED: u32 = 0xa01f;
const META_MD5: u32 = 0x5001;

/// NTFS attributes that AD1 stores as child entries but that are not named data streams.
const INTERNAL_ATTRS: &[&str] = &[
    "$I30",
    "$TXF_DATA",
    "$EA",
    "$EA_INFORMATION",
    "$OBJECT_ID",
    "$SECURITY_DESCRIPTOR",
    "$REPARSE_POINT",
    "$LOGGED_UTILITY_STREAM",
];

pub fn is_ad1(head: &[u8]) -> bool {
    head.starts_with(SIGNATURE) || head.starts_with(SIGNATURE_ENCRYPTED)
}

fn encrypted_unsupported(path: &Path) -> ImageError {
    ImageError::Unsupported(format!(
        "AD1 (encrypted logical image) is not read: {} – please decrypt it with the acquisition tool and the password and export it as E01 or raw",
        path.display()
    ))
}

fn corrupt(detail: impl Into<String>) -> ImageError {
    ImageError::corrupt("ad1", detail)
}

fn le_u32(b: &[u8], o: usize) -> u32 {
    crate::container::util::le32(b, o).unwrap_or(0)
}

fn le_u64(b: &[u8], o: usize) -> u64 {
    crate::container::util::le64(b, o).unwrap_or(0)
}

/// The segment files with their payload ranges (global offsets).
struct Segments {
    /// `None`: segment missing (its length is estimated, reading there fails).
    files: Vec<Option<File>>,
    start: Vec<u64>,
    len: Vec<u64>,
}

impl Segments {
    fn total(&self) -> u64 {
        self.start
            .last()
            .copied()
            .unwrap_or(0)
            .saturating_add(self.len.last().copied().unwrap_or(0))
    }

    /// Reads exactly `buf.len()` bytes from the global offset `g`, also across segment boundaries.
    fn read(&self, mut g: u64, buf: &mut [u8]) -> io::Result<()> {
        let mut done = 0;
        while done < buf.len() {
            let k = match self.start.partition_point(|&s| s <= g) {
                0 => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "AD1-Offset")),
                i => i - 1,
            };
            let within = g - self.start[k];
            if within >= self.len[k] {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("AD1 offset {g} beyond the end"),
                ));
            }
            let n =
                (buf.len() - done).min(usize::try_from(self.len[k] - within).unwrap_or(usize::MAX));
            let Some(Some(file)) = self.files.get(k) else {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("AD1 segment {} missing", k + 1),
                ));
            };
            pread_exact(file, SEG_HEADER + within, &mut buf[done..done + n])?;
            done += n;
            g += n as u64;
        }
        Ok(())
    }
}

/// Small block cache for reading the tree: entries and metadata are scattered, but
/// each in small contiguous ranges.
struct Cache<'a> {
    seg: &'a Segments,
    total: u64,
    blocks: HashMap<u64, Vec<u8>>,
    order: VecDeque<u64>,
}

const BLOCK: u64 = 16 * 1024;
const MAX_BLOCKS: usize = 4096;

impl<'a> Cache<'a> {
    fn new(seg: &'a Segments) -> Self {
        Cache {
            seg,
            total: seg.total(),
            blocks: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn read(&mut self, mut g: u64, n: usize) -> io::Result<Vec<u8>> {
        let mut out = Vec::with_capacity(n);
        while out.len() < n {
            let b = g / BLOCK;
            let off = (g % BLOCK) as usize;
            if !self.blocks.contains_key(&b) {
                let start = b * BLOCK;
                if start >= self.total {
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "AD1 end"));
                }
                let len = BLOCK.min(self.total - start) as usize;
                let mut buf = vec![0u8; len];
                self.seg.read(start, &mut buf)?;
                self.blocks.insert(b, buf);
                self.order.push_back(b);
                if self.order.len() > MAX_BLOCKS
                    && let Some(old) = self.order.pop_front()
                {
                    self.blocks.remove(&old);
                }
            }
            let blk = &self.blocks[&b];
            if off >= blk.len() {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "AD1 end"));
            }
            let take = (n - out.len()).min(blk.len() - off);
            out.extend_from_slice(&blk[off..off + take]);
            g += take as u64;
        }
        Ok(out)
    }
}

struct RawEntry {
    next: u64,
    child: u64,
    meta: u64,
    zmeta: u64,
    size: u64,
    ty: u32,
    name: String,
}

fn read_entry(c: &mut Cache<'_>, g: u64) -> io::Result<RawEntry> {
    let h = c.read(g, 48)?;
    let name_len = le_u32(&h, 44) as usize;
    if name_len > 32 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "AD1 name length",
        ));
    }
    let nb = c.read(g + 48, name_len)?;
    let name = String::from_utf8_lossy(&nb)
        .trim_end_matches('\0')
        .to_string();
    Ok(RawEntry {
        next: le_u64(&h, 0),
        child: le_u64(&h, 8),
        meta: le_u64(&h, 16),
        zmeta: le_u64(&h, 24),
        size: le_u64(&h, 32),
        ty: le_u32(&h, 40),
        name,
    })
}

fn read_meta(c: &mut Cache<'_>, head: u64) -> HashMap<u32, Vec<u8>> {
    let mut m = HashMap::new();
    let mut a = head;
    for _ in 0..1024 {
        if a == 0 {
            break;
        }
        let Ok(h) = c.read(a, 20) else { break };
        let next = le_u64(&h, 0);
        let ty = le_u32(&h, 12);
        let len = le_u32(&h, 16) as usize;
        if len > 1 << 20 {
            break;
        }
        let Ok(v) = c.read(a + 20, len) else { break };
        m.entry(ty).or_insert(v);
        if next == a {
            break;
        }
        a = next;
    }
    m
}

/// `YYYYMMDDThhmmss[.ffffff]` (UTC) → Unix seconds.
fn parse_time(v: &[u8]) -> Option<i64> {
    let s = std::str::from_utf8(v).ok()?.trim_end_matches('\0').trim();
    if s.len() < 15 || s.as_bytes()[8] != b'T' {
        return None;
    }
    let num = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0, 4)?, num(4, 6)?, num(6, 8)?);
    let (h, mi, se) = (num(9, 11)?, num(11, 13)?, num(13, 15)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60 {
        return None;
    }
    let days = crate::fs::util::days_from_civil(y, mo, d);
    Some(days * 86_400 + h * 3_600 + mi * 60 + se)
}

fn is_true(m: &HashMap<u32, Vec<u8>>, ty: u32) -> bool {
    m.get(&ty).is_some_and(|v| v.as_slice() == b"true")
}

fn attributes(m: &HashMap<u32, Vec<u8>>) -> Option<u32> {
    let known = [META_READONLY, META_HIDDEN, META_SYSTEM, META_ARCHIVE]
        .iter()
        .any(|t| m.contains_key(t));
    if !known {
        return None;
    }
    let mut a = 0;
    if is_true(m, META_READONLY) {
        a |= 0x1;
    }
    if is_true(m, META_HIDDEN) {
        a |= 0x2;
    }
    if is_true(m, META_SYSTEM) {
        a |= 0x4;
    }
    if is_true(m, META_ARCHIVE) {
        a |= 0x20;
    }
    Some(a)
}

/// A volume entry like `E:\:OS [NTFS]` or `C:`.
fn is_volume(name: &str) -> bool {
    let b = name.as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
        || (name.ends_with(']') && name.contains(" ["))
}

fn volume_label(name: &str) -> String {
    let b = name.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return (b[0] as char).to_ascii_uppercase().to_string();
    }
    clean(name)
}

/// Name as a path segment: no `/`, no control characters, a real `[deleted]` told apart from
/// FLOW's own folder ([`crate::versions::real_name`]).
fn clean(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|c| {
            if c == '/' || c == '\\' || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    crate::versions::real_name(&name).unwrap_or(name)
}

fn join(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        clean(name)
    } else {
        format!("{parent}/{}", clean(name))
    }
}

/// What an entry needs for reading.
#[derive(Clone)]
struct Item {
    zmeta: u64,
    meta: u64,
    size: u64,
    /// MD5 that the acquisition tool stored in the metadata at acquisition (lowercase hex).
    md5: Option<String>,
}

/// Pending sibling chain while walking the tree.
struct Pending {
    first: u64,
    parent: String,
    deleted: bool,
    /// Children of a volume entry: `[root]` is transparent.
    volume_level: bool,
    /// Children of a file: named data streams of this file.
    stream_of: Option<String>,
    depth: u32,
}

struct Walker<'a> {
    c: Cache<'a>,
    seen: HashSet<u64>,
    out: Vec<(Entry, Item)>,
    warnings: Vec<String>,
}

impl Walker<'_> {
    fn walk(&mut self, start: Pending) {
        let mut stack = vec![start];
        while let Some(p) = stack.pop() {
            if p.depth > 512 {
                self.warnings
                    .push(format!("AD1: directory depth over 512 below {}", p.parent));
                continue;
            }
            let mut g = p.first;
            while g != 0 {
                if !self.seen.insert(g) {
                    self.warnings
                        .push(format!("AD1: entry at {g} linked more than once, skipped"));
                    break;
                }
                let e = match read_entry(&mut self.c, g) {
                    Ok(e) => e,
                    Err(err) => {
                        self.warnings.push(format!(
                            "AD1: entry at {g} below {} not readable: {err}",
                            if p.parent.is_empty() { "/" } else { &p.parent }
                        ));
                        break;
                    }
                };
                self.visit(&p, &e, &mut stack);
                g = e.next;
            }
        }
    }

    fn visit(&mut self, p: &Pending, e: &RawEntry, stack: &mut Vec<Pending>) {
        if e.name.is_empty() || e.name == "." || e.name == ".." {
            return;
        }
        let meta = read_meta(&mut self.c, e.meta);
        let deleted = p.deleted || e.ty == TYPE_DELETED;
        let is_dir = e.ty == TYPE_DIR
            || (e.ty == TYPE_DELETED
                && (meta
                    .get(&META_FILE_CLASS)
                    .is_some_and(|v| v.as_slice() == b"3")
                    || (e.child != 0 && e.zmeta == 0)));
        if let Some(base) = &p.stream_of {
            // Child of a file: named data stream.
            if INTERNAL_ATTRS.contains(&e.name.as_str()) || is_dir {
                return;
            }
            self.push_file(
                format!("{base}:{}", clean(&e.name)),
                Some(&e.name),
                deleted,
                e,
                &meta,
            );
            return;
        }
        if is_dir {
            let transparent = p.volume_level && e.name == "[root]";
            let path = if transparent {
                p.parent.clone()
            } else {
                join(&p.parent, &e.name)
            };
            if e.child != 0 {
                stack.push(Pending {
                    first: e.child,
                    parent: path,
                    deleted,
                    volume_level: false,
                    stream_of: None,
                    depth: p.depth + 1,
                });
            }
            return;
        }
        if !matches!(e.ty, TYPE_FILE | TYPE_UNKNOWN_FILE | TYPE_DELETED) {
            return;
        }
        // Internal attributes of a directory (`$I30` …) are not files.
        if INTERNAL_ATTRS.contains(&e.name.as_str()) {
            return;
        }
        let path = join(&p.parent, &e.name);
        self.push_file(path.clone(), None, deleted, e, &meta);
        if e.child != 0 {
            stack.push(Pending {
                first: e.child,
                parent: p.parent.clone(),
                deleted,
                volume_level: false,
                stream_of: Some(path),
                depth: p.depth + 1,
            });
        }
    }

    fn push_file(
        &mut self,
        path: String,
        stream: Option<&str>,
        deleted: bool,
        e: &RawEntry,
        meta: &HashMap<u32, Vec<u8>>,
    ) {
        let time = |t: u32| meta.get(&t).and_then(|v| parse_time(v));
        let path = if deleted {
            crate::deleted_path("ad1", &path)
        } else {
            path
        };
        let entry = Entry {
            path,
            size: e.size,
            mtime: time(META_MODIFIED),
            ctime: time(META_MFT_CHANGED).or_else(|| time(META_MODIFIED)),
            atime: time(META_ACCESSED),
            btime: time(META_CREATED),
            inode: meta
                .get(&META_MFT_RECORD)
                .map(|v| {
                    String::from_utf8_lossy(v)
                        .trim_end_matches('\0')
                        .to_string()
                })
                .filter(|s| !s.is_empty()),
            deleted: deleted.then(|| "ad1".to_string()),
            attributes: attributes(meta),
            stream: stream.map(str::to_string),
            recorded_size: None,
            local_times: 0,
            millis: [0; 4],
            fn_times: None,
        };
        self.out.push((
            entry,
            Item {
                zmeta: e.zmeta,
                meta: e.meta,
                size: e.size,
                md5: meta
                    .get(&META_MD5)
                    .map(|v| {
                        String::from_utf8_lossy(v)
                            .trim_end_matches('\0')
                            .to_ascii_lowercase()
                    })
                    .filter(|s| s.len() == 32),
            },
        ));
    }
}

/// An opened AD1 file (all segments).
pub struct Ad1Source {
    seg: Segments,
    paths: Vec<PathBuf>,
    chunk_size: u64,
    entries: Vec<Entry>,
    items: Vec<Item>,
    warnings: Vec<String>,
    /// Recently used chunk tables (entry index → offsets).
    tables: Mutex<VecDeque<(usize, Arc<Vec<u64>>)>>,
}

/// Number of cached chunk tables.
const TABLE_SLOTS: usize = 32;

/// Path of segment `n` (2, 3, …) from the first segment `x.ad1` → `x.ad2`, same case as there.
fn segment_path(first: &Path, n: u32) -> Option<PathBuf> {
    let ext = first.extension()?.to_str()?;
    let upper = ext.chars().any(|c| c.is_ascii_uppercase());
    let digits = ext.chars().rev().take_while(|c| c.is_ascii_digit()).count();
    let stem = &ext[..ext.len() - digits];
    let new = format!(
        "{}{n}",
        if upper {
            stem.to_ascii_uppercase()
        } else {
            stem.to_string()
        }
    );
    Some(first.with_extension(new))
}

impl Ad1Source {
    pub fn open(path: &Path) -> Result<Ad1Source> {
        let first = File::open(path)?;
        let mut head = [0u8; 512];
        pread_exact(&first, 0, &mut head)?;
        if head.starts_with(SIGNATURE_ENCRYPTED) {
            return Err(encrypted_unsupported(path));
        }
        if !head.starts_with(SIGNATURE) {
            return Err(corrupt("no ADSEGMENTEDFILE header"));
        }
        let count = le_u32(&head, 0x1c).max(1);
        let logical = u64::from(le_u32(&head, 0x28));
        if count > 10_000 {
            return Err(corrupt(format!("implausible segment count {count}")));
        }
        let mut files = vec![Some(first)];
        let mut paths = vec![path.to_path_buf()];
        let mut warnings = Vec::new();
        for n in 2..=count {
            let p =
                segment_path(path, n).ok_or_else(|| corrupt("segment name cannot be derived"))?;
            match File::open(&p) {
                Ok(f) => {
                    files.push(Some(f));
                    paths.push(p);
                }
                Err(_) => {
                    // Missing segment: files in it are missing, the rest stays readable.
                    warnings.push(format!(
                        "AD1: segment {n} of {count} missing ({}) – files in it are not readable",
                        p.display()
                    ));
                    files.push(None);
                }
            }
        }
        // Segments except the last are of equal size: a missing one is assumed to have the size of
        // the first, so that the offsets of the following ones are right.
        let mut start = Vec::new();
        let mut len = Vec::new();
        let mut acc = 0u64;
        let mut first_len = None;
        for f in &files {
            let l = match f {
                Some(f) => f.metadata()?.len().saturating_sub(SEG_HEADER),
                None => first_len.unwrap_or(0),
            };
            first_len.get_or_insert(l);
            start.push(acc);
            len.push(l);
            acc = acc.saturating_add(l);
        }
        let seg = Segments { files, start, len };
        if logical < SEG_HEADER {
            return Err(corrupt(format!("offset of the logical header {logical}")));
        }
        let mut lh = [0u8; 48];
        seg.read(logical - SEG_HEADER, &mut lh)
            .map_err(|e| corrupt(format!("logical header: {e}")))?;
        if !lh.starts_with(LOGICAL_MAGIC) {
            return Err(corrupt("no ADLOGICALIMAGE header"));
        }
        let version = le_u32(&lh, 16);
        let chunk_size = u64::from(le_u32(&lh, 24));
        let first_entry = le_u64(&lh, 36);
        if !(3..=4).contains(&version) {
            warnings.push(format!("AD1 version {version} unverified (known: 3, 4)"));
        }
        if chunk_size == 0 || chunk_size > 64 << 20 {
            return Err(corrupt(format!("chunk size {chunk_size}")));
        }
        let mut w = Walker {
            c: Cache::new(&seg),
            seen: HashSet::new(),
            out: Vec::new(),
            warnings: Vec::new(),
        };
        // Top level: sources of the image (usually one volume). A single volume is
        // transparent, several get their drive letter or name as prefix.
        let mut tops = Vec::new();
        let mut g = first_entry;
        while g != 0 && tops.len() < 4096 {
            if !w.seen.insert(g) {
                break;
            }
            let e = match read_entry(&mut w.c, g) {
                Ok(e) => e,
                Err(e) if tops.is_empty() => {
                    return Err(corrupt(format!("first entry: {e}")));
                }
                Err(e) => {
                    warnings.push(format!("AD1: source at {g} not readable: {e}"));
                    break;
                }
            };
            g = e.next;
            tops.push(e);
        }
        let single = tops.len() == 1;
        for e in &tops {
            let as_volume = e.ty == TYPE_DIR && is_volume(&e.name);
            if as_volume {
                let label = if single {
                    String::new()
                } else {
                    volume_label(&e.name)
                };
                if e.child != 0 {
                    w.walk(Pending {
                        first: e.child,
                        parent: label,
                        deleted: false,
                        volume_level: true,
                        stream_of: None,
                        depth: 1,
                    });
                }
            } else {
                // Ordinary entry at the top level: treat it like a sibling below the root.
                let p = Pending {
                    first: 0,
                    parent: String::new(),
                    deleted: false,
                    volume_level: false,
                    stream_of: None,
                    depth: 0,
                };
                let mut stack = Vec::new();
                w.visit(&p, e, &mut stack);
                for s in stack {
                    w.walk(s);
                }
            }
        }
        let Walker {
            mut out,
            warnings: mut walk_warnings,
            ..
        } = w;
        warnings.append(&mut walk_warnings);
        if let Some(w) = crate::container::archive::keep_duplicates(&mut out, "AD1", false) {
            warnings.push(w);
        }
        warnings.dedup();
        if warnings.len() > 50 {
            let extra = warnings.len() - 50;
            warnings.truncate(50);
            warnings.push(format!("AD1: {extra} further notes"));
        }
        let (entries, items) = out.into_iter().unzip();
        Ok(Ad1Source {
            seg,
            paths,
            chunk_size,
            entries,
            items,
            warnings,
            tables: Mutex::new(VecDeque::new()),
        })
    }
}

impl Ad1Source {
    /// Chunk start offsets of a file plus the end of the last chunk.
    fn chunk_table(&self, path: &str, it: &Item) -> io::Result<Vec<u64>> {
        let mut nb = [0u8; 8];
        self.seg.read(it.zmeta, &mut nb)?;
        let num = u64::from_le_bytes(nb);
        let expected = it.size.div_ceil(self.chunk_size);
        if num == 0 || num > expected.saturating_add(2) || num > (256 << 20) / 8 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{path}: {num} chunks for {} bytes", it.size),
            ));
        }
        let mut raw = vec![0u8; num as usize * 8];
        self.seg.read(it.zmeta + 8, &mut raw)?;
        let mut offs: Vec<u64> = raw
            .as_chunks::<8>()
            .0
            .iter()
            .map(|c| u64::from_le_bytes(*c))
            .collect();
        let last = *offs.last().unwrap_or(&0);
        // End of the last chunk: the metadata of the entry follows directly; otherwise an upper bound
        // (the zlib stream ends by itself).
        let end = if it.meta > last {
            it.meta
        } else {
            last.saturating_add(2 * self.chunk_size + 1024)
                .min(self.seg.total())
        };
        offs.push(end);
        Ok(offs)
    }

    /// [`Self::chunk_table`] through a small cache: a file that is opened again (hashing, then
    /// parsing; an image inside the AD1 read in pieces, ADR 0038) does not read its table again.
    fn cached_table(&self, i: usize, path: &str, it: &Item) -> io::Result<Arc<Vec<u64>>> {
        if let Ok(t) = self.tables.lock()
            && let Some((_, v)) = t.iter().find(|(k, _)| *k == i)
        {
            return Ok(v.clone());
        }
        let v = Arc::new(self.chunk_table(path, it)?);
        if let Ok(mut t) = self.tables.lock() {
            if t.len() >= TABLE_SLOTS {
                t.pop_front();
            }
            t.push_back((i, v.clone()));
        }
        Ok(v)
    }

    /// MD5 of a file as the acquisition tool stored it at acquisition (compared with the content read).
    pub fn acquisition_md5(&self, path: &str) -> Option<&str> {
        let i = self
            .entries
            .binary_search_by(|x| x.path.as_str().cmp(path))
            .ok()?;
        self.items[i].md5.as_deref()
    }
}

impl ImageSource for Ad1Source {
    fn kind(&self) -> String {
        "ad1".to_string()
    }

    fn warnings(&self) -> Vec<String> {
        self.warnings.clone()
    }

    fn entries(&self) -> &[Entry] {
        &self.entries
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        let i = self
            .entries
            .binary_search_by(|x| x.path.as_str().cmp(path))
            .map_err(|_| ImageError::NoSuchFile(path.to_string()))?;
        let it = self.items[i].clone();
        if it.size == 0 || it.zmeta == 0 {
            return Ok(Box::new(io::Cursor::new(Vec::new())));
        }
        let offs = self.cached_table(i, path, &it)?;
        Ok(Box::new(Ad1Reader {
            seg: &self.seg,
            chunk_size: self.chunk_size,
            size: it.size,
            offs,
            pos: 0,
            cur: None,
            comp: Vec::new(),
            name: path.to_string(),
        }))
    }

    fn image_hash(&self) -> Result<String> {
        hash_files(&self.paths)
    }
}

/// Reads the content of a file chunk by chunk.
struct Ad1Reader<'a> {
    seg: &'a Segments,
    chunk_size: u64,
    size: u64,
    offs: Arc<Vec<u64>>,
    pos: u64,
    cur: Option<(usize, Vec<u8>)>,
    /// Compressed bytes of the current chunk (buffer reused from chunk to chunk).
    comp: Vec<u8>,
    name: String,
}

impl Ad1Reader<'_> {
    fn load(&mut self, i: usize) -> io::Result<()> {
        if self.cur.as_ref().is_some_and(|(k, _)| *k == i) {
            return Ok(());
        }
        let (Some(&a), Some(&b)) = (self.offs.get(i), self.offs.get(i + 1)) else {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("{}: chunk {i} missing", self.name),
            ));
        };
        if b <= a || b - a > 4 * self.chunk_size + 65_536 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: chunk {i} has implausible bounds {a}..{b}", self.name),
            ));
        }
        // Both buffers are reused from the previous chunk instead of allocated per chunk.
        self.comp.resize((b - a) as usize, 0);
        self.seg.read(a, &mut self.comp)?;
        let mut out = match self.cur.take() {
            Some((_, mut v)) => {
                v.clear();
                v
            }
            None => Vec::with_capacity(self.chunk_size as usize),
        };
        flate2::bufread::ZlibDecoder::new(&self.comp[..])
            .take(self.chunk_size)
            .read_to_end(&mut out)
            .map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{}: chunk {i} cannot be unpacked: {e}", self.name),
                )
            })?;
        self.cur = Some((i, out));
        Ok(())
    }
}

impl Read for Ad1Reader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.size || buf.is_empty() {
            return Ok(0);
        }
        let i = (self.pos / self.chunk_size) as usize;
        if i + 1 >= self.offs.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("{}: chunk {i} missing", self.name),
            ));
        }
        self.load(i)?;
        let Some((_, data)) = self.cur.as_ref() else {
            return Err(io::Error::other("AD1: chunk not loaded"));
        };
        let within = (self.pos % self.chunk_size) as usize;
        if within >= data.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("{}: chunk {i} too short", self.name),
            ));
        }
        let n = buf
            .len()
            .min(data.len() - within)
            .min((self.size - self.pos) as usize);
        buf[..n].copy_from_slice(&data[within..within + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Ad1Reader<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let new = match to {
            SeekFrom::Start(o) => o as i128,
            SeekFrom::End(o) => self.size as i128 + o as i128,
            SeekFrom::Current(o) => self.pos as i128 + o as i128,
        };
        if new < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before the start",
            ));
        }
        self.pos = new as u64;
        Ok(self.pos)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::io::Write;

    /// Builds a small AD1v4: volume `C:\:Test [NTFS]` → `[root]` → `Users/quorvin/note.txt`
    /// (content spread over two chunks) with a data stream `Zone.Identifier` and times.
    fn build(content: &[u8], chunk: u32) -> Vec<u8> {
        // Payload globally from 0; file offset = 512 + global.
        let mut body: Vec<u8> = Vec::new();
        // Logical header at global 0 (file 512).
        let mut lh = vec![0u8; 0x79];
        lh[..16].copy_from_slice(b"ADLOGICALIMAGE\0\0");
        lh[16..20].copy_from_slice(&4u32.to_le_bytes());
        lh[20..24].copy_from_slice(&1u32.to_le_bytes());
        lh[24..28].copy_from_slice(&chunk.to_le_bytes());
        lh[36..44].copy_from_slice(&0x79u64.to_le_bytes());
        body.extend_from_slice(&lh);

        fn meta(recs: &[(u32, &[u8])], at: u64) -> Vec<u8> {
            let mut out = Vec::new();
            let mut pos = at;
            for (k, (ty, val)) in recs.iter().enumerate() {
                let len = 20 + val.len() as u64;
                let next = if k + 1 < recs.len() { pos + len } else { 0 };
                out.extend_from_slice(&next.to_le_bytes());
                out.extend_from_slice(&1u32.to_le_bytes());
                out.extend_from_slice(&ty.to_le_bytes());
                out.extend_from_slice(&(val.len() as u32).to_le_bytes());
                out.extend_from_slice(val);
                pos += len;
            }
            out
        }
        fn entry(
            next: u64,
            child: u64,
            meta: u64,
            zmeta: u64,
            size: u64,
            ty: u32,
            name: &str,
        ) -> Vec<u8> {
            let mut e = Vec::new();
            for v in [next, child, meta, zmeta, size] {
                e.extend_from_slice(&v.to_le_bytes());
            }
            e.extend_from_slice(&ty.to_le_bytes());
            e.extend_from_slice(&(name.len() as u32).to_le_bytes());
            e.extend_from_slice(name.as_bytes());
            e.extend_from_slice(&0u64.to_le_bytes()); // parent_index
            e
        }
        // Placeholder layout: first compute all structures. Simply write sequentially and
        // determine offsets in advance.
        let name_vol = "C:\\:Test [NTFS]";
        let e_size = |n: &str| 48 + n.len() as u64 + 8;
        let vol = 0x79u64;
        let root = vol + e_size(name_vol);
        let users = root + e_size("[root]");
        let qu = users + e_size("Users");
        let note = qu + e_size("quorvin");
        // Chunk table + data of the file
        let zmeta = note + e_size("note.txt");
        let chunks: Vec<Vec<u8>> = content
            .chunks(chunk as usize)
            .map(|c| {
                let mut z =
                    flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
                z.write_all(c).unwrap();
                z.finish().unwrap()
            })
            .collect();
        let table_len = 8 + 8 * chunks.len() as u64;
        let mut offs = Vec::new();
        let mut p = zmeta + table_len;
        for c in &chunks {
            offs.push(p);
            p += c.len() as u64;
        }
        let note_meta = p;
        let note_meta_bytes = meta(
            &[
                (META_CREATED, b"20261001T090000"),
                (META_MODIFIED, b"20261018T160000.123456"),
                (META_ACCESSED, b"20261019T080430"),
                (META_HIDDEN, b"true"),
                (META_MFT_RECORD, b"4711"),
            ],
            note_meta,
        );
        let zone = note_meta + note_meta_bytes.len() as u64;
        let zone_content = b"[ZoneTransfer]\r\nZoneId=3\r\n";
        let zone_zmeta = zone + e_size("Zone.Identifier");
        let mut zz = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        zz.write_all(zone_content).unwrap();
        let zchunk = zz.finish().unwrap();
        let zone_meta = zone_zmeta + 16 + zchunk.len() as u64;
        let zone_meta_bytes = meta(&[(META_MODIFIED, b"20261018T160001")], zone_meta);
        let txf = zone_meta + zone_meta_bytes.len() as u64;

        body.extend(entry(0, root, 0, 0, 0, TYPE_DIR, name_vol));
        body.extend(entry(0, users, 0, 0, 0, TYPE_DIR, "[root]"));
        body.extend(entry(0, qu, 0, 0, 0, TYPE_DIR, "Users"));
        body.extend(entry(0, note, 0, 0, 0, TYPE_DIR, "quorvin"));
        body.extend(entry(
            0,
            zone,
            note_meta,
            zmeta,
            content.len() as u64,
            TYPE_FILE,
            "note.txt",
        ));
        body.extend_from_slice(&(chunks.len() as u64).to_le_bytes());
        for o in &offs {
            body.extend_from_slice(&o.to_le_bytes());
        }
        for c in &chunks {
            body.extend_from_slice(c);
        }
        body.extend_from_slice(&note_meta_bytes);
        body.extend(entry(
            txf,
            0,
            zone_meta,
            zone_zmeta,
            zone_content.len() as u64,
            TYPE_FILE,
            "Zone.Identifier",
        ));
        body.extend_from_slice(&1u64.to_le_bytes());
        body.extend_from_slice(&(zone_zmeta + 16).to_le_bytes());
        body.extend_from_slice(&zchunk);
        body.extend_from_slice(&zone_meta_bytes);
        // Internal attribute entry `$TXF_DATA` (must disappear).
        body.extend(entry(0, 0, 0, 0, 0, TYPE_FILE, "$TXF_DATA"));

        let mut seg = vec![0u8; 512];
        seg[..16].copy_from_slice(SIGNATURE);
        seg[0x1c..0x20].copy_from_slice(&1u32.to_le_bytes());
        seg[0x28..0x2c].copy_from_slice(&512u32.to_le_bytes());
        seg.extend_from_slice(&body);
        seg
    }

    #[test]
    fn reads_tree_content_streams_and_times() {
        let content: Vec<u8> = (0..150_000u32).map(|i| (i % 251) as u8).collect();
        let img = build(&content, 65_536);
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.ad1");
        std::fs::write(&p, &img).unwrap();
        let src = Ad1Source::open(&p).unwrap();
        let paths: Vec<&str> = src.entries().iter().map(|e| e.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "Users/quorvin/note.txt",
                "Users/quorvin/note.txt:Zone.Identifier"
            ]
        );
        let e = src.entry("Users/quorvin/note.txt").unwrap();
        assert_eq!(e.size, content.len() as u64);
        assert_eq!(e.btime, Some(1_790_845_200)); // 2026-10-01T09:00:00Z
        assert_eq!(e.attributes, Some(0x2));
        assert_eq!(e.inode.as_deref(), Some("4711"));
        let mut got = Vec::new();
        src.open("Users/quorvin/note.txt")
            .unwrap()
            .read_to_end(&mut got)
            .unwrap();
        assert_eq!(got, content);
        // Seek into the middle of the second chunk.
        let mut r = src.open("Users/quorvin/note.txt").unwrap();
        r.seek(SeekFrom::Start(70_000)).unwrap();
        let mut b = [0u8; 4];
        r.read_exact(&mut b).unwrap();
        assert_eq!(
            b,
            [
                content[70_000],
                content[70_001],
                content[70_002],
                content[70_003]
            ]
        );
        let z = src.entry("Users/quorvin/note.txt:Zone.Identifier").unwrap();
        assert_eq!(z.stream.as_deref(), Some("Zone.Identifier"));
        let mut zs = String::new();
        src.open(&z.path).unwrap().read_to_string(&mut zs).unwrap();
        assert!(zs.contains("ZoneId=3"));
    }

    /// Truncated and corrupted AD1 files give errors or warnings, never a panic or a hang;
    /// reading a file again returns the same bytes (cached chunk table).
    #[test]
    fn damaged_inputs_never_panic() {
        let content: Vec<u8> = (0..150_000u32).map(|i| (i % 251) as u8).collect();
        let good = build(&content, 65_536);
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("d.ad1");
        let mut variants: Vec<Vec<u8>> = Vec::new();
        for cut in [0, 100, 511, 512, 600, good.len() / 2, good.len() - 1] {
            variants.push(good[..cut].to_vec());
        }
        let mut seed = 0x9e37_79b9u32;
        for _ in 0..300 {
            let mut v = good.clone();
            for _ in 0..4 {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let at = 512 + seed as usize % (v.len() - 512);
                v[at] = (seed >> 8) as u8;
            }
            variants.push(v);
        }
        for v in variants {
            std::fs::write(&p, &v).unwrap();
            let Ok(src) = Ad1Source::open(&p) else {
                continue;
            };
            for e in src.entries().to_vec() {
                let read = |src: &Ad1Source| {
                    let mut b = Vec::new();
                    src.open(&e.path)
                        .ok()
                        .and_then(|mut r| r.read_to_end(&mut b).ok().map(|_| b))
                };
                assert_eq!(read(&src), read(&src), "{}", e.path);
            }
        }
    }

    #[test]
    fn time_parsing() {
        assert_eq!(parse_time(b"19700101T000000"), Some(0));
        assert_eq!(parse_time(b"20240831T002446.945119"), Some(1_725_063_886));
        assert_eq!(parse_time(b"garbage"), None);
    }

    #[test]
    fn encrypted_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("e.ad1");
        let mut b = b"ADCRYPT".to_vec();
        b.resize(1024, 0);
        std::fs::write(&p, &b).unwrap();
        assert!(matches!(
            Ad1Source::open(&p),
            Err(ImageError::Unsupported(_))
        ));
    }

    #[test]
    fn segment_names() {
        assert_eq!(
            segment_path(Path::new("/x/img.ad1"), 2).unwrap(),
            PathBuf::from("/x/img.ad2")
        );
        assert_eq!(
            segment_path(Path::new("/x/IMG.AD1"), 12).unwrap(),
            PathBuf::from("/x/IMG.AD12")
        );
    }
}
