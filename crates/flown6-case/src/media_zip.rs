//! Media store as one uncompressed ZIP file (ADR 0036).
//!
//! ```text
//! case.media.zip   ZIP (method 0 "stored", ZIP64 when needed), entries `<aa>/<sha256>`
//! case.media.idx   index: per medium SHA-256 → offset of the local header and size, sorted
//! ```
//!
//! The bytes of a medium are contiguous in the ZIP. The viewer therefore reads as from a file
//! in the folder: offset of the entry plus the requested range. It does not read the whole index,
//! but searches binary directly in the file (20 reads of 48 bytes for a million media);
//! it needs the central directory at the end of the ZIP only if the index is missing or does not match the
//! ZIP (e.g. an archive repacked by hand).
//!
//! Every access checks the local header at the offset (signature, method, name = SHA-256). A
//! wrong index thus never returns foreign bytes.
//!
//! Index format (little endian): `FLOWMIDX` · version u32 (1) · reserved u32 · count u64 ·
//! size of the ZIP u64, then per medium 32 bytes SHA-256 · header offset u64 · size u64,
//! ascending by SHA-256.

use crate::store::MediaLoc;
use crate::with_suffix;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

const IDX_MAGIC: &[u8; 8] = b"FLOWMIDX";
const IDX_VERSION: u32 = 1;
const IDX_HEADER: u64 = 32;
const IDX_RECORD: u64 = 48;
const LOCAL_SIG: u32 = 0x0403_4b50;
const CENTRAL_SIG: u32 = 0x0201_4b50;
const EOCD_SIG: u32 = 0x0605_4b50;
const EOCD64_SIG: u32 = 0x0606_4b50;
const EOCD64_LOC_SIG: u32 = 0x0706_4b50;
/// Name of an entry: `aa/` + 64 hex characters.
const NAME_LEN: usize = 67;
/// Files up to this size are read only once (checksum and writing from the buffer).
const BUFFER_LIMIT: u64 = 64 * 1024 * 1024;
/// DOS date 1980-01-01: fixed time, so the same content gives the same ZIP.
const DOS_DATE: u16 = 0x0021;
const DOS_TIME: u16 = 0;
/// Limit of FAT32 and of ZIP without ZIP64.
pub const FOUR_GB: u64 = 0xFFFF_FFFF;

/// Message after a cancellation from outside.
pub const CANCELLED: &str = "Cancelled";

/// `case.media` → `case.media.zip`.
pub fn zip_path(store: &Path) -> PathBuf {
    with_suffix(store, ".zip")
}

/// `case.media` → `case.media.idx`.
pub fn index_path(store: &Path) -> PathBuf {
    with_suffix(store, ".idx")
}

