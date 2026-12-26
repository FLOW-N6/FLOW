//! Tracing back to the source: read the row behind a `source_ref` again from the image
//! (source panel in the viewer, `flowN6 extract` for embedded media).

use crate::extract::{self, ExtractCtx, Row, sqlite};
use crate::value::Value;
use flown6_catalog::{Description, SourceKind};
use flown6_image::ImageSource;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

/// Database copies kept for the source panel (each is a full copy of the file in the temp
/// folder, within the temp budget).
const KEPT_COPIES: usize = 4;
/// Source panel answers kept (per description, file and `source_ref`).
const KEPT_ANSWERS: usize = 64;

/// What the viewer keeps between two source-panel requests: the last few database copies (a
/// click through the rows of one database copies it once, not once per click) and the last
/// answers. The image is read-only, so neither goes stale while the viewer runs.
#[derive(Default)]
pub struct RawCache {
    copies: Mutex<VecDeque<(String, Arc<CopyCell>)>>,
    answers: Mutex<VecDeque<(String, serde_json::Value)>>,
}

type CopyCell = OnceLock<Result<sqlite::HeldCopy, String>>;

impl RawCache {
    pub fn new() -> RawCache {
        RawCache::default()
    }

    /// The (once made) copy of `path`; the least recently used one beyond [`KEPT_COPIES`] is
    /// deleted. The copy itself is made outside the lock.
    fn copy(&self, path: &str) -> Arc<CopyCell> {
        let mut q = self.copies.lock().unwrap_or_else(|e| e.into_inner());
        let cell = match q.iter().position(|(p, _)| p == path) {
            Some(i) => q.remove(i).map(|(_, c)| c).unwrap_or_default(),
            None => Arc::default(),
        };
        q.push_back((path.to_string(), cell.clone()));
        while q.len() > KEPT_COPIES {
            q.pop_front();
        }
        cell
    }

    /// Drops the kept copy of `path` (it failed; the next request tries again).
    fn forget_copy(&self, path: &str) {
        let mut q = self.copies.lock().unwrap_or_else(|e| e.into_inner());
        q.retain(|(p, _)| p != path);
    }

