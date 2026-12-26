//! Read access to the case file for the exporters (only `flown6_case::open_read_only`).

use crate::Result;
use flown6_catalog::Description;
use rusqlite::{Connection, OptionalExtension};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct DescriptionInfo {
    pub id: String,
    pub version: i64,
    pub sha256: String,
    /// Parsed description file; `None` if the embedded copy does not parse (any more).
    pub parsed: Option<Description>,
}

impl DescriptionInfo {
    pub fn status(&self) -> &'static str {
        self.parsed
            .as_ref()
            .map_or("unknown", |d| d.status().as_str())
    }
}

#[derive(Debug, Clone)]
pub struct SourceFile {
    pub id: i64,
    pub path: String,
    pub size: i64,
    pub sha256: String,
    /// Empty if MD5 was not selected for the run.
    pub md5: String,
    /// From schema 2, if SHA-1 was selected.
    pub sha1: Option<String>,
    pub mtime: Option<i64>,
    pub ctime: Option<i64>,
    pub atime: Option<i64>,
    pub btime: Option<i64>,
    pub inode: Option<String>,
}

impl SourceFile {
    fn lost(id: i64) -> SourceFile {
        SourceFile {
            id,
            path: format!("{}/{id}", flown6_case::UNKNOWN_SOURCE_DIR),
            size: 0,
            sha256: String::new(),
            md5: String::new(),
            sha1: None,
            mtime: None,
            ctime: None,
            atime: None,
            btime: None,
            inode: None,
        }
    }

    /// Placeholder of a source file whose entry in the case file is lost (ADR 0065): path, size
    /// and hashes are unknown.
    pub fn is_unknown(&self) -> bool {
        flown6_case::is_unknown_source(&self.path, &self.sha256)
    }
}

#[derive(Debug, Clone)]
pub struct MediaLink {
    pub field: String,
    pub sha256: String,
    pub md5: String,
    pub sha1: Option<String>,
    pub mime: Option<String>,
    pub size: i64,
    pub source_file_id: Option<i64>,
    pub offset: Option<i64>,
    pub length: Option<i64>,
    /// From schema 4: how a path was matched (`exact`, `ancestor`, `name`) and how many files
    /// matched; NULL for embedded blobs and older case files.
    pub match_method: Option<String>,
    pub match_candidates: Option<i64>,
}

impl MediaLink {
    /// Path in the media store relative to its root (`<aa>/<sha256>`).
    pub fn store_path(&self) -> String {
        format!("{}/{}", self.sha256.get(..2).unwrap_or(""), self.sha256)
    }
}

#[derive(Debug, Clone)]
pub struct Artifact {
    pub id: i64,
    pub description_id: String,
    pub source_file_id: i64,
    pub source_ref: String,
    pub ts: Option<i64>,
    pub data: String,
    pub error: Option<String>,
    /// Stable key (ADR 0012); computed on read for older case files.
    pub record_key: String,
    /// JSON {field: raw value} of the datetime fields (from schema 4), otherwise `None`.
    pub time_raw: Option<String>,
    pub media: Vec<MediaLink>,
}

impl Artifact {
    /// `data` as a JSON object; invalid JSON is treated as `{}` (the raw text stays available via
    /// [`Artifact::data`]).
    pub fn data_json(&self) -> serde_json::Map<String, serde_json::Value> {
        match serde_json::from_str::<serde_json::Value>(&self.data) {
            Ok(serde_json::Value::Object(m)) => m,
            _ => serde_json::Map::new(),
        }
    }
}

/// An opened case file with metadata and description files in memory; source files are looked
/// up by ID ([`CaseFile::source_file`]) or streamed ([`CaseFile::for_each_source_file`]) – a
/// few hundred bytes each, GBs with millions of files – and artifacts are streamed.
pub struct CaseFile {
    conn: Connection,
    /// SHA-256 of the case file (identity of the export's source; Parquet metadata, CASE bundle,
    /// export report).
    pub case_sha256: String,
    pub meta: BTreeMap<String, String>,
    pub descriptions: BTreeMap<String, DescriptionInfo>,
    /// `SELECT … FROM source_files` with or without `sha1` (schema 2).
    source_file_sql: String,
    /// Last looked-up source file: the artifacts of a source file mostly follow each other.
    last_source_file: std::cell::RefCell<Option<(i64, Option<SourceFile>)>>,
    /// Hardening: read errors (damaged case file, values without UTF-8); the export continues.
    problems: std::cell::RefCell<Vec<String>>,
}

