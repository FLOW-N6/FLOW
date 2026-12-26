//! ESE / JET Blue (“Extensible Storage Engine”, `.edb`/`.dat`), read-only, ADR 0038. Own
//! implementation following the public format description (libyal “Extensible Storage Engine
//! (ESE) Database File (EDB) format”).
//!
//! Layout: file header (page 0, copy in page 1) with format revision (0xE8) and page size
//! (0xEC); logical page `n` lies at `(n + 1) × page size`. Each page has a header
//! (40 bytes, 80 bytes for 16/32 KiB and revision ≥ 0x11) and a tag table at the end of the page
//! (4 bytes each: size, offset; tag 0 last). Tables are B+ trees starting at their FDP page;
//! leaf pages (flag 0x2) carry the records, branch pages (without 0x2) point to the child page
//! via the last 4 bytes of an entry.
//!
//! The catalog `MSysObjects` starts at page 4: tables (type 1, FDP page), columns (type 2,
//! column ID, type, codepage) and long-value trees (type 4). Records: byte 0 last fixed
//! column ID, byte 1 last variable column ID, `u16` offset of the variable area; fixed
//! columns one after another, variable columns via a table of end offsets (bit 15 = empty),
//! then the tagged columns (from ID 256: table of ID and offset, flags byte before the value).
//! Long values live in the table's long-value tree (key: LV ID, offset; big-endian).
//!
//! Compressed values (flag 0x2 or header byte): 7-bit ASCII, 7-bit UTF-16, LZXPRESS.
//! Records marked as deleted (tag flag 0x2, deletion not yet cleaned up) are returned
//! with the extra column `_deleted`. A database state “dirty
//! shutdown” (log files not replayed) is read as it is stored on disk.
//!
//! Every number from the file is treated as untrusted: page, tag and column bounds are
//! checked, recursion and page count are limited.

use crate::bytes::{le16, le32};
use std::collections::{BTreeMap, HashSet};
use std::io::{Read, Seek, SeekFrom};

const SIGNATURE: u32 = 0x89AB_CDEF;
const CATALOG_FDP: u32 = 4;
const PAGE_LEAF: u32 = 0x2;
const PAGE_SPACE_TREE: u32 = 0x20;
const TAG_COMMON_KEY: u8 = 0x4;
const TAG_DELETED: u8 = 0x2;
/// Extra column for records marked as deleted.
pub const DELETED_COLUMN: &str = "_deleted";
/// At most this many pages are visited by one tree walk (protection against cycles).
const MAX_TREE_PAGES: usize = 4_000_000;
const MAX_DEPTH: usize = 32;
/// Upper limit for one long value.
const MAX_LONG_VALUE: usize = 64 << 20;
/// Upper limit for all long values of a table together: they are read before the rows and
/// stay in memory until the table is done.
pub const MAX_LONG_VALUES: usize = 256 << 20;

/// How [`Ese::rows_until`] ended.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RowsEnd {
    /// The table's long values exceed [`MAX_LONG_VALUES`]: the rows are complete,
    /// but long values beyond the limit are missing (empty).
    pub long_values_truncated: bool,
    /// Pages of the table that are not or not completely readable: rows are missing.
    pub broken_pages: usize,
    /// The same for the table's long values: values are empty.
    pub broken_long_value_pages: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum EseError {
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("not an ESE database: {0}")]
    Format(String),
    #[error("table {0} not found")]
    NoTable(String),
}

type Result<T> = std::result::Result<T, EseError>;

fn bad(m: impl Into<String>) -> EseError {
    EseError::Format(m.into())
}

/// Column types (`JET_coltyp*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColType {
    Bit,
    UnsignedByte,
    Short,
    Long,
    Currency,
    Single,
    Double,
    DateTime,
    Binary,
    Text,
    LongBinary,
    LongText,
    UnsignedLong,
    LongLong,
    Guid,
    UnsignedShort,
    Other(u32),
}

impl ColType {
    fn from(v: u32) -> ColType {
        match v {
            1 => ColType::Bit,
            2 => ColType::UnsignedByte,
            3 => ColType::Short,
            4 => ColType::Long,
            5 => ColType::Currency,
            6 => ColType::Single,
            7 => ColType::Double,
            8 => ColType::DateTime,
            9 => ColType::Binary,
            10 => ColType::Text,
            11 => ColType::LongBinary,
            12 => ColType::LongText,
            14 => ColType::UnsignedLong,
            15 => ColType::LongLong,
            16 => ColType::Guid,
            17 => ColType::UnsignedShort,
            o => ColType::Other(o),
        }
    }

