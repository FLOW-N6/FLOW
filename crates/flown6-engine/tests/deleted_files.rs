//! Deleted files from the file system (ADR 0026): every row from a file with
//! `Entry.deleted` becomes a deleted row (`recovered:file-<state>:…`, `deleted: true`),
//! also for SQLite sources; the source panel still finds the row.

use flown6_catalog::{Catalog, parse_yaml};
use flown6_image::{Entry, ImageSource, ReadSeek, Result};

const FILES: &str = r#"
schema: 1
id: linux/filesystem/timestamps
version: 1
app: { package: filesystem, versions: [] }
platform: linux
category: filesystem
source: { kind: file, path_glob: "**/*.txt" }
fields:
  path: { from: path, type: string, key: true }
  size: { from: size, type: integer }
fixtures: [fixtures/x/a.txt]
ground_truth: [truth/x/t.jsonl]
"#;

const DB: &str = r#"
schema: 1
id: linux/com.example.notes/notes
version: 1
app: { package: com.example.notes, versions: [] }
platform: linux
category: notes
source: { kind: sqlite, path_glob: "**/notes.db", query: "SELECT id, body FROM notes ORDER BY id" }
fields:
  id: { from: id, type: string, key: true }
  body: { from: body, type: string }
fixtures: [fixtures/x/notes.db]
ground_truth: [truth/x/t.jsonl]
"#;

/// Marks all files under `[deleted]/session-1/` as deleted.
struct Marked {
    inner: Box<dyn ImageSource>,
    entries: Vec<Entry>,
}

impl ImageSource for Marked {
    fn kind(&self) -> String {
        self.inner.kind()
    }
    fn entries(&self) -> &[Entry] {
        &self.entries
    }
    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        self.inner.open(path)
    }
    fn image_hash(&self) -> Result<String> {
        self.inner.image_hash()
    }
}

fn loaded(yaml: &str, dir: &std::path::Path, name: &str) -> flown6_catalog::Loaded {
    flown6_catalog::Loaded {
        desc: parse_yaml(yaml).expect("yaml"),
        sha256: "0".repeat(64),
        yaml: yaml.into(),
        file: dir.join(name),
    }
}

#[test]
fn rows_from_deleted_files_are_deleted() {
    let dir = tempfile::tempdir().expect("tmp");
    let root = dir.path().join("img");
    let live = root.join("home");
    let gone = root.join("[deleted]/session-1/home");
    std::fs::create_dir_all(&live).expect("live");
    std::fs::create_dir_all(&gone).expect("gone");
    std::fs::write(live.join("a.txt"), b"live").expect("a");
    std::fs::write(gone.join("b.txt"), b"old").expect("b");
    let conn = rusqlite::Connection::open(gone.join("notes.db")).expect("db");
    conn.execute_batch(
        "CREATE TABLE notes(id TEXT, body TEXT); INSERT INTO notes VALUES ('1', 'weg');",
    )
    .expect("schema");
    drop(conn);

    let inner = flown6_image::open_image(&root).expect("image");
    let entries = inner
        .entries()
        .iter()
        .map(|e| {
            let mut e = e.clone();
            // The folder on disk is a real one (`[[deleted]]`); here it plays FLOW's own.
            if let Some(p) = flown6_image::versions::source_path(&e.path) {
                e.path = p;
                e.deleted = Some("session-1".into());
            }
            e
        })
        .collect();
    let image = Marked { inner, entries };

    let catalog = Catalog {
        root: dir.path().join("catalog"),
        skipped: Vec::new(),
        descriptions: vec![
            loaded(FILES, dir.path(), "files.yaml"),
            loaded(DB, dir.path(), "notes.yaml"),
        ],
    };
    let opts = flown6_engine::RunOptions {
        created_at: Some("2026-11-10T00:00:00Z".into()),
        threads: 1,
        ..Default::default()
    };
    let out = dir.path().join("case.db");
    flown6_engine::run(&catalog, &image, &out, &opts, &mut |_| {}).expect("run");

    let case = rusqlite::Connection::open(&out).expect("case");
    let mut st = case
        .prepare("SELECT source_ref, data FROM artifacts ORDER BY source_ref")
        .expect("q");
    let rows: Vec<(String, String)> = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .expect("rows")
        .map(|r| r.expect("row"))
        .collect();
    assert_eq!(rows.len(), 3, "{rows:?}");
    let deleted: Vec<&(String, String)> = rows
        .iter()
        .filter(|(r, _)| r.starts_with("recovered:file-session-1:"))
        .collect();
    assert_eq!(deleted.len(), 2, "{rows:?}");
    for (_, data) in &deleted {
        let v: serde_json::Value = serde_json::from_str(data).expect("json");
        assert_eq!(v["deleted"], true);
        assert_eq!(v["recovered_from"], "file-session-1");
    }
    // The live file stays unchanged.
    assert!(
        rows.iter()
            .any(|(r, d)| r == "0:4" && !d.contains("\"deleted\""))
    );

    // Source panel: the reference is resolved without a state.
    let db_ref = &deleted
        .iter()
        .find(|(_, d)| d.contains("weg"))
        .expect("db row")
        .0;
    let raw = flown6_engine::raw::raw_source(
        &image,
        &catalog.root,
        &catalog.descriptions[1].desc,
        "[deleted]/session-1/home/notes.db",
        db_ref,
    );
    assert_eq!(raw["available"], true, "{raw}");
}
