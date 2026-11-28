//! SEGB and protobuf from the file into the case file, with synthetic files.
//! Real Biome files are still missing (ADR 0010).

use flown6_catalog::{Catalog, parse_yaml};
use flown6_engine::extract::segb::{self, Record, Segb};
use flown6_engine::proto::{Wire, write_field};
use serde_json::{Value as J, json};
use std::path::Path;

const COCOA: f64 = 812_000_000.5; // 2026-09-25T03:33:20.5Z

const YAML: &str = r#"
schema: 1
id: ios/com.example.biome/app_infocus
version: 1
app: { package: com.example.biome, versions: [] }
platform: ios
category: other
source:
  kind: segb
  path_glob: "private/var/mobile/Library/Biome/streams/public/App.InFocus/local/*"
  decode: { payload: protobuf }
fields:
  started:   { from: payload.4.1, type: datetime, format: apple_cocoa_s, tz: utc }
  bundle_id: { from: payload.6, type: string }
  offset_s:  { from: payload.5, type: integer, zigzag: true }
  score:     { from: payload.9, type: float, nullable: true }
  bits:      { from: payload.10, type: integer, nullable: true }
  tags:      { from: "payload.3[*]", type: json, nullable: true }
  deleted:   { from: deleted, type: boolean }
  state:     { from: state, type: string }
  crc_ok:    { from: crc_ok, type: boolean }
fixtures: [fixtures/x/a]
ground_truth: [truth/x/t.jsonl]
"#;

const YAML_ITEMS: &str = r#"
schema: 1
id: ios/com.example.biome/tags
version: 1
app: { package: com.example.biome, versions: [] }
platform: ios
category: other
source:
  kind: segb
  path_glob: "private/var/mobile/Library/Biome/streams/public/App.InFocus/local/*"
  decode: { payload: protobuf }
  records: "$.payload.3[*]"
fields:
  tag:     { from: item, type: integer }
  created: { from: created, type: datetime, format: apple_cocoa_s, tz: utc }
fixtures: [fixtures/x/a]
ground_truth: [truth/x/t.jsonl]
"#;

const YAML_SQLITE: &str = r#"
schema: 1
id: ios/com.example.biome/events
version: 1
app: { package: com.example.biome, versions: [] }
platform: ios
category: other
source:
  kind: sqlite
  path_glob: "private/var/mobile/events.db"
  query: "SELECT id, data FROM events"
  decode: { data: protobuf }
fields:
  id:   { from: id, type: string, key: true }
  name: { from: data.6, type: string }
fixtures: [fixtures/x/a]
ground_truth: [truth/x/t.jsonl]
"#;

fn payload(bundle: &str, zigzag: u64, tags: &[u64]) -> Vec<u8> {
    let mut inner = Vec::new();
    write_field(1, Wire::I64(COCOA.to_bits()), &mut inner);
    let mut m = Vec::new();
    write_field(6, Wire::Len(bundle.as_bytes()), &mut m);
    write_field(4, Wire::Len(&inner), &mut m);
    write_field(5, Wire::Varint(zigzag), &mut m);
    for t in tags {
        write_field(3, Wire::Varint(*t), &mut m);
    }
    write_field(9, Wire::I64(0.25f64.to_bits()), &mut m);
    write_field(10, Wire::I64(0.25f64.to_bits()), &mut m);
    write_field(77, Wire::Len(b"niemand fragt danach"), &mut m);
    m
}

fn file(version: u8) -> Vec<u8> {
    let rec = |state, payload| Record {
        state,
        created: COCOA,
        timestamp2: (version == 1).then_some(COCOA + 1.0),
        crc32: 0,
        offset: 0,
        payload,
    };
    segb::write(&Segb {
        version,
        created: (version == 2).then_some(COCOA),
        records: vec![
            rec(1, payload("com.example.one", 7, &[1, 2, 3])),
            rec(3, payload("com.example.two", 8, &[4])),
        ],
        error: None,
    })
}

fn image(root: &Path) {
    let dir = root.join("private/var/mobile/Library/Biome/streams/public/App.InFocus/local");
    std::fs::create_dir_all(&dir).expect("dir");
    std::fs::write(dir.join("1000"), file(1)).expect("v1");
    std::fs::write(dir.join("2000"), file(2)).expect("v2");
    let conn = rusqlite::Connection::open(root.join("private/var/mobile/events.db")).expect("db");
    conn.execute_batch("CREATE TABLE events(id TEXT, data BLOB)")
        .expect("schema");
    conn.execute(
        "INSERT INTO events VALUES('a', ?1)",
        [payload("com.example.db", 2, &[])],
    )
    .expect("insert");
}

