//! Case schema 12 (ADR 0088 addendum): the case index carries the record's local field times and
//! fallback time field and the source file's millisecond times, `$FILE_NAME` times and hash note;
//! an exhibit from an older case file gives NULL there.

use flown6_case::fall::Fall;
use flown6_case::{ArtifactRow, CaseWriter, SourceFileRow};
use std::path::Path;

const YAML: &str = r#"
schema: 1
id: windows/com.example.remote/sessions
version: 1
app: { package: com.example.remote, versions: [] }
platform: windows
category: network
source: { kind: text, path_glob: "log.txt", pattern: "(?P<a>.*)" }
fields:
  id: { from: a, type: string, key: true }
  start: { from: a, type: datetime, format: iso8601, tz: local, nullable: true }
  end: { from: a, type: datetime, format: iso8601, tz: local, nullable: true }
views: { timeline: [start, end] }
fixtures: [fixtures/x/log.txt]
ground_truth: [truth/x/t.jsonl]
"#;

fn write_case(path: &Path) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    let d = flown6_catalog::parse_yaml(YAML).expect("yaml");
    let w = CaseWriter::create(path).expect("case");
    w.set_meta("created_at", "2026-11-27T00:00:00Z")
        .expect("meta");
    w.add_description(&d.id, 1, "abc", YAML).expect("desc");
    let sf = w
        .add_source_file(&SourceFileRow {
            path: "log.txt".into(),
            size: 10,
            sha256: String::new(),
            md5: String::new(),
            mtime: Some(1_700_000_000),
            times_ms: [Some(1_700_000_000_123), None, None, None],
            fn_times: [None, None, None, Some(1_600_000_000_000)],
            hash_note: Some("not hashed: fully sparse".into()),
            hashed_bytes: Some(0),
            ..Default::default()
        })
        .expect("sf");
    w.add_artifact(&ArtifactRow {
        description_id: d.id.clone(),
        source_file_id: sf,
        source_ref: "0:1".into(),
        ts: Some(1_000),
        data: r#"{"id":"1","start":null,"end":"1970-01-01T00:00:00.000001Z"}"#.into(),
        local_times: Some("end".into()),
        ts_field: Some("end".into()),
        ..Default::default()
    })
    .expect("artifact");
    w.finish(&[&d]).expect("finish");
}

#[test]
fn case_index_carries_schema_12_columns() {
    let dir = tempfile::tempdir().expect("tmp");
    let new = dir.path().join("c1/case.db");
    let old = dir.path().join("c2/case.db");
    write_case(&new);
    write_case(&old);
    // The second exhibit as an older case file (schema 11): without the new columns.
    let mut drop = String::from(
        "ALTER TABLE artifacts DROP COLUMN local_times; ALTER TABLE artifacts DROP COLUMN ts_field;",
    );
    for c in [
        "mtime_ms",
        "ctime_ms",
        "atime_ms",
        "btime_ms",
        "fn_mtime",
        "fn_ctime",
        "fn_atime",
        "fn_btime",
        "hash_note",
        "hashed_bytes",
    ] {
        drop += &format!("ALTER TABLE source_files DROP COLUMN {c};");
    }
    drop += "PRAGMA user_version = 11;";
    rusqlite::Connection::open(&old)
        .expect("old")
        .execute_batch(&drop)
        .expect("older schema");
    let mut f = Fall::create(&dir.path().join("fall"), "f", None).expect("fall");
    f.add_exhibit("A1", "", &new, None, "t").expect("add 1");
    f.add_exhibit("A2", "", &old, None, "t").expect("add 2");
    f.build_index(&mut |_| {}).expect("build");
    let c = rusqlite::Connection::open(f.index_path()).expect("index");
    type Row = (
        Option<String>,
        Option<String>,
        Option<i64>,
        Option<i64>,
        Option<String>,
        Option<i64>,
    );
    let rows: Vec<Row> = c
        .prepare(
            "SELECT a.local_times, a.ts_field, s.mtime_ms, s.fn_btime, s.hash_note, s.hashed_bytes \
             FROM artifacts a JOIN source_files s ON s.id = a.source_file_id ORDER BY a.id",
        )
        .expect("prep")
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })
        .expect("q")
        .map(|r| r.expect("row"))
        .collect();
    assert_eq!(
        rows,
        vec![
            (
                Some("end".into()),
                Some("end".into()),
                Some(1_700_000_000_123),
                Some(1_600_000_000_000),
                Some("not hashed: fully sparse".into()),
                Some(0)
            ),
            (None, None, None, None, None, None)
        ]
    );
}
