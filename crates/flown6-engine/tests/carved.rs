//! Carved files in the run (ADR 0028): old copies and empty finds produce no artifacts;
//! carved SQLite databases go through the descriptions of their app via their schema – only
//! if the schema is unambiguous. The case file stays independent of the thread count.
//!
//! The entries are simulated (an in-memory `ImageSource` with `Entry::deleted("carved", …)`),
//! not carved from a real image; the carving itself is checked by `flown6-image`.

use flown6_catalog::{Catalog, parse_yaml};
use flown6_image::{Entry, ImageError, ImageSource, ReadSeek, Result};

/// In-memory image: allocated, deleted and carved files.
struct Mem {
    entries: Vec<Entry>,
    data: Vec<Vec<u8>>,
}

impl Mem {
    fn new(mut files: Vec<(Entry, Vec<u8>)>) -> Mem {
        files.sort_by(|a, b| a.0.path.cmp(&b.0.path));
        let (entries, data) = files.into_iter().unzip();
        Mem { entries, data }
    }
}

impl ImageSource for Mem {
    fn kind(&self) -> String {
        "test".into()
    }
    fn entries(&self) -> &[Entry] {
        &self.entries
    }
    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        let i = self
            .entries
            .binary_search_by(|e| e.path.as_str().cmp(path))
            .map_err(|_| ImageError::NoSuchFile(path.to_string()))?;
        Ok(Box::new(std::io::Cursor::new(self.data[i].as_slice())))
    }
    fn image_hash(&self) -> Result<String> {
        Ok(String::new())
    }
}

fn live(path: &str, data: &[u8]) -> (Entry, Vec<u8>) {
    (Entry::new(path, data.len() as u64), data.to_vec())
}

fn gone(state: &str, path: &str, data: &[u8]) -> (Entry, Vec<u8>) {
    (
        Entry::deleted(state, path, data.len() as u64),
        data.to_vec(),
    )
}

/// Carved file, path as from `flown6_image::carve`.
fn carved(state: &str, ext: &str, offset: u64, data: &[u8]) -> (Entry, Vec<u8>) {
    gone(
        state,
        &format!("{ext}/f{offset:014}-{}.{ext}", data.len()),
        data,
    )
}

fn loaded(yaml: &str, dir: &std::path::Path) -> flown6_catalog::Loaded {
    let desc = parse_yaml(yaml).expect("yaml");
    flown6_catalog::Loaded {
        file: dir.join(format!("{}.yaml", desc.id.replace('/', "_"))),
        desc,
        sha256: "0".repeat(64),
        yaml: yaml.into(),
    }
}

fn catalog(dir: &std::path::Path, yamls: &[&str]) -> Catalog {
    Catalog {
        root: dir.join("catalog"),
        descriptions: yamls.iter().map(|y| loaded(y, dir)).collect(),
        skipped: Vec::new(),
    }
}

/// Runs with 1 and with 8 threads; both case files must be byte-identical.
fn run_both(
    catalog: &Catalog,
    image: &dyn ImageSource,
    dir: &std::path::Path,
) -> flown6_engine::RunReport {
    let mut reports = Vec::new();
    for threads in [1, 8] {
        let out = dir.join(format!("t{threads}/case.db"));
        std::fs::create_dir_all(out.parent().expect("parent")).expect("dir");
        let opts = flown6_engine::RunOptions {
            created_at: Some("2026-11-11T00:00:00Z".into()),
            threads,
            write_report: true,
            ..Default::default()
        };
        reports.push(flown6_engine::run(catalog, image, &out, &opts, &mut |_| {}).expect("run"));
    }
    let b = reports.pop().expect("b");
    let a = reports.pop().expect("a");
    assert_eq!(a.totals, b.totals);
    assert_eq!(a.results, b.results);
    assert_eq!(
        a.case.sha256, b.case.sha256,
        "case file depends on the thread count"
    );
    a
}