    /// Size of fixed columns.
    fn fixed_size(self) -> Option<usize> {
        Some(match self {
            ColType::Bit | ColType::UnsignedByte => 1,
            ColType::Short | ColType::UnsignedShort => 2,
            ColType::Long | ColType::Single | ColType::UnsignedLong => 4,
            ColType::Currency | ColType::Double | ColType::DateTime | ColType::LongLong => 8,
            ColType::Guid => 16,
            _ => return None,
        })
    }

    fn is_text(self) -> bool {
        matches!(self, ColType::Text | ColType::LongText)
    }
}

/// A column according to the catalog.
#[derive(Debug, Clone)]
pub struct Column {
    pub id: u32,
    pub name: String,
    pub typ: ColType,
    /// Codepage for text (1200 = UTF-16LE, otherwise 8-bit).
    pub codepage: u32,
    /// Size according to the catalog (`SpaceUsage`); counts for fixed columns without a type size (binary, text).
    pub size: u32,
}

/// A table according to the catalog.
#[derive(Debug, Clone)]
pub struct Table {
    pub name: String,
    pub id: u32,
    pub fdp: u32,
    /// FDP of the long-value tree (0 = none).
    pub lv_fdp: u32,
    pub columns: Vec<Column>,
}

/// A cell value.
#[derive(Debug, Clone, PartialEq)]
pub enum EseValue {
    Null,
    Bool(bool),
    Int(i64),
    UInt(u64),
    Float(f64),
    /// OLE date (days since 1899-12-30) as Unix seconds.
    DateTime(f64),
    Text(String),
    Binary(Vec<u8>),
    Guid(String),
    /// Multi-value (tagged column with flag “multi-value”).
    Multi(Vec<EseValue>),
}

/// An opened database.
pub struct Ese<R> {
    r: R,
    page_size: usize,
    revision: u32,
    pages: u64,
    tables: Vec<Table>,
    /// Pages skipped as unreadable since the counter was last taken.
    broken: usize,
    broken_catalog: usize,
}

/// An entry of a page: flags, key (complete), data.
struct PageEntry {
    flags: u8,
    key: Vec<u8>,
    data: Vec<u8>,
}

struct Page {
    flags: u32,
    entries: Vec<PageEntry>,
}

impl<R: Read + Seek> Ese<R> {
    /// Opens the database and reads the catalog.
    pub fn open(mut r: R) -> Result<Ese<R>> {
        let len = r.seek(SeekFrom::End(0))?;
        r.seek(SeekFrom::Start(0))?;
        let mut h = vec![0u8; 4096.min(len as usize)];
        r.read_exact(&mut h)?;
        if le32(&h, 4) != Some(SIGNATURE) {
            return Err(bad("signature missing"));
        }
        let revision = le32(&h, 0xE8).unwrap_or(0);
        let page_size = le32(&h, 0xEC).unwrap_or(4096) as usize;
        if !matches!(page_size, 2048 | 4096 | 8192 | 16384 | 32768) {
            return Err(bad(format!("page size {page_size}")));
        }
        let mut db = Ese {
            r,
            page_size,
            revision,
            pages: (len / page_size as u64).saturating_sub(2),
            tables: Vec::new(),
            broken: 0,
            broken_catalog: 0,
        };
        db.tables = db.catalog()?;
        db.broken_catalog = std::mem::take(&mut db.broken);
        Ok(db)
    }

    pub fn tables(&self) -> &[Table] {
        &self.tables
    }

    /// Unreadable pages of the catalog: tables or columns may be missing.
    pub fn broken_catalog_pages(&self) -> usize {
        self.broken_catalog
    }

    fn large(&self) -> bool {
        self.page_size >= 16384 && self.revision >= 0x11
    }

