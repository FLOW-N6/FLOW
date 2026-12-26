//! Deleted rows from the unallocated space of a SQLite file (canonical-data-layer Q3).
//!
//! When SQLite deletes a row, its cell often remains completely in the page: in the area
//! between the pointer list and the cell content (after defragmenting a page or when a
//! leaf page became an interior page) or in a freeblock. Searched there are **intact**
//! cells of a table leaf page (payload length, rowid, record header, values, without overflow, at least
//! three quarters of the table's columns),
//! only in pages belonging to the B-tree of a table – so it is certain which table the
//! cell belonged to. A cell is taken over only if its rowid **no longer** exists in the table:
//! copies of rows that still exist (they remain e.g. when a page is split) are
//! not deleted data.
//!
//! The rows found are written back into a copy of the database (in memory); the
//! description's query runs on this copy as on a WAL state
//! ([`super::sqlite_history`], state `carved`). So the same joins and fields apply.
//!
//! Not read: cells with overflow pages, cells whose start is overwritten (freeblock header),
//! freelist pages (without a B-tree no reliable table), tables without rowid.

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OpenFlags};
use std::collections::{BTreeMap, HashSet};

/// Name of the state in `recovered:<state>:rowid:<n>`.
pub const STATE: &str = "carved";

/// Maximum number of recovered cells per file (protection against false hits en masse).
pub const MAX_CELLS: usize = 200_000;

struct Table {
    name: String,
    root: u32,
    /// Columns in the record: all but the virtual generated ones, which are not stored.
    ncols: usize,
    /// Positions of the stored generated columns in the record, ascending. SQLite computes them
    /// when a row is written back.
    generated: Vec<usize>,
    /// Index of the column that is the rowid (`INTEGER PRIMARY KEY`); the record holds NULL there.
    ipk: Option<usize>,
}

/// A recovered row.
#[derive(Debug, Clone, PartialEq)]
pub struct Cell {
    pub table: String,
    pub rowid: i64,
    pub values: Vec<SqlValue>,
    /// Column that is the rowid (NULL in the record); omitted when writing back.
    pub ipk: Option<usize>,
}

fn varint(b: &[u8], at: usize) -> Option<(u64, usize)> {
    let mut v: u64 = 0;
    for i in 0..9 {
        let c = *b.get(at + i)?;
        if i == 8 {
            return Some(((v << 8) | u64::from(c), at + 9));
        }
        v = (v << 7) | u64::from(c & 0x7f);
        if c < 0x80 {
            return Some((v, at + i + 1));
        }
    }
    None
}

/// Size of the value for a serial type; `None` for the reserved types 10 and 11.
fn serial_size(t: u64) -> Option<usize> {
    Some(match t {
        0 | 8 | 9 => 0,
        1..=4 => t as usize,
        5 => 6,
        6 | 7 => 8,
        10 | 11 => return None,
        _ => ((t - 12) / 2) as usize,
    })
}

fn decode_value(t: u64, raw: &[u8], enc: u8) -> Option<SqlValue> {
    Some(match t {
        0 => SqlValue::Null,
        1..=6 => {
            let mut v: i64 = if raw.first().is_some_and(|b| b & 0x80 != 0) {
                -1
            } else {
                0
            };
            for b in raw {
                v = (v << 8) | i64::from(*b);
            }
            SqlValue::Integer(v)
        }
        7 => SqlValue::Real(f64::from_be_bytes(raw.try_into().ok()?)),
        8 => SqlValue::Integer(0),
        9 => SqlValue::Integer(1),
        t if t >= 12 && t % 2 == 0 => SqlValue::Blob(raw.to_vec()),
        _ => SqlValue::Text(match enc {
            2 | 3 => {
                if !raw.len().is_multiple_of(2) {
                    return None;
                }
                let units: Vec<u16> = raw
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| {
                        if enc == 2 {
                            u16::from_le_bytes(*c)
                        } else {
                            u16::from_be_bytes(*c)
                        }
                    })
                    .collect();
                String::from_utf16(&units).ok()?
            }
            _ => std::str::from_utf8(raw).ok()?.to_string(),
        }),
    })
}