fn sha_bytes(sha: &str) -> Option<[u8; 32]> {
    if sha.len() != 64
        || !sha
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&sha[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

fn entry_name(sha: &str) -> String {
    format!("{}/{sha}", &sha[..2])
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

// ---------------------------------------------------------------------------------------------
// Reading

/// Reading at an offset without a shared file position (in parallel from several threads).
fn read_at(f: &File, buf: &mut [u8], mut off: u64) -> io::Result<()> {
    let mut done = 0;
    while done < buf.len() {
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::read_at(f, &mut buf[done..], off)?;
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_read(f, &mut buf[done..], off)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        done += n;
        off += n as u64;
    }
    Ok(())
}

// Outside of `b`: 0 (never a panic on broken data).
fn u16_at(b: &[u8], i: usize) -> u16 {
    b.get(i..i.saturating_add(2))
        .and_then(|x| x.try_into().ok())
        .map(u16::from_le_bytes)
        .unwrap_or(0)
}
fn u32_at(b: &[u8], i: usize) -> u32 {
    b.get(i..i.saturating_add(4))
        .and_then(|x| x.try_into().ok())
        .map(u32::from_le_bytes)
        .unwrap_or(0)
}
fn u64_at(b: &[u8], i: usize) -> u64 {
    b.get(i..i.saturating_add(8))
        .and_then(|x| x.try_into().ok())
        .map(u64::from_le_bytes)
        .unwrap_or(0)
}

enum Index {
    /// Index file: binary search directly in the file.
    File { file: File, count: u64 },
    /// From the central directory of the ZIP (index missing or not matching).
    Map(HashMap<[u8; 32], (u64, u64)>),
}

/// A media store as ZIP; the index is opened on first access.
pub struct ZipStore {
    zip_path: PathBuf,
    idx_path: PathBuf,
    zip: OnceLock<Option<File>>,
    index: OnceLock<Result<Index, String>>,
}

impl std::fmt::Debug for ZipStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ZipStore")
            .field("zip", &self.zip_path)
            .finish_non_exhaustive()
    }
}

impl ZipStore {
    /// `store` is the path of the store without extension (`…/case.media`).
    pub fn new(store: &Path) -> Self {
        ZipStore {
            zip_path: zip_path(store),
            idx_path: index_path(store),
            zip: OnceLock::new(),
            index: OnceLock::new(),
        }
    }

    pub fn path(&self) -> &Path {
        &self.zip_path
    }

    pub fn exists(&self) -> bool {
        self.zip_path.is_file()
    }

    fn zip(&self) -> Option<&File> {
        self.zip
            .get_or_init(|| File::open(&self.zip_path).ok())
            .as_ref()
    }

    fn index(&self) -> Result<&Index, String> {
        self.index
            .get_or_init(|| {
                let zip_len = std::fs::metadata(&self.zip_path)
                    .map_err(|e| format!("{}: {e}", self.zip_path.display()))?
                    .len();
                match open_index(&self.idx_path, zip_len) {
                    Some(i) => Ok(i),
                    // Without a readable central directory (ZIP truncated or end destroyed): walk the
                    // local headers from the front, as far as they are readable.
                    None => match central_directory(&self.zip_path) {
                        Ok(m) => Ok(Index::Map(m)),
                        Err(e) => match scan_local_headers(&self.zip_path, zip_len) {
                            Some(m) if !m.is_empty() => Ok(Index::Map(m)),
                            _ => Err(e),
                        },
                    },
                }
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    /// Error when opening index or central directory, if there was one.
    pub fn error(&self) -> Option<String> {
        self.index().err()
    }

    /// Location of a medium: offset of the data in the ZIP and size.
    pub fn locate(&self, sha: &str) -> Option<(u64, u64)> {
        let key = sha_bytes(sha)?;
        let (header, data, size) = match self.index().ok()? {
            Index::File { file, count } => {
                let (header, size) = lookup(file, *count, &key)?;
                (header, check_local_header(self.zip()?, header, sha)?, size)
            }
            // From the central directory: name already checked there (also in a subfolder).
            Index::Map(m) => {
                let (header, size) = *m.get(&key)?;
                (header, data_offset_any(self.zip()?, header)?, size)
            }
        };
        if !local_size_matches(self.zip()?, header, size) {
            return None;
        }
        // Only media that lie entirely in the ZIP (truncated ZIP, wrong index).
        let zip_len = self.zip()?.metadata().ok()?.len();
        (data.checked_add(size)? <= zip_len).then_some((data, size))
    }

    /// All media (SHA-256) in the ZIP, ascending.
    pub fn list(&self) -> Result<Vec<String>, String> {
        match self.index()? {
            Index::File { file, count } => {
                let mut out = Vec::with_capacity(*count as usize);
                let mut buf = vec![0u8; (IDX_RECORD as usize) * 4096];
                let mut i = 0u64;
                while i < *count {
                    let n = (count - i).min(4096);
                    let b = &mut buf[..(n * IDX_RECORD) as usize];
                    read_at(file, b, IDX_HEADER + i * IDX_RECORD).map_err(|e| e.to_string())?;
                    for r in b.as_chunks::<{ IDX_RECORD as usize }>().0 {
                        out.push(hex(&r[..32]));
                    }
                    i += n;
                }
                Ok(out)
            }
            Index::Map(m) => {
                let mut v: Vec<String> = m.keys().map(|k| hex(k)).collect();
                v.sort();
                Ok(v)
            }
        }
    }

    /// Number of media according to the index.
    pub fn len(&self) -> u64 {
        match self.index() {
            Ok(Index::File { count, .. }) => *count,
            Ok(Index::Map(m)) => m.len() as u64,
            Err(_) => 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn open_index(path: &Path, zip_len: u64) -> Option<Index> {
    let file = File::open(path).ok()?;
    let mut h = [0u8; IDX_HEADER as usize];
    read_at(&file, &mut h, 0).ok()?;
    if &h[..8] != IDX_MAGIC || u32_at(&h, 8) != IDX_VERSION {
        return None;
    }
    let count = u64_at(&h, 16);
    if u64_at(&h, 24) != zip_len {
        return None;
    }
    let len = file.metadata().ok()?.len();
    if len != IDX_HEADER + count.checked_mul(IDX_RECORD)? {
        return None;
    }
    Some(Index::File { file, count })
}

fn lookup(file: &File, count: u64, key: &[u8; 32]) -> Option<(u64, u64)> {
    let (mut lo, mut hi) = (0u64, count);
    let mut r = [0u8; IDX_RECORD as usize];
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        read_at(file, &mut r, IDX_HEADER + mid * IDX_RECORD).ok()?;
        match r[..32].cmp(&key[..]) {
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
            std::cmp::Ordering::Equal => return Some((u64_at(&r, 32), u64_at(&r, 40))),
        }
    }
    None
}

/// Checks the local header (signature, "stored", name) and returns the offset of the data.
fn check_local_header(zip: &File, off: u64, sha: &str) -> Option<u64> {
    let mut h = [0u8; 30 + NAME_LEN];
    read_at(zip, &mut h, off).ok()?;
    let name_len = u16_at(&h, 26) as usize;
    if u32_at(&h, 0) != LOCAL_SIG
        || u16_at(&h, 8) != 0
        || u16_at(&h, 6) & 1 != 0
        || name_len != NAME_LEN
        || h[30..] != *entry_name(sha).as_bytes()
    {
        return None;
    }
    Some(off + 30 + name_len as u64 + u16_at(&h, 28) as u64)
}

/// Does the size in the local header at `off` match `size`? Unknown (data descriptor)
/// counts as matching. Protects against an index/central directory with a destroyed size.
fn local_size_matches(zip: &File, off: u64, size: u64) -> bool {
    let mut h = [0u8; 30];
    if read_at(zip, &mut h, off).is_err() {
        return false;
    }
    if u16_at(&h, 6) & (1 << 3) != 0 {
        return true;
    }
    let s32 = u32_at(&h, 18);
    if s32 != 0xFFFF_FFFF {
        return u64::from(s32) == size;
    }
    let name_len = u64::from(u16_at(&h, 26));
    let mut extra = vec![0u8; usize::from(u16_at(&h, 28))];
    if read_at(zip, &mut extra, off + 30 + name_len).is_err() {
        return false;
    }
    let mut i = 0usize;
    while i + 4 <= extra.len() {
        let len = u16_at(&extra, i + 2) as usize;
        if u16_at(&extra, i) == 1
            && let Some(b) = extra.get(i + 4..i + 4 + len)
            && b.len() >= 16
        {
            return u64_at(b, 8) == size;
        }
        i += 4 + len;
    }
    false
}

/// Read the central directory (fallback without a matching index): only uncompressed entries
/// `<aa>/<sha256>` (also in a subfolder, e.g. `case.media/aa/…`).
fn central_directory(path: &Path) -> Result<HashMap<[u8; 32], (u64, u64)>, String> {
    let f = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut z = zip::ZipArchive::new(io::BufReader::new(f))
        .map_err(|e| format!("{}: not a readable ZIP ({e})", path.display()))?;
    let mut map = HashMap::new();
    for i in 0..z.len() {
        let Ok(e) = z.by_index_raw(i) else { continue };
        if e.compression() != zip::CompressionMethod::Stored || e.encrypted() {
            continue;
        }
        let Ok(name) = e.name() else { continue };
        let mut parts = name.rsplit('/');
        let (Some(sha), Some(aa)) = (parts.next(), parts.next()) else {
            continue;
        };
        if sha.get(..2) != Some(aa) {
            continue;
        }
        if let Some(k) = sha_bytes(sha) {
            map.insert(k, (e.header_start(), e.size()));
        }
    }
    Ok(map)
}

/// Local headers from the front (ZIP without a readable central directory): only "stored", without
/// data descriptor, name `…/<aa>/<sha256>`; ends at the first unreadable location. Every step
/// advances at least 30 bytes, so the loop terminates.
fn scan_local_headers(path: &Path, zip_len: u64) -> Option<HashMap<[u8; 32], (u64, u64)>> {
    let f = File::open(path).ok()?;
    let mut map = HashMap::new();
    let mut off = 0u64;
    let mut h = [0u8; 30];
    while off.checked_add(30)? <= zip_len {
        if read_at(&f, &mut h, off).is_err() || u32_at(&h, 0) != LOCAL_SIG {
            break;
        }
        let flags = u16_at(&h, 6);
        let method = u16_at(&h, 8);
        let name_len = u64::from(u16_at(&h, 26));
        let extra_len = u64::from(u16_at(&h, 28));
        if flags & (1 << 3) != 0 {
            // Size is only behind the data: cannot walk further.
            break;
        }
        let mut size = u64::from(u32_at(&h, 18));
        let mut name = vec![0u8; name_len as usize];
        if read_at(&f, &mut name, off + 30).is_err() {
            break;
        }
        if size == 0xFFFF_FFFF {
            // ZIP64: size in extra field 0x0001 (first uncompressed, then compressed).
            let mut extra = vec![0u8; extra_len as usize];
            if read_at(&f, &mut extra, off + 30 + name_len).is_err() {
                break;
            }
            let mut i = 0usize;
            let mut found = None;
            while i + 4 <= extra.len() {
                let id = u16_at(&extra, i);
                let len = u16_at(&extra, i + 2) as usize;
                let body = extra.get(i + 4..i + 4 + len);
                if id == 1
                    && let Some(b) = body
                    && b.len() >= 16
                {
                    found = Some(u64_at(b, 8));
                }
                i += 4 + len;
            }
            match found {
                Some(v) => size = v,
                None => break,
            }
        }
        let data = off + 30 + name_len + extra_len;
        let Some(end) = data.checked_add(size).filter(|e| *e <= zip_len) else {
            break;
        };
        if method == 0
            && flags & 1 == 0
            && let Ok(name) = std::str::from_utf8(&name)
        {
            let mut parts = name.rsplit('/');
            if let (Some(sha), Some(aa)) = (parts.next(), parts.next())
                && sha.get(..2) == Some(aa)
                && let Some(k) = sha_bytes(sha)
            {
                map.insert(k, (off, size));
            }
        }
        off = end;
    }
    Some(map)
}

/// Result of [`scan_resume`].
struct ResumeScan {
    /// Complete entries whose data matches name (SHA-256) and CRC-32, and entries the index or
    /// central directory lists although they are damaged.
    entries: Vec<Entry>,
    /// End of the last kept entry: everything behind it is cut off.
    end: u64,
    /// SHA-256 over the bytes `0..end`.
    sha: Sha256,
}

impl ResumeScan {
    fn damaged(&self) -> bool {
        self.entries.iter().any(|e| e.damaged)
    }
}

fn foreign(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!(
            "{}: not a media ZIP written by FLOW, not continued",
            path.display()
        ),
    )
}

/// Entries of the central directory of a finished ZIP. `None` without a complete one that belongs
/// to this file from its first byte on (killed pack; a torn tail may end with a medium that is a
/// ZIP itself). An error if it lists anything this writer never produces.
fn listed_in_directory(f: &File, len: u64, path: &Path) -> io::Result<Option<Vec<Entry>>> {
    let Some(eocd) = len.checked_sub(22) else {
        return Ok(None);
    };
    let mut h = [0u8; 22];
    read_at(f, &mut h, eocd)?;
    if u32_at(&h, 0) != EOCD_SIG || u16_at(&h, 20) != 0 {
        return Ok(None);
    }
    let mut size = u64::from(u32_at(&h, 12));
    let mut start = u64::from(u32_at(&h, 16));
    let mut end = eocd;
    if (size == FOUR_GB || start == FOUR_GB || u16_at(&h, 10) == 0xFFFF)
        && let Some(loc) = eocd.checked_sub(20)
    {
        let mut l = [0u8; 20];
        read_at(f, &mut l, loc)?;
        let at = u64_at(&l, 8);
        if u32_at(&l, 0) == EOCD64_LOC_SIG && at.checked_add(56).is_some_and(|e| e <= loc) {
            let mut e = [0u8; 56];
            read_at(f, &mut e, at)?;
            if u32_at(&e, 0) == EOCD64_SIG {
                (size, start, end) = (u64_at(&e, 40), u64_at(&e, 48), at);
            }
        }
    }
    if start.checked_add(size) != Some(end) {
        return Ok(None);
    }
    let mut cd = vec![0u8; size as usize];
    read_at(f, &mut cd, start)?;
    let mut out = vec![];
    let mut i = 0usize;
    while i < cd.len() {
        let Some(c) = cd.get(i..i + 46).filter(|c| u32_at(c, 0) == CENTRAL_SIG) else {
            // Damaged directory: what was read so far still counts.
            break;
        };
        let (nl, xl) = (u16_at(c, 28) as usize, u16_at(c, 30) as usize);
        let next = i + 46 + nl + xl + u16_at(c, 32) as usize;
        let Some(ne) = cd.get(i + 46..i + 46 + nl + xl) else {
            break;
        };
        let (name, extra) = ne.split_at(nl);
        let Some(key) = entry_key(name).filter(|_| u16_at(c, 8) & 1 == 0 && u16_at(c, 10) == 0)
        else {
            return Err(foreign(path));
        };
        let (mut esize, mut header) = (u64::from(u32_at(c, 24)), u64::from(u32_at(c, 42)));
        let mut k = 0usize;
        while k + 4 <= extra.len() {
            let l = u16_at(extra, k + 2) as usize;
            if u16_at(extra, k) == 1 {
                // Only the values that do not fit into 32 bits, in this order.
                let mut p = k + 4;
                if esize == FOUR_GB {
                    esize = u64_at(extra, p);
                    p += 8;
                }
                if u32_at(c, 20) == u32::MAX {
                    p += 8;
                }
                if header == FOUR_GB {
                    header = u64_at(extra, p);
                }
            }
            k += 4 + l;
        }
        out.push(Entry {
            key,
            header,
            size: esize,
            crc: u32_at(c, 16),
            damaged: true,
        });
        i = next;
    }
    Ok(Some(out))
}

/// Entries of the index file, whatever ZIP size it names (an interrupted [`MediaZipWriter::resume`]
/// of a damaged ZIP keeps the index of the ZIP before). With another size it only counts if one of
/// its entries is where it says: otherwise it belongs to another ZIP.
fn listed_in_index(idx: &Path, f: &File, len: u64) -> Vec<Entry> {
    let read = || -> Option<(u64, Vec<Entry>)> {
        let b = std::fs::read(idx).ok()?;
        let (h, rows) = b.split_at_checked(IDX_HEADER as usize)?;
        if &h[..8] != IDX_MAGIC || u32_at(h, 8) != IDX_VERSION {
            return None;
        }
        let (rows, rest) = rows.as_chunks::<{ IDX_RECORD as usize }>();
        if rows.len() as u64 != u64_at(h, 16) || !rest.is_empty() {
            return None;
        }
        let list = rows
            .iter()
            .map(|r| {
                let mut key = [0u8; 32];
                key.copy_from_slice(&r[..32]);
                Entry {
                    key,
                    header: u64_at(r, 32),
                    size: u64_at(r, 40),
                    crc: 0,
                    damaged: true,
                }
            })
            .collect();
        Some((u64_at(h, 24), list))
    };
    match read() {
        Some((zip_len, list))
            if zip_len == len
                || list
                    .iter()
                    .any(|e| check_local_header(f, e.header, &hex(&e.key)).is_some()) =>
        {
            list
        }
        _ => vec![],
    }
}

/// SHA-256 of an entry name as this writer writes it (`<aa>/<sha256>`).
fn entry_key(name: &[u8]) -> Option<[u8; 32]> {
    let n = std::str::from_utf8(name).ok()?;
    sha_bytes(n.get(3..)?).filter(|_| entry_name(&n[3..]) == n)
}

/// A local header read by [`local_entry`].
enum Local {
    /// Key, CRC-32, offset and size of the data, which lies entirely in the file.
    Entry([u8; 32], u32, u64, u64),
    /// No entry starts here, or it is torn; with the signature found.
    End(u32),
    /// An entry this writer never produces.
    Foreign,
}

fn local_entry(f: &File, off: u64, len: u64) -> io::Result<Local> {
    let mut h = [0u8; 30];
    if off.saturating_add(30) > len {
        return Ok(Local::End(0));
    }
    read_at(f, &mut h, off)?;
    let sig = u32_at(&h, 0);
    if sig != LOCAL_SIG {
        return Ok(Local::End(sig));
    }
    let name_len = usize::from(u16_at(&h, 26));
    let mut ne = vec![0u8; name_len + usize::from(u16_at(&h, 28))];
    let data = off + 30 + ne.len() as u64;
    if data > len {
        return Ok(Local::End(sig));
    }
    read_at(f, &mut ne, off + 30)?;
    let (name, extra) = ne.split_at(name_len);
    let Some(key) = entry_key(name) else {
        return Ok(Local::Foreign);
    };
    if u16_at(&h, 6) & ((1 << 3) | 1) != 0 || u16_at(&h, 8) != 0 {
        return Ok(Local::Foreign);
    }
    let mut size = u64::from(u32_at(&h, 18));
    if size == FOUR_GB {
        let mut i = 0usize;
        let mut found = None;
        while i + 4 <= extra.len() {
            let l = u16_at(extra, i + 2) as usize;
            if u16_at(extra, i) == 1
                && let Some(b) = extra.get(i + 4..i + 4 + l)
                && b.len() >= 16
            {
                found = Some(u64_at(b, 8));
            }
            i += 4 + l;
        }
        let Some(v) = found else {
            return Ok(Local::Foreign);
        };
        size = v;
    }
    Ok(match data.checked_add(size) {
        Some(end) if end <= len => Local::Entry(key, u32_at(&h, 14), data, size),
        _ => Local::End(sig),
    })
}

/// Walks the local headers of a ZIP written by [`MediaZipWriter`] from the front, in one
/// sequential pass. Stops at the central directory, at a torn tail or at the end, but never
/// before the last entry that the index or the central directory lists: a damaged header would
/// otherwise cut off every medium behind it. A listed entry whose header or data is damaged stays
/// listed, so that the verification of the media store still reports it; one that nothing lists
/// stays as dead bytes (its source, if still there, is packed again). Anything this writer never
/// produces is an error.
fn scan_resume(f: &File, path: &Path, idx: &Path) -> io::Result<ResumeScan> {
    let len = f.metadata()?.len();
    // Headers over a handle of their own: under Windows reading at an offset moves the position
    // of the file, and the data is read sequentially through `f`.
    let heads = &File::open(path)?;
    let mut listed: std::collections::BTreeMap<u64, Entry> = listed_in_index(idx, heads, len)
        .into_iter()
        .map(|e| (e.header, e))
        .collect();
    // The central directory wins: it has the CRC-32 too.
    listed.extend(
        listed_in_directory(heads, len, path)?
            .into_iter()
            .flatten()
            .map(|e| (e.header, e)),
    );
    if listed.values().any(|e| {
        e.header
            .saturating_add(30 + NAME_LEN as u64)
            .saturating_add(e.size)
            > len
    }) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{}: shorter than its index says, not continued",
                path.display()
            ),
        ));
    }
    let mut r = io::BufReader::with_capacity(1 << 20, f);
    io::Seek::seek(&mut r, io::SeekFrom::Start(0))?;
    let mut sha = Sha256::new();
    let mut entries: Vec<Entry> = vec![];
    let mut seen = std::collections::HashSet::new();
    let mut off = 0u64;
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let known = listed.remove(&off);
        let next = listed.range(off..).next().map(|(o, _)| *o);
        // The entry here, as far as its header agrees with the listing.
        let here = match local_entry(heads, off, len)? {
            Local::Entry(key, crc, data, size)
                if known
                    .as_ref()
                    .is_none_or(|k| k.key == key && k.size == size)
                    && next.is_none_or(|n| data + size <= n) =>
            {
                Some((key, crc, data, size))
            }
            Local::Foreign if known.is_none() && next.is_none() => return Err(foreign(path)),
            Local::End(sig)
                if off == 0
                    && known.is_none()
                    && next.is_none()
                    && len >= 30
                    && ![LOCAL_SIG, CENTRAL_SIG, EOCD_SIG].contains(&sig) =>
            {
                return Err(foreign(path));
            }
            _ => None,
        };
        // Where the next entry starts: behind this one, or where the listing says.
        let end = match (&here, &known, next) {
            (Some((_, _, data, size)), _, _) => data + size,
            (None, _, Some(n)) => n,
            (None, Some(k), None) => {
                let zip64 = if k.size >= FOUR_GB { 20 } else { 0 };
                (off + 30 + NAME_LEN as u64 + zip64 + k.size).min(len)
            }
            (None, None, None) => break,
        };
        let data = here.as_ref().map_or(end, |(_, _, d, _)| *d);
        let mut esha = Sha256::new();
        let mut crc = crc32fast::Hasher::new();
        let mut at = off;
        while at < end {
            // The header and the data in separate steps.
            let stop = if at < data { data } else { end };
            let want = (stop - at).min(buf.len() as u64) as usize;
            r.read_exact(&mut buf[..want])?;
            sha.update(&buf[..want]);
            if at >= data {
                esha.update(&buf[..want]);
                crc.update(&buf[..want]);
            }
            at += want as u64;
        }
        let crc = crc.finalize();
        let esha = <[u8; 32]>::from(esha.finalize());
        match (here, known) {
            (Some((key, hcrc, _, size)), _) if esha == key && crc == hcrc => {
                if seen.insert(key) {
                    entries.push(Entry {
                        key,
                        header: off,
                        size,
                        crc,
                        damaged: false,
                    });
                }
            }
            (_, Some(k)) => entries.push(k),
            _ => {}
        }
        off = end;
    }
    // Once per medium: an intact copy, otherwise the first damaged one.
    let mut kept = std::collections::HashSet::new();
    entries.retain(|e| !e.damaged || (!seen.contains(&e.key) && kept.insert(e.key)));
    Ok(ResumeScan {
        entries,
        end: off,
        sha,
    })
}

