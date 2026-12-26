//! Reading damaged case files (hardening): detect what is wrong and salvage what is readable.
//!
//! Real cases sit on broken storage media, are half copied or come from a
//! cancelled run. The viewer should still open them, read-only and with a clear message:
//!
//! - [`open_raw`]: opens read-only; if that fails (leftovers of a cancelled run `-wal`/
//!   `-journal` in a write-protected folder, locked file), then with `immutable=1`: SQLite
//!   reads only the main file, without locks and without WAL.
//! - [`diagnose`]: cheap checks on opening (header, truncated file, schema against the
//!   migrations, first/last row of every table, `quick_check` for small files).
//! - [`salvage`]: copies everything readable into a new case file (in blocks via `INSERT … SELECT`,
//!   row by row only around unreadable pages), adds missing tables/columns empty and rebuilds
//!   indexes and the full-text index.
//! - [`quick_check`]: full check, cancellable (the viewer runs it in the background for large
//!   files).
//!
//! The case file itself is never changed.

use crate::{CaseError, MIGRATIONS, Result, SCHEMA_VERSION};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Up to this size `quick_check` already runs on opening (a few seconds).
pub const QUICK_CHECK_MAX: u64 = 256 << 20;

/// At most this many messages from `quick_check`.
const CHECK_LINES: u32 = 20;

fn flags() -> OpenFlags {
    OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_URI
}

fn probe(c: &Connection) -> rusqlite::Result<()> {
    c.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))
}

/// URI `file:…?immutable=1` for `path`: only the main file, without locks, without `-wal`/`-journal`.
/// Same encoding as [`crate::fall::sqlite_uri`] (Windows drive, UNC and verbatim paths); `None`
/// for a path that is not UTF-8 (a lossy URI would name a different file).
pub fn immutable_uri(path: &Path) -> Option<String> {
    let abs = std::path::absolute(path).ok()?;
    abs.to_str()?;
    Some(crate::fall::sqlite_uri(&abs, true))
}

/// Opens `path` read-only; `true` = readable only with `immutable=1` (WAL/journal not taken into account,
/// no lock). Last attempt with `writable_schema`: SQLite then also reads a truncated
/// file (page count in the header larger than the file) instead of rejecting it entirely; the connection
/// stays read-only.
pub fn open_raw(path: &Path) -> Result<(Connection, bool)> {
    // Locked file: do not wait long, read without a lock instead.
    // The short wait comes first: rusqlite opens with 5 s, and `untrusted_schema` already
    // reads the schema.
    let first = Connection::open_with_flags(path, flags()).and_then(|c| {
        c.busy_timeout(Duration::from_millis(300))?;
        crate::untrusted_schema(&c)?;
        probe(&c)?;
        c.busy_timeout(Duration::from_secs(5))?;
        Ok(c)
    });
    match first {
        Ok(c) => Ok((c, false)),
        Err(e) => {
            if let Some(uri) = immutable_uri(path) {
                for tolerant in [false, true] {
                    let c = Connection::open_with_flags(&uri, flags()).and_then(|c| {
                        crate::untrusted_schema(&c)?;
                        if tolerant {
                            c.execute_batch("PRAGMA writable_schema = ON;")?;
                            // The schema was unreadable when the connection opened: the
                            // folding tokenizer (opt-in full text, `crate::fold`) comes now.
                            let _ = crate::fold::install(&c);
                        }
                        probe(&c).map(|_| c)
                    });
                    if let Ok(c) = c {
                        return Ok((c, true));
                    }
                }
            }
            Err(e.into())
        }
    }
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Runs `f` with a time budget; afterwards the query on `conn` is interrupted.
fn with_deadline<T>(
    conn: &Connection,
    budget: Duration,
    stop: &(dyn Fn() -> bool + Sync),
    f: impl FnOnce() -> T,
) -> T {
    let handle = conn.get_interrupt_handle();
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|s| {
        s.spawn(move || {
            let start = std::time::Instant::now();
            loop {
                match rx.recv_timeout(Duration::from_millis(100)) {
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        if start.elapsed() >= budget || stop() {
                            handle.interrupt();
                            return;
                        }
                    }
                    _ => return,
                }
            }
        });
        let out = f();
        let _ = tx.send(());
        out
    })
}

// ---------------------------------------------------------------------------------------------
// Diagnose

/// Result of [`diagnose`].
#[derive(Debug, Default, Clone)]
pub struct Diagnosis {
    /// Damage: reading without salvage would be incomplete or fails.
    pub problems: Vec<String>,
    /// Notes without need for salvage (WAL leftovers, newer schema, …).
    pub notes: Vec<String>,
    /// Schema version according to `meta`, if readable.
    pub schema: Option<u32>,
    /// Readable only with `immutable=1`.
    pub immutable: bool,
    /// `quick_check` ran completely (small file).
    pub checked: bool,
    pub size: u64,
}

impl Diagnosis {
    pub fn needs_salvage(&self) -> bool {
        !self.problems.is_empty()
    }
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut p = path.as_os_str().to_owned();
    p.push(suffix);
    PathBuf::from(p)
}

/// Database header: page size and page count according to the header (if valid).
fn header(path: &Path) -> std::io::Result<Option<(u64, Option<u64>)>> {
    use std::io::Read;
    let mut h = [0u8; 100];
    let mut f = std::fs::File::open(path)?;
    let mut n = 0;
    while n < h.len() {
        let k = f.read(&mut h[n..])?;
        if k == 0 {
            break;
        }
        n += k;
    }
    if n < 100 || &h[..16] != b"SQLite format 3\0" {
        return Ok(None);
    }
    let ps = u16::from_be_bytes([h[16], h[17]]);
    let page = if ps == 1 { 65536 } else { u64::from(ps) };
    if !(512..=65536).contains(&page) || !page.is_power_of_two() {
        return Ok(None);
    }
    let be = |i: usize| u32::from_be_bytes([h[i], h[i + 1], h[i + 2], h[i + 3]]);
    let pages = (be(24) == be(92) && be(28) > 0).then(|| u64::from(be(28)));
    Ok(Some((page, pages)))
}