/// `(path, source_ref, data)` of all artifacts of a description.
fn artifacts(case: &str, description: &str) -> Vec<(String, String, serde_json::Value)> {
    let conn = rusqlite::Connection::open(case).expect("case");
    let mut st = conn
        .prepare(
            "SELECT f.path, a.source_ref, a.data FROM artifacts a \
             JOIN source_files f ON f.id = a.source_file_id \
             WHERE a.description_id = ?1 ORDER BY f.path, a.id",
        )
        .expect("q");
    st.query_map([description], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })
    .expect("rows")
    .map(|r| {
        let (p, s, d) = r.expect("row");
        (p, s, serde_json::from_str(&d).expect("json"))
    })
    .collect()
}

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

#[test]
fn carved_copies_and_empty_finds_are_dropped() {
    let dir = tempfile::tempdir().expect("tmp");
    let image = Mem::new(vec![
        live("home/a.txt", b"live content"),
        gone("mft", "home/old.txt", b"old content"),
        // Copy of an allocated file and of a file recovered via the metadata.
        carved("carved", "txt", 0x1000, b"live content"),
        carved("carved", "txt", 0x2000, b"old content"),
        // Same size as an allocated file, different content: stays.
        carved("carved", "txt", 0x2800, b"LIVE CONTENT"),
        // The same bytes twice in unallocated space: the first by path stays.
        carved("carved", "txt", 0x3000, b"only carved"),
        carved("carved", "txt", 0x4000, b"only carved"),
        // Fragment with the content of a complete file (its path sorts before it) and
        // fragment with the content of an allocated file: both dropped; one of its own stays.
        carved("carved-fragment", "txt", 0x5000, b"only carved"),
        carved("carved-fragment", "txt", 0x6000, b"live content"),
        carved("carved-fragment", "txt", 0x7000, b"a fragment"),
        // Empty or only zeros.
        carved("carved", "txt", 0x8000, b""),
        carved("carved", "txt", 0x9000, &[0u8; 4096]),
        carved("carved-fragment", "txt", 0xa000, &[0u8; 100_000]),
    ]);
    let catalog = catalog(dir.path(), &[FILES]);
    let report = run_both(&catalog, &image, dir.path());

    assert_eq!(report.totals.carved_duplicates, 5);
    assert_eq!(report.totals.carved_empty, 3);
    assert_eq!(report.totals.carved_sqlite_assigned, 0);
    assert_eq!(report.totals.artifacts, 5);
    assert_eq!(report.totals.file_errors, 0);

    let rows = artifacts(&report.case.path, "linux/filesystem/timestamps");
    let paths: Vec<&str> = rows.iter().map(|(p, _, _)| p.as_str()).collect();
    assert_eq!(
        paths,
        [
            "[deleted]/carved-fragment/txt/f00000000028672-10.txt",
            "[deleted]/carved/txt/f00000000010240-12.txt",
            "[deleted]/carved/txt/f00000000012288-11.txt",
            "[deleted]/mft/home/old.txt",
            "home/a.txt",
        ]
    );
    for (path, source_ref, data) in &rows {
        let state = if path.starts_with("[deleted]/carved-fragment/") {
            Some("file-carved-fragment")
        } else if path.starts_with("[deleted]/carved/") {
            Some("file-carved")
        } else if path.starts_with("[deleted]/mft/") {
            Some("file-mft")
        } else {
            None
        };
        match state {
            Some(s) => {
                assert!(
                    source_ref.starts_with(&format!("recovered:{s}:")),
                    "{source_ref}"
                );
                assert_eq!(data["deleted"], true);
                assert_eq!(data["recovered_from"], s);
            }
            None => assert!(data.get("deleted").is_none(), "{data}"),
        }
    }
    // Discarded finds are not among the untouched files either: exactly the kept ones are there
    // (the `filesystem` collections do not count as touching, ADR 0059).
    let untouched: u64 = report.untouched.iter().map(|g| g.files).sum();
    assert_eq!(
        untouched, report.totals.artifacts as u64,
        "{:?}",
        report.untouched
    );

    // `run.json`: counters under `totals`.
    let json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.path().join("t1/run.json")).expect("run.json"))
            .expect("json");
    assert_eq!(json["totals"]["carved_duplicates"], 5);
    assert_eq!(json["totals"]["carved_empty"], 3);
    assert!(json["totals"].get("carved_sqlite_assigned").is_none());
}