/// Offset of the data after a local header (any name).
fn data_offset_any(zip: &File, off: u64) -> Option<u64> {
    let mut h = [0u8; 30];
    read_at(zip, &mut h, off).ok()?;
    if u32_at(&h, 0) != LOCAL_SIG || u16_at(&h, 8) != 0 || u16_at(&h, 6) & 1 != 0 {
        return None;
    }
    Some(off + 30 + u16_at(&h, 26) as u64 + u16_at(&h, 28) as u64)
}

// ---------------------------------------------------------------------------------------------
// Writing

/// Writes through and counts position and SHA-256 of the whole file.
struct Counting {
    inner: BufWriter<File>,
    pos: u64,
    sha: Sha256,
}

impl Write for Counting {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.sha.update(&buf[..n]);
        self.pos += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

struct Entry {
    key: [u8; 32],
    header: u64,
    size: u64,
    crc: u32,
    /// Listed in the ZIP that is continued, but its header or data is damaged.
    damaged: bool,
}

/// Result of [`MediaZipWriter::finish`].
#[derive(Debug, Clone)]
pub struct ZipSummary {
    pub entries: u64,
    pub zip: PathBuf,
    pub zip_bytes: u64,
    pub zip_sha256: String,
    pub index: PathBuf,
    pub index_bytes: u64,
    pub index_sha256: String,
}

/// Result of [`MediaZipWriter::add_file`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Added {
    Added(u64),
    /// Already in the ZIP (same SHA-256); nothing written.
    Duplicate,
    /// Content does not match the SHA-256; nothing written.
    Mismatch,
}