/// Opens a database image in memory (`read_only`: read-only, otherwise modifiable).
pub(super) fn open_image(bytes: &[u8], read_only: bool) -> Option<Connection> {
    if bytes.len() < 100 || !bytes.starts_with(b"SQLite format 3\0") {
        return None;
    }
    // Open without WAL (file format "legacy"): only the file header is copied and adjusted, the
    // rest is read directly from `bytes` (no second copy of the whole database).
    let mut head = [0u8; 100];
    head.copy_from_slice(&bytes[..100]);
    head[18] = 1;
    head[19] = 1;
    let mut conn = Connection::open_with_flags(
        ":memory:",
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let len = bytes.len();
    let reader = std::io::Read::chain(&head[..], &bytes[100..]);
    conn.deserialize_read_exact("main", reader, len, read_only)
        .ok()?;
    let _ = conn.execute_batch("PRAGMA trusted_schema = OFF;");
    super::sqlite::register_helpers(&conn).ok()?;
    super::sqlite::watch(&conn, len as u64);
    Some(conn)
}

fn tables(conn: &Connection) -> Vec<Table> {
    let Ok(mut st) = conn.prepare(
        "SELECT name, rootpage, sql FROM sqlite_master WHERE type = 'table' AND rootpage > 0 ORDER BY rootpage",
    ) else {
        return Vec::new();
    };
    let rows: Vec<(String, i64, Option<String>)> = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .map(|it| it.flatten().collect())
        .unwrap_or_default();
    let mut out = Vec::new();
    for (name, root, sql) in rows {
        let without_rowid = sql.as_deref().is_some_and(|s| {
            s.to_ascii_uppercase()
                .replace(char::is_whitespace, "")
                .contains("WITHOUTROWID")
        });
        if without_rowid || name.starts_with("sqlite_") {
            continue;
        }
        let Ok(root) = u32::try_from(root) else {
            continue;
        };
        let Ok(mut info) = conn.prepare(&format!(
            "PRAGMA table_xinfo(\"{}\")",
            name.replace('"', "\"\"")
        )) else {
            continue;
        };
        // (type, position in the primary key, hidden: 2 virtual and 3 stored generated column)
        let mut cols: Vec<(String, i64, i64)> = info
            .query_map([], |r| {
                Ok((
                    r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    r.get(5)?,
                    r.get(6)?,
                ))
            })
            .map(|it| it.flatten().collect())
            .unwrap_or_default();
        cols.retain(|c| c.2 != 2);
        if cols.is_empty() {
            continue;
        }
        let pks: Vec<usize> = cols
            .iter()
            .enumerate()
            .filter(|(_, c)| c.1 > 0)
            .map(|(i, _)| i)
            .collect();
        let ipk = match pks.as_slice() {
            [i] if cols[*i].0.eq_ignore_ascii_case("INTEGER") => Some(*i),
            _ => None,
        };
        out.push(Table {
            name,
            root,
            ncols: cols.len(),
            generated: (0..cols.len()).filter(|&i| cols[i].2 == 3).collect(),
            ipk,
        });
    }
    out
}

struct Layout<'a> {
    img: &'a [u8],
    ps: usize,
    usable: usize,
}