#[test]
fn report_without_carving_has_no_carved_counters() {
    let dir = tempfile::tempdir().expect("tmp");
    let image = Mem::new(vec![
        live("home/a.txt", b"same"),
        live("home/b.txt", b"same"),
        gone("mft", "home/c.txt", b"same"),
    ]);
    let catalog = catalog(dir.path(), &[FILES]);
    let report = run_both(&catalog, &image, dir.path());
    // Identical contents outside the carving all stay.
    assert_eq!(report.totals.artifacts, 3);
    let json = serde_json::to_value(&report).expect("json");
    let totals = json["totals"].as_object().expect("totals");
    assert!(
        !totals.keys().any(|k| k.starts_with("carved")),
        "{totals:?}"
    );
}

/// Identifying table `chat_message_v2`.
const CHAT: &str = r#"
schema: 1
id: android/com.example.chat/messages
version: 1
app: { package: com.example.chat, versions: [] }
platform: android
category: messaging
source: { kind: sqlite, path_glob: "data/data/com.example.chat/databases/chat.db", query: "SELECT id, body FROM chat_message_v2 ORDER BY id" }
fields:
  id: { from: id, type: string, key: true }
  body: { from: body, type: string }
fixtures: [fixtures/x/chat.db]
ground_truth: [truth/x/t.jsonl]
"#;

/// The same file of the same app, but only a generic table.
const CHAT_SETTINGS: &str = r#"
schema: 1
id: android/com.example.chat/settings
version: 1
app: { package: com.example.chat, versions: [] }
platform: android
category: notes
source: { kind: sqlite, path_glob: "data/data/com.example.chat/databases/chat.db", query: "SELECT key, value FROM settings ORDER BY key" }
fields:
  key: { from: key, type: string, key: true }
  value: { from: value, type: string }
fixtures: [fixtures/x/chat.db]
ground_truth: [truth/x/t.jsonl]
"#;

/// The same app, a different file: does not run on the carved database.
const CHAT_OTHER_FILE: &str = r#"
schema: 1
id: android/com.example.chat/prefs
version: 1
app: { package: com.example.chat, versions: [] }
platform: android
category: notes
source: { kind: sqlite, path_glob: "data/data/com.example.chat/databases/prefs.db", query: "SELECT key FROM settings ORDER BY key" }
fields:
  key: { from: key, type: string, key: true }
fixtures: [fixtures/x/prefs.db]
ground_truth: [truth/x/t.jsonl]
"#;

/// Another app, only a generic table.
const OTHER_SETTINGS: &str = r#"
schema: 1
id: android/com.other.app/settings
version: 1
app: { package: com.other.app, versions: [] }
platform: android
category: notes
source: { kind: sqlite, path_glob: "data/data/com.other.app/databases/app.db", query: "SELECT key, value FROM settings ORDER BY key" }
fields:
  key: { from: key, type: string, key: true }
  value: { from: value, type: string }
fixtures: [fixtures/x/app.db]
ground_truth: [truth/x/t.jsonl]
"#;

/// Two apps with the same schema (e.g. browsers with the same engine).
const BROWSER_ONE: &str = r#"
schema: 1
id: android/org.browser.one/history
version: 1
app: { package: org.browser.one, versions: [] }
platform: android
category: notes
source: { kind: sqlite, path_glob: "data/data/org.browser.one/app/History", query: "SELECT url FROM visited_urls ORDER BY url" }
fields:
  url: { from: url, type: string, key: true }