/// A row of `source_files` (columns as in `CaseFile::source_file_sql`); `None` if unreadable.
fn source_file_row(r: &rusqlite::Row) -> Option<SourceFile> {
    Some(SourceFile {
        id: r.get(0).ok()?,
        path: text(r, 1)?,
        size: r.get(2).ok()?,
        sha256: text(r, 3).unwrap_or_default(),
        md5: text(r, 4).unwrap_or_default(),
        mtime: r.get(5).ok()?,
        ctime: r.get(6).ok()?,
        atime: r.get(7).ok()?,
        btime: r.get(8).ok()?,
        inode: text(r, 9),
        sha1: text(r, 10),
    })
}

/// Text of a column, lossy (no UTF-8 → replacement character; number → text; NULL/blob → None).
fn text(r: &rusqlite::Row, i: usize) -> Option<String> {
    use rusqlite::types::ValueRef;
    match r.get_ref(i).ok()? {
        ValueRef::Text(t) => Some(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Integer(v) => Some(v.to_string()),
        ValueRef::Real(v) => Some(v.to_string()),
        ValueRef::Null | ValueRef::Blob(_) => None,
    }
}

/// Reads all rows of `st`; unreadable rows (`f` → `None`) are counted and skipped, an unreadable
/// spot ends the reading (message in `problems`).
fn lenient_rows<T>(
    st: &mut rusqlite::Statement<'_>,
    what: &str,
    problems: &mut Vec<String>,
    f: impl Fn(&rusqlite::Row) -> Option<T>,
) -> Result<Vec<T>> {
    let mut rows = st.query([])?;
    let mut out = vec![];
    let mut skipped = 0u64;
    loop {
        match rows.next() {
            Ok(Some(r)) => match f(r) {
                Some(v) => out.push(v),
                None => skipped += 1,
            },
            Ok(None) => break,
            Err(e) => {
                problems.push(format!(
                    "{what}: reading aborted after {} rows ({e})",
                    out.len()
                ));
                break;
            }
        }
    }
    if skipped > 0 {
        problems.push(format!("{what}: {skipped} unreadable rows skipped"));
    }
    Ok(out)
}

impl CaseFile {
    pub fn open(path: &Path) -> Result<CaseFile> {
        let conn = flown6_case::open_read_only(path)?;
        let case_sha256 = flown6_case::file_sha256(path)?;
        let mut problems = vec![];
        let meta = {
            let mut st = conn.prepare("SELECT key, value FROM meta ORDER BY key")?;
            lenient_rows(&mut st, "meta", &mut problems, |r| {
                Some((text(r, 0)?, text(r, 1)?))
            })?
            .into_iter()
            .collect::<BTreeMap<_, _>>()
        };
        let descriptions = {
            let mut st =
                conn.prepare("SELECT id, version, sha256, yaml FROM descriptions ORDER BY id")?;
            let rows = lenient_rows(&mut st, "descriptions", &mut problems, |r| {
                Some((
                    text(r, 0)?,
                    r.get::<_, i64>(1).ok()?,
                    text(r, 2)?,
                    text(r, 3)?,
                ))
            })?;
            let mut m = BTreeMap::new();
            for (id, version, sha256, yaml) in rows {
                let parsed = flown6_catalog::parse_yaml(&yaml).ok();
                m.insert(
                    id.clone(),
                    DescriptionInfo {
                        id,
                        version,
                        sha256,
                        parsed,
                    },
                );
            }
            m
        };
        let source_file_sql = format!(
            "SELECT id, path, size, sha256, md5, mtime, ctime, atime, btime, inode, {} FROM source_files",
            sha1_col(&conn, "source_files")?
        );
        Ok(CaseFile {
            conn,
            case_sha256,
            meta,
            descriptions,
            source_file_sql,
            last_source_file: std::cell::RefCell::new(None),
            problems: std::cell::RefCell::new(problems),
        })
    }

    /// The source file with this ID. If its row is lost (damaged case file, ADR 0065), a marked
    /// placeholder ([`SourceFile::is_unknown`]); `None` if the row is unreadable.
    pub fn source_file(&self, id: i64) -> Option<SourceFile> {
        if let Some((last, sf)) = &*self.last_source_file.borrow()
            && *last == id
        {
            return sf.clone();
        }
        let sf = self
            .conn
            .prepare_cached(&format!("{} WHERE id = ?1", self.source_file_sql))
            .ok()
            .and_then(
                |mut st| match st.query_row([id], |r| Ok(source_file_row(r))).optional() {
                    Ok(Some(row)) => row,
                    Ok(None) => Some(SourceFile::lost(id)),
                    Err(_) => None,
                },
            );
        *self.last_source_file.borrow_mut() = Some((id, sf.clone()));
        sf
    }

    /// Calls `f` for every source file in ID order (streamed); unreadable rows are skipped and
    /// reported like the other read errors.
    pub fn for_each_source_file(&self, mut f: impl FnMut(&SourceFile) -> Result<()>) -> Result<()> {
        let mut st = self
            .conn
            .prepare(&format!("{} ORDER BY id", self.source_file_sql))?;
        let mut rows = st.query([])?;
        let (mut read, mut skipped) = (0u64, 0u64);
        loop {
            match rows.next() {
                Ok(Some(r)) => match source_file_row(r) {
                    Some(sf) => {
                        read += 1;
                        f(&sf)?;
                    }
                    None => skipped += 1,
                },
                Ok(None) => break,
                Err(e) => {
                    self.problems.borrow_mut().push(format!(
                        "source_files: reading aborted after {read} rows ({e})"
                    ));
                    break;
                }
            }
        }
        if skipped > 0 {
            self.problems
                .borrow_mut()
                .push(format!("source_files: {skipped} unreadable rows skipped"));
        }
        Ok(())
    }

    /// Read errors so far (for `ExportReport.warnings`).
    pub fn problems(&self) -> Vec<String> {
        let mut v = self.problems.borrow().clone();
        // Several passes (Parquet per description) report the same spot several times.
        let mut seen = std::collections::HashSet::new();
        v.retain(|x| seen.insert(x.clone()));
        v
    }

    pub fn meta(&self, key: &str) -> Option<&str> {
        self.meta.get(key).map(String::as_str)
    }

    pub fn artifact_count(&self) -> Result<u64> {
        let n: i64 = self
            .conn
            .query_row("SELECT count(*) FROM artifacts", [], |r| r.get(0))?;
        Ok(n.max(0) as u64)
    }

    /// Whether a description file has at least one artifact (index on `description_id`).
    pub fn has_artifacts(&self, description: &str) -> Result<bool> {
        Ok(self
            .conn
            .prepare_cached("SELECT 1 FROM artifacts WHERE description_id = ?1 LIMIT 1")?
            .exists([description])?)
    }

    /// Calls `f` for every artifact in ID order, optionally only for one description file.
    pub fn for_each_artifact(
        &self,
        description: Option<&str>,
        mut f: impl FnMut(Artifact) -> Result<()>,
    ) -> Result<()> {
        let mut media_st = self.conn.prepare(&format!(
            "SELECT am.field, m.sha256, m.md5, m.mime, m.size, m.source_file_id, m.offset, m.length, {}, am.match_method, am.match_candidates \
             FROM artifact_media am JOIN media m ON m.sha256 = am.media_sha256 \
             WHERE am.artifact_id = ?1 ORDER BY am.field, m.sha256",
            sha1_col(&self.conn, "media")?.replace("sha1", "m.sha1")
        ))?;
        // After a run a description occupies a gap-free ID range. Then exactly this range is read
        // in order (`+`: not via the index on `description_id`, which would first have to sort
        // all rows including `data` by ID, GBs of temporary data for large cases). Otherwise
        // (merged cases, damaged files) as before.
        let range: Option<(i64, i64)> = description.and_then(|d| {
            self.conn
                .query_row(
                    "SELECT min(id), max(id), count(*) FROM artifacts WHERE description_id = ?1",
                    [d],
                    |r| {
                        Ok((
                            r.get::<_, Option<i64>>(0)?,
                            r.get::<_, Option<i64>>(1)?,
                            r.get::<_, i64>(2)?,
                        ))
                    },
                )
                .ok()
                .and_then(|(lo, hi, n)| {
                    let (lo, hi) = (lo?, hi?);
                    (hi.checked_sub(lo)?.checked_add(1)? == n).then_some((lo, hi))
                })
        });
        let sql = match (description, range) {
            (Some(_), Some(_)) => {
                "SELECT id, description_id, source_file_id, source_ref, ts, data, error, record_key, time_raw FROM artifacts WHERE +description_id = ?2 AND id > ?1 AND id <= ?3 ORDER BY id"
            }
            (Some(_), None) => {
                "SELECT id, description_id, source_file_id, source_ref, ts, data, error, record_key, time_raw FROM artifacts WHERE description_id = ?2 AND id > ?1 ORDER BY id"
            }
            (None, _) => {
                "SELECT id, description_id, source_file_id, source_ref, ts, data, error, record_key, time_raw FROM artifacts WHERE id > ?1 ORDER BY id"
            }
        };
        // Hardening: rows with unreadable values are counted and skipped; if reading aborts at a
        // damaged page, it continues behind the unreadable range.
        let mut last = i64::MIN;
        let mut skipped = 0u64;
        let mut damaged = 0u64;
        // Artifacts whose media links could not be read: exported without media, reported.
        let mut media_errors = 0u64;
        loop {
            let mut st = self.conn.prepare(sql)?;
            let mut rows = match (description, range) {
                (Some(d), Some((lo, hi))) => {
                    st.query(rusqlite::params![last.max(lo.saturating_sub(1)), d, hi])?
                }
                (Some(d), None) => st.query(rusqlite::params![last, d])?,
                (None, _) => st.query([last])?,
            };
            let stopped = loop {
                let r = match rows.next() {
                    Ok(Some(r)) => r,
                    Ok(None) => break false,
                    Err(_) => break true,
                };
                let Ok(id) = r.get::<_, i64>(0) else {
                    break true;
                };
                if id <= last {
                    break true;
                }
                last = id;
                let media = media_st
                    .query_map([id], |m| {
                        Ok(MediaLink {
                            field: m.get(0)?,
                            sha256: m.get(1)?,
                            md5: m.get(2)?,
                            mime: m.get(3)?,
                            size: m.get(4)?,
                            source_file_id: m.get(5)?,
                            offset: m.get(6)?,
                            length: m.get(7)?,
                            sha1: m.get(8)?,
                            match_method: m.get(9)?,
                            match_candidates: m.get(10)?,
                        })
                    })
                    .and_then(|x| x.collect::<std::result::Result<Vec<_>, _>>())
                    .unwrap_or_else(|_| {
                        media_errors += 1;
                        Vec::new()
                    });
                let (Some(description_id), Ok(source_file_id), Ok(ts)) =
                    (text(r, 1), r.get::<_, i64>(2), r.get::<_, Option<i64>>(4))
                else {
                    skipped += 1;
                    continue;
                };
                f(Artifact {
                    id,
                    description_id,
                    source_file_id,
                    source_ref: text(r, 3).unwrap_or_default(),
                    ts,
                    data: text(r, 5).unwrap_or_default(),
                    error: text(r, 6),
                    record_key: text(r, 7).unwrap_or_default(),
                    time_raw: text(r, 8),
                    media,
                })?;
            };
            if !stopped {
                break;
            }
            damaged += 1;
            // Look for the next readable position (as when rescuing the case file).
            let probe = |pos: i64| -> rusqlite::Result<Option<i64>> {
                let q = "SELECT id FROM artifacts WHERE id > ?1 ORDER BY id LIMIT 1";
                match self
                    .conn
                    .query_row(q, [pos], |r| r.get::<_, i64>(0))
                    .optional()?
                {
                    Some(r) if r <= pos => Err(rusqlite::Error::InvalidQuery),
                    r => Ok(r),
                }
            };
            match probe(last) {
                Ok(None) => break,
                Ok(Some(r)) => {
                    // Only this row is unreadable.
                    skipped += 1;
                    last = r;
                }
                Err(_) => match flown6_case::recover::skip_damage(last, &probe) {
                    Some(p) => last = p,
                    None => break,
                },
            }
        }
        let mut p = self.problems.borrow_mut();
        if skipped > 0 {
            p.push(format!("artifacts: {skipped} unreadable rows skipped"));
        }
        if damaged > 0 {
            p.push(format!(
                "artifacts: {damaged} damaged ranges skipped (case file damaged)"
            ));
        }
        if media_errors > 0 {
            p.push(format!(
                "artifact_media: media links of {media_errors} artifacts unreadable, exported without media"
            ));
        }
        Ok(())
    }
}

/// `sha1` if the table has the column (schema 2), otherwise `NULL`.
fn sha1_col(conn: &rusqlite::Connection, table: &str) -> Result<&'static str> {
    let n: i64 = conn.query_row(
        "SELECT count(*) FROM pragma_table_info(?1) WHERE name = 'sha1'",
        [table],
        |r| r.get(0),
    )?;
    Ok(if n > 0 { "sha1" } else { "NULL" })
}