/// Writes `case.media.zip` and `case.media.idx` in one pass, without seeking back:
/// SHA-256 and size of the ZIP are settled afterwards without reading it again.
pub struct MediaZipWriter {
    out: Counting,
    zip_path: PathBuf,
    idx_path: PathBuf,
    entries: Vec<Entry>,
    /// Intact media in the ZIP.
    seen: std::collections::HashSet<[u8; 32]>,
    /// Media listed as damaged ([`Entry::damaged`]).
    damaged: std::collections::HashSet<[u8; 32]>,
}

impl MediaZipWriter {
    /// Creates `<store>.zip` anew (an existing file is an error).
    pub fn create(store: &Path) -> io::Result<Self> {
        let zip_path = zip_path(store);
        let f = File::options()
            .write(true)
            .create_new(true)
            .open(&zip_path)?;
        // An index without a ZIP is a leftover (ZIP deleted by hand, cancelled run): remove it,
        // otherwise `finish` would fail only at the very end, after all media have been written.
        let idx_path = index_path(store);
        if let Err(e) = remove_index(&idx_path) {
            drop(f);
            let _ = std::fs::remove_file(&zip_path);
            return Err(e);
        }
        Ok(MediaZipWriter {
            out: Counting {
                inner: BufWriter::with_capacity(1 << 20, f),
                pos: 0,
                sha: Sha256::new(),
            },
            zip_path,
            idx_path,
            entries: vec![],
            seen: Default::default(),
            damaged: Default::default(),
        })
    }

    /// Continues an existing `<store>.zip` written by this writer (killed pack, or a packed
    /// case whose folder received media later): every complete entry is re-hashed and kept,
    /// the tail after the last complete entry (half-written entry or the old central
    /// directory) is cut off, and new media are appended behind it. A ZIP with entries this
    /// writer never produces (compressed, other names, data descriptors) is left untouched
    /// and is an error, so a foreign archive is never truncated. Nothing is cut off that the
    /// index or the central directory lists; damaged entries stay listed until an intact copy is
    /// added ([`scan_resume`]).
    pub fn resume(store: &Path) -> io::Result<Self> {
        let zip_path = zip_path(store);
        let f = File::options().read(true).write(true).open(&zip_path)?;
        let idx_path = index_path(store);
        let scan = scan_resume(&f, &zip_path, &idx_path)?;
        if scan.damaged() {
            // Only a listing leads past the damaged entries. The central directory is cut off now,
            // so the listing must be in the index until `finish` writes the new one: a killed
            // process would otherwise leave the media behind the damage unreachable. (Readers
            // ignore it, it names another ZIP size.)
            let new = with_suffix(&idx_path, ".new");
            write_index(&new, &scan.entries, f.metadata()?.len())?;
            std::fs::rename(&new, &idx_path)?;
        } else {
            // The index describes the old ZIP: remove it before the ZIP changes.
            remove_index(&idx_path)?;
        }
        f.set_len(scan.end)?;
        let mut f = f;
        io::Seek::seek(&mut f, io::SeekFrom::Start(scan.end))?;
        let keys = |damaged: bool| {
            let of = scan.entries.iter().filter(|e| e.damaged == damaged);
            of.map(|e| e.key).collect()
        };
        let (seen, damaged) = (keys(false), keys(true));
        Ok(MediaZipWriter {
            out: Counting {
                inner: BufWriter::with_capacity(1 << 20, f),
                pos: scan.end,
                sha: scan.sha,
            },
            zip_path,
            idx_path,
            entries: scan.entries,
            seen,
            damaged,
        })
    }

    pub fn zip_path(&self) -> &Path {
        &self.zip_path
    }

    /// Number of media added.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Discards the unfinished ZIP (e.g. without a single medium).
    pub fn discard(self) -> io::Result<()> {
        let path = self.zip_path.clone();
        drop(self);
        std::fs::remove_file(path)
    }

    /// Everything written so far to the disk.
    fn sync(&mut self) -> io::Result<()> {
        self.out.flush()?;
        self.out.inner.get_ref().sync_data()?;
        #[cfg(test)]
        tests::SYNCED.set(self.out.pos);
        Ok(())
    }

    /// Bytes written so far.
    pub fn position(&self) -> u64 {
        self.out.pos
    }

    /// Adds a file after its SHA-256 has been checked (see [`MediaZipWriter::add`]).
    pub fn add_file(
        &mut self,
        src: &Path,
        sha: &str,
        cancel: Option<&AtomicBool>,
    ) -> io::Result<Added> {
        let len = std::fs::metadata(src)?.len();
        self.add(
            &MediaLoc {
                file: src.to_path_buf(),
                offset: 0,
                len,
            },
            sha,
            cancel,
        )
    }

    /// Adds a medium (file or range in another ZIP) after its SHA-256 has been
    /// checked. Up to 64 MB it is read once; larger ones twice, because the SHA-256 check and
    /// CRC-32 must be settled before the data.
    pub fn add(
        &mut self,
        src_loc: &MediaLoc,
        sha: &str,
        cancel: Option<&AtomicBool>,
    ) -> io::Result<Added> {
        let src = src_loc.file.as_path();
        let key = sha_bytes(sha)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid SHA-256"))?;
        if self.seen.contains(&key) {
            return Ok(Added::Duplicate);
        }
        let mut f = src_loc.open()?;
        let size = src_loc.len;
        let mut buffer = (size <= BUFFER_LIMIT).then(|| Vec::with_capacity(size as usize));
        let (got, crc, n) = digest(&mut f, buffer.as_mut(), cancel)?;
        if n != size || got != key {
            return Ok(Added::Mismatch);
        }
        let header = self.out.pos;
        self.local_header(sha, size, crc)?;
        match buffer {
            Some(b) => self.out.write_all(&b)?,
            None => {
                let mut f = src_loc.open()?;
                let mut sha2 = Sha256::new();
                let mut buf = vec![0u8; 1 << 20];
                let mut left = size;
                while left > 0 {
                    check_cancel(cancel)?;
                    let want = left.min(buf.len() as u64) as usize;
                    let k = f.read(&mut buf[..want])?;
                    if k == 0 {
                        return Err(changed(src));
                    }
                    sha2.update(&buf[..k]);
                    self.out.write_all(&buf[..k])?;
                    left -= k as u64;
                }
                if <[u8; 32]>::from(sha2.finalize()) != key {
                    return Err(changed(src));
                }
            }
        }
        self.seen.insert(key);
        self.entries.push(Entry {
            key,
            header,
            size,
            crc,
            damaged: false,
        });
        // The intact copy replaces a damaged one in the listing.
        if self.damaged.remove(&key) {
            self.entries.retain(|e| !(e.damaged && e.key == key));
        }
        Ok(Added::Added(size))
    }

    fn local_header(&mut self, sha: &str, size: u64, crc: u32) -> io::Result<()> {
        let zip64 = size >= FOUR_GB;
        let mut h = Vec::with_capacity(30 + NAME_LEN + 20);
        h.extend_from_slice(&LOCAL_SIG.to_le_bytes());
        h.extend_from_slice(&(if zip64 { 45u16 } else { 20 }).to_le_bytes());
        h.extend_from_slice(&0u16.to_le_bytes()); // Flags
        h.extend_from_slice(&0u16.to_le_bytes()); // stored
        h.extend_from_slice(&DOS_TIME.to_le_bytes());
        h.extend_from_slice(&DOS_DATE.to_le_bytes());
        h.extend_from_slice(&crc.to_le_bytes());
        let s32 = if zip64 { FOUR_GB as u32 } else { size as u32 };
        h.extend_from_slice(&s32.to_le_bytes());
        h.extend_from_slice(&s32.to_le_bytes());
        h.extend_from_slice(&(NAME_LEN as u16).to_le_bytes());
        h.extend_from_slice(&(if zip64 { 20u16 } else { 0 }).to_le_bytes());
        h.extend_from_slice(entry_name(sha).as_bytes());
        if zip64 {
            h.extend_from_slice(&1u16.to_le_bytes());
            h.extend_from_slice(&16u16.to_le_bytes());
            h.extend_from_slice(&size.to_le_bytes());
            h.extend_from_slice(&size.to_le_bytes());
        }
        self.out.write_all(&h)
    }

