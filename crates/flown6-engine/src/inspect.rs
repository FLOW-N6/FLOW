//! `flowN6 inspect`: structure of a file in the image, never its content (agent tool `flown6_inspect`).
//!
//! - SQLite: tables, columns (declared type, NOT NULL, PK, default), indexes, triggers, views,
//!   row counts, `user_version`, encoding, page size
//! - plist/json/xml: key paths with value types and frequency (lists as `[*]`; dictionaries with
//!   many or data-like keys as `.*`), no values
//! - LevelDB: number of entries and key prefixes (up to the first separator, redacted)
//!
//! Shared helpers for opening files from the image for `sample` and `synthesize` live here.

use crate::extract::{ExtractError, sqlite};
use crate::layout::{PackageResolver, detect_type, head};
use crate::proto::{Proto, printable};
use crate::redact::{Redactor, is_identifier};
use crate::value::Value;
use flown6_image::ImageSource;
use rusqlite::Connection;
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    #[error("File not in the image: {0}")]
    NotFound(String),
    #[error("{0}")]
    Extract(#[from] ExtractError),
    #[error("SQLite: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("Image: {0}")]
    Image(#[from] flown6_image::ImageError),
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("file type `{0}` is not supported here")]
    Unsupported(String),
    #[error("{0}")]
    Other(String),
}

/// Normalises a path named by the user or agent and checks whether it is in the image.
pub fn resolve_path(image: &dyn ImageSource, path: &str) -> Result<String, ToolError> {
    let p = path.trim().trim_start_matches('/');
    let norm =
        flown6_image::normalize_path(p).ok_or_else(|| ToolError::NotFound(path.to_string()))?;
    if image.entry(&norm).is_some() {
        return Ok(norm);
    }
    // LevelDB: directory instead of file.
    let current = format!("{norm}/CURRENT");
    if image.entry(&current).is_some() {
        return Ok(current);
    }
    Err(ToolError::NotFound(path.to_string()))
}

/// File type of a file in the image (`sqlite`, `plist`, `json`, `xml`, `leveldb`, …).
pub fn file_type(image: &dyn ImageSource, path: &str) -> &'static str {
    detect_type(path, &head(image, path, 64))
}

/// Opens an SQLite file from the image as an immutable copy in a temp directory.
pub fn open_sqlite(
    image: &dyn ImageSource,
    path: &str,
) -> Result<(tempfile::TempDir, Connection), ToolError> {
    let dir = tempfile::tempdir()?;
    let mut f = image.open(path)?;
    let conn = sqlite::open_copy(image, path, &mut *f, dir.path())?;
    Ok((dir, conn))
}

/// A LevelDB entry (key, value).
pub type KeyValue = (Vec<u8>, Vec<u8>);

/// Reads all entries of a LevelDB (directory of the file `path`) from a copy.
pub fn leveldb_entries(
    image: &dyn ImageSource,
    path: &str,
    limit: usize,
) -> Result<Vec<KeyValue>, ToolError> {
    let dir = crate::extract::leveldb::parent_dir(path);
    let prefix = if dir.is_empty() {
        String::new()
    } else {
        format!("{dir}/")
    };
    let tmp = tempfile::tempdir()?;
    // The copy counts against the run's temp budget ([`flown6_guard::temp`]).
    let lease = flown6_guard::temp::lease();
    let mut bytes = 0u64;
    for e in image.entries() {
        let Some(name) = e.path.strip_prefix(&prefix) else {
            continue;
        };
        // The name comes from the image and becomes a file name on the host: as in the extractor,
        // only what LevelDB itself creates (no `LOCK`, no subfolders, no `D:x`).
        if !crate::extract::leveldb::is_leveldb_file(name) {
            continue;
        }
        let mut r = image.open(&e.path)?;
        let f = std::fs::File::create(tmp.path().join(name))?;
        bytes = bytes.saturating_add(lease.copy(&mut r, f)?);
    }
    if !tmp.path().join("CURRENT").exists() {
        return Err(ToolError::Other(format!(
            "not a LevelDB directory (CURRENT missing) in `{dir}`"
        )));
    }
    // With a deadline as in the extractor (ADR 0065): a pathological LevelDB stops nothing.
    let leveldb = |e: String| ToolError::Other(format!("leveldb: {e}"));
    let mut db = crate::extract::leveldb::LimitedDb::open(tmp.path(), bytes).map_err(leveldb)?;
    let mut it = db.iter().map_err(leveldb)?;
    let mut out = Vec::new();
    while let Some(kv) = it.next_entry().map_err(leveldb)? {
        if out.len() >= limit {
            break;
        }
        out.push(kv);
    }
    Ok(out)
}