impl Layout<'_> {
    fn page(&self, no: u32) -> Option<&[u8]> {
        let at = (no as usize).checked_sub(1)?.checked_mul(self.ps)?;
        self.img.get(at..at + self.ps)
    }

    /// Offset of the page header (page 1 starts with the 100-byte file header).
    fn head(no: u32) -> usize {
        if no == 1 { 100 } else { 0 }
    }

    fn u16(p: &[u8], at: usize) -> usize {
        p.get(at..at + 2)
            .map_or(0, |b| usize::from(u16::from_be_bytes([b[0], b[1]])))
    }

    fn u32(p: &[u8], at: usize) -> u32 {
        p.get(at..at + 4)
            .map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// All pages (interior and leaves) of the table B-tree from `root`.
    fn tree(&self, root: u32, seen: &mut HashSet<u32>, out: &mut Vec<u32>) {
        // A page is marked when it is pushed, not only when visited: so each is at most
        // once on the stack, even if a damaged file points from every interior page to the same
        // children (otherwise the stack would grow with pages × cells).
        let mut stack = Vec::new();
        let push = |stack: &mut Vec<u32>, seen: &mut HashSet<u32>, no: u32| {
            if no != 0 && self.page(no).is_some() && seen.insert(no) {
                stack.push(no);
            }
        };
        push(&mut stack, seen, root);
        while let Some(no) = stack.pop() {
            let Some(p) = self.page(no) else { continue };
            let h = Self::head(no);
            match p.get(h) {
                Some(0x0D) => out.push(no),
                Some(0x05) => {
                    out.push(no);
                    // There are no more pointers than fit into the page.
                    let n = Self::u16(p, h + 3).min(self.ps.saturating_sub(h + 12) / 2);
                    for i in 0..n {
                        let cp = Self::u16(p, h + 12 + 2 * i);
                        push(&mut stack, seen, Self::u32(p, cp));
                    }
                    push(&mut stack, seen, Self::u32(p, h + 8));
                }
                _ => {}
            }
        }
    }

    /// Unallocated areas of a page: the gap before the cell content and the freeblocks.
    fn free_regions(&self, no: u32) -> Vec<(usize, usize)> {
        let Some(p) = self.page(no) else {
            return Vec::new();
        };
        let h = Self::head(no);
        let hdr = if p[h] == 0x05 { 12 } else { 8 };
        let n = Self::u16(p, h + 3);
        let start = Self::u16(p, h + 5);
        let content = if start == 0 { 65_536 } else { start }.min(self.usable);
        let mut out = Vec::new();
        let gap_from = h + hdr + 2 * n;
        if gap_from < content {
            out.push((gap_from, content));
        }
        let mut f = Self::u16(p, h + 1);
        let mut guard = 0;
        while f >= 4 && f + 4 <= self.usable && guard < 10_000 {
            let size = Self::u16(p, f + 2);
            if size < 4 || f + size > self.usable {
                break;
            }
            out.push((f, f + size));
            // Freeblocks are in ascending order. A pointer backwards (cycle in a
            // damaged page) would make the same areas be searched up to 10,000 times.
            let next = Self::u16(p, f);
            if next != 0 && next < f + size {
                break;
            }
            f = next;
            guard += 1;
        }
        out
    }
}

/// Tries to read an intact cell of a table leaf page at `at`; returns rowid, values and
/// the end of the cell.
fn cell_at(
    p: &[u8],
    at: usize,
    end: usize,
    t: &Table,
    max_local: usize,
    enc: u8,
) -> Option<(i64, Vec<SqlValue>, usize)> {
    let (len, a) = varint(p, at)?;
    let len = usize::try_from(len).ok()?;
    if len < 2 || len > max_local {
        return None;
    }
    let (rowid, b) = varint(p, a)?;
    let (hlen, c) = varint(p, b)?;
    let hlen = usize::try_from(hlen).ok()?;
    if hlen < 2 || hlen > len || b + len > end {
        return None;
    }
    let mut types = Vec::new();
    let mut q = c;
    while q < b + hlen {
        // More types than columns: not a cell of this table. Stop here instead of parsing a
        // header of up to a page's length at every byte position of the free area.
        if types.len() == t.ncols {
            return None;
        }
        let (st, next) = varint(p, q)?;
        serial_size(st)?;
        types.push(st);
        q = next;
    }
    // At least three quarters of the columns: older rows have fewer after `ALTER TABLE … ADD COLUMN`,
    // fragments (one or two values that happen to look like a cell) considerably fewer.
    let min_cols = (t.ncols * 3).div_ceil(4).max(1);
    if q != b + hlen || types.len() < min_cols {
        return None;
    }
    // Types from garbage data can state huge sizes: sum up without overflow.
    let body = types
        .iter()
        .map(|s| serial_size(*s).unwrap_or(0))
        .fold(0usize, usize::saturating_add);
    if hlen.checked_add(body) != Some(len) {
        return None;
    }
    if let Some(i) = t.ipk
        && types.get(i).is_some_and(|s| *s != 0)
    {
        return None;
    }
    let mut pos = b + hlen;
    let mut values = Vec::with_capacity(types.len());
    for st in types {
        let n = serial_size(st)?;
        values.push(decode_value(st, p.get(pos..pos + n)?, enc)?);
        pos += n;
    }
    Some((rowid as i64, values, b + len))
}