    /// Write central directory and end, then the index; both files to disk.
    pub fn finish(mut self) -> io::Result<ZipSummary> {
        let cd_start = self.out.pos;
        let entries = std::mem::take(&mut self.entries);
        for e in &entries {
            let name = entry_name(&hex(&e.key));
            let big_size = e.size >= FOUR_GB;
            let big_off = e.header >= FOUR_GB;
            let mut extra = vec![];
            if big_size || big_off {
                let mut d = vec![];
                if big_size {
                    d.extend_from_slice(&e.size.to_le_bytes());
                    d.extend_from_slice(&e.size.to_le_bytes());
                }
                if big_off {
                    d.extend_from_slice(&e.header.to_le_bytes());
                }
                extra.extend_from_slice(&1u16.to_le_bytes());
                extra.extend_from_slice(&(d.len() as u16).to_le_bytes());
                extra.extend_from_slice(&d);
            }
            let ver: u16 = if extra.is_empty() { 20 } else { 45 };
            let s32 = if big_size {
                FOUR_GB as u32
            } else {
                e.size as u32
            };
            let o32 = if big_off {
                FOUR_GB as u32
            } else {
                e.header as u32
            };
            let mut h = Vec::with_capacity(46 + NAME_LEN + extra.len());
            h.extend_from_slice(&CENTRAL_SIG.to_le_bytes());
            h.extend_from_slice(&ver.to_le_bytes()); // made by
            h.extend_from_slice(&ver.to_le_bytes()); // needed to extract
            h.extend_from_slice(&0u16.to_le_bytes());
            h.extend_from_slice(&0u16.to_le_bytes());
            h.extend_from_slice(&DOS_TIME.to_le_bytes());
            h.extend_from_slice(&DOS_DATE.to_le_bytes());
            h.extend_from_slice(&e.crc.to_le_bytes());
            h.extend_from_slice(&s32.to_le_bytes());
            h.extend_from_slice(&s32.to_le_bytes());
            h.extend_from_slice(&(NAME_LEN as u16).to_le_bytes());
            h.extend_from_slice(&(extra.len() as u16).to_le_bytes());
            h.extend_from_slice(&0u16.to_le_bytes()); // Kommentar
            h.extend_from_slice(&0u16.to_le_bytes()); // Disk
            h.extend_from_slice(&0u16.to_le_bytes()); // internal attributes
            h.extend_from_slice(&0u32.to_le_bytes()); // external attributes
            h.extend_from_slice(&o32.to_le_bytes());
            h.extend_from_slice(name.as_bytes());
            h.extend_from_slice(&extra);
            self.out.write_all(&h)?;
        }
        let cd_size = self.out.pos - cd_start;
        let n = entries.len() as u64;
        if n >= 0xFFFF || cd_start >= FOUR_GB || cd_size >= FOUR_GB {
            let eocd64 = self.out.pos;
            let mut h = Vec::with_capacity(56 + 20);
            h.extend_from_slice(&EOCD64_SIG.to_le_bytes());
            h.extend_from_slice(&44u64.to_le_bytes());
            h.extend_from_slice(&45u16.to_le_bytes());
            h.extend_from_slice(&45u16.to_le_bytes());
            h.extend_from_slice(&0u32.to_le_bytes());
            h.extend_from_slice(&0u32.to_le_bytes());
            h.extend_from_slice(&n.to_le_bytes());
            h.extend_from_slice(&n.to_le_bytes());
            h.extend_from_slice(&cd_size.to_le_bytes());
            h.extend_from_slice(&cd_start.to_le_bytes());
            h.extend_from_slice(&EOCD64_LOC_SIG.to_le_bytes());
            h.extend_from_slice(&0u32.to_le_bytes());
            h.extend_from_slice(&eocd64.to_le_bytes());
            h.extend_from_slice(&1u32.to_le_bytes());
            self.out.write_all(&h)?;
        }
        let mut h = Vec::with_capacity(22);
        h.extend_from_slice(&EOCD_SIG.to_le_bytes());
        h.extend_from_slice(&0u16.to_le_bytes());
        h.extend_from_slice(&0u16.to_le_bytes());
        let n16 = n.min(0xFFFF) as u16;
        h.extend_from_slice(&n16.to_le_bytes());
        h.extend_from_slice(&n16.to_le_bytes());
        h.extend_from_slice(&(cd_size.min(FOUR_GB) as u32).to_le_bytes());
        h.extend_from_slice(&(cd_start.min(FOUR_GB) as u32).to_le_bytes());
        h.extend_from_slice(&0u16.to_le_bytes());
        self.out.write_all(&h)?;
        self.out.flush()?;
        let zip_bytes = self.out.pos;
        let zip_sha256 = hex(&self.out.sha.clone().finalize());
        let Counting { inner, .. } = self.out;
        let f = inner.into_inner().map_err(|e| e.into_error())?;
        f.sync_all()?;
        drop(f);

        // Index (one may still be there from a damaged ZIP that was continued).
        remove_index(&self.idx_path)?;
        let (index_bytes, index_sha256) = write_index(&self.idx_path, &entries, zip_bytes)?;
        Ok(ZipSummary {
            entries: n,
            zip: self.zip_path,
            zip_bytes,
            zip_sha256,
            index: self.idx_path,
            index_bytes,
            index_sha256,
        })
    }
}

fn remove_index(idx: &Path) -> io::Result<()> {
    match std::fs::remove_file(idx) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Writes the index of a ZIP of `zip_bytes` bytes to disk. Returns its size and SHA-256.
fn write_index(path: &Path, entries: &[Entry], zip_bytes: u64) -> io::Result<(u64, String)> {
    let mut sorted: Vec<&Entry> = entries.iter().collect();
    sorted.sort_by_key(|e| e.key);
    let f = File::create(path)?;
    let mut w = Counting {
        inner: BufWriter::with_capacity(1 << 20, f),
        pos: 0,
        sha: Sha256::new(),
    };
    w.write_all(IDX_MAGIC)?;
    w.write_all(&IDX_VERSION.to_le_bytes())?;
    w.write_all(&0u32.to_le_bytes())?;
    w.write_all(&(sorted.len() as u64).to_le_bytes())?;
    w.write_all(&zip_bytes.to_le_bytes())?;
    for e in &sorted {
        w.write_all(&e.key)?;
        w.write_all(&e.header.to_le_bytes())?;
        w.write_all(&e.size.to_le_bytes())?;
    }
    w.flush()?;
    let (bytes, sha) = (w.pos, hex(&w.sha.clone().finalize()));
    let f = w.inner.into_inner().map_err(|e| e.into_error())?;
    f.sync_all()?;
    Ok((bytes, sha))
}

fn check_cancel(cancel: Option<&AtomicBool>) -> io::Result<()> {
    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, CANCELLED));
    }
    Ok(())
}

fn changed(src: &Path) -> io::Error {
    io::Error::other(format!("{} changed while packing", src.display()))
}

/// SHA-256, CRC-32 and length; fills `keep` if given.
fn digest(
    r: &mut impl Read,
    mut keep: Option<&mut Vec<u8>>,
    cancel: Option<&AtomicBool>,
) -> io::Result<([u8; 32], u32, u64)> {
    let mut sha = Sha256::new();
    let mut crc = crc32fast::Hasher::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut n = 0u64;
    loop {
        check_cancel(cancel)?;
        let k = r.read(&mut buf)?;
        if k == 0 {
            break;
        }
        sha.update(&buf[..k]);
        crc.update(&buf[..k]);
        if let Some(v) = keep.as_mut() {
            v.extend_from_slice(&buf[..k]);
        }
        n += k as u64;
    }
    Ok((sha.finalize().into(), crc.finalize(), n))
}

/// Packs a media store folder into `<store>.zip` + `<store>.idx` and then deletes the folder.
/// Every file is re-hashed in the process (one that does not match its name is an error). The
/// files are deleted in batches ([`BATCH`]), each only after its copy in the ZIP is on the disk: a
/// power failure never costs a medium, and space is needed only once plus one batch. An existing
/// `<store>.zip` (killed pack, or media added to a packed case) is continued, see
/// [`MediaZipWriter::resume`].
pub fn pack_dir(
    store: &Path,
    cancel: Option<&AtomicBool>,
    progress: &mut dyn FnMut(u64, u64),
) -> io::Result<ZipSummary> {
    pack_dir_with(store, BATCH, cancel, progress)
}