fn catalog(root: &Path) -> Catalog {
    Catalog {
        root: root.join("catalog"),
        skipped: Vec::new(),
        descriptions: [YAML, YAML_ITEMS, YAML_SQLITE]
            .iter()
            .map(|y| flown6_catalog::Loaded {
                desc: parse_yaml(y).expect("yaml"),
                sha256: "0".repeat(64),
                yaml: (*y).into(),
                file: root.join("x.yaml"),
            })
            .collect(),
    }
}

/// Run; per description the records in file order.
fn run(root: &Path, img: &Path, out: &str, cat: &Catalog) -> Vec<(String, J, Option<String>)> {
    let image = flown6_image::open_image(img).expect("image");
    let out = root.join(out);
    let report = flown6_engine::run(
        cat,
        image.as_ref(),
        &out,
        &flown6_engine::RunOptions {
            created_at: Some("2026-10-30T00:00:00Z".into()),
            ..Default::default()
        },
        &mut |_| {},
    )
    .expect("run");
    let conn = flown6_case::open_read_only(Path::new(&report.case.path)).expect("open");
    let mut st = conn
        .prepare("SELECT description_id, data, error FROM artifacts ORDER BY id")
        .expect("q");
    st.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            serde_json::from_str(&r.get::<_, String>(1)?).expect("json"),
            r.get(2)?,
        ))
    })
    .expect("rows")
    .map(|r| r.expect("row"))
    .collect()
}

fn of<'a>(
    rows: &'a [(String, J, Option<String>)],
    id: &str,
) -> Vec<&'a (String, J, Option<String>)> {
    rows.iter().filter(|r| r.0 == id).collect()
}

#[test]
fn both_versions_reach_the_case_file_with_all_rules() {
    let dir = tempfile::tempdir().expect("tmp");
    let img = dir.path().join("img");
    image(&img);
    let rows = run(dir.path(), &img, "case.db", &catalog(dir.path()));

    let main = of(&rows, "ios/com.example.biome/app_infocus");
    assert_eq!(main.len(), 4, "two entries each in v1 and v2");
    for r in &main {
        assert_eq!(r.2, None, "conversion error: {:?}", r.2);
    }
    let first = &main[0].1;
    assert_eq!(first["bundle_id"], "com.example.one");
    assert_eq!(first["started"], "2026-09-25T03:33:20.500Z");
    assert_eq!(
        first["offset_s"], -4,
        "ZigZag only where the field requires it"
    );
    assert_eq!(first["score"], 0.25, "float reads 8 bytes as a double");
    assert_eq!(
        first["bits"],
        0.25f64.to_bits() as i64,
        "integer reads the same 8 bytes as an integer"
    );
    assert_eq!(first["tags"], json!([1, 2, 3]), "repeated field as a list");
    assert_eq!(first["deleted"], false);
    assert_eq!(first["crc_ok"], true);
    // A field that occurs once is readable as a list just the same.
    assert_eq!(main[1].1["tags"], json!([4]));
    assert_eq!(
        main[1].1["deleted"], true,
        "deleted entries stay and are marked"
    );
    assert_eq!(main[1].1["state"], "deleted");

    // What no description names stays visible in the record.
    let raw = &first["payload_raw"];
    assert_eq!(raw["77"], "niemand fragt danach");
    assert_eq!(raw["6"], "com.example.one");
    assert_eq!(raw["4"]["1"]["f64"], COCOA);
    assert_eq!(raw["3"], json!([1, 2, 3]));

    // `records` turns one entry into several rows; the time of the entry stays reachable.
    let tags = of(&rows, "ios/com.example.biome/tags");
    let got: Vec<_> = tags.iter().map(|r| r.1["tag"].clone()).collect();
    assert_eq!(
        got,
        [
            json!(1),
            json!(2),
            json!(3),
            json!(4),
            json!(1),
            json!(2),
            json!(3),
            json!(4)
        ]
    );
    assert_eq!(tags[0].1["created"], "2026-09-25T03:33:20.500Z");

    // Protobuf in a SQLite column, same rules.
    let db = of(&rows, "ios/com.example.biome/events");
    assert_eq!(db[0].1["name"], "com.example.db");
    assert_eq!(db[0].1["data_raw"]["77"], "niemand fragt danach");
}

