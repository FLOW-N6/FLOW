//! `source.variants`: the same artifact in several structures, selected by the content of the file.
#![allow(clippy::unwrap_used)]

use flown6_catalog::{Catalog, CheckContext, Loaded, parse_yaml, sha256_hex, static_checks};
use flown6_engine::extract::segb::{self, Record, Segb};
use flown6_engine::proto::{Wire, write_field};
use flown6_engine::raw::raw_source;
use flown6_engine::runner::FileResult;
use flown6_engine::validate::{ValidateOptions, validate};
use flown6_engine::{RunOptions, RunReport, run};
use serde_json::Value as J;
use std::path::Path;

const DB: &str = "data/data/com.example.chat/databases/msg.db";

fn description(source: &str) -> String {
    format!(
        r#"
schema: 1
id: android/com.example.chat/messages
version: 1
app: {{ package: com.example.chat, versions: [] }}
platform: android
category: messaging
source:
{source}
fields:
  id:   {{ from: id, type: integer, key: true }}
  body: {{ from: body, type: string, nullable: true }}
fixtures: [fixtures/com.example.chat/a/{DB}]
ground_truth: [truth/com.example.chat/a/truth.jsonl]
"#
    )
}

const TWO_VARIANTS: &str = r#"  kind: sqlite
  path_glob: "data/data/com.example.chat/databases/msg.db"
  variants:
    - name: text_column
      requires: { messages: [id, text] }
      query: SELECT id, text AS body FROM messages
    - name: body_column
      requires: { messages: [id, body] }
      query: SELECT id, body AS body FROM messages"#;

const SINGLE_QUERY: &str = r#"  kind: sqlite
  path_glob: "data/data/com.example.chat/databases/msg.db"
  query: SELECT id, body FROM messages"#;

fn write_db(root: &Path, ddl: &str) {
    let p = root.join(DB);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    let c = rusqlite::Connection::open(p).unwrap();
    c.execute_batch(ddl).unwrap();
}

fn loaded(yaml: &str) -> Loaded {
    Loaded {
        desc: parse_yaml(yaml).unwrap_or_else(|e| panic!("{e:?}")),
        yaml: yaml.to_string(),
        sha256: sha256_hex(yaml.as_bytes()),
        file: "x.yaml".into(),
    }
}

fn run_on(yaml: &str, image: &Path) -> (RunReport, tempfile::TempDir) {
    let catalog = Catalog {
        root: image.to_path_buf(),
        descriptions: vec![loaded(yaml)],
        skipped: Vec::new(),
    };
    let dir = tempfile::tempdir().unwrap();
    let img = flown6_image::open_image(image).unwrap();
    let opts = RunOptions {
        created_at: Some("2026-10-30T00:00:00Z".into()),
        image_label: "t".into(),
        write_report: false,
        // Variants are tested, not the platform gate (test folders look like iOS).
        any_platform: true,
        ..Default::default()
    };
    let report = run(
        &catalog,
        img.as_ref(),
        &dir.path().join("case.db"),
        &opts,
        &mut |_| {},
    )
    .unwrap();
    (report, dir)
}

fn file(report: &RunReport) -> &FileResult {
    &report.results[0].files[0]
}

fn bodies(dir: &tempfile::TempDir) -> Vec<J> {
    let c = rusqlite::Connection::open(dir.path().join("case.db")).unwrap();
    let mut st = c.prepare("SELECT data FROM artifacts ORDER BY id").unwrap();
    st.query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|d| serde_json::from_str::<J>(&d.unwrap()).unwrap()["body"].clone())
        .collect()
}