    fn answer(&self, key: &str) -> Option<serde_json::Value> {
        let q = self.answers.lock().unwrap_or_else(|e| e.into_inner());
        q.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    fn keep_answer(&self, key: String, v: &serde_json::Value) {
        let mut q = self.answers.lock().unwrap_or_else(|e| e.into_inner());
        q.retain(|(k, _)| *k != key);
        q.push_back((key, v.clone()));
        while q.len() > KEPT_ANSWERS {
            q.pop_front();
        }
    }
}

/// Runs the extractor of the description file on `path` and returns the row with `source_ref`.
/// Extractors that can (Outlook stores) read only that row; all others stop right after it.
pub fn source_row(
    image: &dyn ImageSource,
    catalog_root: &Path,
    desc: &Description,
    path: &str,
    source_ref: &str,
) -> Result<Option<Row>, String> {
    let source_ref = crate::runner::strip_file_state(source_ref);
    let entry = image
        .entry(path)
        .ok_or_else(|| format!("File not in the image: {path}"))?
        .clone();
    let mut file = image.open(path).map_err(|e| e.to_string())?;
    let keychain = desc
        .source
        .cipher
        .as_ref()
        .and_then(|_| crate::keychain::Keychain::from_image(image));
    let ctx = ExtractCtx {
        image,
        entry: &entry,
        catalog_root,
        sqlite_copies: None,
        shared: None,
        row_reads: None,
        variant: Default::default(),
        keychain: keychain.as_ref(),
        only_ref: Some(source_ref),
        key_column: crate::extract::sqlite::key_column(desc),
        report: Default::default(),
    };
    let mut found = None;
    let res =
        extract::for_kind(desc.source.kind).rows(&mut *file, &desc.source, &ctx, &mut |row| {
            if row.source_ref == source_ref {
                if found.is_none() {
                    found = Some(row);
                }
                // Found: end the reading (the error is dropped below).
                return Err(extract::ExtractError::format("raw", "row found"));
            }
            Ok(())
        });
    // A damaged file may have delivered the wanted row before the error.
    if found.is_none() {
        res.map_err(|e| e.to_string())?;
    }
    Ok(found)
}

/// Raw data for the source panel: for SQLite the original row of the primary table by `rowid`,
/// for tree sources the subtree, for `file` a hex window at the start of the file.
pub fn raw_source(
    image: &dyn ImageSource,
    catalog_root: &Path,
    desc: &Description,
    path: &str,
    source_ref: &str,
) -> serde_json::Value {
    match raw_source_inner(image, catalog_root, desc, path, source_ref, None) {
        Ok(v) => v,
        Err(e) => serde_json::json!({ "available": false, "error": e }),
    }
}

/// [`raw_source`] with the copies and answers kept in `cache` (the viewer). `desc_key` names
/// the description's exact content (its SHA-256): an answer is reused only for the same one.
pub fn raw_source_cached(
    image: &dyn ImageSource,
    catalog_root: &Path,
    desc: &Description,
    desc_key: &str,
    path: &str,
    source_ref: &str,
    cache: &RawCache,
) -> serde_json::Value {
    let key = format!("{desc_key}\u{0}{path}\u{0}{source_ref}");
    if let Some(v) = cache.answer(&key) {
        return v;
    }
    match raw_source_inner(image, catalog_root, desc, path, source_ref, Some(cache)) {
        Ok(v) => {
            cache.keep_answer(key, &v);
            v
        }
        Err(e) => serde_json::json!({ "available": false, "error": e }),
    }
}

fn raw_source_inner(
    image: &dyn ImageSource,
    catalog_root: &Path,
    desc: &Description,
    path: &str,
    source_ref: &str,
    cache: Option<&RawCache>,
) -> Result<serde_json::Value, String> {
    let source_ref = crate::runner::strip_file_state(source_ref);
    match desc.source.kind {
        SourceKind::Sqlite => {
            if let Some(v) = recovered_row(image, desc, path, source_ref) {
                return Ok(v);
            }
            let rowid = source_ref
                .strip_prefix("rowid:")
                .and_then(|s| s.parse::<i64>().ok());
            let may_have_table = !desc.source.variants.is_empty()
                || desc
                    .source
                    .query
                    .as_deref()
                    .and_then(primary_table)
                    .is_some();
            // An encrypted database needs the key; the extractor below reads its row.
            if let (Some(rowid), true, None) = (rowid, may_have_table, &desc.source.cipher) {
                let make = || -> Result<sqlite::HeldCopy, String> {
                    let mut file = image.open(path).map_err(|e| e.to_string())?;
                    sqlite::HeldCopy::create(image, path, &mut *file).map_err(|e| e.to_string())
                };
                // Kept for the next request (a failed copy is not kept), or for this one only.
                let cell = cache.map(|c| c.copy(path));
                let own;
                let held = match &cell {
                    Some(cell) => match cell.get_or_init(make) {
                        Ok(h) => h,
                        Err(e) => {
                            let e = e.clone();
                            if let Some(c) = cache {
                                c.forget_copy(path);
                            }
                            return Err(e);
                        }
                    },
                    None => {
                        own = make()?;
                        &own
                    }
                };
                let conn = held.open().map_err(|e| e.to_string())?;
                let (query, _) =
                    sqlite::select_query(&conn, &desc.source).map_err(|e| e.to_string())?;
                // A column `rowid` of the table's own hides the real one; then `_rowid_`/`oid`
                // as when extracting, otherwise look up the row via the extractor.
                if let Some((table, rid)) =
                    sqlite::rowid_table(&conn, query, sqlite::key_column(desc))
                        .and_then(|t| sqlite::rowid_name(&conn, &t).map(|r| (t, r)))
                {
                    let sql = format!(
                        "SELECT * FROM \"{}\" WHERE {rid} = ?1",
                        table.replace('"', "\"\"")
                    );
                    let mut st = conn.prepare(&sql).map_err(|e| e.to_string())?;
                    let names: Vec<String> = st.column_names().map(str::to_string).collect();
                    let mut rows = st.query([rowid]).map_err(|e| e.to_string())?;
                    if let Some(r) = rows.next().map_err(|e| e.to_string())? {
                        let mut cols = serde_json::Map::new();
                        for (i, n) in names.iter().enumerate() {
                            let v = sqlite::to_value(r.get_ref(i).map_err(|e| e.to_string())?);
                            cols.insert(n.clone(), raw_json(&v));
                        }
                        return Ok(
                            serde_json::json!({ "available": true, "kind": "sqlite", "table": table, "rowid": rowid, "columns": cols }),
                        );
                    }
                }
            }
            let row =
                source_row(image, catalog_root, desc, path, source_ref)?.ok_or("row not found")?;
            Ok(
                serde_json::json!({ "available": true, "kind": "sqlite", "query_row": raw_json(&row.node) }),
            )
        }
        SourceKind::File => {
            let mut f = image.open(path).map_err(|e| e.to_string())?;
            let mut buf = vec![0u8; 512];
            let n = std::io::Read::read(&mut f, &mut buf).map_err(|e| e.to_string())?;
            buf.truncate(n);
            Ok(
                serde_json::json!({ "available": true, "kind": "file", "offset": 0, "hex": hex_dump(&buf, 0) }),
            )
        }
        kind => {
            // The source panel shows the file, not the names from `map`.
            let mut desc = desc.clone();
            for v in &mut desc.source.variants {
                v.map.clear();
            }
            let row =
                source_row(image, catalog_root, &desc, path, source_ref)?.ok_or("row not found")?;
            Ok(
                serde_json::json!({ "available": true, "kind": kind.as_str(), "ref": source_ref, "tree": raw_json(&row.node) }),
            )
        }
    }
}

/// Recovered row (`recovered:<stand>:rowid:<n>`): build only this one version and read the
/// row of the primary table. `None` if that is not possible (then the extractor searches).
fn recovered_row(
    image: &dyn ImageSource,
    desc: &Description,
    path: &str,
    source_ref: &str,
) -> Option<serde_json::Value> {
    use std::io::Read;
    let (state, inner) = crate::extract::sqlite_history::parse_ref(source_ref)?;
    let rowid: i64 = inner.strip_prefix("rowid:")?.parse().ok()?;
    let read_all = |p: &str| -> Option<Vec<u8>> {
        let mut v = Vec::new();
        image
            .open(p)
            .ok()?
            .take(crate::extract::MAX_IN_MEMORY)
            .read_to_end(&mut v)
            .ok()?;
        Some(v)
    };
    let main = read_all(path)?;
    let wal = read_all(&format!("{path}-wal")).unwrap_or_default();
    let conn = crate::extract::sqlite_history::open_state(&main, &wal, state)?;
    let (query, _) = sqlite::select_query(&conn, &desc.source).ok()?;
    // The table whose rowid the extractor took (the grain of a join, ADR 0012 addendum).
    let table = sqlite::rowid_table(&conn, query, sqlite::key_column(desc))?;
    let rid = sqlite::rowid_name(&conn, &table)?;
    let sql = format!(
        "SELECT * FROM \"{}\" WHERE {rid} = ?1",
        table.replace('"', "\"\"")
    );
    let mut st = conn.prepare(&sql).ok()?;
    let names: Vec<String> = st.column_names().map(str::to_string).collect();
    let mut rows = st.query([rowid]).ok()?;
    let r = rows.next().ok()??;
    let mut cols = serde_json::Map::new();
    for (i, n) in names.iter().enumerate() {
        cols.insert(n.clone(), raw_json(&sqlite::to_value(r.get_ref(i).ok()?)));
    }
    Some(
        serde_json::json!({ "available": true, "kind": "sqlite", "table": table, "rowid": rowid, "state": state, "columns": cols }),
    )
}

/// Like `Value::to_json`, but blobs with the first 32 bytes as hex (source panel).
pub fn raw_json(v: &Value) -> serde_json::Value {
    match v {
        Value::Bytes(b) => serde_json::json!({
            "len": b.len(),
            "sha256": flown6_catalog::sha256_hex(b),
            "head_hex": flown6_catalog::hex(&b[..b.len().min(32)]),
        }),
        Value::List(l) => serde_json::Value::Array(l.iter().map(raw_json).collect()),
        Value::Map(m) => {
            serde_json::Value::Object(m.iter().map(|(k, x)| (k.clone(), raw_json(x))).collect())
        }
        Value::Proto(p) => raw_json(&p.to_plain()),
        other => other.to_json(),
    }
}

/// Hex dump in lines of 16 bytes: `00000000  41 42 …  |AB…|`.
pub fn hex_dump(data: &[u8], base: u64) -> Vec<String> {
    data.chunks(16)
        .enumerate()
        .map(|(i, c)| {
            let hex: Vec<String> = c.iter().map(|b| format!("{b:02x}")).collect();
            let ascii: String = c
                .iter()
                .map(|b| {
                    if b.is_ascii_graphic() || *b == b' ' {
                        *b as char
                    } else {
                        '.'
                    }
                })
                .collect();
            format!(
                "{:08x}  {:<47}  |{}|",
                base + (i * 16) as u64,
                hex.join(" "),
                ascii
            )
        })
        .collect()
}

/// Primary table of a query (first table after the topmost FROM).
pub fn primary_table(query: &str) -> Option<String> {
    let q = query.trim().trim_end_matches(';');
    // Only queries whose rowid corresponds unambiguously to a row of the primary table.
    sqlite::rewrite_with_rowid(q)?;
    let toks = sqlite::top_level_tokens(q);
    let i = toks
        .iter()
        .position(|(_, w)| w.eq_ignore_ascii_case("FROM"))?;
    let t = sqlite::unquote_ident(&toks.get(i + 1)?.1);
    if t.is_empty() { None } else { Some(t) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primary_tables() {
        assert_eq!(
            primary_table("SELECT m.id FROM messages m LEFT JOIN chats c ON 1").as_deref(),
            Some("messages")
        );
        assert_eq!(
            primary_table("select a from \"t x\"").as_deref(),
            Some("t x")
        );
        assert_eq!(primary_table("SELECT DISTINCT a FROM t"), None);
        assert_eq!(
            hex_dump(b"AB", 0)[0],
            format!("00000000  {:<47}  |AB|", "41 42")
        );
    }

    /// The source panel opens an encrypted database with the key from the image's keychain.
    #[test]
    fn row_of_an_encrypted_database() {
        let cat = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../catalog");
        let desc = flown6_catalog::load_file(
            &cat.join("descriptions/ios/org.whispersystems.signal/messages.yaml"),
        )
        .expect("description")
        .desc;
        let image = flown6_image::open_image(&cat.join("fixtures/org.whispersystems.signal/7.88"))
            .expect("image");
        let db = image
            .entries()
            .iter()
            .find(|e| e.path.ends_with("grdb/signal.sqlite"))
            .expect("database")
            .path
            .clone();
        let raw = raw_source(image.as_ref(), &cat, &desc, &db, "rowid:1");
        assert_eq!(raw["available"], true, "{raw}");
        assert_eq!(raw["query_row"]["id"], 1, "{raw}");
    }

    #[test]
    fn shadowed_rowid_column_reads_the_real_row() {
        let img = tempfile::tempdir().expect("tmp");
        let db = "data/data/com.example.chat/databases/msg.db";
        let p = img.path().join(db);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        let c = rusqlite::Connection::open(&p).expect("db");
        // The table's own column `rowid` deliberately contains the number being searched for.
        c.execute_batch(
            "CREATE TABLE messages(rowid INTEGER, body TEXT); INSERT INTO messages VALUES (2, 'erste'), (1, 'zweite');",
        )
        .expect("setup");
        drop(c);
        let yaml = format!(
            r#"
schema: 1
id: android/com.example.chat/messages
version: 1
app: {{ package: com.example.chat, versions: [] }}
platform: android
category: messaging
source:
  kind: sqlite
  path_glob: "{db}"
  query: SELECT body FROM messages
fields:
  body: {{ from: body, type: string }}
fixtures: [fixtures/com.example.chat/a/{db}]
ground_truth: [truth/com.example.chat/a/truth.jsonl]
"#
        );
        let desc = flown6_catalog::parse_yaml(&yaml).expect("yaml");
        let image = flown6_image::open_image(img.path()).expect("image");
        let raw = raw_source(image.as_ref(), img.path(), &desc, db, "rowid:2");
        assert_eq!(raw["table"], "messages", "{raw}");
        assert_eq!(raw["columns"]["body"], "zweite", "{raw}");
        assert_eq!(raw["columns"]["rowid"], 1, "{raw}");

        // The viewer keeps the copy: other rows of the same database are read from it.
        let cache = RawCache::new();
        let a = raw_source_cached(
            image.as_ref(),
            img.path(),
            &desc,
            "d",
            db,
            "rowid:2",
            &cache,
        );
        assert_eq!(a, raw);
        let b = raw_source_cached(
            image.as_ref(),
            img.path(),
            &desc,
            "d",
            db,
            "rowid:1",
            &cache,
        );
        assert_eq!(b["columns"]["body"], "erste", "{b}");
        assert_eq!(cache.copies.lock().expect("lock").len(), 1);
        assert_eq!(cache.answers.lock().expect("lock").len(), 2);
        for i in 0..KEPT_COPIES {
            cache.copy(&format!("other{i}.db"));
        }
        assert!(
            !cache
                .copies
                .lock()
                .expect("lock")
                .iter()
                .any(|(p, _)| p == db),
            "least recently used copy dropped"
        );
    }
}