/// Searches for intact deleted cells; result ordered by page and position.
pub fn carve(img: &[u8]) -> Vec<Cell> {
    let Some(conn) = open_image(img, true) else {
        return Vec::new();
    };
    let ps = match u16::from_be_bytes([img[16], img[17]]) {
        1 => 65_536,
        n => usize::from(n),
    };
    if ps < 512 || !img.len().is_multiple_of(ps) {
        return Vec::new();
    }
    let usable = ps.saturating_sub(usize::from(img[20]));
    let enc = img[56..60]
        .iter()
        .fold(0u32, |a, b| (a << 8) | u32::from(*b)) as u8;
    let lay = Layout { img, ps, usable };
    let max_local = usable.saturating_sub(35);
    let tables = tables(&conn);
    let mut seen = HashSet::new();
    let mut owned: BTreeMap<u32, usize> = BTreeMap::new();
    for (ti, t) in tables.iter().enumerate() {
        let mut pages = Vec::new();
        lay.tree(t.root, &mut seen, &mut pages);
        for no in pages {
            owned.insert(no, ti);
        }
    }
    let mut out: Vec<Cell> = Vec::new();
    let mut taken: HashSet<(usize, i64)> = HashSet::new();
    // Build the query once per table, not per cell found.
    let exists_sql: Vec<String> = tables
        .iter()
        .map(|t| {
            format!(
                "SELECT 1 FROM \"{}\" WHERE _rowid_ = ?1",
                t.name.replace('"', "\"\"")
            )
        })
        .collect();
    let exists = |conn: &Connection, ti: usize, rowid: i64| -> bool {
        conn.prepare_cached(&exists_sql[ti])
            .and_then(|mut st| st.exists([rowid]))
            .unwrap_or(true)
    };
    for (&no, &ti) in &owned {
        let t = &tables[ti];
        let Some(p) = lay.page(no) else { continue };
        for (from, to) in lay.free_regions(no) {
            let mut at = from;
            while at + 3 < to {
                match cell_at(p, at, to, t, max_local, enc) {
                    Some((rowid, mut values, end)) => {
                        if !taken.contains(&(ti, rowid)) && !exists(&conn, ti, rowid) {
                            taken.insert((ti, rowid));
                            let mut i = 0;
                            values.retain(|_| {
                                i += 1;
                                !t.generated.contains(&(i - 1))
                            });
                            let before = |i: usize| t.generated.iter().filter(|&&g| g < i).count();
                            out.push(Cell {
                                table: t.name.clone(),
                                rowid,
                                values,
                                ipk: t.ipk.map(|i| i - before(i)),
                            });
                            if out.len() >= MAX_CELLS {
                                return out;
                            }
                        }
                        at = end;
                    }
                    None => at += 1,
                }
            }
        }
    }
    out
}

/// Builds the state `carved`: the database plus the recovered rows. `None` if there
/// are none. Triggers and foreign keys are off in the copy; rows that violate a constraint
/// (UNIQUE, NOT NULL) are missing.
pub fn open_carved(img: &[u8]) -> Option<Connection> {
    open_carved_cells(img, &carve(img))
}

/// The columns of a table that can be written (no generated ones), as in [`Cell::values`].
fn writable_columns(conn: &Connection, table: &str) -> Vec<String> {
    conn.prepare("SELECT name FROM pragma_table_xinfo(?1) WHERE hidden = 0 ORDER BY cid")
        .and_then(|mut st| {
            st.query_map([table], |r| r.get::<_, String>(0))
                .map(|it| it.flatten().collect())
        })
        .unwrap_or_default()
}