fixtures: [fixtures/x/History]
ground_truth: [truth/x/t.jsonl]
"#;

const BROWSER_TWO: &str = r#"
schema: 1
id: android/org.browser.two/history
version: 1
app: { package: org.browser.two, versions: [] }
platform: android
category: notes
source: { kind: sqlite, path_glob: "data/data/org.browser.two/app/History", query: "SELECT url FROM visited_urls ORDER BY url" }
fields:
  url: { from: url, type: string, key: true }
fixtures: [fixtures/x/History]
ground_truth: [truth/x/t.jsonl]
"#;

/// Variants with `requires`: only the second matches the carved database.
const NOTES: &str = r#"
schema: 1
id: android/com.example.notes/notes
version: 1
app: { package: com.example.notes, versions: [] }
platform: android
category: notes
source:
  kind: sqlite
  path_glob: "data/data/com.example.notes/databases/notes.db"
  variants:
    - name: v2
      requires: { note_entry: [id, body, colour] }
      query: "SELECT id, body FROM note_entry ORDER BY id"
    - name: v1
      requires: { note_entry: [id, text] }
      query: "SELECT id, text AS body FROM note_entry ORDER BY id"
fields:
  id: { from: id, type: string, key: true }
  body: { from: body, type: string }
fixtures: [fixtures/x/notes.db]
ground_truth: [truth/x/t.jsonl]
"#;

fn sqlite_bytes(dir: &std::path::Path, name: &str, sql: &str) -> Vec<u8> {
    let p = dir.join(name);
    let conn = rusqlite::Connection::open(&p).expect("db");
    conn.execute_batch(sql).expect("sql");
    drop(conn);
    std::fs::read(&p).expect("read")
}