#[test]
fn wrong_reading_is_reported_not_guessed() {
    let dir = tempfile::tempdir().expect("tmp");
    let img = dir.path().join("img");
    image(&img);
    // Path into a text field and ZigZag on an 8-byte value: error on the record, row stays.
    let yaml = YAML
        .replace(
            "from: payload.5, type: integer, zigzag: true",
            "from: payload.9, type: integer, zigzag: true",
        )
        .replace(
            "from: payload.6, type: string",
            "from: payload.6.99, type: string",
        );
    let cat = Catalog {
        root: dir.path().join("catalog"),
        skipped: Vec::new(),
        descriptions: vec![flown6_catalog::Loaded {
            desc: parse_yaml(&yaml).expect("yaml"),
            sha256: "0".repeat(64),
            yaml,
            file: dir.path().join("x.yaml"),
        }],
    };
    let rows = run(dir.path(), &img, "case.db", &cat);
    assert_eq!(rows.len(), 4);
    let err = rows[0].2.as_deref().expect("error");
    assert!(
        err.contains("bundle_id") && err.contains("offset_s"),
        "{err}"
    );
    assert_eq!(rows[0].1["payload_raw"]["6"], "com.example.one");
}

#[test]
fn damaged_file_keeps_readable_records_and_reports_the_rest() {
    let dir = tempfile::tempdir().expect("tmp");
    let img = dir.path().join("img");
    image(&img);
    let d = img.join("private/var/mobile/Library/Biome/streams/public/App.InFocus/local");
    let mut v1 = file(1);
    let second = segb::parse(&v1).expect("parse").records[1].offset - 32;
    v1[second..second + 4].copy_from_slice(&(-1i32).to_le_bytes());
    std::fs::write(d.join("1000"), v1).expect("write");
    std::fs::remove_file(d.join("2000")).expect("rm");
    let image_src = flown6_image::open_image(&img).expect("image");
    let report = flown6_engine::run(
        &catalog(dir.path()),
        image_src.as_ref(),
        &dir.path().join("case.db"),
        &flown6_engine::RunOptions::default(),
        &mut |_| {},
    )
    .expect("run");
    let conn = flown6_case::open_read_only(Path::new(&report.case.path)).expect("open");
    let n: i64 = conn
        .query_row(
            "SELECT count(*) FROM artifacts WHERE description_id = 'ios/com.example.biome/app_infocus'",
            [],
            |r| r.get(0),
        )
        .expect("n");
    assert_eq!(n, 1, "the readable entry stays");
    assert!(
        format!("{:?}", report).contains("invalid length"),
        "the rest is reported"
    );
}

#[test]
fn fixture_keeps_structure_and_replaces_content() {
    let dir = tempfile::tempdir().expect("tmp");
    let img = dir.path().join("img");
    image(&img);
    let image_src = flown6_image::open_image(&img).expect("image");
    let synth = dir.path().join("synth");
    let d = "private/var/mobile/Library/Biome/streams/public/App.InFocus/local";
    let synth_dir = synth.join(d);
    for (name, version) in [("1000", 1u8), ("2000", 2)] {
        let out = synth_dir.join(name);
        let (rep, _) = flown6_engine::synth::synthesize_file(
            image_src.as_ref(),
            &format!("{d}/{name}"),
            &out,
            None,
            &Default::default(),
        )
        .expect("synth");
        assert_eq!(rep.ty, "segb");
        let data = std::fs::read(&out).expect("read");
        assert_eq!(segb::version_of(&data), Some(version));
        assert!(
            !data.windows(11).any(|w| w == b"com.example"),
            "content must not be taken over"
        );
        assert!(!data.windows(7).any(|w| w == b"niemand"));
    }
    // The same description reads the fixture: same rows, same structure, new values.
    let db_dir = synth.join("private/var/mobile");
    std::fs::copy(
        img.join("private/var/mobile/events.db"),
        db_dir.join("events.db"),
    )
    .expect("db");
    let rows = run(dir.path(), &synth, "synth.db", &catalog(dir.path()));
    let main = of(&rows, "ios/com.example.biome/app_infocus");
    assert_eq!(main.len(), 4);
    for r in &main {
        assert_eq!(r.2, None, "{:?}", r.2);
        assert_eq!(r.1["crc_ok"], true, "CRC matches the new content");
        assert_ne!(r.1["bundle_id"], "com.example.one");
        assert_ne!(r.1["started"], "2026-09-25T03:33:20.500Z");
    }
    assert_eq!(main[0].1["tags"], json!([1, 2, 3]), "small numbers stay");
    assert_eq!(main[1].1["deleted"], true, "state stays");
}