/// Bytes packed between two syncs of the ZIP: one sync per file would cost minutes with many
/// thousand small media.
const BATCH: u64 = 256 * 1024 * 1024;

fn pack_dir_with(
    store: &Path,
    batch: u64,
    cancel: Option<&AtomicBool>,
    progress: &mut dyn FnMut(u64, u64),
) -> io::Result<ZipSummary> {
    let mut files: Vec<(String, PathBuf)> = vec![];
    for d in std::fs::read_dir(store)? {
        let d = d?;
        if !d.file_type()?.is_dir() {
            continue;
        }
        for f in std::fs::read_dir(d.path())? {
            let f = f?;
            let name = f.file_name().to_string_lossy().into_owned();
            if f.file_type()?.is_file() && sha_bytes(&name).is_some() {
                files.push((name, f.path()));
            }
        }
    }
    files.sort();
    // A ZIP already there is continued: after a killed pack, the media already packed exist
    // only in it (their files were deleted).
    let mut w = if zip_path(store).exists() {
        MediaZipWriter::resume(store)?
    } else {
        MediaZipWriter::create(store)?
    };
    let total = files.len() as u64;
    let mut run = || -> io::Result<()> {
        // Files in the ZIP, but perhaps not on the disk yet.
        let mut packed: Vec<&Path> = vec![];
        let mut synced = w.position();
        for (i, (sha, p)) in files.iter().enumerate() {
            progress(i as u64, total);
            match w.add_file(p, sha, cancel)? {
                Added::Added(_) | Added::Duplicate => {
                    packed.push(p);
                    if w.position() - synced >= batch {
                        w.sync()?;
                        synced = w.position();
                        for p in packed.drain(..) {
                            std::fs::remove_file(p)?;
                        }
                    }
                }
                Added::Mismatch => {
                    return Err(io::Error::other(format!(
                        "{} does not match its SHA-256",
                        p.display()
                    )));
                }
            }
        }
        Ok(())
    };
    if let Err(e) = run() {
        // Files already packed go back into the folder, then the half ZIP is removed. Damaged
        // media cannot go back: then the ZIP is completed with what it has and stays.
        let back = if w.damaged.is_empty() {
            w.restore(store)
        } else {
            w.finish().map(|_| ())
        };
        return Err(match back {
            Ok(()) => e,
            Err(b) => io::Error::other(format!(
                "{e}; writing back to {} failed: {b}",
                store.display()
            )),
        });
    }
    // The remaining files go with the folder, after `finish` has synced the ZIP.
    let s = w.finish()?;
    std::fs::remove_dir_all(store)?;
    Ok(s)
}