#[test]
fn sqlite_picks_the_variant_the_schema_fits() {
    let img = tempfile::tempdir().unwrap();
    write_db(
        img.path(),
        "CREATE TABLE messages(id INTEGER PRIMARY KEY, BODY TEXT); INSERT INTO messages VALUES (1, 'hallo');",
    );
    let (report, dir) = run_on(&description(TWO_VARIANTS), img.path());
    let f = file(&report);
    assert_eq!(f.variant.as_deref(), Some("body_column"));
    assert_eq!((f.rows, report.totals.uncovered_files), (1, 0));
    assert_eq!(bodies(&dir), vec![J::from("hallo")]);

    let c = rusqlite::Connection::open(dir.path().join("case.db")).unwrap();
    let row: (String, Option<String>, i64) = c
        .query_row(
            "SELECT variant, detail, uncovered FROM description_files",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(row, ("body_column".into(), None, 0));
}

/// `when`: same schema, different content. The guarded variant matches only if its probe is
/// true; otherwise the next variant applies ("first matching wins" stays unchanged).
#[test]
fn sqlite_when_probe_decides_between_variants_of_the_same_schema() {
    let guarded = r#"  kind: sqlite
  path_glob: "data/data/com.example.chat/databases/msg.db"
  variants:
    - name: half_migrated
      requires: { message: [id], messages: [id, text] }
      when: SELECT NOT EXISTS (SELECT 1 FROM message WHERE chat > 0)
      query: SELECT id, text AS body FROM messages
    - name: current
      requires: { message: [id, chat, body] }
      query: SELECT id, body FROM message"#;
    let ddl = "CREATE TABLE messages(id INTEGER PRIMARY KEY, text TEXT);
        INSERT INTO messages VALUES (7, 'old');
        CREATE TABLE message(id INTEGER PRIMARY KEY, chat INTEGER, body TEXT);
        INSERT INTO message VALUES (1, -1, NULL);";
    let img = tempfile::tempdir().unwrap();
    write_db(img.path(), ddl);
    let (report, dir) = run_on(&description(guarded), img.path());
    assert_eq!(file(&report).variant.as_deref(), Some("half_migrated"));
    assert_eq!(bodies(&dir), vec![J::from("old")]);
    // Provenance stays rowid-based, so deleted rows can be recovered.
    let c = rusqlite::Connection::open(dir.path().join("case.db")).unwrap();
    let r: String = c
        .query_row("SELECT source_ref FROM artifacts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(r, "rowid:7");

    let img = tempfile::tempdir().unwrap();
    write_db(
        img.path(),
        &format!("{ddl} INSERT INTO message VALUES (2, 5, 'new');"),
    );
    let (report, dir) = run_on(&description(guarded), img.path());
    assert_eq!(file(&report).variant.as_deref(), Some("current"));
    assert_eq!(bodies(&dir), vec![J::Null, J::from("new")]);
}

#[test]
fn sqlite_without_fitting_variant_is_uncovered_and_names_the_schema() {
    let img = tempfile::tempdir().unwrap();
    write_db(
        img.path(),
        "CREATE TABLE messages(id INTEGER PRIMARY KEY, secret_v3 TEXT); INSERT INTO messages VALUES (1, 'geheim');",
    );
    let (report, dir) = run_on(&description(TWO_VARIANTS), img.path());
    let f = file(&report);
    let u = f.uncovered.as_ref().expect("uncovered");
    assert_eq!(f.error, None);
    assert_eq!((f.rows, report.totals.file_errors), (0, 0));
    assert_eq!(report.totals.uncovered_files, 1);
    assert!(u.reason.contains("messages.text"), "{}", u.reason);
    assert_eq!(u.tables["messages"], vec!["id", "secret_v3"]);

    let c = rusqlite::Connection::open(dir.path().join("case.db")).unwrap();
    let detail: String = c
        .query_row(
            "SELECT detail FROM description_files WHERE uncovered = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(detail.contains("secret_v3") && !detail.contains("geheim"));
}

/// The many descriptions without variants now also distinguish structure and damage.
#[test]
fn a_query_that_does_not_fit_is_uncovered_but_a_damaged_file_stays_an_error() {
    let img = tempfile::tempdir().unwrap();
    write_db(img.path(), "CREATE TABLE messages(id INTEGER PRIMARY KEY);");
    let (report, _dir) = run_on(&description(SINGLE_QUERY), img.path());
    assert_eq!(report.totals.uncovered_files, 1);
    assert_eq!(report.totals.file_errors, 0);
    assert!(
        file(&report)
            .uncovered
            .as_ref()
            .unwrap()
            .reason
            .contains("no such column"),
        "{:?}",
        file(&report).uncovered
    );

    let broken = tempfile::tempdir().unwrap();
    let p = broken.path().join(DB);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, vec![0x55; 8192]).unwrap();
    for source in [SINGLE_QUERY, TWO_VARIANTS] {
        let (report, _dir) = run_on(&description(source), broken.path());
        assert_eq!(report.totals.uncovered_files, 0, "{source}");
        assert_eq!(report.totals.file_errors, 1, "{source}");
    }
}

#[test]
fn source_panel_uses_the_table_of_the_chosen_variant() {
    let img = tempfile::tempdir().unwrap();
    write_db(
        img.path(),
        "CREATE TABLE old_messages(id INTEGER PRIMARY KEY, body TEXT, extra TEXT); INSERT INTO old_messages VALUES (7, 'x', 'y');",
    );
    let source = r#"  kind: sqlite
  path_glob: "data/data/com.example.chat/databases/msg.db"
  variants:
    - name: new
      requires: { messages: [id] }
      query: SELECT id, body FROM messages
    - name: old
      requires: { old_messages: [id] }
      query: SELECT id, body FROM old_messages"#;
    let d = loaded(&description(source));
    let image = flown6_image::open_image(img.path()).unwrap();
    let raw = raw_source(image.as_ref(), img.path(), &d.desc, DB, "rowid:7");
    assert_eq!(raw["table"], "old_messages", "{raw}");
    assert_eq!(raw["columns"]["extra"], "y", "{raw}");
}

const JSON_VARIANTS: &str = r#"  kind: json
  path_glob: "data/data/com.example.chat/messages.json"
  variants:
    - name: flat
      path: "$.messages[*]"
      requires: [text]
      map: { body: text }
    - name: nested
      path: "$.items[*]"
      requires: [content.body]
      map: { body: content.body }"#;

fn json_image(content: &str) -> tempfile::TempDir {
    let img = tempfile::tempdir().unwrap();
    let p = img.path().join("data/data/com.example.chat/messages.json");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, content).unwrap();
    img
}

#[test]
fn tree_sources_choose_by_rows_and_keep_fields_the_same() {
    let flat = json_image(r#"{"messages":[{"id":1,"text":"a"}]}"#);
    let (report, dir) = run_on(&description(JSON_VARIANTS), flat.path());
    assert_eq!(file(&report).variant.as_deref(), Some("flat"));
    assert_eq!(bodies(&dir), vec![J::from("a")]);

    // The column only has to occur in one row; the first may omit it.
    let nested = json_image(r#"{"items":[{"id":1},{"id":2,"content":{"body":"b"}}]}"#);
    let (report, dir) = run_on(&description(JSON_VARIANTS), nested.path());
    assert_eq!(file(&report).variant.as_deref(), Some("nested"));
    assert_eq!(bodies(&dir), vec![J::Null, J::from("b")]);
}

#[test]
fn tree_source_with_unknown_rows_is_uncovered_and_an_empty_file_is_not() {
    let other = json_image(r#"{"items":[{"id":1,"content":{"title":"t"}}]}"#);
    let (report, _dir) = run_on(&description(JSON_VARIANTS), other.path());
    let u = file(&report).uncovered.as_ref().expect("uncovered");
    assert!(u.reason.contains("content.body"), "{}", u.reason);
    assert_eq!(report.totals.artifacts, 0);

    let empty = json_image(r#"{"messages":[]}"#);
    let (report, _dir) = run_on(&description(JSON_VARIANTS), empty.path());
    assert_eq!(report.totals.uncovered_files, 0);
    assert_eq!(file(&report).rows, 0);

    let broken = json_image("{ kein json");
    let (report, _dir) = run_on(&description(JSON_VARIANTS), broken.path());
    assert_eq!(report.totals.uncovered_files, 0);
    assert_eq!(report.totals.file_errors, 1);
}

/// The case for which it is needed with Biome: the same value under a different field number.
#[test]
fn segb_field_number_can_change_between_variants() {
    let source = r#"  kind: segb
  path_glob: "private/var/mobile/Library/Biome/streams/*"
  decode: { payload: protobuf }
  variants:
    - name: field_9
      requires: [payload.9]
      map: { body: payload.9, id: payload.1 }
    - name: field_6
      requires: [payload.6]
      map: { body: payload.6, id: payload.1 }"#;
    let mut payload = Vec::new();
    write_field(1, Wire::Varint(5), &mut payload);
    write_field(6, Wire::Len(b"com.example.mail"), &mut payload);
    let data = segb::write(&Segb {
        version: 2,
        created: Some(812_000_000.0),
        records: vec![Record {
            state: 1,
            created: 812_000_000.0,
            timestamp2: None,
            crc32: 0,
            offset: 0,
            payload,
        }],
        error: None,
    });
    let img = tempfile::tempdir().unwrap();
    let p = img
        .path()
        .join("private/var/mobile/Library/Biome/streams/1");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, data).unwrap();
    let (report, dir) = run_on(&description(source), img.path());
    assert_eq!(file(&report).variant.as_deref(), Some("field_6"));
    assert_eq!(bodies(&dir), vec![J::from("com.example.mail")]);
}

fn static_issues(source: &str) -> Vec<String> {
    let root = tempfile::tempdir().unwrap();
    let ctx = CheckContext {
        catalog_root: root.path(),
        enforce_path: false,
        third_party_licenses: None,
    };
    static_checks(&loaded(&description(source)), &ctx)
        .into_iter()
        .filter(|i| i.at.starts_with("source"))
        .map(|i| format!("{}: {}", i.at, i.message))
        .collect()
}

#[test]
fn static_checks_reject_what_a_variant_may_not_do() {
    let head = "  kind: sqlite\n  path_glob: \"**/x.db\"\n";
    let cases = [
        (
            format!(
                "{head}  query: SELECT 1 AS id\n  variants:\n    - {{ name: a, requires: {{ t: [c] }}, query: SELECT 1 AS id }}"
            ),
            "query belongs in the variants",
        ),
        (
            format!(
                "{head}  variants:\n    - {{ name: a, requires: {{ t: [c] }}, query: SELECT 1 AS id }}\n    - {{ name: a, requires: {{ t: [d] }}, query: SELECT 1 AS id }}"
            ),
            "occurs twice",
        ),
        (
            format!("{head}  variants:\n    - {{ name: a, requires: {{ t: [c] }} }}"),
            "requires query",
        ),
        (
            format!("{head}  variants:\n    - {{ name: a, requires: [c], query: SELECT 1 AS id }}"),
            "table → columns",
        ),
        (
            format!(
                "{head}  variants:\n    - {{ name: a, requires: {{ t: [c] }}, query: DELETE FROM t }}"
            ),
            "query",
        ),
        (
            format!(
                "{head}  variants:\n    - {{ name: a, requires: {{ t: [c] }}, query: SELECT 1 AS id, map: {{ x: y }} }}"
            ),
            "map does not exist with sqlite",
        ),
        (
            "  kind: json\n  path_glob: \"**/x\"\n  variants:\n    - { name: a, requires: [c] }"
                .to_string(),
            "path missing",
        ),
        (
            "  kind: file\n  path_glob: \"**/x\"\n  variants:\n    - { name: a, requires: [c] }"
                .to_string(),
            "not possible with file",
        ),
    ];
    for (source, want) in cases {
        let issues = static_issues(&source);
        assert!(
            issues.iter().any(|i| i.contains(want)),
            "{want} missing in {issues:?} for\n{source}"
        );
    }
    assert_eq!(static_issues(TWO_VARIANTS), Vec::<String>::new());
}

/// `validate` requires: every variant has a fixture and delivers all columns of the fields.
#[test]
fn validate_finds_untested_variants_and_silently_missing_columns() {
    let catalog = tempfile::tempdir().unwrap();
    let root = catalog.path().join("fixtures/com.example.chat/a");
    write_db(
        &root,
        "CREATE TABLE messages(id INTEGER PRIMARY KEY, body TEXT); INSERT INTO messages VALUES (1, 'x');",
    );
    let truth = catalog.path().join("truth/com.example.chat/a/truth.jsonl");
    std::fs::create_dir_all(truth.parent().unwrap()).unwrap();
    std::fs::write(
        &truth,
        "{\"artifact\":\"android/com.example.chat/messages\",\"match\":{},\"expect_types\":{\"id\":\"integer\"},\"origin\":\"seed\"}\n",
    )
    .unwrap();
    let opts = ValidateOptions {
        catalog_root: catalog.path(),
        enforce_path: false,
        third_party_licenses: None,
    };
    let fixture_issues = |source: &str| -> Vec<String> {
        let report = validate(&loaded(&description(source)), &opts);
        report
            .checks
            .iter()
            .filter(|c| c.check == "fixture")
            .flat_map(|c| c.issues.iter().map(|i| i.message.clone()))
            .collect()
    };

    let issues = fixture_issues(TWO_VARIANTS);
    assert_eq!(
        issues,
        vec!["Variant `text_column` is not matched by any fixture"]
    );

    let no_body = r#"  kind: sqlite
  path_glob: "data/data/com.example.chat/databases/msg.db"
  variants:
    - name: only
      requires: { messages: [id] }
      query: SELECT id FROM messages"#;
    assert_eq!(
        fixture_issues(no_body),
        vec!["Field `body`: column `body` missing from the result"]
    );
}

#[test]
fn every_failing_variant_is_named_in_the_file_error() {
    // Not a SEGB file: every variant fails on its own.
    let source = r#"  kind: segb
  path_glob: "data/data/com.example.chat/messages.json"
  variants:
    - name: first
      requires: [id]
    - name: second
      requires: [body]"#;
    let img = json_image(r#"{"messages":[{"id":1}]}"#);
    let (report, _dir) = run_on(&description(source), img.path());
    let err = file(&report).error.clone().expect("file error");
    assert!(
        err.contains("first") && err.contains("second"),
        "both variants in the error: {err}"
    );
}

// ------------------------------------------------- attach, recovery, encryption

const WITH_ATTACH: &str = r#"  kind: sqlite
  path_glob: "data/data/com.example.chat/databases/msg.db"
  attach: { names: "Name Index" }
  query: SELECT m.id, n.text AS body FROM messages m LEFT JOIN names.texts n ON n.id = m.text_id"#;

#[test]
fn attach_reads_a_sibling_database() {
    let img = tempfile::tempdir().unwrap();
    write_db(
        img.path(),
        "CREATE TABLE messages (id INTEGER PRIMARY KEY, text_id INTEGER); INSERT INTO messages VALUES (1, 10), (2, 20);",
    );
    let sib = img.path().join(DB).with_file_name("Name Index");
    let c = rusqlite::Connection::open(&sib).unwrap();
    c.execute_batch("CREATE TABLE texts (id INTEGER PRIMARY KEY, text TEXT); INSERT INTO texts VALUES (10, 'zehn'), (20, 'zwanzig');")
        .unwrap();
    drop(c);
    let (report, dir) = run_on(&description(WITH_ATTACH), img.path());
    assert!(file(&report).error.is_none(), "{:?}", file(&report).error);
    assert_eq!(bodies(&dir), [J::from("zehn"), J::from("zwanzig")]);
    // If the neighbouring file is missing, the structure is not covered – no crash, no silent nothing.
    std::fs::remove_file(&sib).unwrap();
    let (report, _dir) = run_on(&description(WITH_ATTACH), img.path());
    assert!(file(&report).uncovered.is_some(), "{:?}", file(&report));
}

#[test]
fn rows_deleted_in_the_wal_are_recovered_and_marked() {
    let img = tempfile::tempdir().unwrap();
    let p = img.path().join(DB);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    let c = rusqlite::Connection::open(&p).unwrap();
    c.execute_batch(
        "PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;
         CREATE TABLE messages (id INTEGER PRIMARY KEY, body TEXT);
         INSERT INTO messages VALUES (1, 'bleibt'), (2, 'weg');
         PRAGMA wal_checkpoint(TRUNCATE);
         DELETE FROM messages WHERE id = 2;",
    )
    .unwrap();
    // Copy of main file and WAL while the connection is open (as on a device).
    let snap = tempfile::tempdir().unwrap();
    let dst = snap.path().join(DB);
    std::fs::create_dir_all(dst.parent().unwrap()).unwrap();
    std::fs::copy(&p, &dst).unwrap();
    std::fs::copy(
        format!("{}-wal", p.display()),
        format!("{}-wal", dst.display()),
    )
    .unwrap();
    drop(c);
    let (report, dir) = run_on(&description(SINGLE_QUERY), snap.path());
    assert!(file(&report).error.is_none());
    let conn = rusqlite::Connection::open(dir.path().join("case.db")).unwrap();
    let rows: Vec<(String, String)> = conn
        .prepare("SELECT source_ref, data FROM artifacts ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].0, "rowid:1");
    let d: J = serde_json::from_str(&rows[1].1).unwrap();
    assert_eq!(rows[1].0, "recovered:main:rowid:2");
    assert_eq!(d["body"], J::from("weg"));
    assert_eq!(d["deleted"], J::Bool(true));
    assert_eq!(d["recovered_from"], J::from("main"));
}

#[test]
fn recovered_marker_never_replaces_the_apps_own_deleted_value() {
    // The app has its own `deleted` column (here: a deletion time). For a row recovered from the
    // WAL its original value must stay; the record is deleted through its `source_ref`.
    let img = tempfile::tempdir().unwrap();
    let p = img.path().join(DB);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    let c = rusqlite::Connection::open(&p).unwrap();
    c.execute_batch(
        "PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;
         CREATE TABLE messages (id INTEGER PRIMARY KEY, body TEXT, deleted TEXT);
         INSERT INTO messages VALUES (1, 'bleibt', NULL), (2, 'weg', 'app-marked');
         PRAGMA wal_checkpoint(TRUNCATE);
         DELETE FROM messages WHERE id = 2;",
    )
    .unwrap();
    let snap = tempfile::tempdir().unwrap();
    let dst = snap.path().join(DB);
    std::fs::create_dir_all(dst.parent().unwrap()).unwrap();
    std::fs::copy(&p, &dst).unwrap();
    std::fs::copy(
        format!("{}-wal", p.display()),
        format!("{}-wal", dst.display()),
    )
    .unwrap();
    drop(c);
    let yaml = description(
        r#"  kind: sqlite
  path_glob: "data/data/com.example.chat/databases/msg.db"
  query: SELECT id, body, deleted FROM messages"#,
    )
    .replace(
        "  body: { from: body, type: string, nullable: true }",
        "  body: { from: body, type: string, nullable: true }\n  deleted: { from: deleted, type: string, nullable: true }",
    );
    let (report, dir) = run_on(&yaml, snap.path());
    assert!(file(&report).error.is_none());
    let conn = rusqlite::Connection::open(dir.path().join("case.db")).unwrap();
    let (r, data): (String, String) = conn
        .query_row(
            "SELECT source_ref, data FROM artifacts WHERE source_ref LIKE 'recovered:%'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let d: J = serde_json::from_str(&data).unwrap();
    assert_eq!(r, "recovered:main:rowid:2");
    assert_eq!(d["deleted"], J::from("app-marked"), "{d}");
    assert_eq!(d["recovered_from"], J::from("main"));
}

/// Schema 11 (ADR 0088): earlier versions of edited rows, the WAL-only marker, raw values of
/// mapped codes and the incomplete file recorded in the case file itself.
#[test]
fn edited_rows_wal_origin_raw_values_and_incomplete_files() {
    let img = tempfile::tempdir().unwrap();
    let p = img.path().join(DB);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    let c = rusqlite::Connection::open(&p).unwrap();
    c.execute_batch(
        "PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;
         CREATE TABLE messages (id INTEGER PRIMARY KEY, body TEXT, dir INTEGER);
         INSERT INTO messages VALUES (1, 'original', 1), (2, 'unchanged', 2);
         PRAGMA wal_checkpoint(TRUNCATE);
         UPDATE messages SET body = 'edited' WHERE id = 1;
         INSERT INTO messages VALUES (3, 'new in the wal', 7);",
    )
    .unwrap();
    let snap = tempfile::tempdir().unwrap();
    let dst = snap.path().join(DB);
    std::fs::create_dir_all(dst.parent().unwrap()).unwrap();
    std::fs::copy(&p, &dst).unwrap();
    std::fs::copy(
        format!("{}-wal", p.display()),
        format!("{}-wal", dst.display()),
    )
    .unwrap();
    drop(c);
    let yaml = description(
        r#"  kind: sqlite
  path_glob: "data/data/com.example.chat/databases/msg.db"
  query: SELECT id, body, dir FROM messages"#,
    )
    .replace(
        "  body: { from: body, type: string, nullable: true }",
        "  body: { from: body, type: string, nullable: true }\n  dir: { from: dir, type: string, values: {1: outgoing, 2: incoming} }",
    );
    let (report, dir) = run_on(&yaml, snap.path());
    assert!(file(&report).error.is_none(), "{:?}", file(&report));
    let conn = rusqlite::Connection::open(dir.path().join("case.db")).unwrap();
    type Rec = (String, String, Option<String>, Option<String>);
    let rows: Vec<Rec> = conn
        .prepare("SELECT source_ref, data, raw_values, origin FROM artifacts ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let refs: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(
        refs,
        ["rowid:1", "rowid:2", "rowid:3", "recovered:main:rowid:1"],
        "{rows:?}"
    );
    // The edited row's earlier content is a recovered (deleted) record of its own.
    let old: J = serde_json::from_str(&rows[3].1).unwrap();
    assert_eq!(old["body"], J::from("original"));
    assert_eq!(old["deleted"], J::Bool(true));
    // Changed and new rows exist only in the WAL; the unchanged one and the old version do not.
    let origins: Vec<Option<&str>> = rows.iter().map(|r| r.3.as_deref()).collect();
    assert_eq!(origins, [Some("wal"), None, Some("wal"), None]);
    // The mapped code stays as raw value; an unmapped one equals the stored text.
    assert_eq!(rows[0].2.as_deref(), Some(r#"{"dir":1}"#));
    assert_eq!(rows[2].2, None);
    assert!(file(&report).notes.is_empty(), "{:?}", file(&report).notes);

    // A damaged file: the error is in the case file too, not only in run.json.
    let broken = tempfile::tempdir().unwrap();
    let b = broken.path().join(DB);
    std::fs::create_dir_all(b.parent().unwrap()).unwrap();
    std::fs::write(&b, vec![0x55; 8192]).unwrap();
    let (report, dir) = run_on(&description(SINGLE_QUERY), broken.path());
    assert_eq!(report.totals.file_errors, 1);
    let conn = rusqlite::Connection::open(dir.path().join("case.db")).unwrap();
    let detail: String = conn
        .query_row("SELECT detail FROM description_files", [], |r| r.get(0))
        .unwrap();
    let detail: J = serde_json::from_str(&detail).unwrap();
    assert!(
        detail["error"]
            .as_str()
            .is_some_and(|e| !e.is_empty() && file(&report).error.as_deref() == Some(e)),
        "{detail} vs {:?}",
        file(&report).error
    );
}

/// Limits of the WAL history are notes in the run report and the case file, not silent.
#[test]
fn wal_history_limits_are_reported_as_notes() {
    let img = tempfile::tempdir().unwrap();
    let p = img.path().join(DB);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    let c = rusqlite::Connection::open(&p).unwrap();
    c.execute_batch(
        "PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;
         CREATE TABLE messages (id INTEGER PRIMARY KEY, body TEXT);
         INSERT INTO messages VALUES (1, 'a');
         PRAGMA wal_checkpoint(TRUNCATE);
         INSERT INTO messages VALUES (2, 'b');
         INSERT INTO messages VALUES (3, 'c');",
    )
    .unwrap();
    let snap = tempfile::tempdir().unwrap();
    let dst = snap.path().join(DB);
    std::fs::create_dir_all(dst.parent().unwrap()).unwrap();
    std::fs::copy(&p, &dst).unwrap();
    // A frame of another WAL generation behind the valid ones (salt changed).
    let mut wal = std::fs::read(format!("{}-wal", p.display())).unwrap();
    let ps = u32::from_be_bytes(wal[8..12].try_into().unwrap()) as usize;
    let mut frame = wal[32..32 + 24 + ps].to_vec();
    frame[8] ^= 0xff;
    wal.extend(frame);
    std::fs::write(format!("{}-wal", dst.display()), wal).unwrap();
    drop(c);
    let (report, dir) = run_on(&description(SINGLE_QUERY), snap.path());
    let notes = &file(&report).notes;
    assert!(
        notes.iter().any(|n| n.contains("older WAL generation")),
        "{notes:?}"
    );
    let conn = rusqlite::Connection::open(dir.path().join("case.db")).unwrap();
    let detail: String = conn
        .query_row("SELECT detail FROM description_files", [], |r| r.get(0))
        .unwrap();
    let detail: J = serde_json::from_str(&detail).unwrap();
    assert_eq!(detail["notes"], serde_json::json!(notes), "{detail}");
}