#[test]
fn carved_sqlite_runs_only_with_a_distinctive_schema() {
    let dir = tempfile::tempdir().expect("tmp");
    let build = dir.path().join("build");
    std::fs::create_dir_all(&build).expect("build");
    let db = |name: &str, sql: &str| sqlite_bytes(&build, name, sql);
    let settings = "CREATE TABLE settings(key TEXT, value TEXT); INSERT INTO settings VALUES ('theme', 'dark');";

    let live_chat = db(
        "live.db",
        &format!(
            "CREATE TABLE chat_message_v2(id TEXT, body TEXT); \
             INSERT INTO chat_message_v2 VALUES ('1', 'noch da'); {settings}"
        ),
    );
    // Unambiguous: identifying table of the chat app, plus the generic table.
    let old_chat = db(
        "old.db",
        &format!(
            "CREATE TABLE chat_message_v2(id TEXT, body TEXT); \
             INSERT INTO chat_message_v2 VALUES ('7', 'gecarvt'), ('8', 'auch'); {settings}"
        ),
    );
    // Only the generic table: matches two apps and identifies none.
    let only_settings = db("settings.db", settings);
    // Schema of two apps: ambiguous.
    let urls = db(
        "urls.db",
        "CREATE TABLE visited_urls(url TEXT); INSERT INTO visited_urls VALUES ('https://example.org/');",
    );
    // Identifying table, but a required column is missing.
    let wrong_columns = db(
        "wrong.db",
        "CREATE TABLE chat_message_v2(id TEXT, content TEXT); INSERT INTO chat_message_v2 VALUES ('9', 'x');",
    );
    // Identifying tables of two apps in one file: no assignment.
    let two_apps = db(
        "two.db",
        "CREATE TABLE chat_message_v2(id TEXT, body TEXT); INSERT INTO chat_message_v2 VALUES ('5', 'x'); \
         CREATE TABLE note_entry(id TEXT, text TEXT); INSERT INTO note_entry VALUES ('5', 'y');",
    );
    // Variant v1 matches.
    let notes = db(
        "notes.db",
        "CREATE TABLE note_entry(id TEXT, text TEXT); INSERT INTO note_entry VALUES ('3', 'alte Notiz');",
    );
    // Fragment with a matching schema: fragments are not assigned.
    let fragment = db(
        "frag.db",
        "CREATE TABLE note_entry(id TEXT, text TEXT); INSERT INTO note_entry VALUES ('4', 'Fragment');",
    );
    // Copy of the allocated database: dropped as a duplicate.
    let copy_of_live = live_chat.clone();

    let image = Mem::new(vec![
        live("data/data/com.example.chat/databases/chat.db", &live_chat),
        carved("carved", "db", 0x10000, &old_chat),
        carved("carved", "db", 0x20000, &only_settings),
        carved("carved", "db", 0x30000, &urls),
        carved("carved", "db", 0x40000, &wrong_columns),
        carved("carved", "db", 0x50000, &two_apps),
        carved("carved", "db", 0x60000, &notes),
        carved("carved-fragment", "db", 0x70000, &fragment),
        carved("carved", "db", 0x80000, &copy_of_live),
    ]);
    let catalog = catalog(
        dir.path(),
        &[
            CHAT,
            CHAT_OTHER_FILE,
            CHAT_SETTINGS,
            NOTES,
            OTHER_SETTINGS,
            BROWSER_ONE,
            BROWSER_TWO,
        ],
    );
    let report = run_both(&catalog, &image, dir.path());

    assert_eq!(report.totals.carved_duplicates, 1);
    assert_eq!(report.totals.carved_sqlite_assigned, 2);
    assert_eq!(report.totals.file_errors, 0);
    assert_eq!(report.totals.uncovered_files, 0);

    let old_path = format!("[deleted]/carved/db/f{:014}-{}.db", 0x10000, old_chat.len());
    let notes_path = format!("[deleted]/carved/db/f{:014}-{}.db", 0x60000, notes.len());
    let files_of = |id: &str| -> Vec<String> {
        report
            .results
            .iter()
            .find(|r| r.id == id)
            .map(|r| r.files.iter().map(|f| f.path.clone()).collect())
            .unwrap_or_default()
    };
    let live_path = "data/data/com.example.chat/databases/chat.db".to_string();
    assert_eq!(
        files_of("android/com.example.chat/messages"),
        [old_path.clone(), live_path.clone()]
    );
    // Same app, same file (`path_glob`): runs along although `settings` identifies nothing.
    assert_eq!(
        files_of("android/com.example.chat/settings"),
        [old_path.clone(), live_path]
    );
    assert!(files_of("android/com.example.chat/prefs").is_empty());
    assert!(files_of("android/com.other.app/settings").is_empty());
    assert!(files_of("android/org.browser.one/history").is_empty());
    assert!(files_of("android/org.browser.two/history").is_empty());
    assert_eq!(files_of("android/com.example.notes/notes"), [notes_path]);
    let notes_result = report
        .results
        .iter()
        .find(|r| r.id == "android/com.example.notes/notes")
        .expect("notes");
    assert_eq!(notes_result.files[0].variant.as_deref(), Some("v1"));

    let rows = artifacts(&report.case.path, "android/com.example.chat/messages");
    assert_eq!(rows.len(), 3, "{rows:?}");
    for (path, source_ref, data) in &rows {
        if *path == old_path {
            assert!(
                source_ref.starts_with("recovered:file-carved:rowid:"),
                "{source_ref}"
            );
            assert_eq!(data["deleted"], true);
            assert_eq!(data["recovered_from"], "file-carved");
        } else {
            assert!(source_ref.starts_with("rowid:"), "{source_ref}");
            assert!(data.get("deleted").is_none());
        }
    }
    let rows = artifacts(&report.case.path, "android/com.example.notes/notes");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].2["body"], "alte Notiz");
    assert_eq!(rows[0].2["deleted"], true);
}