impl MediaZipWriter {
    /// After an error: all added media back as files to `<store>/<aa>/<sha>`,
    /// then delete the unfinished ZIP.
    fn restore(mut self, store: &Path) -> io::Result<()> {
        self.out.flush()?;
        let zip = File::open(&self.zip_path)?;
        for e in &self.entries {
            let sha = hex(&e.key);
            let dst = store.join(&sha[..2]).join(&sha);
            if dst.is_file() {
                continue;
            }
            let data = check_local_header(&zip, e.header, &sha)
                .ok_or_else(|| io::Error::other("unfinished ZIP not readable"))?;
            std::fs::create_dir_all(dst.parent().unwrap_or(store))?;
            let mut r = io::Read::take(
                {
                    let mut f = File::open(&self.zip_path)?;
                    io::Seek::seek(&mut f, io::SeekFrom::Start(data))?;
                    f
                },
                e.size,
            );
            // Under a temporary name: a killed restore never leaves a short file under the
            // SHA-256 name (`pack_dir` only picks up names that are a SHA-256).
            let part = with_suffix(&dst, ".part");
            let mut w = File::create(&part)?;
            if io::copy(&mut r, &mut w)? != e.size {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            w.sync_all()?;
            drop(w);
            std::fs::rename(&part, &dst)?;
        }
        drop(zip);
        std::fs::remove_file(&self.zip_path)?;
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    thread_local! {
        /// Position of the last sync of a ZIP on this thread.
        pub(super) static SYNCED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }

    fn sha(d: &[u8]) -> String {
        hex(&Sha256::digest(d))
    }

    fn put(store: &Path, d: &[u8]) -> String {
        let h = sha(d);
        std::fs::create_dir_all(store.join(&h[..2])).unwrap();
        std::fs::write(store.join(&h[..2]).join(&h), d).unwrap();
        h
    }

    /// A file is deleted only once its copy in the ZIP is on the disk.
    #[test]
    fn pack_dir_deletes_only_synced_media() {
        let t = tempfile::tempdir().unwrap();
        let store = t.path().join("case.media");
        let mut all: Vec<String> = (0..20u8).map(|i| put(&store, &[i; 1000])).collect();
        all.sort();
        SYNCED.set(0);
        let mut deleted_early = 0;
        pack_dir_with(&store, 3000, None, &mut |_, _| {
            let gone = all.iter().filter(|h| !store.join(&h[..2]).join(h).exists());
            let gone = gone.count() as u64;
            deleted_early = deleted_early.max(gone);
            assert!(
                gone * (30 + NAME_LEN as u64 + 1000) <= SYNCED.get(),
                "{gone} deleted"
            );
        })
        .unwrap();
        assert!(deleted_early > 0, "deleted in batches, not only at the end");
        let z = ZipStore::new(&store);
        assert!(all.iter().all(|h| z.locate(h).is_some()));
    }

    /// Continuing a ZIP with a damaged header or damaged data in the middle keeps every medium
    /// behind it, and the damaged one stays listed until an intact copy is added. The same if
    /// only the central directory or only the index is left, and after a kill in between.
    #[test]
    fn pack_dir_never_cuts_off_listed_media() {
        let media: Vec<Vec<u8>> = (0..6u8).map(|i| vec![i; 500 + usize::from(i)]).collect();
        let mut sorted: Vec<(String, &Vec<u8>)> = media.iter().map(|d| (sha(d), d)).collect();
        sorted.sort();
        let entry = |i: usize| -> usize { (0..i).map(|k| 30 + NAME_LEN + sorted[k].1.len()).sum() };
        // Signature, size, name and data of the third entry.
        for (what, at) in [
            ("sig", 0),
            ("size", 18),
            ("name", 35),
            ("data", 30 + NAME_LEN + 7),
        ] {
            for left in ["both", "directory", "index", "killed"] {
                let t = tempfile::tempdir().unwrap();
                let store = t.path().join("case.media");
                for d in &media {
                    put(&store, d);
                }
                pack_dir(&store, None, &mut |_, _| {}).unwrap();
                let mut zip = std::fs::read(zip_path(&store)).unwrap();
                zip[entry(2) + at] ^= 0x41;
                match left {
                    "directory" => std::fs::remove_file(index_path(&store)).unwrap(),
                    // The end record destroyed: no central directory.
                    "index" => {
                        let n = zip.len();
                        zip[n - 22] ^= 0xff;
                    }
                    _ => {}
                }
                std::fs::write(zip_path(&store), &zip).unwrap();
                if left == "killed" {
                    // Resumed, then killed before `finish`.
                    drop(MediaZipWriter::resume(&store).unwrap());
                    assert!(std::fs::metadata(zip_path(&store)).unwrap().len() < zip.len() as u64);
                }
                let new = put(&store, b"added later");
                let s = pack_dir(&store, None, &mut |_, _| {}).unwrap();
                assert_eq!(s.entries, 7, "{what} {left}");
                let bytes = std::fs::read(&s.zip).unwrap();
                assert_eq!(sha(&bytes), s.zip_sha256);
                let z = ZipStore::new(&store);
                let list = z.list().unwrap();
                assert!(list.contains(&sorted[2].0), "{what} {left}: still listed");
                for (i, (h, d)) in sorted.iter().enumerate() {
                    if i != 2 {
                        let (o, l) = z.locate(h).unwrap();
                        assert_eq!(&bytes[o as usize..(o + l) as usize], &d[..]);
                    }
                }
                assert!(z.locate(&new).is_some());
                // An intact copy replaces the damaged one.
                put(&store, sorted[2].1);
                assert_eq!(pack_dir(&store, None, &mut |_, _| {}).unwrap().entries, 7);
                let bytes = std::fs::read(zip_path(&store)).unwrap();
                let (o, l) = ZipStore::new(&store).locate(&sorted[2].0).unwrap();
                assert_eq!(&bytes[o as usize..(o + l) as usize], &sorted[2].1[..]);
            }
        }
    }

    /// An error while continuing a damaged ZIP keeps the ZIP: the damaged medium cannot go back
    /// into the folder under its SHA-256.
    #[test]
    fn pack_dir_error_keeps_a_damaged_zip() {
        let t = tempfile::tempdir().unwrap();
        let store = t.path().join("case.media");
        let (a, b) = (put(&store, b"first"), put(&store, b"second"));
        pack_dir(&store, None, &mut |_, _| {}).unwrap();
        let mut zip = std::fs::read(zip_path(&store)).unwrap();
        zip[30 + NAME_LEN] ^= 0xff;
        std::fs::write(zip_path(&store), &zip).unwrap();
        std::fs::create_dir_all(store.join("ff")).unwrap();
        std::fs::write(store.join("ff").join("f".repeat(64)), b"wrong").unwrap();
        assert!(pack_dir(&store, None, &mut |_, _| {}).is_err());
        let list = ZipStore::new(&store).list().unwrap();
        assert!(list.contains(&a) && list.contains(&b), "{list:?}");
    }

    /// A ZIP shorter than its index says (aborted copy) is left alone.
    #[test]
    fn pack_dir_refuses_a_short_zip() {
        let t = tempfile::tempdir().unwrap();
        let store = t.path().join("case.media");
        for i in 0..4u8 {
            put(&store, &[i; 300]);
        }
        pack_dir(&store, None, &mut |_, _| {}).unwrap();
        let zip = std::fs::read(zip_path(&store)).unwrap();
        std::fs::write(zip_path(&store), &zip[..900]).unwrap();
        put(&store, b"later");
        assert!(pack_dir(&store, None, &mut |_, _| {}).is_err());
        assert_eq!(std::fs::read(zip_path(&store)).unwrap(), &zip[..900]);
        assert!(index_path(&store).exists());
    }

    #[test]
    fn write_read_roundtrip() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("src");
        std::fs::create_dir(&src).unwrap();
        let store = t.path().join("case.media");
        let mut w = MediaZipWriter::create(&store).unwrap();
        let mut all = vec![];
        for i in 0..50u32 {
            let d: Vec<u8> = (0..(i * 97)).map(|x| (x * 7 + i) as u8).collect();
            let h = sha(&d);
            let p = src.join(&h);
            std::fs::write(&p, &d).unwrap();
            assert!(matches!(w.add_file(&p, &h, None).unwrap(), Added::Added(_)));
            assert_eq!(w.add_file(&p, &h, None).unwrap(), Added::Duplicate);
            all.push((h, d));
        }
        let bad = src.join("bad");
        std::fs::write(&bad, b"x").unwrap();
        assert_eq!(
            w.add_file(&bad, &"0".repeat(64), None).unwrap(),
            Added::Mismatch
        );
        let s = w.finish().unwrap();
        assert_eq!(s.entries, 50);
        let bytes = std::fs::read(&s.zip).unwrap();
        assert_eq!(sha(&bytes), s.zip_sha256);
        assert_eq!(bytes.len() as u64, s.zip_bytes);

        let z = ZipStore::new(&store);
        assert_eq!(z.len(), 50);
        for (h, d) in &all {
            let (off, len) = z.locate(h).unwrap();
            assert_eq!(&bytes[off as usize..(off + len) as usize], &d[..]);
        }
        assert!(z.locate(&"f".repeat(64)).is_none());
        let mut l: Vec<String> = all.iter().map(|x| x.0.clone()).collect();
        l.sort();
        assert_eq!(z.list().unwrap(), l);

        // Foreign readers: the zip crate reads the same bytes and checks CRC-32.
        let mut a = zip::ZipArchive::new(File::open(&s.zip).unwrap()).unwrap();
        for (h, d) in &all {
            let mut e = a.by_name(&entry_name(h)).unwrap();
            let mut got = vec![];
            e.read_to_end(&mut got).unwrap();
            assert_eq!(&got, d);
        }

        // Without index: central directory as fallback.
        std::fs::remove_file(index_path(&store)).unwrap();
        let z = ZipStore::new(&store);
        for (h, d) in &all {
            let (off, len) = z.locate(h).unwrap();
            assert_eq!(&bytes[off as usize..(off + len) as usize], &d[..]);
        }
    }

    /// Hardening: truncated ZIP, destroyed index, bit errors: no panic, never foreign bytes,
    /// readable media before the cut stay reachable.
    #[test]
    fn damaged_zip_and_index() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("src");
        std::fs::create_dir(&src).unwrap();
        let store = t.path().join("case.media");
        let mut w = MediaZipWriter::create(&store).unwrap();
        let mut all = vec![];
        for i in 0..40u32 {
            let d: Vec<u8> = (0..(i * 301 + 5)).map(|x| (x * 13 + i) as u8).collect();
            let h = sha(&d);
            let p = src.join(&h);
            std::fs::write(&p, &d).unwrap();
            w.add_file(&p, &h, None).unwrap();
            all.push((h, d));
        }
        let s = w.finish().unwrap();
        let zip = std::fs::read(&s.zip).unwrap();
        let idx = std::fs::read(index_path(&store)).unwrap();
        let check = |expect_some_found: bool| {
            let z = ZipStore::new(&store);
            let bytes = std::fs::read(zip_path(&store)).unwrap();
            let mut found = 0;
            for (h, d) in &all {
                if let Some((off, len)) = z.locate(h) {
                    let got = bytes
                        .get(off as usize..(off + len) as usize)
                        .expect("in the ZIP");
                    assert_eq!(got, &d[..], "foreign bytes for {h}");
                    found += 1;
                }
            }
            let _ = z.list();
            if expect_some_found {
                assert!(found > 0);
            }
            found
        };
        // Truncated: index no longer matches, central directory missing → local headers.
        for frac in [1usize, 10, 50, 90, 99] {
            std::fs::write(zip_path(&store), &zip[..zip.len() * frac / 100]).unwrap();
            let n = check(frac >= 50);
            assert!(n < all.len() || frac == 99);
        }
        std::fs::write(zip_path(&store), &zip).unwrap();
        // Index with destroyed offsets/sizes (length stays the same, checks apply per entry).
        let mut bad = idx.clone();
        for r in 0..all.len() {
            let o = IDX_HEADER as usize + r * IDX_RECORD as usize;
            let v = if r % 2 == 0 { u64::MAX } else { 7 };
            bad[o + 32 + (r % 2) * 8..o + 40 + (r % 2) * 8].copy_from_slice(&v.to_le_bytes());
        }
        std::fs::write(index_path(&store), &bad).unwrap();
        check(false);
        // Bit errors in the ZIP and in the index.
        let mut x = 0x2545_F491_4F6C_DD1Du64;
        for _ in 0..20 {
            let mut z2 = zip.clone();
            let mut i2 = idx.clone();
            for _ in 0..16 {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let a = (x % z2.len() as u64) as usize;
                z2[a] ^= 1 << (x % 8);
                let b = ((x >> 20) % i2.len() as u64) as usize;
                i2[b] ^= 1 << ((x >> 8) % 8);
            }
            std::fs::write(zip_path(&store), &z2).unwrap();
            std::fs::write(index_path(&store), &i2).unwrap();
            let z = ZipStore::new(&store);
            for (h, _) in &all {
                if let Some((off, len)) = z.locate(h) {
                    assert!(off + len <= z2.len() as u64);
                }
            }
            let _ = z.list();
        }
        // Index missing, ZIP missing.
        std::fs::remove_file(index_path(&store)).unwrap();
        std::fs::write(zip_path(&store), &zip).unwrap();
        assert_eq!(check(true), all.len());
        std::fs::remove_file(zip_path(&store)).unwrap();
        let z = ZipStore::new(&store);
        assert!(z.locate(&all[0].0).is_none());
        assert!(z.error().is_some());
    }

    #[test]
    fn stale_index_is_ignored() {
        let t = tempfile::tempdir().unwrap();
        let store = t.path().join("case.media");
        let d = b"hallo".to_vec();
        let h = sha(&d);
        let p = t.path().join("f");
        std::fs::write(&p, &d).unwrap();
        let mut w = MediaZipWriter::create(&store).unwrap();
        w.add_file(&p, &h, None).unwrap();
        w.finish().unwrap();
        // Index names a different ZIP size: it is ignored, the central directory applies.
        let mut idx = std::fs::read(index_path(&store)).unwrap();
        idx[24] ^= 1;
        std::fs::write(index_path(&store), &idx).unwrap();
        let z = ZipStore::new(&store);
        assert!(z.locate(&h).is_some());
    }

    /// An index without a ZIP (leftover) must not let packing fail at the end.
    #[test]
    fn leftover_index_without_zip_is_replaced() {
        let t = tempfile::tempdir().unwrap();
        let store = t.path().join("case.media");
        std::fs::write(index_path(&store), b"alt").unwrap();
        let d = b"hallo".to_vec();
        let h = sha(&d);
        let p = t.path().join("f");
        std::fs::write(&p, &d).unwrap();
        let mut w = MediaZipWriter::create(&store).unwrap();
        w.add_file(&p, &h, None).unwrap();
        let s = w.finish().unwrap();
        assert_eq!(s.entries, 1);
        let z = ZipStore::new(&store);
        assert!(z.locate(&h).is_some());
        assert!(z.error().is_none());
    }