    fn read_page(&mut self, n: u32) -> Result<Page> {
        if u64::from(n) == 0 || u64::from(n) > self.pages {
            return Err(bad(format!("page {n} out of range")));
        }
        let ps = self.page_size;
        let mut b = vec![0u8; ps];
        self.r
            .seek(SeekFrom::Start((u64::from(n) + 1) * ps as u64))?;
        self.r.read_exact(&mut b)?;
        let large = self.large();
        let hdr = if large { 80 } else { 40 };
        let flags = le32(&b, 36).unwrap_or(0);
        // Only the lower 12 bits count the tags; the upper ones carry other information.
        let ntags = usize::from(le16(&b, 34).unwrap_or(0) & 0x0FFF);
        if ntags * 4 > ps - hdr {
            return Err(bad(format!("page {n}: too many tags")));
        }
        // Every page of a tree has at least tag 0: a zeroed page is as damaged as one with entries
        // outside of it. What is readable of it still counts.
        let mut damaged = ntags == 0;
        let mut raw = Vec::with_capacity(ntags);
        for i in 0..ntags {
            let t = ps - 4 * (i + 1);
            let size = le16(&b, t).unwrap_or(0);
            let off = le16(&b, t + 2).unwrap_or(0);
            let (size, off, mut tflags) = if large {
                (usize::from(size & 0x7FFF), usize::from(off & 0x7FFF), 0u8)
            } else {
                (
                    usize::from(size & 0x1FFF),
                    usize::from(off & 0x1FFF),
                    (off >> 13) as u8,
                )
            };
            let start = hdr + off;
            let Some(v) = b.get(start..start + size) else {
                damaged = true;
                raw.push((0, Vec::new()));
                continue;
            };
            let mut v = v.to_vec();
            if large && i > 0 && v.len() >= 2 {
                // Large pages: flags in the upper 3 bits of the first word of the data.
                tflags = v[1] >> 5;
                v[1] &= 0x1F;
            }
            raw.push((tflags, v));
        }
        // Tag 0: common key (not on root pages).
        let common: Vec<u8> = if flags & 0x1 == 0 {
            raw.first().map(|r| r.1.clone()).unwrap_or_default()
        } else {
            Vec::new()
        };
        let mut entries = Vec::new();
        for (tflags, v) in raw.into_iter().skip(1) {
            let mut p = 0;
            let mut key = Vec::new();
            if tflags & TAG_COMMON_KEY != 0 {
                let c = usize::from(le16(&v, 0).unwrap_or(0));
                key.extend_from_slice(&common[..c.min(common.len())]);
                p = 2;
            }
            let Some(kl) = le16(&v, p) else { continue };
            let kl = usize::from(kl);
            p += 2;
            let Some(k) = v.get(p..p + kl) else {
                damaged = true;
                continue;
            };
            key.extend_from_slice(k);
            p += kl;
            entries.push(PageEntry {
                flags: tflags,
                key,
                data: v[p..].to_vec(),
            });
        }
        self.broken += usize::from(damaged);
        Ok(Page { flags, entries })
    }

    /// Visits the leaf entries of the tree from `fdp` in key order until `f` stops with
    /// `false`.
    fn walk(&mut self, fdp: u32, f: &mut dyn FnMut(&PageEntry) -> bool) -> Result<()> {
        let mut seen = HashSet::new();
        self.walk_page(fdp, 0, &mut seen, f).map(|_| ())
    }