/// Reads a tree file (plist/json/xml) completely.
pub fn read_tree(image: &dyn ImageSource, path: &str, ty: &str) -> Result<Value, ToolError> {
    let size = image.entry(path).map_or(0, |e| e.size);
    let mut f = image.open(path)?;
    let data = crate::extract::read_all(&mut *f, "tree", size)?;
    Ok(match ty {
        "plist" => crate::extract::plist::parse_plist(&data)?,
        "json" => crate::extract::tree::parse_json(&data)?,
        "xml" => crate::extract::xml::parse_xml(&data)?,
        "segb" => crate::extract::segb::parse_tree(&data)?,
        other => return Err(ToolError::Unsupported(other.to_string())),
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct FileSchema {
    pub path: String,
    pub size: u64,
    #[serde(rename = "type")]
    pub ty: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sqlite: Option<SqliteSchema>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tree: Option<TreeSchema>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub leveldb: Option<LeveldbSchema>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SqliteSchema {
    pub encoding: String,
    pub page_size: i64,
    pub user_version: i64,
    pub application_id: i64,
    pub tables: Vec<TableSchema>,
    pub indexes: Vec<IndexSchema>,
    pub triggers: Vec<NamedSql>,
    pub views: Vec<NamedSql>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TableSchema {
    pub name: String,
    /// `table`, `virtual` or `shadow` (internal table of a virtual table).
    pub kind: String,
    pub without_rowid: bool,
    pub sql: Option<String>,
    pub columns: Vec<ColumnSchema>,
    pub row_count: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ColumnSchema {
    pub name: String,
    pub decl_type: String,
    pub notnull: bool,
    pub pk: i64,
    /// 0 normal, 1 hidden (virtual table), 2/3 generated.
    pub hidden: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct IndexSchema {
    pub name: String,
    pub table: String,
    pub unique: bool,
    pub columns: Vec<String>,
    pub sql: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NamedSql {
    pub name: String,
    pub table: String,
    pub sql: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TreeSchema {
    pub format: String,
    pub paths: Vec<PathInfo>,
    /// Paths were cut off after this number.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct PathInfo {
    pub path: String,
    pub types: Vec<String>,
    pub count: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct LeveldbSchema {
    pub entries: u64,
    pub prefixes: Vec<PrefixInfo>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PrefixInfo {
    pub prefix: String,
    pub count: u64,
}

pub fn quote_ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

/// Tables of a database: (name, kind, WITHOUT ROWID) from `PRAGMA table_list`, without `sqlite_` internals.
pub fn table_list(conn: &Connection) -> Result<Vec<(String, String, bool)>, ToolError> {
    let mut st = conn.prepare(
        "SELECT name, type, wr FROM pragma_table_list WHERE schema = 'main' ORDER BY name",
    )?;
    let rows = st.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)? != 0,
        ))
    })?;
    let mut out = Vec::new();
    for r in rows {
        let (name, ty, wr) = r?;
        if name.starts_with("sqlite_") || ty == "view" {
            continue;
        }
        out.push((name, ty, wr));
    }
    Ok(out)
}

pub fn columns(conn: &Connection, table: &str) -> Result<Vec<ColumnSchema>, ToolError> {
    let mut st = conn.prepare(&format!(
        "SELECT name, type, \"notnull\", dflt_value, pk, hidden FROM pragma_table_xinfo({})",
        sql_string(table)
    ))?;
    let rows = st.query_map([], |r| {
        Ok(ColumnSchema {
            name: r.get(0)?,
            decl_type: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
            notnull: r.get::<_, i64>(2)? != 0,
            default: r.get::<_, Option<String>>(3)?,
            pk: r.get(4)?,
            hidden: r.get(5)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub fn sql_string(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn master_sql(conn: &Connection, ty: &str, name: &str) -> Option<String> {
    conn.query_row(
        "SELECT sql FROM sqlite_master WHERE type = ?1 AND name = ?2",
        [ty, name],
        |r| r.get::<_, Option<String>>(0),
    )
    .ok()
    .flatten()
}

pub fn sqlite_schema(conn: &Connection) -> Result<SqliteSchema, ToolError> {
    let pragma = |p: &str| {
        conn.query_row(&format!("PRAGMA {p}"), [], |r| r.get::<_, i64>(0))
            .unwrap_or(0)
    };
    let encoding = conn
        .query_row("PRAGMA encoding", [], |r| r.get::<_, String>(0))
        .unwrap_or_default();
    let mut tables = Vec::new();
    for (name, kind, without_rowid) in table_list(conn)? {
        let row_count = if kind == "virtual" || kind == "table" || kind == "shadow" {
            conn.query_row(
                &format!("SELECT count(*) FROM {}", quote_ident(&name)),
                [],
                |r| r.get::<_, i64>(0),
            )
            .ok()
            .map(|n| n as u64)
        } else {
            None
        };
        tables.push(TableSchema {
            sql: master_sql(conn, "table", &name),
            columns: columns(conn, &name).unwrap_or_default(),
            name,
            kind,
            without_rowid,
            row_count,
        });
    }
    let mut indexes = Vec::new();
    let mut triggers = Vec::new();
    let mut views = Vec::new();
    let mut st = conn.prepare("SELECT type, name, tbl_name, sql FROM sqlite_master WHERE type IN ('index','trigger','view') ORDER BY type, name")?;
    let rows: Vec<(String, String, String, Option<String>)> = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    for (ty, name, table, sql) in rows {
        match ty.as_str() {
            "index" => {
                let cols: Vec<String> = conn
                    .prepare(&format!(
                        "SELECT name FROM pragma_index_info({}) ORDER BY seqno",
                        sql_string(&name)
                    ))
                    .and_then(|mut s| {
                        s.query_map([], |r| r.get::<_, Option<String>>(0))
                            .and_then(|it| it.collect::<Result<Vec<_>, _>>())
                    })
                    .map(|v| {
                        v.into_iter()
                            .map(|c| c.unwrap_or_else(|| "<expr>".into()))
                            .collect()
                    })
                    .unwrap_or_default();
                let unique = conn
                    .query_row(
                        &format!(
                            "SELECT \"unique\" FROM pragma_index_list({}) WHERE name = ?1",
                            sql_string(&table)
                        ),
                        [&name],
                        |r| r.get::<_, i64>(0),
                    )
                    .map(|u| u != 0)
                    .unwrap_or(false);
                indexes.push(IndexSchema {
                    name,
                    table,
                    unique,
                    columns: cols,
                    sql,
                });
            }
            "trigger" => triggers.push(NamedSql { name, table, sql }),
            _ => views.push(NamedSql { name, table, sql }),
        }
    }
    Ok(SqliteSchema {
        encoding,
        page_size: pragma("page_size"),
        user_version: pragma("user_version"),
        application_id: pragma("application_id"),
        tables,
        indexes,
        triggers,
        views,
    })
}

const MAX_PATHS: usize = 2000;
/// Dictionaries with more keys count as data (e.g. keyed by contact) → `.*`.
const MAX_LITERAL_KEYS: usize = 32;

fn collect_paths(
    v: &Value,
    path: &str,
    out: &mut BTreeMap<String, (BTreeMap<String, ()>, u64)>,
    red: &mut Redactor,
) {
    let e = out
        .entry(if path.is_empty() {
            "$".into()
        } else {
            path.to_string()
        })
        .or_default();
    let ty = match v {
        Value::Proto(Proto::Len { bytes, fields }) => match (printable(bytes), fields) {
            (Some(_), _) => "string",
            (None, Some(_)) => "message",
            (None, None) => "blob",
        },
        other => other.type_name(),
    };
    e.0.insert(ty.to_string(), ());
    e.1 += 1;
    match v {
        Value::List(l) => {
            for x in l {
                collect_paths(x, &format!("{path}[*]"), out, red);
            }
        }
        Value::Map(m) => {
            let data_keys = m.len() > MAX_LITERAL_KEYS || m.keys().any(|k| !is_identifier(k));
            for (k, x) in m {
                let seg = if data_keys {
                    ".*".to_string()
                } else {
                    format!(".{}", red.key(k))
                };
                collect_paths(
                    x,
                    &format!("{}{seg}", if path.is_empty() { "$" } else { path }),
                    out,
                    red,
                );
            }
        }
        // Field numbers are structure: they stay literally in the path, even as digits.
        Value::Proto(Proto::Len {
            bytes,
            fields: Some(f),
        }) if printable(bytes).is_none() => {
            for (k, x) in f {
                collect_paths(x, &format!("{path}.{k}"), out, red);
            }
        }
        _ => {}
    }
}

pub fn tree_schema(root: &Value, format: &str) -> TreeSchema {
    let mut map = BTreeMap::new();
    collect_paths(root, "", &mut map, &mut Redactor::new());
    let truncated = map.len() > MAX_PATHS;
    let paths = map
        .into_iter()
        .take(MAX_PATHS)
        .map(|(path, (types, count))| PathInfo {
            path,
            types: types.into_keys().collect(),
            count,
        })
        .collect();
    TreeSchema {
        format: format.to_string(),
        paths,
        truncated,
    }
}

/// Prefix of a LevelDB key: up to the first character outside `[A-Za-z0-9_-]`, max. 24 bytes, redacted.
pub fn key_prefix(k: &[u8], red: &mut Redactor) -> String {
    let n = k
        .iter()
        .take(24)
        .take_while(|b| b.is_ascii_alphanumeric() || **b == b'_' || **b == b'-')
        .count();
    let p = String::from_utf8_lossy(&k[..n]).into_owned();
    if p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty() {
        "<digits>".into()
    } else {
        red.key(&p)
    }
}

pub fn leveldb_schema(entries: &[(Vec<u8>, Vec<u8>)]) -> LeveldbSchema {
    let mut red = Redactor::new();
    let mut counts: BTreeMap<String, u64> = BTreeMap::new();
    for (k, _) in entries {
        *counts.entry(key_prefix(k, &mut red)).or_default() += 1;
    }
    let mut prefixes: Vec<PrefixInfo> = counts
        .into_iter()
        .map(|(prefix, count)| PrefixInfo { prefix, count })
        .collect();
    prefixes.sort_by(|a, b| b.count.cmp(&a.count).then(a.prefix.cmp(&b.prefix)));
    prefixes.truncate(50);
    LeveldbSchema {
        entries: entries.len() as u64,
        prefixes,
    }
}

/// Structure of a file; errors are in the result (`error`) so that package inspections keep running.
pub fn inspect_file(image: &dyn ImageSource, path: &str) -> Result<FileSchema, ToolError> {
    let path = resolve_path(image, path)?;
    let size = image.entry(&path).map_or(0, |e| e.size);
    let ty = file_type(image, &path);
    let mut fs = FileSchema {
        path: path.clone(),
        size,
        ty: ty.to_string(),
        sqlite: None,
        tree: None,
        leveldb: None,
        error: None,
    };
    let res: Result<(), ToolError> = (|| {
        match ty {
            "sqlite" => {
                let (_dir, conn) = open_sqlite(image, &path)?;
                fs.sqlite = Some(sqlite_schema(&conn)?);
            }
            "plist" | "json" | "xml" | "segb" => {
                fs.tree = Some(tree_schema(&read_tree(image, &path, ty)?, ty))
            }
            "leveldb" => {
                fs.leveldb = Some(leveldb_schema(&leveldb_entries(image, &path, 1_000_000)?))
            }
            _ => {}
        }
        Ok(())
    })();
    if let Err(e) = res {
        fs.error = Some(e.to_string());
    }
    Ok(fs)
}

/// All inspectable files of a package (LevelDB once per directory).
pub fn inspect_package(
    image: &dyn ImageSource,
    package: &str,
) -> Result<Vec<FileSchema>, ToolError> {
    let mut resolver = PackageResolver::new(image);
    let mut out = Vec::new();
    let mut seen_ldb = std::collections::BTreeSet::new();
    for e in image.entries() {
        if resolver.resolve(&e.path).package != package {
            continue;
        }
        let ty = file_type(image, &e.path);
        match ty {
            "sqlite" | "plist" | "json" | "xml" | "segb" => out.push(inspect_file(image, &e.path)?),
            "leveldb" => {
                let dir = crate::extract::leveldb::parent_dir(&e.path).to_string();
                let current = format!("{dir}/CURRENT");
                if seen_ldb.insert(dir) && image.entry(&current).is_some() {
                    out.push(inspect_file(image, &current)?);
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_paths_without_values() {
        let v = Value::from_json(
            &serde_json::json!({"items": [{"id": 1, "body": "geheim"}, {"id": 2, "body": null}], "byUser": {"hans@mailbox.zz": 1}}),
        );
        let s = tree_schema(&v, "json");
        let json = serde_json::to_string(&s).expect("json");
        assert!(!json.contains("geheim") && !json.contains("hans"));
        assert!(s.paths.iter().any(|p| p.path == "$.items[*].body"
            && p.types == vec!["null".to_string(), "string".to_string()]));
        assert!(s.paths.iter().any(|p| p.path == "$.byUser.*"));
    }

    #[test]
    fn sqlite_schema_lists_structure() {
        let conn = Connection::open_in_memory().expect("db");
        conn.execute_batch(
            "CREATE TABLE t(id INTEGER PRIMARY KEY, body TEXT NOT NULL DEFAULT '', ts INTEGER);
             CREATE UNIQUE INDEX t_ts ON t(ts);
             CREATE TRIGGER tr AFTER INSERT ON t BEGIN SELECT 1; END;
             CREATE VIEW v AS SELECT id FROM t;
             INSERT INTO t(body, ts) VALUES ('geheim', 1), ('x', 2);",
        )
        .expect("setup");
        let s = sqlite_schema(&conn).expect("schema");
        assert_eq!(s.tables.len(), 1);
        assert_eq!(s.tables[0].row_count, Some(2));
        assert_eq!(s.tables[0].columns[1].decl_type, "TEXT");
        assert!(
            s.indexes
                .iter()
                .any(|i| i.name == "t_ts" && i.unique && i.columns == vec!["ts".to_string()])
        );
        assert_eq!(s.triggers[0].name, "tr");
        assert_eq!(s.views[0].name, "v");
        assert!(!serde_json::to_string(&s).expect("j").contains("geheim"));
    }
}