/// Tables and their columns (without `sqlite_*`).
fn tables(c: &Connection, schema: &str) -> rusqlite::Result<BTreeMap<String, Vec<String>>> {
    let names: Vec<(String, bool)> = c
        .prepare(&format!(
            "SELECT name, coalesce(sql, '') LIKE 'CREATE VIRTUAL%' FROM {schema}.sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name"
        ))?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = BTreeMap::new();
    for (n, virt) in names {
        // Virtual tables only by name (reading their columns would mean opening them).
        if virt {
            out.insert(n, vec![]);
            continue;
        }
        let cols: Vec<String> = c
            .prepare(&format!("PRAGMA {schema}.table_info({})", quote(&n)))?
            .query_map([], |r| r.get(1))?
            .collect::<rusqlite::Result<_>>()?;
        out.insert(n, cols);
    }
    Ok(out)
}

/// Empty case file in memory with the migrations up to `version`.
fn reference(version: u32) -> rusqlite::Result<Connection> {
    let c = Connection::open_in_memory()?;
    let n = (version.clamp(1, SCHEMA_VERSION)) as usize;
    for m in MIGRATIONS.iter().take(n) {
        c.execute_batch(m)?;
    }
    Ok(c)
}

/// Tables and columns as a flat set (`t`, `t.c`).
fn items(t: &BTreeMap<String, Vec<String>>) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for (n, cols) in t {
        out.insert(n.clone());
        for c in cols {
            out.insert(format!("{n}.{c}"));
        }
    }
    out
}

/// Schema version, estimated from what is present (if `meta.schema_version` is missing): the highest
/// one of whose new tables/columns something is present.
fn infer_version(have: &BTreeMap<String, Vec<String>>) -> Option<u32> {
    let have = items(have);
    let mut prev = BTreeSet::new();
    let mut best = None;
    for v in 1..=SCHEMA_VERSION {
        let cur = items(&reference(v).and_then(|r| tables(&r, "main")).ok()?);
        if cur.difference(&prev).any(|i| have.contains(i)) {
            best = Some(v);
        }
        prev = cur;
    }
    best
}

/// Missing tables and columns compared with schema `version`.
fn missing(
    have: &BTreeMap<String, Vec<String>>,
    version: u32,
) -> rusqlite::Result<Vec<(String, Option<String>)>> {
    let r = reference(version)?;
    let want = tables(&r, "main")?;
    let mut out = vec![];
    for (t, cols) in want {
        match have.get(&t) {
            None => out.push((t, None)),
            Some(h) => {
                for c in cols {
                    if !h.contains(&c) {
                        out.push((t.clone(), Some(c)));
                    }
                }
            }
        }
    }
    Ok(out)
}

fn is_without_rowid(sql: &str) -> bool {
    sql.to_ascii_uppercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .contains("WITHOUT ROWID")
}