    /// `Ok(false)`: `f` stopped.
    fn walk_page(
        &mut self,
        n: u32,
        depth: usize,
        seen: &mut HashSet<u32>,
        f: &mut dyn FnMut(&PageEntry) -> bool,
    ) -> Result<bool> {
        if depth > MAX_DEPTH || seen.len() > MAX_TREE_PAGES || !seen.insert(n) {
            self.broken += 1;
            return Ok(true);
        }
        let page = self.read_page(n)?;
        if page.flags & PAGE_SPACE_TREE != 0 {
            return Ok(true);
        }
        if page.flags & PAGE_LEAF != 0 {
            for e in &page.entries {
                if !f(e) {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        for e in &page.entries {
            let Some(child) = e.data.len().checked_sub(4).and_then(|o| le32(&e.data, o)) else {
                self.broken += 1;
                continue;
            };
            match self.walk_page(child, depth + 1, seen, f) {
                Ok(true) => {}
                Ok(false) => return Ok(false),
                // Skip individual broken child pages and keep reading the rest – unless the
                // activity's budget is exceeded: then every further read fails, and
                // the table would otherwise silently end with whatever was read so far.
                Err(e) => {
                    if flown6_guard::check().is_err() {
                        return Err(e);
                    }
                    self.broken += 1;
                }
            }
        }
        Ok(true)
    }

    fn catalog(&mut self) -> Result<Vec<Table>> {
        // Fixed columns of the catalog: 1 ObjidTable u32, 2 Type u16, 3 Id u32,
        // 4 ColtypOrPgnoFDP u32, 5 SpaceUsage u32, 6 Flags u32, 7 PagesOrLocale u32 …;
        // variable: 128 Name.
        // (ObjidTable, Type, Id, ColtypOrPgnoFDP, (Codepage, SpaceUsage), Name)
        type CatalogRow = (u32, u16, u32, u32, (u32, u32), String);
        let mut rows: Vec<CatalogRow> = Vec::new();
        let mut row = |e: &PageEntry| {
            let d = &e.data;
            if d.len() < 4 || e.flags & TAG_DELETED != 0 {
                return;
            }
            let last_fixed = d[0];
            if last_fixed < 7 {
                return;
            }
            let (Some(objid), Some(ty), Some(id), Some(coltyp), Some(codepage)) = (
                le32(d, 4),
                le16(d, 8),
                le32(d, 10),
                le32(d, 14),
                le32(d, 26),
            ) else {
                return;
            };
            let var_off = usize::from(le16(d, 2).unwrap_or(0));
            let last_var = d[1];
            let name = if last_var >= 128 {
                le16(d, var_off).and_then(|end| {
                    if end & 0x8000 != 0 {
                        return None;
                    }
                    let n_var = usize::from(last_var - 127);
                    let base = var_off + 2 * n_var;
                    d.get(base..base + usize::from(end & 0x7FFF))
                        .map(|b| String::from_utf8_lossy(b).into_owned())
                })
            } else {
                None
            }
            .unwrap_or_default();
            let space = le32(d, 18).unwrap_or(0);
            rows.push((objid, ty, id, coltyp, (codepage, space), name));
        };
        self.walk(CATALOG_FDP, &mut |e| {
            row(e);
            true
        })?;
        let mut tables: BTreeMap<u32, Table> = BTreeMap::new();
        for (objid, ty, id, coltyp, _, name) in &rows {
            if *ty == 1 {
                tables.insert(
                    *objid,
                    Table {
                        name: name.clone(),
                        id: *id,
                        fdp: *coltyp,
                        lv_fdp: 0,
                        columns: Vec::new(),
                    },
                );
            }
        }
        for (objid, ty, id, coltyp, (codepage, size), name) in rows {
            let Some(t) = tables.get_mut(&objid) else {
                continue;
            };
            match ty {
                2 => t.columns.push(Column {
                    id,
                    name,
                    typ: ColType::from(coltyp),
                    codepage,
                    size,
                }),
                4 => t.lv_fdp = coltyp,
                _ => {}
            }
        }
        let mut out: Vec<Table> = tables.into_values().collect();
        for t in &mut out {
            t.columns.sort_by_key(|c| c.id);
        }
        if out.is_empty() {
            return Err(bad("catalog empty"));
        }
        Ok(out)
    }

    /// All long values of a table: LV ID → bytes. Keys in the tree (big-endian): for
    /// 32-bit LIDs header `lid` (4 bytes) or chunk `lid ‖ offset` (8), for 64-bit LIDs (newer
    /// engine, bit 63 set) header `lid` (8) or chunk `lid ‖ offset` (12).
    ///
    /// All together occupy at most `limit` bytes ([`MAX_LONG_VALUES`]); the second return value says whether
    /// values are missing because of that (in key order, all from the first one that no longer fits).
    fn long_values(&mut self, lv_fdp: u32, limit: usize) -> Result<(BTreeMap<u64, Vec<u8>>, bool)> {
        let mut out: BTreeMap<u64, Vec<u8>> = BTreeMap::new();
        if lv_fdp == 0 {
            return Ok((out, false));
        }
        let mut total = 0usize;
        let mut truncated = false;
        self.walk(lv_fdp, &mut |e| {
            let k = &e.key;
            let be32 = |o: usize| u32::from_be_bytes([k[o], k[o + 1], k[o + 2], k[o + 3]]);
            let (id, off) = match k.len() {
                12 => (
                    (u64::from(be32(0)) << 32) | u64::from(be32(4)),
                    be32(8) as usize,
                ),
                8 if k[0] & 0x80 == 0 => (u64::from(be32(0)), be32(4) as usize),
                _ => return true, // header of a long value (reference count, size)
            };
            let v = out.entry(id).or_default();
            if off == v.len() && v.len() + e.data.len() <= MAX_LONG_VALUE {
                if total + e.data.len() > limit {
                    // Better no value than a truncated one.
                    out.remove(&id);
                    truncated = true;
                    return false;
                }
                total += e.data.len();
                v.extend_from_slice(&e.data);
            }
            true
        })?;
        Ok((out, truncated))
    }

    /// Reads all records of a table; per row column name → value (without NULL columns).
    /// Records marked as deleted (tag flag 0x2: deletion not yet cleaned up) are included,
    /// with the extra column [`DELETED_COLUMN`] = `true`.
    pub fn rows(
        &mut self,
        table: &str,
        f: &mut dyn FnMut(BTreeMap<String, EseValue>),
    ) -> Result<()> {
        self.rows_until(table, &mut |r| {
            f(r);
            true
        })
        .map(|_| ())
    }

    /// Like [`Ese::rows`], but `f` can end reading (`false`), and the result says whether
    /// long values are missing.
    pub fn rows_until(
        &mut self,
        table: &str,
        f: &mut dyn FnMut(BTreeMap<String, EseValue>) -> bool,
    ) -> Result<RowsEnd> {
        let t = self
            .tables
            .iter()
            .find(|t| t.name == table)
            .cloned()
            .ok_or_else(|| EseError::NoTable(table.to_string()))?;
        // A broken long-value tree costs the long values, not the rows – unless the
        // activity's budget is exceeded (then everything else fails too).
        self.broken = 0;
        let (lvs, long_values_truncated) = match self.long_values(t.lv_fdp, MAX_LONG_VALUES) {
            Ok(l) => l,
            Err(e) if flown6_guard::check().is_err() => return Err(e),
            Err(_) => {
                self.broken += 1;
                Default::default()
            }
        };
        let broken_long_value_pages = std::mem::take(&mut self.broken);
        let large = self.large();
        // Entries without a readable record (e.g. cleaned-up deletions with an empty remainder) are dropped.
        self.walk(t.fdp, &mut |e| {
            if let Some(mut r) = record(&t, &e.data, &lvs, large) {
                if e.flags & TAG_DELETED != 0 {
                    r.insert(DELETED_COLUMN.to_string(), EseValue::Bool(true));
                }
                return f(r);
            }
            true
        })?;
        Ok(RowsEnd {
            long_values_truncated,
            broken_pages: std::mem::take(&mut self.broken),
            broken_long_value_pages,
        })
    }
}

/// Decodes a record.
fn record(
    t: &Table,
    d: &[u8],
    lvs: &BTreeMap<u64, Vec<u8>>,
    large: bool,
) -> Option<BTreeMap<String, EseValue>> {
    let mut out = BTreeMap::new();
    let last_fixed = u32::from(*d.first()?);
    let last_var = u32::from(*d.get(1)?);
    let var_off = usize::from(le16(d, 2)?);
    // fixed columns: one after another from byte 4; behind them, directly before the variable area, a
    // bitmap with one bit per fixed column (set = NULL). A NULL column still occupies its
    // space; without the bitmap it would appear as 0, an empty date as 1899-12-30.
    let bitmap_len = (last_fixed as usize).div_ceil(8);
    let bitmap = var_off
        .checked_sub(bitmap_len)
        .filter(|start| *start >= 4)
        .and_then(|start| d.get(start..var_off));
    let mut p = 4usize;
    for c in t
        .columns
        .iter()
        .filter(|c| c.id <= last_fixed && c.id < 128)
    {
        // Fixed columns without a type size (binary, fixed-length text): size from the catalog.
        let typed = c.typ.fixed_size();
        let n = typed.unwrap_or(c.size.min(255) as usize);
        let v = d.get(p..p + n)?;
        p += n;
        let bit = c.id.wrapping_sub(1);
        let null = c.id >= 1
            && bitmap
                .and_then(|b| b.get((bit / 8) as usize))
                .is_some_and(|x| x & (1 << (bit % 8)) != 0);
        if null {
            continue;
        }
        let value = if typed.is_some() {
            fixed_value(c.typ, v)
        } else {
            var_value(c, v)
        };
        out.insert(c.name.clone(), value);
    }
    // variable columns
    let n_var = if last_var >= 128 { last_var - 127 } else { 0 } as usize;
    let var_data = var_off + 2 * n_var;
    let mut prev = 0usize;
    for i in 0..n_var {
        let end_raw = le16(d, var_off + 2 * i)?;
        let end = usize::from(end_raw & 0x7FFF);
        let id = 128 + i as u32;
        if end_raw & 0x8000 == 0 {
            if let Some(c) = t.columns.iter().find(|c| c.id == id)
                && let Some(v) = d.get(var_data + prev..var_data + end)
            {
                out.insert(c.name.clone(), var_value(c, v));
            }
            prev = end;
        }
    }
    // tagged columns
    let tag_start = var_data + prev;
    if let Some(tagged) = d.get(tag_start..)
        && tagged.len() >= 4
    {
        let first = usize::from(le16(tagged, 2)? & 0x3FFF);
        let count = (first / 4).min(tagged.len() / 4);
        let mut items = Vec::with_capacity(count);
        for i in 0..count {
            let id = u32::from(le16(tagged, 4 * i)?);
            let raw = le16(tagged, 4 * i + 2)?;
            let off = usize::from(raw & if large { 0x7FFF } else { 0x3FFF });
            let has_flags = large || raw & 0x4000 != 0;
            items.push((id, off, has_flags));
        }
        for (i, &(id, off, has_flags)) in items.iter().enumerate() {
            let end = items.get(i + 1).map_or(tagged.len(), |x| x.1);
            let Some(v) = tagged.get(off..end.max(off)) else {
                continue;
            };
            let Some(c) = t.columns.iter().find(|c| c.id == id) else {
                continue;
            };
            let (flags, v) = if has_flags && !v.is_empty() {
                (v[0], &v[1..])
            } else {
                (0, v)
            };
            out.insert(c.name.clone(), tagged_value(c, flags, v, lvs));
        }
    }
    Some(out)
}

fn fixed_value(t: ColType, v: &[u8]) -> EseValue {
    match t {
        ColType::Bit => EseValue::Bool(v[0] != 0),
        ColType::UnsignedByte => EseValue::UInt(u64::from(v[0])),
        ColType::Short => EseValue::Int(i64::from(i16::from_le_bytes([v[0], v[1]]))),
        ColType::UnsignedShort => EseValue::UInt(u64::from(u16::from_le_bytes([v[0], v[1]]))),
        ColType::Long => EseValue::Int(i64::from(i32::from_le_bytes([v[0], v[1], v[2], v[3]]))),
        ColType::UnsignedLong => {
            EseValue::UInt(u64::from(u32::from_le_bytes([v[0], v[1], v[2], v[3]])))
        }
        ColType::Single => EseValue::Float(f64::from(f32::from_le_bytes([v[0], v[1], v[2], v[3]]))),
        ColType::LongLong | ColType::Currency => EseValue::Int(i64::from_le_bytes([
            v[0], v[1], v[2], v[3], v[4], v[5], v[6], v[7],
        ])),
        ColType::Double => EseValue::Float(f64::from_le_bytes([
            v[0], v[1], v[2], v[3], v[4], v[5], v[6], v[7],
        ])),
        ColType::DateTime => {
            let days = f64::from_le_bytes([v[0], v[1], v[2], v[3], v[4], v[5], v[6], v[7]]);
            EseValue::DateTime(crate::time::ole_to_unix_s(days))
        }
        ColType::Guid => EseValue::Guid(guid(v)),
        _ => EseValue::Binary(v.to_vec()),
    }
}

fn guid(b: &[u8]) -> String {
    if b.len() < 16 {
        return String::new();
    }
    format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{}",
        u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        u16::from_le_bytes([b[4], b[5]]),
        u16::from_le_bytes([b[6], b[7]]),
        b[8],
        b[9],
        crate::bytes::hex(&b[10..16])
    )
}

fn text(c: &Column, v: &[u8]) -> String {
    if c.codepage == 1200 {
        crate::bytes::utf16le(v).trim_end_matches('\0').to_string()
    } else {
        // 8-bit: ASCII or Windows-1252, read as Latin-1.
        v.iter()
            .map(|&b| char::from(b))
            .collect::<String>()
            .trim_end_matches('\0')
            .to_string()
    }
}

fn var_value(c: &Column, v: &[u8]) -> EseValue {
    if let Some(n) = c.typ.fixed_size() {
        if v.len() >= n {
            return fixed_value(c.typ, &v[..n]);
        }
        return EseValue::Binary(v.to_vec());
    }
    if c.typ.is_text() {
        EseValue::Text(text(c, v))
    } else {
        EseValue::Binary(v.to_vec())
    }
}

/// Flags of a tagged value (new format): 0x1 variable size, 0x2 compressed,
/// 0x4 long value (data = LV ID), 0x8 multi-value, 0x10 multi-value of exactly two values: the
/// first byte is the size of the first one, the second one takes the rest.
fn tagged_value(c: &Column, flags: u8, v: &[u8], lvs: &BTreeMap<u64, Vec<u8>>) -> EseValue {
    let resolve = |v: &[u8]| -> Vec<u8> {
        if flags & 0x4 == 0 || v.len() < 4 {
            return v.to_vec();
        }
        // LID: 8 bytes with bit 63 (64-bit LID) or 4 bytes, little endian.
        let id = if v.len() >= 8 && v[7] & 0x80 != 0 {
            u64::from_le_bytes([v[0], v[1], v[2], v[3], v[4], v[5], v[6], v[7]])
        } else {
            u64::from(u32::from_le_bytes([v[0], v[1], v[2], v[3]]))
        };
        lvs.get(&id).cloned().unwrap_or_default()
    };
    let plain = |raw: Vec<u8>| -> Vec<u8> {
        if flags & 0x2 != 0 {
            decompress(&raw).unwrap_or(raw)
        } else {
            raw
        }
    };
    if flags & 0x10 != 0
        && flags & 0x4 == 0
        && let Some((&size, rest)) = v.split_first()
        && let Some((a, b)) = rest.split_at_checked(usize::from(size))
    {
        return EseValue::Multi(vec![var_value(c, a), var_value(c, b)]);
    }
    if flags & 0x8 != 0 && flags & 0x4 == 0 {
        // Multi-value: table of u16 offsets, then the values.
        let first = usize::from(le16(v, 0).unwrap_or(0) & 0x7FFF);
        let n = (first / 2).min(v.len() / 2);
        let offs: Vec<usize> = (0..n)
            .filter_map(|i| le16(v, 2 * i).map(|x| usize::from(x & 0x7FFF)))
            .collect();
        let vals = offs
            .iter()
            .enumerate()
            .filter_map(|(i, &o)| {
                let e = offs.get(i + 1).copied().unwrap_or(v.len());
                v.get(o..e.max(o)).map(|b| var_value(c, b))
            })
            .collect();
        return EseValue::Multi(vals);
    }
    let bytes = plain(resolve(v));
    var_value(c, &bytes)
}

/// Compressed values: header byte >> 3 = method (1 7-bit ASCII, 2 7-bit UTF-16, 3 LZXPRESS).
pub fn decompress(v: &[u8]) -> Option<Vec<u8>> {
    let kind = v.first()? >> 3;
    match kind {
        1 | 2 => {
            let bits = (v.len() - 1) * 8;
            let n = bits / 7;
            let mut out = Vec::with_capacity(n * if kind == 2 { 2 } else { 1 });
            let mut acc: u32 = 0;
            let mut have = 0;
            for &b in &v[1..] {
                acc |= u32::from(b) << have;
                have += 8;
                while have >= 7 {
                    let ch = (acc & 0x7F) as u8;
                    acc >>= 7;
                    have -= 7;
                    out.push(ch);
                    if kind == 2 {
                        out.push(0);
                    }
                }
            }
            Some(out)
        }
        3 => {
            let size = usize::from(le16(v, 1)?);
            flown6_image::fs::mscomp::xpress_plain(v.get(3..)?, size).ok()
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// OLE dates before 1899-12-30 use the same non-linear rule as `time::epoch_to_ns`.
    #[test]
    fn datetime_before_1899_keeps_time_of_day() {
        let at = |d: f64| match fixed_value(ColType::DateTime, &d.to_le_bytes()) {
            EseValue::DateTime(s) => s,
            other => panic!("{other:?}"),
        };
        let base = -25_569.0 * 86_400.0;
        // -1.25 = 1899-12-29 06:00 → 18 h before 1899-12-30 00:00.
        assert_eq!(at(-1.25), base - 18.0 * 3600.0);
        assert_eq!(at(0.75), base + 18.0 * 3600.0);
        assert_eq!(at(25_569.5), 43_200.0);
        let ns = crate::time::epoch_to_ns(
            flown6_catalog::DatetimeFormat::OleDate,
            crate::time::Num::Float(-1.25),
        )
        .expect("ole");
        assert_eq!(ns, (at(-1.25) * 1e9) as i128);
    }

    /// A damaged page costs what it held, and is counted: a page of the table, and one of its
    /// long values (the rows still come).
    #[test]
    fn unreadable_pages_are_counted() {
        let d = std::fs::read(
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../catalog/fixtures/Microsoft.Windows.WebCache/seed/Users/quorvin")
                .join("AppData/Local/Microsoft/Windows/WebCache/WebCacheV01.dat"),
        )
        .expect("fixture");
        let zeroed = |page: u32, page_size: usize| {
            let mut d = d.clone();
            d[(page as usize + 1) * page_size..][..page_size].fill(0);
            d
        };
        let read = |d: Vec<u8>| {
            let mut db = Ese::open(std::io::Cursor::new(d)).expect("ese");
            let mut n = 0;
            let end = db
                .rows_until("Container_1", &mut |_| {
                    n += 1;
                    true
                })
                .expect("rows");
            (n, end)
        };
        let db = Ese::open(std::io::Cursor::new(d.clone())).expect("ese");
        assert_eq!(db.broken_catalog_pages(), 0);
        let (rows, end) = read(d.clone());
        assert_eq!(end, RowsEnd::default());

        let table = db.tables().iter().find(|t| t.name == "Container_1");
        let (root, lv) = table.map(|t| (t.fdp, t.lv_fdp)).expect("Container_1");
        let (n, end) = read(zeroed(lv, db.page_size));
        assert_eq!(n, rows);
        assert_eq!((end.broken_pages, end.broken_long_value_pages), (0, 1));

        let (n, end) = read(zeroed(root, db.page_size));
        assert_eq!((n, end.broken_pages), (0, 1));
        // The second entry of the page reaches beyond its end.
        let mut beyond = d.clone();
        let tag = (root as usize + 2) * db.page_size - 8;
        beyond[tag..tag + 2].copy_from_slice(&0x7FFFu16.to_le_bytes());
        let (n, end) = read(beyond);
        assert_eq!((n, end.broken_pages), (rows - 1, 1));
    }

    /// Exactly two values: size of the first one, then both.
    #[test]
    fn two_values_with_a_size() {
        let c = Column {
            id: 256,
            name: "x".into(),
            typ: ColType::LongBinary,
            codepage: 0,
            size: 0,
        };
        let v = |flags, data: &[u8]| tagged_value(&c, flags, data, &BTreeMap::new());
        let two = EseValue::Multi(vec![
            EseValue::Binary(vec![1, 2]),
            EseValue::Binary(vec![3, 4, 5]),
        ]);
        assert_eq!(v(0x18, &[2, 1, 2, 3, 4, 5]), two);
        assert_eq!(v(0x8, &[4, 0, 6, 0, 1, 2, 3, 4, 5]), two);
    }

    /// The long values of a table are limited in total: whatever no longer fits is missing entirely
    /// (no truncated value), and this is reported.
    #[test]
    fn long_values_are_capped_in_total() {
        let d = std::fs::read(
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../catalog/fixtures/Microsoft.Windows.WebCache/seed/Users/quorvin")
                .join("AppData/Local/Microsoft/Windows/WebCache/WebCacheV01.dat"),
        )
        .expect("fixture");
        let mut db = Ese::open(std::io::Cursor::new(d)).expect("ese");
        let t = db
            .tables()
            .iter()
            .find(|t| t.name == "Container_1")
            .cloned()
            .expect("Container_1");
        let (all, truncated) = db.long_values(t.lv_fdp, MAX_LONG_VALUES).expect("lv");
        let total: usize = all.values().map(Vec::len).sum();
        assert!(total > 0 && !truncated);
        let (fits, truncated) = db.long_values(t.lv_fdp, total).expect("lv");
        assert_eq!((fits.len(), truncated), (all.len(), false));
        let (cut, truncated) = db.long_values(t.lv_fdp, total - 1).expect("lv");
        assert!(truncated);
        assert!(cut.len() < all.len());
        assert!(cut.iter().all(|(id, v)| all.get(id) == Some(v)));
        // The rows still come, and `rows_until` ends when the consumer says so.
        let mut n = 0;
        let end = db.rows_until("Container_1", &mut |_| {
            n += 1;
            false
        });
        assert_eq!(n, 1);
        assert!(!end.expect("rows").long_values_truncated);
    }

    fn col(id: u32, name: &str, typ: ColType, size: u32) -> Column {
        Column {
            id,
            name: name.into(),
            typ,
            codepage: 1252,
            size,
        }
    }

    /// Fixed columns: the NULL bitmap before the variable area counts (a NULL column occupies
    /// its space but yields no value), and fixed binary/text columns have the size
    /// from the catalog.
    #[test]
    fn fixed_columns_honour_null_bitmap_and_catalog_size() {
        let t = Table {
            name: "t".into(),
            id: 1,
            fdp: 1,
            lv_fdp: 0,
            columns: vec![
                col(1, "id", ColType::Long, 4),
                col(2, "when", ColType::DateTime, 8),
                col(3, "tag", ColType::Binary, 3),
                col(4, "n", ColType::Short, 2),
                col(128, "name", ColType::Text, 0),
            ],
        };
        let mut d = vec![4u8, 128, 0, 0];
        d.extend(7i32.to_le_bytes()); // id
        d.extend([0u8; 8]); // when: NULL, space remains
        d.extend([0xAA, 0xBB, 0xCC]); // tag
        d.extend(513i16.to_le_bytes()); // n
        d.push(0b0000_0010); // bitmap: column 2 is NULL
        let var_off = d.len() as u16;
        d[2..4].copy_from_slice(&var_off.to_le_bytes());
        d.extend(2u16.to_le_bytes()); // end of variable column 128
        d.extend(b"ab");
        let r = record(&t, &d, &BTreeMap::new(), false).expect("record");
        assert_eq!(r.get("id"), Some(&EseValue::Int(7)));
        assert_eq!(r.get("when"), None, "NULL date is not 1899-12-30");
        assert_eq!(
            r.get("tag"),
            Some(&EseValue::Binary(vec![0xAA, 0xBB, 0xCC]))
        );
        assert_eq!(r.get("n"), Some(&EseValue::Int(513)));
        assert_eq!(r.get("name"), Some(&EseValue::Text("ab".into())));
        // Truncated and damaged records: no panic.
        for cut in 0..d.len() {
            let _ = record(&t, &d[..cut], &BTreeMap::new(), false);
        }
        for m in crate::value::corrupt_variants(&d, 2000) {
            let _ = record(&t, &m, &BTreeMap::new(), false);
            let _ = record(&t, &m, &BTreeMap::new(), true);
        }
    }
}
