//! Integration tests of the exporters over a hand-built case file (without engine, without image).

use flown6_case::{ArtifactRow, CaseWriter, MediaRow, SourceFileRow};
use flown6_export::{Format, export, export_case_value, validate_case_light};
use serde_json::Value;
use std::path::{Path, PathBuf};

const CHAT: &str = r#"
schema: 1
id: android/com.example.chat/messages
version: 1
status: tested
app: { package: com.example.chat, versions: ["14.3.2"] }
platform: android
category: messaging
source: { kind: sqlite, path_glob: "data/data/com.example.chat/databases/msgstore*.db", query: "SELECT id, ts, sender, body, chat, media FROM m" }
fields:
  id:        { from: id, type: string, key: true }
  timestamp: { from: ts, type: datetime, format: unix_ms, tz: utc }
  sender:    { from: sender, type: string }
  body:      { from: body, type: string, nullable: true }
  chat:      { from: chat, type: string, nullable: true }
  media:     { from: media, type: media_ref, nullable: true }
views:
  chat: { thread: chat, sender: sender, body: body, time: timestamp, media: media }
  timeline: [timestamp]
maps_to: { case: uco-observable:Message }
fixtures: [fixtures/com.example.chat/14.3.2/msgstore.db]
ground_truth: [truth/com.example.chat/14.3.2/truth.jsonl]
"#;

const HISTORY: &str = r#"
schema: 1
id: android/com.example.browser/history
version: 3
status: seed
seeded_at: "2026-10-01"
app: { package: com.example.browser, versions: [] }
platform: android
category: browser_history
source: { kind: sqlite, path_glob: "data/data/com.example.browser/databases/history.db", query: "SELECT url, title, visits, last FROM h" }
fields:
  url:             { from: url, type: string, key: true }
  title:           { from: title, type: string, nullable: true }
  visit_count:     { from: visits, type: integer }
  last_visit_time: { from: last, type: datetime, format: webkit_us, tz: utc }
maps_to: { case: uco-observable:URLHistory }
fixtures: [fixtures/com.example.browser/seed/history.db]
ground_truth: [truth/com.example.browser/seed/truth.jsonl]
derived_from:
  - project: Plaso
    url: https://github.com/log2timeline/plaso
    commit: ee5a0ab4f7af07f61b0554ba8edc0700514efc5a
    path: plaso/parsers/sqlite_plugins/chrome_history.py
    license: Apache-2.0
    what: format knowledge only
"#;

const PLACES: &str = r#"
schema: 1
id: ios/com.example.maps/places
version: 2
app: { package: com.example.maps, versions: ["1.0"] }
platform: ios
category: location
source: { kind: sqlite, path_glob: "places.db", query: "SELECT id, lat, lon, t FROM p" }
fields:
  id:        { from: id, type: integer, key: true }
  latitude:  { from: lat, type: float }
  longitude: { from: lon, type: float }
  timestamp: { from: t, type: datetime, format: unix_s, tz: utc }
views:
  map: { lat: latitude, lon: longitude, time: timestamp }
maps_to: { case: uco-location:Location }
fixtures: [fixtures/com.example.maps/1.0/places.db]
ground_truth: [truth/com.example.maps/1.0/truth.jsonl]
verified_by:
  - { by: tester1, package: verification/com.example.maps/1.0/a, date: "2026-10-20", app_version: "1.0" }
"#;

const ODD: &str = r#"
schema: 1
id: android/com.example.odd/things
version: 1
app: { package: com.example.odd, versions: [] }
platform: android
category: other
source: { kind: sqlite, path_glob: "odd.db", query: "SELECT a, b, c FROM t" }
fields:
  name:  { from: a, type: string, key: true }
  thumb: { from: b, type: blob, nullable: true }
  extra: { from: c, type: json, nullable: true }
maps_to: { case: uco-observable:Gibtsnicht }
fixtures: [fixtures/com.example.odd/x/odd.db]
ground_truth: [truth/com.example.odd/x/truth.jsonl]
"#;

fn sf(path: &str, sha: char, md5: char) -> SourceFileRow {
    SourceFileRow {
        path: path.into(),
        size: 4096,
        sha256: sha.to_string().repeat(64),
        md5: md5.to_string().repeat(32),
        sha1: None,
        mtime: Some(1_792_504_000),
        ctime: Some(1_792_504_000),
        atime: None,
        btime: None,
        inode: Some("42".into()),
        local_times: None,
        ..Default::default()
    }
}

fn art(
    desc: &str,
    file: i64,
    r: &str,
    ts: Option<i64>,
    data: &str,
    error: Option<&str>,
) -> ArtifactRow {
    ArtifactRow {
        description_id: desc.into(),
        source_file_id: file,
        source_ref: r.into(),
        ts,
        data: data.into(),
        error: error.map(Into::into),
        time_raw: None,
        raw_values: None,
        origin: None,
        ..Default::default()
    }
}