/// Reads the first and last row of every table (all columns): catches truncated files and
/// destroyed pages at the edge of the B-trees without reading the whole file.
fn probe_tables(c: &Connection) -> Vec<String> {
    let mut out = vec![];
    let list: rusqlite::Result<Vec<(String, String)>> = c
        .prepare("SELECT name, coalesce(sql, '') FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
        .and_then(|mut s| {
            s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()
        });
    let list = match list {
        Ok(l) => l,
        Err(e) => return vec![format!("Schema not readable: {e}")],
    };
    for (t, sql) in list {
        if sql.to_ascii_uppercase().starts_with("CREATE VIRTUAL") {
            continue;
        }
        let mut sqls = vec![format!("SELECT * FROM {} LIMIT 1", quote(&t))];
        if !is_without_rowid(&sql) {
            sqls.push(format!(
                "SELECT * FROM {} ORDER BY rowid DESC LIMIT 1",
                quote(&t)
            ));
        }
        for q in sqls {
            let r = c
                .query_row(&q, [], |r| {
                    for i in 0..r.as_ref().column_count() {
                        r.get_ref(i)?;
                    }
                    Ok(())
                })
                .optional();
            if let Err(e) = r {
                out.push(format!("Table {t} not fully readable ({e})"));
                break;
            }
        }
    }
    out
}

/// Cheap check on opening. Reads the whole file only if it is small
/// ([`QUICK_CHECK_MAX`]).
pub fn diagnose(path: &Path) -> Diagnosis {
    let mut d = Diagnosis {
        size: std::fs::metadata(path).map(|m| m.len()).unwrap_or(0),
        ..Default::default()
    };
    for s in ["-wal", "-journal"] {
        if let Ok(m) = std::fs::metadata(sidecar(path, s))
            && m.len() > 0
        {
            d.notes.push(format!(
                "Leftovers of a cancelled write ({s}, {} bytes) next to the case file.",
                m.len()
            ));
        }
    }
    match header(path) {
        Ok(None) => {
            d.problems
                .push("No valid SQLite header (file empty, truncated or overwritten).".into());
            return d;
        }
        Err(e) => {
            d.problems.push(format!("File not readable: {e}"));
            return d;
        }
        Ok(Some((page, pages))) => {
            if let Some(n) = pages {
                let want = n.saturating_mul(page);
                if d.size < want {
                    d.problems.push(format!(
                        "Case file truncated: {} of {} bytes present.",
                        d.size, want
                    ));
                }
            }
            if !d.size.is_multiple_of(page) {
                d.notes.push(format!(
                    "File size is not a multiple of the page size ({page})."
                ));
            }
        }
    }
    let conn = match open_raw(path) {
        Ok((c, imm)) => {
            if imm {
                d.immutable = true;
                d.notes.push(
                    "Readable only without lock and without WAL/journal (locked or leftovers of a cancelled run); data that is only in the WAL is missing."
                        .into(),
                );
            }
            c
        }
        Err(e) => {
            d.problems.push(format!("Opening failed: {e}"));
            return d;
        }
    };
    let have = match tables(&conn, "main") {
        Ok(t) => t,
        Err(e) => {
            d.problems.push(format!("Schema not readable: {e}"));
            return d;
        }
    };
    d.schema = crate::schema_version(&conn).ok();
    let version = match d.schema {
        Some(v) => {
            if v > SCHEMA_VERSION {
                d.notes.push(format!(
                    "Schema version {v} is newer than this version ({SCHEMA_VERSION}); unknown parts are not shown."
                ));
            }
            v
        }
        None => {
            d.problems
                .push("meta.schema_version missing or not readable.".into());
            infer_version(&have).unwrap_or(1)
        }
    };
    match missing(&have, version) {
        Ok(m) if !m.is_empty() => {
            let list: Vec<String> = m
                .iter()
                .take(12)
                .map(|(t, c)| match c {
                    Some(c) => format!("{t}.{c}"),
                    None => t.clone(),
                })
                .collect();
            d.problems.push(format!(
                "Missing for schema {version}: {}{}",
                list.join(", "),
                if m.len() > 12 { " …" } else { "" }
            ));
        }
        Ok(_) => {}
        Err(e) => d.problems.push(format!("Schema comparison failed: {e}")),
    }
    d.problems.extend(probe_tables(&conn));
    if d.size <= QUICK_CHECK_MAX && d.problems.is_empty() {
        match check_conn(&conn, Duration::from_secs(30), &|| false) {
            Ok(p) => {
                d.checked = true;
                d.problems.extend(p);
            }
            Err(e) => d.notes.push(format!("Integrity check not finished: {e}")),
        }
    }
    d
}

fn check_conn(
    conn: &Connection,
    budget: Duration,
    stop: &(dyn Fn() -> bool + Sync),
) -> Result<Vec<String>> {
    let r = with_deadline(conn, budget, stop, || -> rusqlite::Result<Vec<String>> {
        let mut st = conn.prepare(&format!("PRAGMA quick_check({CHECK_LINES})"))?;
        let rows = st.query_map([], |r| r.get::<_, Option<String>>(0))?;
        let mut out = vec![];
        for r in rows {
            out.push(r?.unwrap_or_default());
        }
        Ok(out)
    });
    match r {
        Ok(lines) if lines.len() == 1 && lines[0] == "ok" => Ok(vec![]),
        Ok(lines) => Ok(vec![format!("Integrity check: {}", lines.join("; "))]),
        // Damage that already aborts the check.
        Err(rusqlite::Error::SqliteFailure(f, m))
            if matches!(
                f.code,
                rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase
            ) =>
        {
            Ok(vec![format!(
                "Integrity check: {}",
                m.unwrap_or_else(|| f.to_string())
            )])
        }
        Err(e) => Err(e.into()),
    }
}

/// Full check (`quick_check`) on its own connection; aborts as soon as `stop` is true.
/// Empty list: OK.
pub fn quick_check(path: &Path, stop: &(dyn Fn() -> bool + Sync)) -> Result<Vec<String>> {
    let (c, _) = open_raw(path)?;
    check_conn(&c, Duration::from_secs(24 * 3600), stop)
}

// ---------------------------------------------------------------------------------------------
// Salvage

/// Result of a table in [`salvage`].
#[derive(Debug, Default, Clone)]
pub struct TableSalvage {
    pub name: String,
    pub copied: u64,
    /// Individual rows that could not be read.
    pub lost_rows: u64,
    /// Skipped unreadable ranges (pages); how many rows were in them is unknown.
    pub damaged_ranges: u64,
    /// Rest of the table lost from an unreadable location on (tables without rowid).
    pub rest_lost: bool,
}

impl TableSalvage {
    pub fn lossless(&self) -> bool {
        self.lost_rows == 0 && self.damaged_ranges == 0 && !self.rest_lost
    }
}

#[derive(Debug, Default, Clone)]
pub struct SalvageReport {
    pub tables: Vec<TableSalvage>,
    /// Errors with schema objects and additions (compact).
    pub problems: Vec<String>,
    /// Added empty tables/columns.
    pub added: Vec<String>,
    pub schema: Option<u32>,
    /// A table, a column or part of the schema is lost as a whole: its rows appear in no entry of
    /// `tables`.
    pub incomplete: bool,
}

impl SalvageReport {
    pub fn lossless(&self) -> bool {
        !self.incomplete && self.tables.iter().all(TableSalvage::lossless)
    }

    /// One line for the UI.
    pub fn summary(&self) -> String {
        let rows: u64 = self.tables.iter().map(|t| t.copied).sum();
        let mut parts = vec![format!("{rows} rows salvaged")];
        let lossy: Vec<String> = self
            .tables
            .iter()
            .filter(|t| !t.lossless())
            .map(|t| {
                let mut s = format!("{} ({} read", t.name, t.copied);
                if t.damaged_ranges > 0 {
                    s.push_str(&format!(", {} unreadable ranges", t.damaged_ranges));
                }
                if t.lost_rows > 0 {
                    s.push_str(&format!(", {} rows discarded", t.lost_rows));
                }
                if t.rest_lost {
                    s.push_str(", rest unreadable");
                }
                s.push(')');
                s
            })
            .collect();
        if !lossy.is_empty() {
            parts.push(format!("Losses: {}", lossy.join(", ")));
        }
        if !self.added.is_empty() {
            parts.push(format!("added empty: {}", self.added.join(", ")));
        }
        if !self.problems.is_empty() {
            let mut p: Vec<String> = self.problems.iter().take(5).cloned().collect();
            if self.problems.len() > 5 {
                p.push("…".into());
            }
            parts.push(p.join("; "));
        }
        parts.join(". ")
    }
}

/// Shadow table of an FTS5 table with its rows directly after creation.
type Shadow = (String, Vec<Vec<rusqlite::types::Value>>);

struct Obj {
    kind: String,
    name: String,
    sql: String,
}

/// Copies everything readable from `src` into a new case file `dst` (replaced). Rows keep
/// their rowid; unreadable pages are skipped. Missing tables and columns of the
/// schema version are added empty, indexes and the full-text index are rebuilt.
/// `stop`: cancel (error).
pub fn salvage(src: &Path, dst: &Path, stop: &(dyn Fn() -> bool + Sync)) -> Result<SalvageReport> {
    salvage_with(src, dst, stop, true)
}

/// Like [`salvage`]; `bulk = false`: everything row by row (comparison in tests).
fn salvage_with(
    src: &Path,
    dst: &Path,
    stop: &(dyn Fn() -> bool + Sync),
    bulk: bool,
) -> Result<SalvageReport> {
    for s in ["", "-journal", "-wal", "-shm"] {
        let p = sidecar(dst, s);
        if p.exists() {
            std::fs::remove_file(&p)?;
        }
    }
    // Two connections: read errors of the source must not touch the destination's transaction.
    let uri = immutable_uri(src)
        .ok_or_else(|| CaseError::Other(format!("Path not readable: {}", src.display())))?;
    let s = Connection::open_with_flags(&uri, flags())?;
    crate::untrusted_schema(&s)?;
    // Read a truncated file and unreadable schema entries anyway.
    s.execute_batch("PRAGMA writable_schema = ON;")?;
    let c = Connection::open(dst)?;
    c.execute_batch(
        "PRAGMA journal_mode = MEMORY; PRAGMA synchronous = OFF; PRAGMA foreign_keys = OFF; PRAGMA temp_store = MEMORY; \
         PRAGMA cache_size = -262144;",
    )?;
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 8);
    // Sort indexes with several threads (speed only).
    let _ = c.execute_batch(&format!("PRAGMA threads = {threads};"));
    // The source is also attached to the destination: tables are copied in blocks with `INSERT … SELECT` (one
    // block per transaction; a read error discards only this block, which then runs row by row via
    // the second connection). If attaching fails, everything is copied row by row.
    let bulk = bulk
        && c.execute("ATTACH DATABASE ?1 AS src", [&uri]).is_ok()
        && c.execute_batch("PRAGMA writable_schema = ON; PRAGMA src.cache_size = -65536;")
            .is_ok()
        && c.query_row("SELECT count(*) FROM src.sqlite_master", [], |_| Ok(()))
            .is_ok();
    let mut rep = SalvageReport::default();
    // Schema of the source, as far as readable.
    let mut objs = vec![];
    {
        let mut st = s
            .prepare("SELECT type, name, sql FROM sqlite_master ORDER BY rowid")
            .map_err(|e| CaseError::NotACase(format!("schema not readable ({e})")))?;
        let mut rows = st
            .query([])
            .map_err(|e| CaseError::NotACase(format!("schema not readable ({e})")))?;
        loop {
            match rows.next() {
                Ok(Some(r)) => {
                    let kind: String = r.get(0).unwrap_or_default();
                    let name: String = r.get(1).unwrap_or_default();
                    let sql: Option<String> = r.get(2).unwrap_or_default();
                    if let Some(sql) = sql
                        && !name.starts_with("sqlite_")
                    {
                        objs.push(Obj { kind, name, sql });
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    rep.incomplete = true;
                    rep.problems
                        .push(format!("Schema only partly readable ({e})"));
                    break;
                }
            }
        }
    }
    if objs.is_empty() {
        return Err(CaseError::NotACase(
            "no readable tables (schema empty or destroyed)".into(),
        ));
    }
    c.execute_batch("BEGIN")?;
    let virtuals: Vec<&Obj> = objs
        .iter()
        .filter(|o| o.kind == "table" && o.sql.to_ascii_uppercase().starts_with("CREATE VIRTUAL"))
        .collect();
    let is_shadow = |n: &str| {
        virtuals
            .iter()
            .any(|v| n.len() > v.name.len() + 1 && n.starts_with(&format!("{}_", v.name)))
    };
    let mut copy: Vec<(String, bool)> = vec![];
    for o in objs.iter().filter(|o| o.kind == "table") {
        if virtuals.iter().any(|v| v.name == o.name) || is_shadow(&o.name) {
            continue;
        }
        match c.execute_batch(&o.sql) {
            Ok(()) => copy.push((o.name.clone(), is_without_rowid(&o.sql))),
            Err(e) => {
                rep.incomplete = true;
                rep.problems.push(format!("Table {}: {e}", o.name));
            }
        }
    }
    // Virtual tables (FTS5) create their shadow tables themselves; their rows are
    // taken over, the index is rebuilt on losses.
    // FTS5: name, shadow tables and their initial rows (format version in `_config`).
    let mut fts: Vec<(String, Vec<Shadow>)> = vec![];
    for v in &virtuals {
        match c.execute_batch(&v.sql) {
            Ok(()) => {
                let mut shadows = vec![];
                for o in objs
                    .iter()
                    .filter(|o| o.kind == "table" && is_shadow(&o.name))
                {
                    if o.name.starts_with(&format!("{}_", v.name)) {
                        let fresh = rows_of(&c, &o.name).unwrap_or_default();
                        if c.execute_batch(&format!("DELETE FROM main.{}", quote(&o.name)))
                            .is_ok()
                        {
                            copy.push((o.name.clone(), is_without_rowid(&o.sql)));
                            shadows.push((o.name.clone(), fresh));
                        }
                    }
                }
                if v.sql.to_ascii_lowercase().contains("fts5") {
                    fts.push((v.name.clone(), shadows));
                }
            }
            Err(e) => rep.problems.push(format!("Table {}: {e}", v.name)),
        }
    }
    // In blocks: copying in separate transactions (see `copy_table`); otherwise everything in one.
    if bulk {
        c.execute_batch("COMMIT")?;
    }
    let content_of = |f: &str| {
        objs.iter()
            .find(|o| o.name == f)
            .and_then(|o| content_table(&o.sql))
    };
    for (t, without_rowid) in &copy {
        if stop() {
            return Err(CaseError::Other("cancelled".into()));
        }
        // Shadow table of a full-text index whose content table has losses: the index is
        // rebuilt anyway, copying would be wasted work.
        if let Some((f, _)) = fts.iter().find(|(_, sh)| sh.iter().any(|(n, _)| n == t))
            && content_of(f)
                .is_some_and(|ct| rep.tables.iter().any(|x| x.name == ct && !x.lossless()))
        {
            continue;
        }
        let r = copy_table(&s, &c, t, *without_rowid, bulk, stop);
        match r {
            Ok(ts) => rep.tables.push(ts),
            Err(e) => {
                rep.problems.push(format!("Table {t}: {e}"));
                rep.tables.push(TableSalvage {
                    name: t.clone(),
                    rest_lost: true,
                    ..Default::default()
                });
            }
        }
    }
    if c.is_autocommit() {
        c.execute_batch("BEGIN")?;
    }
    // Rebuild the full-text index if rows are missing (its entries would otherwise point nowhere or
    // the format is destroyed): shadow tables back to the initial state, then `rebuild`.
    for (f, shadows) in &fts {
        let lossy = |name: &str| {
            rep.tables.iter().any(|t| {
                !t.lossless() && (t.name == name || t.name.starts_with(&format!("{name}_")))
            })
        };
        let content_lost = objs
            .iter()
            .find(|o| &o.name == f)
            .and_then(|o| content_table(&o.sql))
            .is_some_and(|t| lossy(&t));
        // Copied without read errors, but perhaps with unnoticed corrupted bytes: check the structure of the
        // index (without comparing with the content, `rank` 0); if it is broken, rebuild.
        if !(lossy(f) || content_lost)
            && c.execute_batch(&format!(
                "INSERT INTO main.{0}({0}, rank) VALUES ('integrity-check', 0)",
                quote(f)
            ))
            .is_ok()
        {
            continue;
        }
        if stop() {
            return Err(CaseError::Other("cancelled".into()));
        }
        let r = reset_shadows(&c, shadows).and_then(|_| rebuild_fts(&c, f, stop));
        if let Err(e) = r {
            rep.problems
                .push(format!("Full-text index {f} not rebuilt: {e}"));
        }
    }
    // Schema version: from the source or estimated; add missing tables/columns empty.
    let have = tables(&c, "main")?;
    let version = match crate::schema_version(&c) {
        Ok(v) => v,
        Err(_) => {
            let v = infer_version(&have).unwrap_or(1);
            c.execute_batch(
                "CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)",
            )?;
            c.execute(
                "INSERT OR REPLACE INTO meta(key, value) VALUES ('schema_version', ?1)",
                [v.to_string()],
            )?;
            rep.incomplete = true;
            rep.added
                .push(format!("meta.schema_version (estimated {v})"));
            v
        }
    };
    rep.schema = Some(version);
    if let Ok(r) = reference(version) {
        let miss = missing(&have, version).unwrap_or_default();
        for (t, col) in miss {
            let res = match &col {
                None => r
                    .query_row(
                        "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?1",
                        [&t],
                        |x| x.get::<_, String>(0),
                    )
                    .and_then(|sql| c.execute_batch(&sql)),
                Some(col) => r
                    .query_row(
                        &format!(
                            "SELECT type, dflt_value FROM pragma_table_info({}) WHERE name = ?1",
                            quote_lit(&t)
                        ),
                        [col],
                        |x| Ok((x.get::<_, String>(0)?, x.get::<_, Option<String>>(1)?)),
                    )
                    .and_then(|(ty, dflt)| {
                        let d = dflt.map(|d| format!(" DEFAULT {d}")).unwrap_or_default();
                        c.execute_batch(&format!(
                            "ALTER TABLE main.{} ADD COLUMN {} {ty}{d}",
                            quote(&t),
                            quote(col)
                        ))
                    }),
            };
            let label = match &col {
                Some(col) => format!("{t}.{col}"),
                None => t.clone(),
            };
            // What the schema version has and the source lacks was lost. (The full-text tables with
            // their shadow tables are only an index.)
            rep.incomplete |= !is_shadow(&t) && !t.starts_with("artifacts_fts");
            match res {
                Ok(()) => {
                    // Shadow tables are created with their virtual table.
                    if !is_shadow(&t) {
                        rep.added.push(label);
                    }
                }
                Err(e) => {
                    // Shadow tables are missing if the virtual table was already missing.
                    if !is_shadow(&t) {
                        rep.problems.push(format!("{label} not added: {e}"));
                    }
                }
            }
        }
        // Virtual tables of the reference that are missing (e.g. full-text index).
        if let Ok(mut st) = r.prepare(
            "SELECT name, sql FROM sqlite_master WHERE type = 'table' AND sql LIKE 'CREATE VIRTUAL%'",
        ) && let Ok(rows) = st.query_map([], |x| Ok((x.get::<_, String>(0)?, x.get::<_, String>(1)?)))
        {
            for (n, sql) in rows.flatten() {
                let exists = c
                    .query_row(
                        "SELECT 1 FROM sqlite_master WHERE name = ?1",
                        [&n],
                        |_| Ok(()),
                    )
                    .optional()
                    .ok()
                    .flatten()
                    .is_some();
                if !exists {
                    match c.execute_batch(&sql).and_then(|_| rebuild_fts(&c, &n, stop)) {
                        Ok(()) => rep.added.push(n.clone()),
                        Err(e) => rep.problems.push(format!("{n} not added: {e}")),
                    }
                }
            }
        }
    }
    // Indexes, views, triggers of the source; then missing indexes of the schema version.
    for kind in ["index", "view", "trigger"] {
        for o in objs.iter().filter(|o| o.kind == kind) {
            if stop() {
                return Err(CaseError::Other("cancelled".into()));
            }
            if let Err(e) = c.execute_batch(&o.sql) {
                rep.problems.push(format!("{kind} {}: {e}", o.name));
            }
        }
    }
    if let Ok(r) = reference(version)
        && let Ok(mut st) = r
            .prepare("SELECT name, sql FROM sqlite_master WHERE type = 'index' AND sql IS NOT NULL")
        && let Ok(rows) = st.query_map([], |x| Ok((x.get::<_, String>(0)?, x.get::<_, String>(1)?)))
    {
        for (n, sql) in rows.flatten() {
            let exists = c
                .query_row(
                    "SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = ?1",
                    [&n],
                    |_| Ok(()),
                )
                .optional()
                .ok()
                .flatten()
                .is_some();
            if !exists && let Err(e) = c.execute_batch(&sql) {
                rep.problems.push(format!("index {n}: {e}"));
            }
        }
    }
    if let Ok(v) = s.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)) {
        let _ = c.execute_batch(&format!("PRAGMA main.user_version = {v}"));
    }
    c.execute_batch("COMMIT")?;
    Ok(rep)
}

