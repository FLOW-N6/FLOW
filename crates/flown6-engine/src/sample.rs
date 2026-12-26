//! `flowN6 sample`: N sample rows of a file, with `--redact` through the redactor (rule 3).
//!
//! SQLite: per table the first N rows by `rowid` (WITHOUT ROWID: primary key order);
//! value ranges of numeric columns over the whole table. plist/json/xml: the tree with lists
//! shortened to N elements. LevelDB: the first N key/value pairs.
//! The agent tool `flown6_sample` always calls this function with `redact = true`.

use crate::inspect::{
    ToolError, file_type, leveldb_entries, open_sqlite, quote_ident, read_tree, resolve_path,
    table_list,
};
use crate::redact::{REDACTOR_VERSION, Ranges, Redactor, Secret, blob_summary};
use crate::value::Value;
use flown6_image::ImageSource;
use serde::Serialize;

/// Maximum number of rows per table, regardless of `-n`.
pub const MAX_SAMPLE_ROWS: usize = 50;

#[derive(Debug, Clone, Serialize)]
pub struct SampleReport {
    pub path: String,
    #[serde(rename = "type")]
    pub ty: String,
    pub redacted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redactor_version: Option<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tables: Vec<TableSample>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tree: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entries: Option<Vec<serde_json::Value>>,
    /// Value ranges (minimum, maximum, example) of numeric columns or paths (redacted only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ranges: Option<Ranges>,
    /// Text: most frequent (redacted) line shapes with count.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forms: Option<Vec<(usize, String)>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TableSample {
    pub name: String,
    pub row_count: u64,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<serde_json::Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ranges: Option<Ranges>,
    /// Damaged table: why `row_count` (then 0) or further `rows` are missing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Unredacted rendering (only for the human at the terminal): blobs as length + 8 bytes hex.
fn raw_value(v: &Value) -> serde_json::Value {
    match v {
        Value::Bytes(b) => blob_summary(b),
        Value::List(l) => serde_json::Value::Array(l.iter().map(raw_value).collect()),
        Value::Map(m) => {
            serde_json::Value::Object(m.iter().map(|(k, x)| (k.clone(), raw_value(x))).collect())
        }
        Value::Proto(p) => raw_value(&p.to_plain()),
        other => other.to_json(),
    }
}

fn truncate_lists(v: &Value, n: usize) -> Value {
    match v {
        Value::List(l) => Value::List(l.iter().take(n).map(|x| truncate_lists(x, n)).collect()),
        Value::Map(m) => Value::Map(
            m.iter()
                .map(|(k, x)| (k.clone(), truncate_lists(x, n)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Sample rows of a file in the image.
pub fn sample_file(
    image: &dyn ImageSource,
    path: &str,
    n: usize,
    redact: bool,
) -> Result<SampleReport, ToolError> {
    sample_file_in_run(image, path, n, redact, &Secret::random())
}

/// [`sample_file`] as part of a run with several samples: equal values are replaced the same way in
/// all of them.
pub fn sample_file_in_run(
    image: &dyn ImageSource,
    path: &str,
    n: usize,
    redact: bool,
    secret: &Secret,
) -> Result<SampleReport, ToolError> {
    let n = n.clamp(1, MAX_SAMPLE_ROWS);
    let path = resolve_path(image, path)?;
    let ty = file_type(image, &path);
    let mut red = Redactor::with_secret(secret);
    let mut rep = SampleReport {
        path: path.clone(),
        ty: ty.to_string(),
        redacted: redact,
        redactor_version: redact.then_some(REDACTOR_VERSION),
        tables: Vec::new(),
        tree: None,
        entries: None,
        ranges: None,
        forms: None,
    };
    match ty {
        "sqlite" => {
            let (_dir, conn) = open_sqlite(image, &path)?;
            rep.tables = sample_sqlite(&conn, n, redact.then_some(&mut red))?;
        }
        "plist" | "json" | "xml" | "segb" => {
            let t = truncate_lists(&read_tree(image, &path, ty)?, n);
            if redact {
                let mut ranges = red.ranges();
                rep.tree = Some(red.value(&t, "$", &mut ranges));
                rep.ranges = Some(ranges);
            } else {
                rep.tree = Some(raw_value(&t));
            }
        }
        "leveldb" => {
            let mut ranges = red.ranges();
            let mut out = Vec::new();
            for (k, v) in leveldb_entries(image, &path, n)? {
                let key = String::from_utf8_lossy(&k).into_owned();
                let val = match serde_json::from_slice::<serde_json::Value>(&v) {
                    Ok(j) => Value::from_json(&j),
                    Err(_) => Value::Bytes(v),
                };
                out.push(if redact {
                    serde_json::json!({ "key": red.text(&key), "value": red.value(&val, "value", &mut ranges) })
                } else {
                    serde_json::json!({ "key": key, "value": raw_value(&val) })
                });
            }
            rep.entries = Some(out);
            if redact {
                rep.ranges = Some(ranges);
            }
        }
        "text" => {
            use std::io::Read;
            let f = image.open(&path)?;
            let mut data = Vec::new();
            f.take(8 << 20)
                .read_to_end(&mut data)
                .map_err(|e| ToolError::Other(e.to_string()))?;
            let text = String::from_utf8_lossy(&data);
            if redact {
                let (lines, forms) = crate::redact::text_lines(&text, n);
                rep.entries = Some(lines.into_iter().map(serde_json::Value::String).collect());
                rep.forms = Some(forms);
            } else {
                rep.entries = Some(
                    text.lines()
                        .take(n)
                        .map(|l| serde_json::Value::String(l.to_string()))
                        .collect(),
                );
            }
        }
        other => return Err(ToolError::Unsupported(other.to_string())),
    }
    Ok(rep)
}

/// First `n` rows of every table (by rowid), redacted if a redactor is passed. A damaged table
/// keeps the rows read so far and says so ([`TableSample::error`]); the others are not affected.
pub fn sample_sqlite(
    conn: &rusqlite::Connection,
    n: usize,
    mut red: Option<&mut Redactor>,
) -> Result<Vec<TableSample>, ToolError> {
    let mut out = Vec::new();
    for (name, kind, without_rowid) in table_list(conn)? {
        if kind == "shadow" {
            continue;
        }
        let mut errors = Vec::new();
        let count = conn.query_row(
            &format!("SELECT count(*) FROM {}", quote_ident(&name)),
            [],
            |r| r.get::<_, i64>(0),
        );
        let row_count = count.unwrap_or_else(|e| {
            errors.push(format!("row count not readable: {e}"));
            0
        }) as u64;
        let order = if without_rowid { "" } else { " ORDER BY rowid" };
        let Ok(mut st) = conn.prepare(&format!(
            "SELECT * FROM {}{order} LIMIT {n}",
            quote_ident(&name)
        )) else {
            continue;
        };
        let columns: Vec<String> = st.column_names().map(str::to_string).collect();
        let mut rows = Vec::new();
        let mut read = || -> rusqlite::Result<()> {
            let mut q = st.query([])?;
            while let Some(r) = q.next()? {
                let mut row = Vec::new();
                for (i, c) in columns.iter().enumerate() {
                    let v = crate::extract::sqlite::to_value(r.get_ref(i)?);
                    row.push(match red.as_deref_mut() {
                        Some(red) => {
                            let mut ranges = red.ranges();
                            red.value(&v, c, &mut ranges)
                        }
                        None => raw_value(&v),
                    });
                }
                rows.push(row);
            }
            Ok(())
        };
        if let Err(e) = read() {
            errors.push(format!("further rows not readable: {e}"));
        }
        let ranges = red
            .as_deref()
            .map(|red| column_ranges(conn, &name, &columns, red.ranges()));
        out.push(TableSample {
            name,
            row_count,
            columns,
            rows,
            ranges,
            error: (!errors.is_empty()).then(|| errors.join("; ")),
        });
    }
    Ok(out)
}

/// Minimum, maximum, count and an example of numeric values per column over the whole table, added
/// to `ranges` ([`Redactor::ranges`]).
pub fn column_ranges(
    conn: &rusqlite::Connection,
    table: &str,
    columns: &[String],
    mut ranges: Ranges,
) -> Ranges {
    for c in columns {
        let col = quote_ident(c);
        let sql = format!(
            "SELECT count({col}), min({col}), max({col}), (SELECT {col} FROM {t} WHERE typeof({col}) IN ('integer','real') LIMIT 1), sum(typeof({col}) = 'real') FROM {t} WHERE typeof({col}) IN ('integer','real')",
            t = quote_ident(table)
        );
        let res = conn.query_row(&sql, [], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Option<f64>>(1)?,
                r.get::<_, Option<f64>>(2)?,
                r.get::<_, Option<f64>>(3)?,
                r.get::<_, Option<i64>>(4)?,
            ))
        });
        if let Ok((count, Some(min), Some(max), Some(ex), reals)) = res
            && count > 0
        {
            ranges.set(c, count as u64, min, max, ex, reals.unwrap_or(0) == 0);
        }
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A damaged table does not cost the sample of the others, and its row count is not simply 0.
    #[test]
    fn damaged_table_does_not_end_the_sample() {
        let dir = tempfile::tempdir().expect("tmp");
        let p = dir.path().join("a.db");
        let conn = rusqlite::Connection::open(&p).expect("db");
        conn.execute_batch(
            "PRAGMA page_size = 4096;
             CREATE TABLE a(x); INSERT INTO a VALUES (1);
             CREATE TABLE b(x); INSERT INTO b VALUES (2);",
        )
        .expect("setup");
        let root: i64 = conn
            .query_row(
                "SELECT rootpage FROM sqlite_master WHERE name = 'a'",
                [],
                |r| r.get(0),
            )
            .expect("root");
        drop(conn);
        let mut data = std::fs::read(&p).expect("read");
        let at = (root as usize - 1) * 4096;
        data[at..at + 4096].fill(0xEE);
        std::fs::write(&p, data).expect("write");
        let conn = rusqlite::Connection::open(&p).expect("db");
        let t = sample_sqlite(&conn, 5, None).expect("sample");
        assert_eq!(t.len(), 2);
        let why = t[0].error.as_deref().expect("error");
        assert!(why.contains("row count not readable"), "{why}");
        assert!(why.contains("further rows not readable"), "{why}");
        assert_eq!((t[1].row_count, t[1].rows.len()), (1, 1));
        assert_eq!(t[1].error, None);
    }

    #[test]
    fn sqlite_samples_are_redacted_with_ranges() {
        let conn = rusqlite::Connection::open_in_memory().expect("db");
        conn.execute_batch(
            "CREATE TABLE m(id INTEGER PRIMARY KEY, ts INTEGER, body TEXT, who TEXT, pic BLOB);
             INSERT INTO m(ts, body, who, pic) VALUES (1760968992000, 'Treffen morgen bei Hans', 'hans@mailbox.zz', x'89504E470D0A1A0A0000');
             INSERT INTO m(ts, body, who, pic) VALUES (1760969100000, NULL, '+41 79 123 45 67', NULL);",
        )
        .expect("setup");
        let mut red = Redactor::new();
        let t = sample_sqlite(&conn, 5, Some(&mut red)).expect("sample");
        let json = serde_json::to_string(&t).expect("json");
        for leak in [
            "Treffen",
            "Hans",
            "hans@mailbox.zz",
            "+41 79",
            "89504e470d0a1a0a0000",
        ] {
            assert!(!json.contains(leak), "{leak} in {json}");
        }
        let ranges = t[0].ranges.as_ref().expect("ranges");
        assert_eq!(ranges.0["ts"].min, serde_json::json!(1760968992000_i64));
        assert_eq!(ranges.0["ts"].max, serde_json::json!(1760969100000_i64));
        assert_eq!(t[0].rows[1][2], serde_json::Value::Null);
        assert_eq!(
            t[0].rows[0][4],
            serde_json::json!({"blob_len": 10, "head_hex": "89504e470d0a1a0a"})
        );
    }
}