/// Builds a case file with four description files, media and a conversion error.
fn build_case(path: &Path) {
    let descs: Vec<(&str, flown6_catalog::Description)> = [CHAT, HISTORY, PLACES, ODD]
        .iter()
        .map(|y| (*y, flown6_catalog::parse_yaml(y).expect("yaml")))
        .collect();
    let w = CaseWriter::create(path).expect("create");
    w.set_meta("created_at", "2026-10-28T10:00:00Z")
        .expect("meta");
    w.set_meta("engine_version", "0.1.0").expect("meta");
    w.set_meta("catalog_commit", "abc123").expect("meta");
    w.set_meta("image_kind", "directory").expect("meta");
    for (y, d) in &descs {
        w.add_description(
            &d.id,
            d.version,
            &flown6_catalog::sha256_hex(y.as_bytes()),
            y,
        )
        .expect("desc");
    }
    let chat = w
        .add_source_file(&sf(
            "data/data/com.example.chat/databases/msgstore.db",
            'a',
            'b',
        ))
        .expect("sf");
    let img = w
        .add_source_file(&sf(
            "data/data/com.example.chat/files/Media/IMG-1.png",
            'c',
            'd',
        ))
        .expect("sf");
    let hist = w
        .add_source_file(&sf(
            "data/data/com.example.browser/databases/history.db",
            'e',
            'f',
        ))
        .expect("sf");
    let places = w.add_source_file(&sf("places.db", '1', '2')).expect("sf");
    let odd = w.add_source_file(&sf("odd.db", '3', '4')).expect("sf");
    let c = "android/com.example.chat/messages";
    w.add_artifact(&art(c, chat, "rowid:1", Some(1_792_504_992_000_000_000), r#"{"id":"1","timestamp":"2026-10-20T14:03:12Z","sender":"zorbak@chat.example.org","body":"hallo","chat":"Bergtour","media":null}"#, None)).expect("a");
    let with_media = w
        .add_artifact(&art(c, chat, "rowid:2", Some(1_792_505_112_500_000_000), r#"{"id":"2","timestamp":"2026-10-20T14:05:12.500Z","sender":"+999 5550 1234","body":null,"chat":"Bergtour","media":"Media/IMG-1.png"}"#, None))
        .expect("a");
    w.add_media(&MediaRow {
        sha256: "c".repeat(64),
        md5: "d".repeat(32),
        sha1: None,
        mime: Some("image/png".into()),
        size: 4096,
        source_file_id: Some(img),
        offset: None,
        length: None,
        thumb: None,
        perceptual: None,
    })
    .expect("m");
    w.link_media(with_media, &"c".repeat(64), "media")
        .expect("link");
    let h = "android/com.example.browser/history";
    w.add_artifact(&art(h, hist, "rowid:7", Some(1_792_000_000_000_000_000), r#"{"url":"https://example.org/a b","title":"A","visit_count":3,"last_visit_time":"2026-10-14T10:13:20Z"}"#, None)).expect("a");
    w.add_artifact(&art(
        h,
        hist,
        // Recovered from an earlier state of the database (deleted record).
        "recovered:wal:8",
        None,
        r#"{"url":"https://example.org/","title":null,"visit_count":1,"last_visit_time":null}"#,
        Some("last_visit_time: kein Datum"),
    ))
    .expect("a");
    let p = "ios/com.example.maps/places";
    w.add_artifact(&art(
        p,
        places,
        "rowid:1",
        Some(1_792_400_000_000_000_000),
        r#"{"id":1,"latitude":0.5,"longitude":0.0000001,"timestamp":"2026-10-19T08:53:20Z"}"#,
        None,
    ))
    .expect("a");
    let o = "android/com.example.odd/things";
    w.add_artifact(&art(
        o,
        odd,
        "rowid:1",
        None,
        r#"{"name":"x","thumb":{"len":3,"sha256":"00"},"extra":{"k":[1,2]}}"#,
        None,
    ))
    .expect("a");
    let refs: Vec<&flown6_catalog::Description> = descs.iter().map(|(_, d)| d).collect();
    w.finish(&refs).expect("finish");
}

fn setup() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tmp");
    let case = dir.path().join("case.db");
    build_case(&case);
    (dir, case)
}

#[test]
fn jsonl_lines_ordered_with_provenance_and_media() {
    let (dir, case) = setup();
    let out = dir.path().join("a.jsonl");
    let rep = export(&case, Format::Jsonl, &out).expect("export");
    assert_eq!(rep.artifacts, 6);
    let text = std::fs::read_to_string(&out).expect("read");
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).expect("json"))
        .collect();
    assert_eq!(lines.len(), 6);
    let ids: Vec<i64> = lines
        .iter()
        .map(|l| l["id"].as_i64().expect("id"))
        .collect();
    assert_eq!(ids, vec![1, 2, 3, 4, 5, 6]);
    let second = &lines[1];
    assert_eq!(second["ts"], 1_792_505_112_500_000_000_i64);
    assert_eq!(second["ts_iso"], "2026-10-20T14:05:12.500Z");
    assert_eq!(second["data"]["chat"], "Bergtour");
    assert_eq!(second["fields"]["timestamp"], "datetime");
    assert_eq!(second["fields"]["media"], "media_ref");
    assert_eq!(second["timeline"], serde_json::json!(["timestamp"]));
    assert_eq!(
        second["provenance"]["path"],
        "data/data/com.example.chat/databases/msgstore.db"
    );
    assert_eq!(second["provenance"]["sha256"], "a".repeat(64));
    assert_eq!(second["provenance"]["md5"], "b".repeat(32));
    assert_eq!(second["provenance"]["source_ref"], "rowid:2");
    assert_eq!(second["provenance"]["description_version"], 1);
    assert_eq!(second["provenance"]["engine_version"], "0.1.0");
    assert_eq!(second["provenance"]["catalog_commit"], "abc123");
    assert_eq!(
        second["media"][0]["store_path"],
        format!("cc/{}", "c".repeat(64))
    );
    assert_eq!(
        second["media"][0]["source_path"],
        "data/data/com.example.chat/files/Media/IMG-1.png"
    );
    assert_eq!(lines[3]["error"], "last_visit_time: kein Datum");
    assert_eq!(lines[3]["ts"], Value::Null);
    // Deleted (recovered) records are flagged explicitly, the others are not.
    assert_eq!(lines[3]["deleted"], true);
    assert_eq!(lines[0]["deleted"], false);
    // Identity of the source and checksum file next to the export.
    assert_eq!(
        rep.case_sha256,
        flown6_case::file_sha256(&case).expect("sha")
    );
    let manifest = rep.manifest.clone().expect("manifest");
    assert_eq!(manifest, dir.path().join("a.jsonl.sha256"));
    assert_eq!(
        std::fs::read_to_string(&manifest).expect("sums"),
        format!("{}  a.jsonl\n", rep.files[0].sha256)
    );
    assert_eq!(
        rep.files[0].sha256,
        flown6_case::file_sha256(&out).expect("sha")
    );
    assert_eq!(lines[2]["provenance"]["description_status"], "seed");
    assert_eq!(lines[4]["provenance"]["description_status"], "verified");

    // Existing directory as target → artifacts.jsonl in it, byte-identical.
    let rep2 = export(&case, Format::Jsonl, dir.path()).expect("export");
    assert_eq!(rep2.files[0].path, dir.path().join("artifacts.jsonl"));
    assert_eq!(rep.files[0].sha256, rep2.files[0].sha256);
}

#[test]
fn parquet_layout_types_and_determinism() {
    use arrow::array::{Array, AsArray};
    use arrow::datatypes::{DataType, TimeUnit, TimestampNanosecondType};
    use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;

    let (dir, case) = setup();
    // A description file without records (as most of the embedded catalog): no file.
    {
        let empty = CHAT.replace("com.example.chat/messages", "com.example.empty/messages");
        rusqlite::Connection::open(&case)
            .expect("rw")
            .execute(
                "INSERT INTO descriptions(id, version, sha256, yaml) VALUES (?1, 1, 'e', ?2)",
                ["android/com.example.empty/messages", empty.as_str()],
            )
            .expect("empty description");
    }
    let out = dir.path().join("pq");
    let rep = export(&case, Format::Parquet, &out).expect("export");
    assert!(
        !out.join("android.com_example_empty.messages.parquet")
            .exists(),
        "no file for a description without records"
    );
    let names: Vec<String> = rep
        .files
        .iter()
        .map(|f| {
            f.path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
        .collect();
    assert_eq!(
        names,
        vec![
            "artifacts.parquet",
            "android.com_example_browser.history.parquet",
            "android.com_example_chat.messages.parquet",
            "android.com_example_odd.things.parquet",
            "ios.com_example_maps.places.parquet",
        ]
    );
    let read = |name: &str| {
        let f = std::fs::File::open(out.join(name)).expect("open");
        let r = ParquetRecordBatchReaderBuilder::try_new(f)
            .expect("reader")
            .build()
            .expect("build");
        r.map(|b| b.expect("batch")).collect::<Vec<_>>()
    };
    let all = read("artifacts.parquet");
    assert_eq!(all.iter().map(|b| b.num_rows()).sum::<usize>(), 6);
    assert_eq!(
        all[0]
            .schema()
            .field_with_name("data")
            .expect("data")
            .data_type(),
        &DataType::Utf8
    );
    assert_eq!(
        all[0]
            .schema()
            .field_with_name("ts")
            .expect("ts")
            .data_type(),
        &DataType::Timestamp(TimeUnit::Nanosecond, Some("UTC".into()))
    );

    let chat = read("android.com_example_chat.messages.parquet");
    let b = &chat[0];
    assert_eq!(b.num_rows(), 2);
    let data = b.column_by_name("data").expect("data").as_struct();
    let ts = data
        .column_by_name("timestamp")
        .expect("ts")
        .as_primitive::<TimestampNanosecondType>();
    assert_eq!(ts.value(1), 1_792_505_112_500_000_000);
    let body = data
        .column_by_name("body")
        .expect("body")
        .as_string::<i32>();
    assert!(body.is_null(1));
    assert_eq!(body.value(0), "hallo");
    let media = b.column_by_name("media").expect("media").as_list::<i32>();
    match media.data_type() {
        DataType::List(item) => match item.data_type() {
            DataType::Struct(fs) => {
                let md5 = fs.iter().find(|f| f.name() == "md5").expect("md5");
                assert!(md5.is_nullable(), "md5 kann fehlen → nullable");
            }
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    }
    assert_eq!(media.value_length(0), 0);
    assert_eq!(media.value_length(1), 1);
    let prov = b.column_by_name("provenance").expect("prov").as_struct();
    assert_eq!(
        prov.column_by_name("source_ref")
            .expect("r")
            .as_string::<i32>()
            .value(1),
        "rowid:2"
    );

    let odd = read("android.com_example_odd.things.parquet");
    let data = odd[0].column_by_name("data").expect("data").as_struct();
    let thumb = data.column_by_name("thumb").expect("thumb");
    assert_eq!(
        thumb.data_type(),
        &DataType::Struct(
            vec![
                arrow::datatypes::Field::new("len", DataType::Int64, true),
                arrow::datatypes::Field::new("sha256", DataType::Utf8, true)
            ]
            .into()
        )
    );
    assert_eq!(
        thumb
            .as_struct()
            .column_by_name("len")
            .expect("len")
            .as_primitive::<arrow::datatypes::Int64Type>()
            .value(0),
        3
    );
    assert_eq!(
        data.column_by_name("extra")
            .expect("extra")
            .as_string::<i32>()
            .value(0),
        r#"{"k":[1,2]}"#
    );

    let hist = read("android.com_example_browser.history.parquet");
    let data = hist[0].column_by_name("data").expect("data").as_struct();
    let last = data
        .column_by_name("last_visit_time")
        .expect("t")
        .as_primitive::<TimestampNanosecondType>();
    assert!(last.is_null(1), "Konvertierungsfehler → NULL");

    let deleted = hist[0]
        .column_by_name("deleted")
        .expect("deleted")
        .as_boolean();
    assert!(!deleted.value(0));
    assert!(deleted.value(1), "recovered record flagged");

    let rep2 = export(&case, Format::Parquet, &dir.path().join("pq2")).expect("export");
    let shas = |r: &flown6_export::ExportReport| {
        r.files.iter().map(|f| f.sha256.clone()).collect::<Vec<_>>()
    };
    assert_eq!(shas(&rep), shas(&rep2), "byte-identisch");

    // SHA256SUMS.txt lists every written file with its hash, relative to the directory.
    let sums = std::fs::read_to_string(out.join("SHA256SUMS.txt")).expect("sums");
    assert_eq!(
        rep.manifest.as_deref(),
        Some(out.join("SHA256SUMS.txt").as_path())
    );
    assert_eq!(sums.lines().count(), rep.files.len());
    for f in &rep.files {
        let name = f.path.file_name().expect("name").to_string_lossy();
        assert!(sums.contains(&format!("{}  {name}\n", f.sha256)), "{sums}");
    }
    // A file left over from an earlier export in the same directory is named, not listed.
    std::fs::write(out.join("old.view.parquet"), b"x").expect("stale");
    let rep3 = export(&case, Format::Parquet, &out).expect("export");
    assert!(
        rep3.warnings
            .iter()
            .any(|w| w.contains("old.view.parquet") && w.contains("not part of this export")),
        "{:?}",
        rep3.warnings
    );
    let sums = std::fs::read_to_string(out.join("SHA256SUMS.txt")).expect("sums");
    assert!(!sums.contains("old.view.parquet"));
}

fn nodes_of<'a>(doc: &'a Value, ty: &str) -> Vec<&'a Value> {
    doc["@graph"]
        .as_array()
        .expect("graph")
        .iter()
        .filter(|n| match &n["@type"] {
            Value::String(t) => t == ty,
            Value::Array(ts) => ts.iter().any(|t| t == ty),
            _ => false,
        })
        .collect()
}

#[test]
fn case_export_is_valid_deterministic_and_complete() {
    let (dir, case) = setup();
    let out = dir.path().join("case.jsonld");
    let rep = export(&case, Format::Case, &out).expect("export");
    assert!(
        rep.warnings
            .iter()
            .any(|w| w.contains("uco-observable:Gibtsnicht")),
        "{:?}",
        rep.warnings
    );
    let doc: Value = serde_json::from_slice(&std::fs::read(&out).expect("read")).expect("json");
    let issues = validate_case_light(&doc);
    assert!(issues.is_empty(), "{issues:#?}");

    let (doc2, _) = export_case_value(&case).expect("value");
    assert_eq!(doc, doc2);
    let rep2 = export(&case, Format::Case, &dir.path().join("again.jsonld")).expect("export");
    assert_eq!(rep.files[0].sha256, rep2.files[0].sha256, "byte-identisch");

    assert_eq!(nodes_of(&doc, "uco-observable:File").len(), 5);
    let msgs = nodes_of(&doc, "uco-observable:Message");
    assert_eq!(msgs.len(), 2);
    let facet = &msgs[0]["uco-core:hasFacet"][0];
    assert_eq!(facet["@type"], "uco-observable:MessageFacet");
    assert_eq!(facet["uco-observable:messageText"], "hallo");
    assert_eq!(
        facet["uco-observable:sentTime"]["@value"],
        "2026-10-20T14:03:12Z"
    );
    assert_eq!(facet["uco-observable:sessionID"], "Bergtour");
    assert!(
        facet["uco-observable:from"]["@id"]
            .as_str()
            .expect("from")
            .starts_with("kb:applicationaccount-")
    );
    assert!(
        msgs[0]["uco-core:description"][0]
            .as_str()
            .expect("d")
            .starts_with("data: {\"id\":\"1\"")
    );

    let hist = nodes_of(&doc, "uco-observable:URLHistory");
    assert_eq!(hist.len(), 2);
    let entry = &hist[0]["uco-core:hasFacet"][0]["uco-observable:urlHistoryEntry"];
    assert_eq!(entry["@type"], "uco-observable:URLHistoryEntry");
    assert_eq!(entry["uco-observable:visitCount"]["@value"], "3");
    assert_eq!(nodes_of(&doc, "uco-observable:URL").len(), 2);

    let loc = nodes_of(&doc, "uco-location:Location");
    assert_eq!(
        loc[0]["uco-core:hasFacet"][0]["uco-location:longitude"]["@value"],
        "0.0000001"
    );
    // Location is not an observable → uco-core:Relationship instead of ObservableRelationship.
    assert_eq!(nodes_of(&doc, "uco-core:Relationship").len(), 1);
    assert_eq!(
        nodes_of(&doc, "uco-observable:ObservableObject").len(),
        1,
        "unknown class falls back"
    );

    let rels = nodes_of(&doc, "uco-observable:ObservableRelationship");
    let kinds: Vec<&str> = rels
        .iter()
        .filter_map(|r| r["uco-core:kindOfRelationship"].as_str())
        .collect();
    assert_eq!(
        kinds.iter().filter(|k| **k == "Contained_Within").count(),
        6,
        "5 artifacts (without location) + media item in file"
    );
    assert_eq!(kinds.iter().filter(|k| **k == "Attached_To").count(), 1);
    assert_eq!(nodes_of(&doc, "uco-observable:ContentData").len(), 1);

    let prov = nodes_of(&doc, "case-investigation:ProvenanceRecord");
    assert_eq!(prov.len(), 4);
    let text = |n: &Value| {
        n["uco-core:description"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default()
    };
    let seed = prov
        .iter()
        .find(|p| p["uco-core:name"] == "android/com.example.browser/history")
        .expect("seed");
    assert!(text(seed).contains("not verified against real data"));
    assert_eq!(
        seed["uco-core:externalReference"][0]["uco-core:referenceURL"]["@value"],
        "https://github.com/log2timeline/plaso"
    );
    assert_eq!(seed["uco-core:object"].as_array().map(Vec::len), Some(2));
    let verified = prov
        .iter()
        .find(|p| p["uco-core:name"] == "ios/com.example.maps/places")
        .expect("verified");
    assert!(text(verified).contains("verified_by: by=tester1; package=verification/com.example.maps/1.0/a; date=2026-10-20; app_version=1.0"));

    // Record key, deleted flag and the case file's identity travel with the export.
    let tags_of = |n: &Value| -> Vec<String> {
        n["uco-core:tag"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };
    assert!(
        tags_of(hist[1]).contains(&"deleted".to_string()),
        "{:?}",
        hist[1]
    );
    assert!(!tags_of(hist[0]).contains(&"deleted".to_string()));
    assert!(
        tags_of(hist[0])
            .iter()
            .any(|t| t.starts_with("record_key:"))
    );

    let tools = nodes_of(&doc, "uco-tool:Tool");
    assert_eq!(tools[0]["uco-tool:version"], "0.1.0");
    assert_eq!(tools[1]["uco-tool:version"], "abc123");
    let bundle = nodes_of(&doc, "uco-core:Bundle");
    assert_eq!(bundle.len(), 1);
    assert_eq!(
        bundle[0]["uco-core:objectCreatedTime"]["@value"],
        "2026-10-28T10:00:00Z"
    );
    assert!(text(bundle[0]).contains(&format!(
        "case_file_sha256: {}",
        flown6_case::file_sha256(&case).expect("sha")
    )));
    assert_eq!(
        bundle[0]["uco-core:object"].as_array().map(Vec::len),
        Some(doc["@graph"].as_array().map_or(0, Vec::len) - 1)
    );

    // All IRIs unique.
    let mut ids = std::collections::BTreeSet::new();
    for n in doc["@graph"].as_array().expect("graph") {
        assert!(
            ids.insert(n["@id"].as_str().expect("id").to_string()),
            "{}",
            n["@id"]
        );
    }
}

#[test]
fn light_check_detects_tampering() {
    let (_dir, case) = setup();
    let (mut doc, _) = export_case_value(&case).expect("value");
    let graph = doc["@graph"].as_array_mut().expect("graph");
    // Relationship without target, hash with a broken value, date without a valid format.
    for n in graph.iter_mut() {
        if n["@type"] == "uco-observable:ObservableRelationship" {
            if let Some(o) = n.as_object_mut() {
                o.remove("uco-core:target");
            }
            break;
        }
    }
    let s = serde_json::to_string(&doc)
        .expect("s")
        .replacen("\"aaaaaaaa", "\"zzzzzzzz", 1)
        .replacen(
            "\"@value\":\"2026-10-20T14:03:12Z\"",
            "\"@value\":\"2026-13-20T14:03:12Z\"",
            1,
        );
    let doc: Value = serde_json::from_str(&s).expect("json");
    let issues = validate_case_light(&doc).join("\n");
    assert!(issues.contains("uco-core:target: at least 1"), "{issues}");
    assert!(issues.contains("not a valid xsd:hexBinary"), "{issues}");
    assert!(issues.contains("not a valid xsd:dateTime"), "{issues}");
}

#[test]
fn not_a_case_file_is_an_input_error() {
    let dir = tempfile::tempdir().expect("tmp");
    let bogus = dir.path().join("x.db");
    std::fs::write(&bogus, b"not sqlite").expect("w");
    let err = export(&bogus, Format::Jsonl, &dir.path().join("o.jsonl")).expect_err("fail");
    assert!(
        matches!(
            err,
            flown6_export::ExportError::Case(_) | flown6_export::ExportError::Sql(_)
        ),
        "{err:?}"
    );
    assert!(!dir.path().join("o.jsonl").exists());
    assert!(!dir.path().join("o.jsonl.tmp").exists());
}

/// Helper test: `FLOWN6_CASE_LIGHT=<case.db> cargo test -p flown6-export -- --ignored light_check_on`
#[test]
#[ignore]
fn light_check_on_external_case() {
    let Some(p) = std::env::var_os("FLOWN6_CASE_LIGHT") else {
        return;
    };
    let (doc, warnings) = export_case_value(Path::new(&p)).expect("export");
    let issues = validate_case_light(&doc);
    eprintln!("Warnungen: {warnings:#?}");
    assert!(issues.is_empty(), "{issues:#?}");
}

#[test]
fn refuses_to_overwrite_case_sidecar_or_media_store() {
    let (dir, case) = setup();
    let before = std::fs::read(&case).expect("read");
    for f in [Format::Jsonl, Format::Case] {
        for out in [
            case.clone(),
            dir.path().join("case.notes.db"),
            dir.path().join("case.vectors"),
            dir.path().join("case.db-wal"),
            dir.path().join("case.media/x.jsonl"),
            dir.path().join("sub/../case.db"),
        ] {
            let e = export(&case, f, &out).expect_err(&format!("{f:?} {}", out.display()));
            assert!(matches!(e, flown6_export::ExportError::Output(_)), "{e}");
        }
    }
    let e = export(&case, Format::Parquet, &dir.path().join("case.media")).expect_err("parquet");
    assert!(matches!(e, flown6_export::ExportError::Output(_)), "{e}");
    assert_eq!(
        std::fs::read(&case).expect("read"),
        before,
        "case file unchanged"
    );
    // A normal target next to it stays allowed.
    export(&case, Format::Jsonl, &dir.path().join("out.jsonl")).expect("export");
}

/// Hardening: values without UTF-8, wrong types and a truncated case file do not abort an
/// export; losses are listed in `warnings`.
#[test]
fn damaged_case_exports_what_is_readable() {
    let (dir, case) = setup();
    {
        let c = rusqlite::Connection::open(&case).expect("rw");
        c.execute_batch(
            "PRAGMA foreign_keys = OFF; \
             UPDATE artifacts SET data = CAST(x'ff7b00' AS TEXT) WHERE id = 1; \
             UPDATE artifacts SET description_id = x'00ff' WHERE id = 2; \
             UPDATE artifacts SET ts = 'kaputt' WHERE id = 3; \
             UPDATE source_files SET path = CAST(x'2fff' AS TEXT) || id;",
        )
        .expect("damage");
    }
    for f in [Format::Jsonl, Format::Case, Format::Parquet] {
        let out = dir.path().join(format!("out-{}", f.as_str()));
        if f == Format::Parquet {
            std::fs::create_dir_all(&out).expect("dir");
        }
        let r = export(&case, f, &out).expect("export despite broken values");
        assert!(r.artifacts > 0);
        assert!(
            r.warnings.iter().any(|w| w.contains("unreadable rows")),
            "{f:?}: {:?}",
            r.warnings
        );
    }
    // Truncated: the export returns what is readable, or an error – never a panic.
    let len = std::fs::metadata(&case).expect("len").len();
    for frac in [30u64, 60, 90] {
        let q = dir.path().join(format!("cut{frac}.db"));
        std::fs::copy(&case, &q).expect("copy");
        std::fs::OpenOptions::new()
            .write(true)
            .open(&q)
            .and_then(|f| f.set_len(len * frac / 100))
            .expect("cut");
        let _ = export(
            &q,
            Format::Jsonl,
            &dir.path().join(format!("cut{frac}.jsonl")),
        );
    }
}

/// Artifacts of one description come in ID order and complete, whether they occupy a gap-free
/// ID range (after a run) or are interleaved (merged).
#[test]
fn per_description_rows_are_complete_for_contiguous_and_interleaved_ids() {
    let dir = tempfile::tempdir().expect("tmp");
    let c = "android/com.example.chat/messages";
    let h = "android/com.example.browser/history";
    for (name, order) in [
        ("block.db", [c, c, c, h, h]),
        ("mixed.db", [c, h, c, h, c]),
        ("tail.db", [h, h, c, c, c]),
    ] {
        let path = dir.path().join(name);
        let w = CaseWriter::create(&path).expect("create");
        for y in [CHAT, HISTORY] {
            let d = flown6_catalog::parse_yaml(y).expect("yaml");
            w.add_description(&d.id, d.version, "x", y).expect("desc");
        }
        let f = w.add_source_file(&sf("a.db", 'a', 'b')).expect("sf");
        let mut want: Vec<(i64, String)> = vec![];
        for (i, d) in order.iter().enumerate() {
            let id = w
                .add_artifact(&art(d, f, &format!("rowid:{i}"), None, "{}", None))
                .expect("artifact");
            want.push((id, d.to_string()));
        }
        w.finish(&[]).expect("finish");
        let cf = flown6_export::CaseFile::open(&path).expect("open");
        for d in [c, h, "android/none/none"] {
            let mut got = vec![];
            cf.for_each_artifact(Some(d), |a| {
                assert_eq!(a.description_id, d);
                got.push(a.id);
                Ok(())
            })
            .expect("rows");
            let exp: Vec<i64> = want
                .iter()
                .filter(|(_, x)| x == d)
                .map(|(id, _)| *id)
                .collect();
            assert_eq!(got, exp, "{name} {d}");
        }
    }
}

/// Case file with one chat message per sender under `app` and one call with `number`.
fn identity_case(path: &Path, image_hash: &str, senders: &[(&str, &str)], number: &str) {
    let w = CaseWriter::create(path).expect("create");
    w.set_meta("image_hash", image_hash).expect("meta");
    w.set_meta("created_at", "2026-10-28T10:00:00Z")
        .expect("meta");
    let mut parsed = vec![];
    for app in ["chat", "other"] {
        let y = CHAT.replace("com.example.chat", &format!("com.example.{app}"));
        let d = flown6_catalog::parse_yaml(&y).expect("yaml");
        w.add_description(&d.id, 1, &flown6_catalog::sha256_hex(y.as_bytes()), &y)
            .expect("desc");
        parsed.push(d);
    }
    let y = CALLS;
    let d = flown6_catalog::parse_yaml(y).expect("yaml");
    w.add_description(&d.id, 1, &flown6_catalog::sha256_hex(y.as_bytes()), y)
        .expect("desc");
    parsed.push(d);
    let f = w.add_source_file(&sf("data/x.db", 'a', 'b')).expect("sf");
    for (i, (app, sender)) in senders.iter().enumerate() {
        let data = serde_json::json!({ "id": i.to_string(), "sender": sender, "body": "x" });
        w.add_artifact(&art(
            &format!("android/com.example.{app}/messages"),
            f,
            &format!("rowid:{i}"),
            None,
            &data.to_string(),
            None,
        ))
        .expect("a");
    }
    let data = serde_json::json!({ "id": "c", "number": number });
    w.add_artifact(&art(
        "android/com.example.dialer/calls",
        f,
        "rowid:c",
        None,
        &data.to_string(),
        None,
    ))
    .expect("a");
    let refs: Vec<&flown6_catalog::Description> = parsed.iter().collect();
    w.finish(&refs).expect("finish");
}

const CALLS: &str = r#"
schema: 1
id: android/com.example.dialer/calls
version: 1
app: { package: com.example.dialer, versions: ["1"] }
platform: android
category: calls
source: { kind: sqlite, path_glob: "calls.db", query: "SELECT id, number FROM c" }
fields:
  id:     { from: id, type: string, key: true }
  number: { from: number, type: string }
maps_to: { case: uco-observable:Call }
fixtures: [fixtures/com.example.dialer/1/calls.db]
ground_truth: [truth/com.example.dialer/1/truth.jsonl]
"#;

/// (IRI, identifier) of all accounts of an export.
fn accounts(doc: &Value) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = nodes_of(doc, "uco-observable:ApplicationAccount")
        .into_iter()
        .chain(nodes_of(doc, "uco-observable:PhoneAccount"))
        .map(|n| {
            let f = &n["uco-core:hasFacet"][0];
            let value = f["uco-observable:accountIdentifier"]
                .as_str()
                .or(f["uco-observable:phoneNumber"].as_str())
                .expect("identifier");
            (n["@id"].as_str().expect("id").into(), value.into())
        })
        .collect();
    v.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
    v
}

/// Only phone numbers in international form and e-mail addresses are one account across apps and
/// exhibits; any other identifier is one account per app and exhibit.
#[test]
fn case_accounts_are_identical_only_by_phone_number_or_address() {
    let dir = tempfile::tempdir().expect("tmp");
    let one = dir.path().join("one.db");
    let two = dir.path().join("two.db");
    identity_case(
        &one,
        "1111",
        &[
            ("chat", "4711"),
            ("chat", "4711"),
            ("other", "4711"),
            ("chat", "Anna@Example.org"),
            ("other", "Anna <Anna@example.ORG>"),
            ("chat", "+999 5550-1234"),
            ("other", "0555 1234"),
        ],
        "+99955501234",
    );
    let (doc, _) = export_case_value(&one).expect("value");
    assert!(validate_case_light(&doc).is_empty());
    let single = accounts(&doc);
    let names: Vec<&str> = single.iter().map(|a| a.1.as_str()).collect();
    assert_eq!(
        names,
        [
            "+99955501234",
            "0555 1234",
            "4711",
            "4711",
            "Anna@example.org"
        ],
        "one per app for 4711, one for the number of a message and a call"
    );

    identity_case(
        &two,
        "2222",
        &[
            ("chat", "4711"),
            ("chat", "Anna@example.org"),
            ("other", "0555 1234"),
        ],
        "+999 5550 1234",
    );
    let both = dir.path().join("both.db");
    let src = |name: &str, case: &Path| flown6_case::merge::Source {
        name: name.into(),
        case: case.into(),
    };
    flown6_case::merge::merge(&[src("A1", &one), src("A2", &two)], &both, &mut |_| {})
        .expect("merge");
    let (doc, _) = export_case_value(&both).expect("value");
    let issues = validate_case_light(&doc);
    assert!(issues.is_empty(), "{issues:#?}");
    let merged = accounts(&doc);
    let count = |v: &str| merged.iter().filter(|a| a.1 == v).count();
    assert_eq!(count("+99955501234"), 1);
    assert_eq!(count("Anna@example.org"), 1);
    assert_eq!(count("4711"), 3, "two apps in A1, one in A2");
    assert_eq!(count("0555 1234"), 2, "national number: per exhibit");
    // The same exhibit exported alone or in a case: the same accounts.
    for a in &single {
        assert!(merged.contains(a), "{a:?}");
    }
    // Which app and exhibit an identifier belongs to is stated on the account.
    assert!(
        nodes_of(&doc, "uco-observable:ApplicationAccount")
            .iter()
            .any(|n| n["uco-core:description"]
                == "identifier valid only within: app=android/com.example.other; exhibit=A1")
    );
    let (again, _) = export_case_value(&both).expect("value");
    assert_eq!(doc, again);
}

/// A record whose source file row was lost through damage (ADR 0065) is exported with a file that
/// is marked as unknown; the unknown files of two exhibits are never taken for the same one.
#[test]
fn records_without_source_file_are_marked() {
    let dir = tempfile::tempdir().expect("tmp");
    let lost = |name: &str, image: &str| {
        let case = dir.path().join(name);
        identity_case(&case, image, &[("chat", "4711")], "+99955501234");
        let c = rusqlite::Connection::open(&case).expect("open");
        c.execute_batch("PRAGMA foreign_keys = OFF; DELETE FROM source_files;")
            .expect("delete");
        case
    };
    let src = |case: &Path| flown6_case::merge::Source {
        name: case
            .file_stem()
            .and_then(|s| s.to_str())
            .expect("name")
            .into(),
        case: case.into(),
    };
    let merged = |out: &str, a: &Path, b: &Path| {
        let out = dir.path().join(out);
        flown6_case::merge::merge(&[src(a), src(b)], &out, &mut |_| {}).expect("merge");
        out
    };
    let (a, b, c) = (lost("a.db", "1"), lost("b.db", "2"), lost("c.db", "3"));
    let both = merged("both.db", &a, &b);

    let out = dir.path().join("out.jsonl");
    export(&both, Format::Jsonl, &out).expect("export");
    let text = std::fs::read_to_string(&out).expect("read");
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).expect("json"))
        .filter(|l| l["provenance"].is_object())
        .collect();
    assert_eq!(lines.len(), 4);
    for l in &lines {
        let p = &l["provenance"];
        assert_eq!(p["source_file_unknown"], true, "{p}");
        assert!(
            p["path"]
                .as_str()
                .expect("path")
                .contains("/[source file unknown]/"),
            "{p}"
        );
        assert_eq!(p["sha256"], "");
    }

    let files = |case: &Path| -> std::collections::BTreeSet<String> {
        let (doc, _) = export_case_value(case).expect("value");
        let issues = validate_case_light(&doc);
        assert!(issues.is_empty(), "{issues:#?}");
        nodes_of(&doc, "uco-observable:File")
            .into_iter()
            .map(|f| {
                assert!(f["uco-core:hasFacet"].is_null(), "{f}");
                assert!(
                    f["uco-core:description"]
                        .as_str()
                        .expect("description")
                        .starts_with("Source file unknown"),
                    "{f}"
                );
                f["@id"].as_str().expect("id").to_string()
            })
            .collect()
    };
    let first = files(&both);
    assert_eq!(first.len(), 2);
    assert_eq!(first, files(&both));
    // The damaged case file itself, without placeholders of its own.
    assert_eq!(files(&b).len(), 1);
    // Another exhibit under the same name in another case: another file.
    std::fs::rename(&c, dir.path().join("c0.db")).expect("rename");
    std::fs::rename(&a, dir.path().join("a0.db")).expect("rename");
    std::fs::rename(dir.path().join("c0.db"), &a).expect("rename");
    let other = files(&merged("other.db", &a, &b));
    assert_eq!(first.intersection(&other).count(), 1, "only the one of b");
}