fn rows_of(c: &Connection, t: &str) -> rusqlite::Result<Vec<Vec<rusqlite::types::Value>>> {
    let mut st = c.prepare(&format!("SELECT * FROM main.{}", quote(t)))?;
    let n = st.column_count();
    let rows = st
        .query_map([], |r| (0..n).map(|i| r.get(i)).collect())?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// Shadow tables of an FTS5 table to the state directly after creation.
fn reset_shadows(c: &Connection, shadows: &[Shadow]) -> rusqlite::Result<()> {
    for (t, rows) in shadows {
        c.execute_batch(&format!("DELETE FROM main.{}", quote(t)))?;
        for r in rows {
            let marks = vec!["?"; r.len()].join(", ");
            c.execute(
                &format!("INSERT INTO main.{} VALUES ({marks})", quote(t)),
                rusqlite::params_from_iter(r.iter()),
            )?;
        }
    }
    Ok(())
}

fn rebuild_fts(c: &Connection, f: &str, stop: &(dyn Fn() -> bool + Sync)) -> rusqlite::Result<()> {
    // Like the writer: large buffer, no merging during the build (FTS5; for other
    // virtual tables this fails without consequences).
    let _ = c.execute_batch(&format!(
        "INSERT INTO main.{0}({0}, rank) VALUES ('hashsize', 67108864); \
         INSERT INTO main.{0}({0}, rank) VALUES ('automerge', 0);",
        quote(f)
    ));
    let sql = format!("INSERT INTO main.{0}({0}) VALUES ('rebuild')", quote(f));
    with_deadline(c, Duration::from_secs(24 * 3600), stop, || {
        c.execute_batch(&sql)
    })
}

fn quote_lit(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// `content='…'` of an FTS5 table.
fn content_table(sql: &str) -> Option<String> {
    let low = sql.to_ascii_lowercase();
    let i = low.find("content")?;
    let rest = sql.get(i + "content".len()..)?.trim_start();
    let rest = rest.strip_prefix('=')?.trim_start();
    let q = rest.chars().next()?;
    if q != '\'' && q != '"' {
        return None;
    }
    let body = rest.get(1..)?;
    let end = body.find(q)?;
    Some(body.get(..end)?.to_string())
}

fn columns(c: &Connection, t: &str) -> rusqlite::Result<(Vec<String>, bool)> {
    let mut st = c.prepare(&format!("PRAGMA table_info({})", quote(t)))?;
    let rows: Vec<(String, String, i64)> = st
        .query_map([], |r| Ok((r.get(1)?, r.get(2)?, r.get(5)?)))?
        .collect::<rusqlite::Result<_>>()?;
    // INTEGER PRIMARY KEY is the rowid itself.
    let pk: Vec<&(String, String, i64)> = rows.iter().filter(|r| r.2 > 0).collect();
    let alias = pk.len() == 1 && pk[0].1.eq_ignore_ascii_case("INTEGER");
    Ok((rows.into_iter().map(|r| quote(&r.0)).collect(), alias))
}

/// Rows per block when copying with `INSERT … SELECT`.
const CHUNK: i64 = 20_000;

/// Holds a transaction on `c` for copying row by row (only if none is open).
struct Tx<'a>(Option<&'a Connection>);

impl<'a> Tx<'a> {
    fn begin(c: &'a Connection) -> Tx<'a> {
        Tx((c.is_autocommit() && c.execute_batch("BEGIN").is_ok()).then_some(c))
    }
}

impl Drop for Tx<'_> {
    fn drop(&mut self) {
        if let Some(c) = self.0.take() {
            let _ = c.execute_batch("COMMIT");
        }
    }
}

/// Copies a table from `s` (source) to `c`. With rowid ascending: in blocks with
/// `INSERT … SELECT` via the source `src` attached to `c` (`bulk`), each block one transaction.
/// If a block fails (unreadable page), it runs row by row via `s`: if reading aborts,
/// the row or the unreadable range is skipped and resumed behind it; after a
/// block of error-free rows it continues in blocks again. Without rowid: row by row up to the
/// first unreadable location.
fn copy_table(
    s: &Connection,
    c: &Connection,
    t: &str,
    without_rowid: bool,
    bulk: bool,
    stop: &(dyn Fn() -> bool + Sync),
) -> Result<TableSalvage> {
    let (cols, alias) = columns(s, t)?;
    let q = quote(t);
    let explicit_rowid = !without_rowid && !alias;
    let list = if explicit_rowid {
        format!("rowid, {}", cols.join(", "))
    } else {
        cols.join(", ")
    };
    let width = cols.len() + usize::from(explicit_rowid);
    let marks = vec!["?"; width].join(", ");
    let mut ins = c.prepare(&format!(
        "INSERT OR IGNORE INTO main.{q}({list}) VALUES ({marks})"
    ))?;
    let mut ts = TableSalvage {
        name: t.to_string(),
        ..Default::default()
    };
    // Bind values directly from the row read (no copy per row in Rust).
    let mut put = |r: &rusqlite::Row, from: usize, ts: &mut TableSalvage| {
        let done = (|| -> rusqlite::Result<usize> {
            for i in 0..width {
                ins.raw_bind_parameter(
                    i + 1,
                    rusqlite::types::ToSqlOutput::Borrowed(r.get_ref(from + i)?),
                )?;
            }
            ins.raw_execute()
        })();
        match done {
            Ok(n) if n > 0 => ts.copied += 1,
            _ => ts.lost_rows += 1,
        }
    };
    if without_rowid {
        let _tx = Tx::begin(c);
        let mut sel = s.prepare(&format!("SELECT {list} FROM {q}"))?;
        let mut rows = sel.query([])?;
        let mut k = 0u32;
        loop {
            k = k.wrapping_add(1);
            if k.is_multiple_of(4096) && stop() {
                return Err(CaseError::Other("cancelled".into()));
            }
            match rows.next() {
                Ok(Some(r)) => put(r, 0, &mut ts),
                Ok(None) => break,
                Err(_) => {
                    ts.rest_lost = true;
                    break;
                }
            }
        }
        return Ok(ts);
    }
    let sel_sql = format!("SELECT rowid, {list} FROM {q} WHERE rowid > ?1 ORDER BY rowid");
    let next_sql = format!("SELECT rowid FROM {q} WHERE rowid > ?1 ORDER BY rowid LIMIT 1");
    // Destroyed pages can return rowids out of order: counts as unreadable, so it
    // always only goes forward.
    let next = |pos: i64| -> rusqlite::Result<Option<i64>> {
        match s
            .query_row(&next_sql, [pos], |r| r.get::<_, i64>(0))
            .optional()?
        {
            Some(r) if r <= pos => Err(rusqlite::Error::InvalidQuery),
            r => Ok(r),
        }
    };
    // Next block: last rowid and number of rows, then all rows up to there at once.
    let bound_sql = format!(
        "SELECT max(r), count(*) FROM (SELECT rowid AS r FROM src.{q} WHERE rowid > ?1 ORDER BY rowid LIMIT {CHUNK})"
    );
    let bulk_sql = format!(
        "INSERT OR IGNORE INTO main.{q}({list}) SELECT {list} FROM src.{q} WHERE rowid > ?1 AND rowid <= ?2 ORDER BY rowid"
    );
    let bulk_step = |pos: i64| -> rusqlite::Result<Option<(i64, u64, u64)>> {
        let (end, n): (Option<i64>, i64) = c
            .prepare_cached(&bound_sql)?
            .query_row([pos], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let Some(end) = end else { return Ok(None) };
        if end <= pos {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let changed = c.prepare_cached(&bulk_sql)?.execute([pos, end])?;
        Ok(Some((
            end,
            u64::try_from(n).unwrap_or(0),
            u64::try_from(changed).unwrap_or(0),
        )))
    };
    /// Outcome of a row-by-row pass.
    enum Pass {
        Done,
        Stopped,
        /// A block read without errors: back to block mode.
        Bulk,
    }
    let mut pos = i64::MIN;
    let mut k = 0u32;
    let mut rowwise = !bulk;
    loop {
        if stop() {
            return Err(CaseError::Other("cancelled".into()));
        }
        if !rowwise {
            match bulk_step(pos) {
                Ok(None) => break,
                Ok(Some((end, n, changed))) => {
                    ts.copied += changed;
                    ts.lost_rows += n.saturating_sub(changed);
                    pos = end;
                    continue;
                }
                // This block row by row.
                Err(_) => rowwise = true,
            }
        }
        let finished = {
            let _tx = Tx::begin(c);
            (|| -> rusqlite::Result<Pass> {
                let mut sel = s.prepare(&sel_sql)?;
                let mut rows = sel.query([pos])?;
                let mut clean = 0i64;
                loop {
                    k = k.wrapping_add(1);
                    if k.is_multiple_of(4096) && stop() {
                        return Ok(Pass::Stopped);
                    }
                    if bulk && clean >= CHUNK {
                        return Ok(Pass::Bulk);
                    }
                    let Some(r) = rows.next()? else {
                        return Ok(Pass::Done);
                    };
                    let id: i64 = r.get(0)?;
                    if id <= pos {
                        return Err(rusqlite::Error::InvalidQuery);
                    }
                    put(r, 1, &mut ts);
                    pos = id;
                    clean += 1;
                }
            })()
        };
        match finished {
            Ok(Pass::Done) => break,
            Ok(Pass::Stopped) => continue,
            Ok(Pass::Bulk) => {
                rowwise = false;
                continue;
            }
            Err(_) => {}
        }
        // Read error behind `pos`: if the next row is still on a readable path, only it is
        // broken; otherwise skip the unreadable range.
        match next(pos) {
            Ok(None) => break,
            Ok(Some(r)) => {
                ts.lost_rows += 1;
                pos = r;
            }
            Err(_) => {
                ts.damaged_ranges += 1;
                match skip_damage(pos, &next) {
                    Some(p) => pos = p,
                    None => break,
                }
            }
        }
    }
    Ok(ts)
}

/// Smallest position behind `pos` from which the next rowid is readable again (exponential, then
/// binary). `None`: nothing readable any more up to the end.
pub fn skip_damage(pos: i64, next: &dyn Fn(i64) -> rusqlite::Result<Option<i64>>) -> Option<i64> {
    let mut bad: i64 = 0;
    let mut step: i64 = 1;
    let good = loop {
        let p = pos.checked_add(step)?;
        if next(p).is_ok() {
            break step;
        }
        bad = step;
        step = step.checked_mul(2).unwrap_or(i64::MAX);
        if bad == i64::MAX {
            return None;
        }
    };
    // next(pos + bad) fails (bad = 0: the starting point), next(pos + good) succeeds.
    let (mut lo, mut hi) = (bad, good);
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if next(pos + mid).is_ok() {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    Some(pos + hi)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_of_fts() {
        assert_eq!(
            content_table(
                "CREATE VIRTUAL TABLE x USING fts5(data, content='artifacts', content_rowid='id')"
            )
            .as_deref(),
            Some("artifacts")
        );
        assert_eq!(
            content_table("CREATE VIRTUAL TABLE x USING fts5(data)"),
            None
        );
    }

    #[test]
    fn skip_finds_first_readable() {
        // rowids 11..=40 unreadable.
        let next = |p: i64| -> rusqlite::Result<Option<i64>> {
            if (10..40).contains(&p) {
                Err(rusqlite::Error::InvalidQuery)
            } else {
                Ok(Some(p + 1))
            }
        };
        assert_eq!(skip_damage(10, &next), Some(40));
        let none = |_: i64| -> rusqlite::Result<Option<i64>> { Err(rusqlite::Error::InvalidQuery) };
        assert_eq!(skip_damage(0, &none), None);
    }

    /// Salvaging in blocks and row by row give the same: same rows (with rowid), same losses.
    #[test]
    fn bulk_copy_equals_row_by_row() {
        const YAML: &str = r#"
schema: 1
id: android/com.example.chat/messages
version: 1
app: { package: com.example.chat, versions: [] }
platform: android
category: messaging
source: { kind: sqlite, path_glob: "a.db", query: "SELECT 1 AS id, 2 AS ts" }
fields:
  id: { from: id, type: string, key: true }
  body: { from: id, type: string }
  timestamp: { from: ts, type: datetime, format: unix_ms, tz: utc }
fixtures: [fixtures/x/a.db]
ground_truth: [truth/x/t.jsonl]
"#;
        let dir = tempfile::tempdir().expect("tmp");
        let case = dir.path().join("case.db");
        let d = flown6_catalog::parse_yaml(YAML).expect("yaml");
        let w = crate::CaseWriter::create(&case).expect("create");
        w.add_description(&d.id, 1, "abc", YAML).expect("desc");
        let sf = w
            .add_source_file(&crate::SourceFileRow {
                path: "a.db".into(),
                size: 1,
                sha256: "s".into(),
                md5: "m".into(),
                sha1: None,
                mtime: Some(1),
                ctime: None,
                atime: None,
                btime: None,
                inode: None,
                local_times: None,
                ..Default::default()
            })
            .expect("sf");
        // More rows than a block, gaps in the rowids not needed: the pages count.
        for i in 0..(CHUNK * 2 + 777) {
            w.add_artifact(&crate::ArtifactRow {
                description_id: d.id.clone(),
                source_file_id: sf,
                source_ref: format!("rowid:{i}"),
                ts: Some(i),
                data: format!(
                    r#"{{"id":"{i}","body":"{}"}}"#,
                    "y".repeat((i % 5) as usize * 30)
                ),
                error: None,
                time_raw: None,
                raw_values: None,
                origin: None,
                ..Default::default()
            })
            .expect("artifact");
        }
        w.finish(&[&d]).expect("finish");
        let len = std::fs::metadata(&case).expect("len").len();
        {
            use std::io::{Seek, SeekFrom, Write};
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .open(&case)
                .expect("open");
            for frac in [20u64, 45, 70] {
                f.seek(SeekFrom::Start(len * frac / 100 / 4096 * 4096))
                    .expect("seek");
                f.write_all(&[0u8; 4096]).expect("write");
            }
        }
        let rows = |p: &Path| -> Vec<(i64, String)> {
            let c = Connection::open(p).expect("open");
            c.prepare("SELECT id, data FROM artifacts ORDER BY id")
                .expect("prep")
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .expect("q")
                .collect::<rusqlite::Result<_>>()
                .expect("rows")
        };
        let a = dir.path().join("bulk.db");
        let b = dir.path().join("zeilen.db");
        let ra = salvage_with(&case, &a, &|| false, true).expect("bulk");
        let rb = salvage_with(&case, &b, &|| false, false).expect("rows");
        let (xa, xb) = (rows(&a), rows(&b));
        assert!(!xa.is_empty());
        assert_eq!(xa, xb);
        let art = |r: &SalvageReport| {
            r.tables
                .iter()
                .find(|t| t.name == "artifacts")
                .map(|t| (t.copied, t.lost_rows, t.damaged_ranges > 0))
        };
        assert_eq!(art(&ra).map(|x| x.0), art(&rb).map(|x| x.0));
        assert_eq!(art(&ra).map(|x| x.2), art(&rb).map(|x| x.2));
        assert_eq!(ra.summary(), rb.summary());
        // The damage hits the records (otherwise the test would only check the normal case).
        assert_eq!(art(&ra).map(|x| x.2), Some(true), "{}", ra.summary());
    }

    #[test]
    fn uri_escapes() {
        let u = immutable_uri(Path::new("/a b/c?#%.db")).expect("uri");
        // Windows puts the current drive in front (`file:///D:/a%20b/…`).
        assert!(u.starts_with("file:///"), "{u}");
        assert!(u.contains("/a%20b/c%3F%23%25.db?"), "{u}");
        assert!(u.ends_with("immutable=1"), "{u}");
    }
}