/// Like [`open_carved`], with the cells already found by [`carve`] for the same image.
pub fn open_carved_cells(img: &[u8], cells: &[Cell]) -> Option<Connection> {
    if cells.is_empty() {
        return None;
    }
    let conn = open_image(img, false)?;
    conn.execute_batch("PRAGMA foreign_keys = OFF;").ok()?;
    let triggers: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'trigger'")
        .and_then(|mut st| {
            st.query_map([], |r| r.get::<_, String>(0))
                .map(|it| it.flatten().collect())
        })
        .unwrap_or_default();
    for t in triggers {
        let _ = conn.execute_batch(&format!(
            "DROP TRIGGER IF EXISTS \"{}\";",
            t.replace('"', "\"\"")
        ));
    }
    let mut inserted = 0usize;
    // Look up the rowid name and columns once per table (not per cell), prepare the statement once per
    // (table, column count), everything in one transaction.
    let mut meta: std::collections::HashMap<&str, Option<(&'static str, Vec<String>)>> =
        std::collections::HashMap::new();
    let _ = conn.execute_batch("BEGIN");
    for c in cells {
        let Some((rid, names)) = meta
            .entry(c.table.as_str())
            .or_insert_with(|| {
                super::sqlite::rowid_name(&conn, &c.table)
                    .map(|rid| (rid, writable_columns(&conn, &c.table)))
            })
            .as_ref()
        else {
            continue;
        };
        if names.len() < c.values.len() {
            continue;
        }
        let mut cols: Vec<String> = Vec::new();
        let mut params: Vec<&SqlValue> = Vec::with_capacity(c.values.len() + 1);
        let rowid = SqlValue::Integer(c.rowid);
        params.push(&rowid);
        for (i, (n, v)) in names.iter().zip(&c.values).enumerate() {
            if Some(i) == c.ipk {
                continue;
            }
            cols.push(format!("\"{}\"", n.replace('"', "\"\"")));
            params.push(v);
        }
        if cols.is_empty() {
            continue;
        }
        let marks = (0..=cols.len())
            .map(|i| format!("?{}", i + 1))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "INSERT OR IGNORE INTO \"{}\" ({rid}, {}) VALUES ({marks})",
            c.table.replace('"', "\"\""),
            cols.join(", ")
        );
        if let Ok(n) = conn
            .prepare_cached(&sql)
            .and_then(|mut st| st.execute(rusqlite::params_from_iter(params)))
        {
            inserted += n;
        }
    }
    let _ = conn.execute_batch("COMMIT");
    if inserted == 0 {
        return None;
    }
    let _ = conn.execute_batch("PRAGMA query_only = ON;");
    Some(conn)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A DB whose deleted rows remain in the page as intact cells
    /// (secure_delete off, as on the devices).
    fn db(dir: &std::path::Path) -> Vec<u8> {
        let p = dir.join("c.sqlite");
        let c = Connection::open(&p).expect("open");
        c.execute_batch(
            "PRAGMA secure_delete = OFF; PRAGMA page_size = 4096;
             CREATE TABLE t (id INTEGER PRIMARY KEY, body TEXT, n INTEGER);
             CREATE TABLE u (x TEXT);",
        )
        .expect("init");
        for i in 1..=400 {
            c.execute(
                "INSERT INTO t (id, body, n) VALUES (?1, ?2, ?3)",
                rusqlite::params![i, format!("Nachricht Nummer {i} mit etwas Text"), i * 10],
            )
            .expect("ins");
        }
        c.execute_batch("INSERT INTO u VALUES ('bleibt');")
            .expect("u");
        // Deleted: the 3 most recent rows, one at a time from the end. They lie at the start of the
        // cell content; SQLite only moves its start, the cells remain intact.
        // 200 is deleted from the middle of the page: there the freeblock header overwrites the
        // start of the cell; the cell is no longer reliably readable.
        c.execute_batch(
            "DELETE FROM t WHERE id = 400; DELETE FROM t WHERE id = 399;
             DELETE FROM t WHERE id = 398; DELETE FROM t WHERE id = 200;",
        )
        .expect("del");
        drop(c);
        std::fs::read(&p).expect("read")
    }

    #[test]
    fn finds_intact_deleted_cells_only() {
        let dir = tempfile::tempdir().expect("dir");
        let img = db(dir.path());
        let cells = carve(&img);
        let ids: Vec<i64> = cells.iter().map(|c| c.rowid).collect();
        for want in [398, 399, 400] {
            assert!(ids.contains(&want), "{want} missing: {ids:?}");
        }
        // No cell of a row that still exists.
        assert!(
            cells.iter().all(|c| c.rowid >= 398 || c.rowid == 200),
            "{ids:?}"
        );
        let c = cells.iter().find(|c| c.rowid == 399).expect("399");
        assert_eq!(c.table, "t");
        assert_eq!(
            c.values,
            vec![
                SqlValue::Null,
                SqlValue::Text("Nachricht Nummer 399 mit etwas Text".into()),
                SqlValue::Integer(3990)
            ]
        );
        let conn = open_carved(&img).expect("state");
        let (body, n): (String, i64) = conn
            .query_row("SELECT body, n FROM t WHERE id = 400", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .expect("row");
        assert_eq!(body, "Nachricht Nummer 400 mit etwas Text");
        assert_eq!(n, 4000);
        let total: i64 = conn
            .query_row("SELECT COUNT(*) FROM t", [], |r| r.get(0))
            .expect("count");
        assert_eq!(total as usize, 396 + cells.len());
    }

    /// Generated columns: virtual ones are not in the record, stored ones are, and neither can be
    /// written back.
    #[test]
    fn tables_with_generated_columns() {
        let dir = tempfile::tempdir().expect("dir");
        let p = dir.path().join("g.sqlite");
        let c = Connection::open(&p).expect("open");
        c.execute_batch(
            "PRAGMA secure_delete = OFF;
             CREATE TABLE t (a TEXT, s TEXT AS (a || '!') STORED, v TEXT AS (a || '?') VIRTUAL,
                             id INTEGER PRIMARY KEY, b TEXT);",
        )
        .expect("init");
        for i in 1..=5 {
            c.execute(
                "INSERT INTO t (id, a, b) VALUES (?1, ?2, 'b')",
                rusqlite::params![i, format!("text {i}")],
            )
            .expect("ins");
        }
        c.execute_batch("DELETE FROM t WHERE id = 5;").expect("del");
        drop(c);
        let img = std::fs::read(&p).expect("read");
        let cells = carve(&img);
        assert_eq!(cells.len(), 1);
        assert_eq!((cells[0].rowid, cells[0].ipk), (5, Some(1)));
        let conn = open_carved(&img).expect("state");
        let row: (String, String, String, String) = conn
            .query_row("SELECT a, s, v, b FROM t WHERE id = 5", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .expect("row");
        assert_eq!(
            row,
            (
                "text 5".into(),
                "text 5!".into(),
                "text 5?".into(),
                "b".into()
            )
        );
    }

    #[test]
    fn nothing_deleted_nothing_found() {
        let dir = tempfile::tempdir().expect("dir");
        let p = dir.path().join("n.sqlite");
        let c = Connection::open(&p).expect("open");
        c.execute_batch(
            "CREATE TABLE t (id INTEGER PRIMARY KEY, body TEXT);
             INSERT INTO t (body) VALUES ('a'), ('b');",
        )
        .expect("init");
        drop(c);
        let img = std::fs::read(&p).expect("read");
        assert!(carve(&img).is_empty());
        assert!(open_carved(&img).is_none());
    }

    /// Damaged pages: a freeblock that points to itself, and an interior page that
    /// claims 65,535 cells and points to itself. Every area and every page counts
    /// exactly once.
    #[test]
    fn cyclic_freeblocks_and_self_referencing_pages_are_visited_once() {
        let ps = 4096usize;
        let mut img = vec![0u8; 3 * ps];
        // Page 2: leaf, cell content from 50, first freeblock at 100 (size 50, next: 100).
        let p2 = ps;
        img[p2] = 0x0D;
        img[p2 + 1..p2 + 3].copy_from_slice(&100u16.to_be_bytes());
        img[p2 + 5..p2 + 7].copy_from_slice(&50u16.to_be_bytes());
        img[p2 + 100..p2 + 102].copy_from_slice(&100u16.to_be_bytes());
        img[p2 + 102..p2 + 104].copy_from_slice(&50u16.to_be_bytes());
        // Page 3: interior page with 0xFFFF cells, right pointer to itself.
        let p3 = 2 * ps;
        img[p3] = 0x05;
        img[p3 + 3..p3 + 5].copy_from_slice(&u16::MAX.to_be_bytes());
        img[p3 + 8..p3 + 12].copy_from_slice(&3u32.to_be_bytes());
        // Pointer 0 points to a cell whose child is page 3 again; pointer 1 to page 2.
        img[p3 + 12..p3 + 14].copy_from_slice(&200u16.to_be_bytes());
        img[p3 + 200..p3 + 204].copy_from_slice(&3u32.to_be_bytes());
        img[p3 + 14..p3 + 16].copy_from_slice(&300u16.to_be_bytes());
        img[p3 + 300..p3 + 304].copy_from_slice(&2u32.to_be_bytes());
        let lay = Layout {
            img: &img,
            ps,
            usable: ps,
        };
        assert_eq!(lay.free_regions(2), vec![(8, 50), (100, 150)]);
        let mut seen = HashSet::new();
        let mut pages = Vec::new();
        lay.tree(3, &mut seen, &mut pages);
        pages.sort_unstable();
        assert_eq!(pages, vec![2, 3]);
    }

    #[test]
    fn garbage_never_panics() {
        let dir = tempfile::tempdir().expect("dir");
        let img = db(dir.path());
        let mut x: u32 = 7;
        for _ in 0..30 {
            let mut m = img.clone();
            for _ in 0..200 {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                let at = 100 + (x as usize) % (m.len() - 100);
                m[at] = (x >> 16) as u8;
            }
            let _ = carve(&m);
            let _ = open_carved(&m);
        }
        let _ = carve(b"SQLite format 3\0");
        let _ = carve(&[]);
    }
}