    #[test]
    fn many_entries_use_zip64_end() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("s");
        std::fs::create_dir(&src).unwrap();
        let store = t.path().join("case.media");
        let mut w = MediaZipWriter::create(&store).unwrap();
        let mut hs = vec![];
        for i in 0..70_000u32 {
            let d = i.to_le_bytes();
            let h = sha(&d);
            let p = src.join("x");
            std::fs::write(&p, d).unwrap();
            w.add_file(&p, &h, None).unwrap();
            if i % 9973 == 0 {
                hs.push((h, d));
            }
        }
        let s = w.finish().unwrap();
        let mut a = zip::ZipArchive::new(File::open(&s.zip).unwrap()).unwrap();
        assert_eq!(a.len(), 70_000);
        let z = ZipStore::new(&store);
        let bytes = std::fs::read(&s.zip).unwrap();
        for (h, d) in &hs {
            let (off, len) = z.locate(h).unwrap();
            assert_eq!(&bytes[off as usize..(off + len) as usize], &d[..]);
            let mut e = a.by_name(&entry_name(h)).unwrap();
            let mut got = vec![];
            e.read_to_end(&mut got).unwrap();
            assert_eq!(&got, d);
        }
    }

    #[test]
    fn pack_dir_replaces_folder() {
        let t = tempfile::tempdir().unwrap();
        let store = t.path().join("case.media");
        let d = b"inhalt".to_vec();
        let h = sha(&d);
        std::fs::create_dir_all(store.join(&h[..2])).unwrap();
        std::fs::write(store.join(&h[..2]).join(&h), &d).unwrap();
        let s = pack_dir(&store, None, &mut |_, _| {}).unwrap();
        assert_eq!(s.entries, 1);
        assert!(!store.exists());
        assert!(ZipStore::new(&store).locate(&h).is_some());
    }

    /// Killed pack: the ZIP ends at an arbitrary byte, the files of the entries completely in
    /// it are gone (or the last one is still there: killed between flush and delete). A new
    /// `pack_dir` continues the half ZIP and loses nothing.
    #[test]
    fn pack_dir_resumes_after_kill() {
        let t = tempfile::tempdir().unwrap();
        let all: Vec<(String, Vec<u8>)> = (0..12u32)
            .map(|i| {
                let d: Vec<u8> = (0..(i * 211 + 3)).map(|x| (x * 31 + i) as u8).collect();
                (sha(&d), d)
            })
            .collect();
        let mut sorted = all.clone();
        sorted.sort();
        // Reference: the complete ZIP as an uninterrupted pack writes it.
        let ref_store = t.path().join("ref.media");
        for (h, d) in &sorted {
            std::fs::create_dir_all(ref_store.join(&h[..2])).unwrap();
            std::fs::write(ref_store.join(&h[..2]).join(h), d).unwrap();
        }
        let full_summary = pack_dir(&ref_store, None, &mut |_, _| {}).unwrap();
        let full = std::fs::read(&full_summary.zip).unwrap();
        let z = ZipStore::new(&ref_store);
        let ends: Vec<u64> = sorted
            .iter()
            .map(|(h, _)| {
                let (o, l) = z.locate(h).unwrap();
                o + l
            })
            .collect();
        let mut cuts: Vec<usize> = (0..full.len()).step_by(97).collect();
        cuts.extend(ends.iter().map(|e| *e as usize));
        cuts.extend([1, 29, 30, 31, 96, full.len() - 1, full.len()]);
        for (n, cut) in cuts.into_iter().enumerate() {
            for keep_last in [false, true] {
                let store = t.path().join(format!("c{n}{keep_last}.media"));
                std::fs::create_dir_all(&store).unwrap();
                let done = ends.iter().filter(|e| **e as usize <= cut).count();
                for (i, (h, d)) in sorted.iter().enumerate() {
                    if i >= done || (keep_last && i + 1 == done) {
                        std::fs::create_dir_all(store.join(&h[..2])).unwrap();
                        std::fs::write(store.join(&h[..2]).join(h), d).unwrap();
                    }
                }
                std::fs::write(zip_path(&store), &full[..cut]).unwrap();
                let s = pack_dir(&store, None, &mut |_, _| {}).unwrap();
                assert_eq!(s.entries, all.len() as u64, "cut {cut}");
                assert!(!store.exists());
                let bytes = std::fs::read(&s.zip).unwrap();
                assert_eq!(sha(&bytes), s.zip_sha256, "cut {cut}");
                assert_eq!(bytes, full, "cut {cut}: same ZIP as uninterrupted");
                let zs = ZipStore::new(&store);
                assert!(zs.error().is_none());
                for (h, d) in &all {
                    let (off, len) = zs.locate(h).unwrap();
                    assert_eq!(&bytes[off as usize..(off + len) as usize], &d[..]);
                }
                let mut a = zip::ZipArchive::new(File::open(&s.zip).unwrap()).unwrap();
                assert_eq!(a.len(), all.len());
                for (h, d) in &all {
                    let mut got = vec![];
                    a.by_name(&entry_name(h))
                        .unwrap()
                        .read_to_end(&mut got)
                        .unwrap();
                    assert_eq!(&got, d);
                }
            }
        }
    }

    /// A packed case whose folder got media later: both end up in one ZIP.
    #[test]
    fn pack_dir_merges_into_finished_zip() {
        let t = tempfile::tempdir().unwrap();
        let store = t.path().join("case.media");
        let put = |d: &[u8]| {
            let h = sha(d);
            std::fs::create_dir_all(store.join(&h[..2])).unwrap();
            std::fs::write(store.join(&h[..2]).join(&h), d).unwrap();
            h
        };
        let a = put(b"first");
        pack_dir(&store, None, &mut |_, _| {}).unwrap();
        let b = put(b"second");
        let s = pack_dir(&store, None, &mut |_, _| {}).unwrap();
        assert_eq!(s.entries, 2);
        let z = ZipStore::new(&store);
        assert!(z.locate(&a).is_some() && z.locate(&b).is_some());
    }

    /// A corrupted complete entry is not indexed; its file, if still there, is packed again.
    #[test]
    fn pack_dir_resume_skips_corrupt_entry() {
        let t = tempfile::tempdir().unwrap();
        let store = t.path().join("case.media");
        let d = b"payload-bytes".to_vec();
        let h = sha(&d);
        std::fs::create_dir_all(store.join(&h[..2])).unwrap();
        std::fs::write(store.join(&h[..2]).join(&h), &d).unwrap();
        pack_dir(&store, None, &mut |_, _| {}).unwrap();
        let mut zip = std::fs::read(zip_path(&store)).unwrap();
        zip[30 + NAME_LEN] ^= 0xff;
        std::fs::write(zip_path(&store), &zip).unwrap();
        std::fs::create_dir_all(store.join(&h[..2])).unwrap();
        std::fs::write(store.join(&h[..2]).join(&h), &d).unwrap();
        let s = pack_dir(&store, None, &mut |_, _| {}).unwrap();
        assert_eq!(s.entries, 1);
        let bytes = std::fs::read(&s.zip).unwrap();
        let (off, len) = ZipStore::new(&store).locate(&h).unwrap();
        assert_eq!(&bytes[off as usize..(off + len) as usize], &d[..]);
    }

    /// A ZIP this writer did not produce is never truncated.
    #[test]
    fn pack_dir_refuses_foreign_zip() {
        let t = tempfile::tempdir().unwrap();
        let store = t.path().join("case.media");
        let d = b"x".to_vec();
        let h = sha(&d);
        std::fs::create_dir_all(store.join(&h[..2])).unwrap();
        std::fs::write(store.join(&h[..2]).join(&h), &d).unwrap();
        let mut zw = zip::ZipWriter::new(File::create(zip_path(&store)).unwrap());
        zw.start_file(
            "notes.txt",
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated),
        )
        .unwrap();
        zw.write_all(b"hello hello hello").unwrap();
        zw.finish().unwrap();
        let before = std::fs::read(zip_path(&store)).unwrap();
        assert!(pack_dir(&store, None, &mut |_, _| {}).is_err());
        assert_eq!(std::fs::read(zip_path(&store)).unwrap(), before);
        assert!(store.join(&h[..2]).join(&h).is_file());
    }

    #[test]
    fn pack_dir_restores_on_error() {
        let t = tempfile::tempdir().unwrap();
        let store = t.path().join("case.media");
        let good = b"gut".to_vec();
        let hg = sha(&good);
        // Name sorted after the good file, content does not match: error after the first entry.
        let hb = "f".repeat(64);
        for (h, d) in [(&hg, &good[..]), (&hb, &b"falsch"[..])] {
            std::fs::create_dir_all(store.join(&h[..2])).unwrap();
            std::fs::write(store.join(&h[..2]).join(h), d).unwrap();
        }
        assert!(hg < hb);
        assert!(pack_dir(&store, None, &mut |_, _| {}).is_err());
        assert_eq!(std::fs::read(store.join(&hg[..2]).join(&hg)).unwrap(), good);
        assert!(store.join("ff").join(&hb).is_file());
        assert!(!zip_path(&store).exists());
        assert!(!index_path(&store).exists());
    }
}
