//! Filter "Carving" (ADR 0028): `carved=only|exclude|nofragments`, independent of `deleted`.
//!
//! A small case with all kinds of records: normal ones, files recovered via the metadata
//! (`recovered:file-mft:…`), carved files (`recovered:file-carved:…`), fragments
//! (`recovered:file-carved-fragment:…`) and deleted rows from databases (`recovered:wal1:…`,
//! `recovered:carved:…` = unallocated area of an SQLite file, ADR 0025, not file carving).
//! Checked with derived structures (there the filter computes over the ID ranges of the carved
//! artifacts, `flown6_view::carved`), computed live and downgraded to schema 4 (there via
//! `source_ref`): all three ways must return the same. Plus a real run: an image with PNGs in
//! unallocated space, carving on open, the engine with the catalog's file system descriptions,
//! viewer.

#![allow(clippy::unwrap_used)]

mod support;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use flown6_case::{ArtifactRow, CaseWriter, SourceFileRow};
use flown6_view::ViewOptions;
use serde_json::Value;
use std::path::Path;
use tower::ServiceExt;

const FILES: &str = r#"schema: 1
id: android/org.example.files/files
version: 1
title: Dateien
app: { package: org.example.files, versions: ["1.0"] }
platform: android
category: media
source:
  kind: sqlite
  path_glob: "**/files.db"
  query: "SELECT id, seen, name FROM files"
fields:
  id:   { from: id, type: string, key: true }
  seen: { from: seen, type: datetime, format: unix_ms, tz: utc, nullable: true, label: Gesehen }
  name: { from: name, type: string, label: Name }
views:
  timeline: [seen]
fixtures: [fixtures/org.example.files/1.0/files.db]
ground_truth: [truth/org.example.files/1.0/truth.jsonl]
"#;

const ROWS: &str = r#"schema: 1
id: android/org.example.rows/rows
version: 1
title: Zeilen
app: { package: org.example.rows, versions: ["1.0"] }
platform: android
category: notes
source:
  kind: sqlite
  path_glob: "**/rows.db"
  query: "SELECT id, seen, name FROM rows"
fields:
  id:   { from: id, type: string, key: true }
  seen: { from: seen, type: datetime, format: unix_ms, tz: utc, nullable: true, label: Gesehen }
  name: { from: name, type: string, label: Name }
views:
  timeline: [seen]
fixtures: [fixtures/org.example.rows/1.0/rows.db]
ground_truth: [truth/org.example.rows/1.0/truth.jsonl]
"#;

const D_FILES: &str = "android/org.example.files/files";
const D_ROWS: &str = "android/org.example.rows/rows";
const T0: i64 = 1_772_352_000_000;

type Record = (&'static str, &'static str, &'static str, bool);

const CARVED_PNG_1: &str = "p1/[deleted]/carved/png/f00000000004096-900.png";
const CARVED_PNG_2: &str = "p1/[deleted]/carved/png/f00000000008192-900.png";
const CARVED_PNG_3: &str = "p1/[deleted]/carved/png/f00000000012288-400.png";
const CARVED_PDF_1: &str = "p2/[deleted]/carved/pdf/f00000000004096-700.pdf";
const CARVED_PDF_2: &str = "p2/[deleted]/carved/pdf/f00000000008192-300.pdf";
const CARVED_DB: &str = "p2/[deleted]/carved/sqlite/f00000000016384-4096.sqlite";
const CARVED_JPG_1: &str = "p3/[deleted]/carved/jpg/f00000000004096-800.jpg";
const CARVED_JPG_2: &str = "p3/[deleted]/carved/jpg/f00000000008192-200.jpg";
const WHOLE: &str = "recovered:file-carved:file";
const FRAGMENT: &str = "recovered:file-carved-fragment:file";
const BY_MFT: &str = "recovered:file-mft:file";

/// (description, path of the source file, `source_ref`, with time).
const RECORDS: [Record; 16] = [
    (D_FILES, "p1/Bilder/a.png", "file", true),
    (D_FILES, "p1/Bilder/b.png", "file", true),
    (D_FILES, "p1/Bilder/c.png", "file", true),
    (D_FILES, "p1/[deleted]/mft/Bilder/d.png", BY_MFT, true),
    (D_FILES, "p1/[deleted]/mft/Bilder/e.png", BY_MFT, true),
    (D_FILES, CARVED_PNG_1, WHOLE, false),
    (D_FILES, CARVED_PNG_2, WHOLE, false),
    (D_FILES, CARVED_PNG_3, FRAGMENT, false),
    (D_FILES, CARVED_PDF_1, WHOLE, false),
    (D_FILES, CARVED_PDF_2, FRAGMENT, false),
    (D_FILES, CARVED_DB, WHOLE, false),
    (D_ROWS, "p1/data/rows.db", "rowid:1", true),
    (D_ROWS, "p1/data/rows.db", "rowid:2", true),
    (D_ROWS, "p1/data/rows.db", "rowid:3", false),
    (D_ROWS, "p1/data/rows.db", "recovered:wal1:rowid:9", true),
    (
        D_ROWS,
        "p1/data/rows.db",
        "recovered:carved:rowid:50",
        false,
    ),
];

/// Plus what makes the ID ranges of the carved files impure: a carved SQLite file from which
/// a row of an earlier WAL state also comes (deleted, but not carved), carved files with a time
/// and a normal file in between.
const MIXED: [Record; 6] = [
    (D_ROWS, CARVED_DB, "recovered:file-carved:rowid:1", false),
    (D_ROWS, CARVED_DB, "recovered:wal1:rowid:2", true),
    (D_ROWS, "p2/data/rows.db", "rowid:7", true),
    (D_FILES, CARVED_JPG_1, WHOLE, true),
    (D_FILES, "p3/Bilder/z.png", "file", true),
    (D_FILES, CARVED_JPG_2, FRAGMENT, true),
];

fn build(path: &Path, records: &[Record]) {
    let descs: Vec<(&str, flown6_catalog::Description)> = [FILES, ROWS]
        .iter()
        .map(|y| (*y, flown6_catalog::parse_yaml(y).expect("yaml")))
        .collect();
    let w = CaseWriter::create(path).unwrap();
    for (k, v) in [
        ("engine_version", "test"),
        ("catalog_commit", "test"),
        ("image_kind", "raw"),
        ("created_at", "2026-11-11T00:00:00Z"),
    ] {
        w.set_meta(k, v).unwrap();
    }
    for (yaml, d) in &descs {
        w.add_description(
            &d.id,
            d.version,
            &flown6_catalog::sha256_hex(yaml.as_bytes()),
            yaml,
        )
        .unwrap();
    }
    let mut files: std::collections::HashMap<&str, i64> = Default::default();
    for (n, (desc, file, source_ref, timed)) in records.iter().enumerate() {
        let sf = *files.entry(file).or_insert_with(|| {
            w.add_source_file(&SourceFileRow {
                path: (*file).into(),
                size: 900,
                sha256: flown6_catalog::sha256_hex(file.as_bytes()),
                md5: "0".repeat(32),
                sha1: None,
                mtime: None,
                ctime: None,
                atime: None,
                btime: None,
                inode: None,
                local_times: None,
                ..Default::default()
            })
            .unwrap()
        });
        let ts = T0 + n as i64 * 3_600_000;
        w.add_artifact(&ArtifactRow {
            description_id: (*desc).into(),
            source_file_id: sf,
            source_ref: (*source_ref).into(),
            ts: timed.then_some(ts * 1_000_000),
            data: serde_json::json!({
                "id": format!("{n}"),
                "seen": timed.then_some(ts),
                "name": format!("Eintrag {n}"),
            })
            .to_string(),
            error: None,
            time_raw: None,
            raw_values: None,
            origin: None,
            ..Default::default()
        })
        .unwrap();
    }
    let refs: Vec<&flown6_catalog::Description> = descs.iter().map(|(_, d)| d).collect();
    w.finish(&refs).unwrap();
}

/// Downgrades a case file to schema 4 (like `tests/derived.rs`).
fn downgrade(path: &Path) {
    let c = rusqlite::Connection::open(path).unwrap();
    c.execute_batch(
        "DROP TABLE description_stats; DROP TABLE segments; DROP TABLE event_fields; DROP TABLE events; \
         DROP TABLE time_counts; DROP TABLE threads; DROP TABLE thread_messages; DROP TABLE thread_participants; \
         DROP TABLE locations; DROP INDEX artifacts_ts; DROP INDEX artifacts_desc_ts; \
         CREATE INDEX artifacts_ts ON artifacts(ts); CREATE INDEX artifacts_desc ON artifacts(description_id); \
         UPDATE meta SET value = '4' WHERE key = 'schema_version'; VACUUM;",
    )
    .unwrap();
}

async fn get(r: &axum::Router, uri: &str) -> Value {
    let resp = r
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(
        status,
        StatusCode::OK,
        "{uri}: {}",
        String::from_utf8_lossy(&body)
    );
    serde_json::from_slice(&body).unwrap()
}

struct Fixture {
    _dir: tempfile::TempDir,
    records: Vec<Record>,
    /// Derived structures, computed live, schema 4.
    routers: Vec<(&'static str, axum::Router)>,
    /// State of the first way (with derived structures).
    state: std::sync::Arc<flown6_view::state::AppState>,
}

fn fixture() -> Fixture {
    fixture_of(RECORDS.to_vec())
}

/// Like [`fixture`], plus the records from [`MIXED`].
fn mixed() -> Fixture {
    fixture_of(RECORDS.iter().chain(MIXED.iter()).copied().collect())
}

fn fixture_of(records: Vec<Record>) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let case = dir.path().join("case.db");
    build(&case, &records);
    let old = dir.path().join("old").join("case.db");
    std::fs::create_dir_all(old.parent().unwrap()).unwrap();
    std::fs::copy(&case, &old).unwrap();
    downgrade(&old);
    let state = |path: &Path, live: bool| {
        let mut opts = ViewOptions::new(path);
        opts.live = live;
        flown6_view::prepare(&opts).unwrap()
    };
    let derived = state(&case, false);
    Fixture {
        routers: vec![
            ("abgeleitet", flown6_view::router(derived.clone())),
            ("live", flown6_view::router(state(&case, true))),
            ("schema 4", flown6_view::router(state(&old, false))),
        ],
        state: derived,
        records,
        _dir: dir,
    }
}

impl Fixture {
    /// The location of the carved artifacts, once a request has needed them.
    fn index(&self) -> Option<&flown6_view::carved::CarvedIndex> {
        index_of(&self.state)
    }

    /// Expected `source_ref` of the records that `keep` keeps.
    fn expected(&self, keep: impl Fn(&str) -> bool) -> Vec<String> {
        let mut v: Vec<String> = self
            .records
            .iter()
            .map(|r| r.2.to_string())
            .filter(|s| keep(s))
            .collect();
        v.sort();
        v
    }
}

fn index_of(state: &flown6_view::state::AppState) -> Option<&flown6_view::carved::CarvedIndex> {
    state.catalog.carved.get().and_then(|x| x.as_ref())
}

/// Triggers the computation and waits for the cross-check in the background.
async fn settled<'a>(
    r: &axum::Router,
    state: &'a flown6_view::state::AppState,
) -> &'a flown6_view::carved::CarvedIndex {
    get(r, "/api/tree?carved=only").await;
    let ix = index_of(state).expect("berechnet");
    for _ in 0..400 {
        if ix.is_settled() {
            return ix;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("cross-check not finished");
}

fn refs(page: &Value) -> Vec<String> {
    let mut v: Vec<String> = page["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["sourceRef"].as_str().unwrap().to_string())
        .collect();
    v.sort();
    v
}

fn is_carved(s: &str) -> bool {
    s.starts_with("recovered:file-carved:") || is_fragment(s)
}

fn is_fragment(s: &str) -> bool {
    s.starts_with("recovered:file-carved-fragment:")
}

fn is_deleted(s: &str) -> bool {
    s.starts_with("recovered:")
}

fn tree_item(tree: &Value, d: &str) -> Option<(i64, i64)> {
    tree["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["descriptionId"] == d)
        .map(|i| (i["count"].as_i64().unwrap(), i["deleted"].as_i64().unwrap()))
}

#[tokio::test]
async fn carved_filter_returns_the_right_records() {
    let f = fixture();
    assert!(f.index().is_none(), "erst beim ersten Filtern berechnet");
    right_records(&f).await;
    // Carved files are contiguous: the filter is a condition on the ID.
    assert!(f.index().is_some_and(|ix| ix.is_exact()));
}

/// The same when other artifacts sit between the carved ones and carved files have a time:
/// the ranges are only a superset, the result stays the same.
#[tokio::test]
async fn carved_filter_is_right_when_the_id_ranges_are_not_pure() {
    let f = mixed();
    right_records(&f).await;
    assert!(f.index().is_some_and(|ix| !ix.is_exact()));
    same_on_all_paths(&f).await;
    let ev = get(&f.routers[0].1, "/api/timeline/events?carved=only").await;
    assert_eq!(ev["total"], 2);
    let all = get(&f.routers[0].1, "/api/timeline/events").await;
    let ev = get(&f.routers[0].1, "/api/timeline/events?carved=nofragments").await;
    assert_eq!(ev["total"], all["total"].as_i64().unwrap() - 1);
}

/// A carved artifact from a source file outside `[deleted]/carved…/` (the engine writes none
/// like that): the cross-check finds it, and the filter computes via `source_ref` again.
#[tokio::test]
async fn a_carved_record_outside_the_expected_ranges_disables_the_shortcut() {
    let mut records = RECORDS.to_vec();
    records.insert(1, (D_FILES, "p9/sonst/x.bin", WHOLE, false));
    records.push((D_ROWS, "p9/sonst/y.db", FRAGMENT, true));
    let f = fixture_of(records);
    let ix = settled(&f.routers[0].1, &f.state).await;
    assert!(ix.is_rejected());
    right_records(&f).await;
    same_on_all_paths(&f).await;
    // A clean case passes the cross-check.
    let f = fixture();
    assert!(!settled(&f.routers[0].1, &f.state).await.is_rejected());
}

/// Real run: PNGs in the unallocated space of an image without a file system, two of them truncated.
/// What carving reports (`run.json` › `image.carving`) the filter finds – via the ID ranges
/// and, computed live, via `source_ref`.
#[tokio::test]
async fn carved_files_of_a_real_run_are_found_by_the_filter() {
    let dir = tempfile::tempdir().unwrap();
    let img = dir.path().join("raw.dd");
    let mut data = vec![0u8; 1 << 20];
    let mut at = 4096usize;
    for i in 0..9u8 {
        let mut png = support::demo::png(i, 96, 80);
        if i % 4 == 1 {
            png.truncate(png.len() / 2);
        }
        data[at..at + png.len()].copy_from_slice(&png);
        at = (at + png.len() + 8192).div_ceil(512) * 512;
    }
    std::fs::write(&img, &data).unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../catalog");
    let mut catalog = flown6_catalog::Catalog::load(&root).unwrap();
    catalog
        .descriptions
        .retain(|d| d.desc.id.contains("/filesystem/"));
    assert!(!catalog.descriptions.is_empty());
    let open = flown6_image::OpenOptions {
        carve: Some(flown6_image::CarveOptions {
            fragments: true,
            threads: 2,
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut log = vec![];
    let image =
        flown6_image::open_image_opts(&img, &open, &mut |m| log.push(m.to_string())).unwrap();
    // The carving messages, as `runs.rs` reads them for the progress.
    assert!(
        log.iter()
            .any(|m| m.starts_with("Carving ") && m.ends_with("7 complete file(s), 2 fragment(s)")),
        "{log:?}"
    );
    let case = dir.path().join("case.db");
    let opts = flown6_engine::RunOptions {
        created_at: Some("2026-11-11T00:00:00Z".into()),
        ..Default::default()
    };
    let report = flown6_engine::run(&catalog, image.as_ref(), &case, &opts, &mut |_| {}).unwrap();
    let carving = report.image.carving.clone().expect("carving im Report");
    assert_eq!((carving.files, carving.fragment_files), (7, 2));

    let state = |live: bool| {
        let mut opts = ViewOptions::new(&case);
        opts.live = live;
        flown6_view::prepare(&opts).unwrap()
    };
    let derived = state(false);
    let fast = flown6_view::router(derived.clone());
    let live = flown6_view::router(state(true));
    let ix = settled(&fast, &derived).await;
    assert!(!ix.is_rejected(), "path and source_ref match");
    assert!(ix.is_exact());
    let tree = get(&fast, "/api/tree").await;
    let descs: Vec<String> = tree["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["descriptionId"].as_str().unwrap().to_string())
        .collect();
    assert!(!descs.is_empty());
    for (name, r) in [("abgeleitet", &fast), ("live", &live)] {
        for d in &descs {
            let enc = d.replace('/', "%2F");
            let total = |v: Value| v["total"].as_u64().unwrap();
            let all = total(get(r, &format!("/api/artifacts?description={enc}")).await);
            let only = get(r, &format!("/api/artifacts?description={enc}&carved=only")).await;
            assert_eq!(total(only.clone()), 9, "{name}: {d}");
            assert!(refs(&only).iter().all(|s| is_carved(s)), "{name}: {d}");
            assert_eq!(refs(&only).iter().filter(|s| is_fragment(s)).count(), 2);
            let without = get(
                r,
                &format!("/api/artifacts?description={enc}&carved=exclude"),
            )
            .await;
            assert_eq!(total(without), all - 9, "{name}: {d}");
            let whole = get(
                r,
                &format!("/api/artifacts?description={enc}&carved=nofragments"),
            )
            .await;
            assert_eq!(total(whole.clone()), all - 2, "{name}: {d}");
            assert!(!refs(&whole).iter().any(|s| is_fragment(s)), "{name}: {d}");
        }
    }
    for c in ["only", "exclude", "nofragments"] {
        for rest in [
            "",
            "&sort=path.asc",
            "&sort=description.desc&limit=5&offset=3",
            "&q=png",
        ] {
            for path in ["/api/artifacts", "/api/tree"] {
                let uri = format!("{path}?carved={c}{rest}");
                assert_eq!(get(&fast, &uri).await, get(&live, &uri).await, "{uri}");
            }
        }
    }
}

async fn right_records(f: &Fixture) {
    type Keep = fn(&str) -> bool;
    let cases: [(&str, Keep); 10] = [
        ("", |_| true),
        ("carved=only", is_carved),
        ("carved=exclude", |s| !is_carved(s)),
        ("carved=nofragments", |s| !is_fragment(s)),
        // Unknown value: no filter.
        ("carved=irgendwas", |_| true),
        // Independent of the "Deleted" filter; both apply together.
        ("deleted=only&carved=exclude", |s| {
            is_deleted(s) && !is_carved(s)
        }),
        ("deleted=only&carved=nofragments", |s| {
            is_deleted(s) && !is_fragment(s)
        }),
        ("deleted=only&carved=only", is_carved),
        ("deleted=exclude&carved=only", |_| false),
        ("deleted=exclude&carved=nofragments", |s| !is_deleted(s)),
    ];
    for (name, r) in &f.routers {
        for (q, keep) in cases {
            let want = f.expected(keep);
            for sort in [
                "",
                "&sort=ts.asc",
                "&sort=ts.desc",
                "&sort=path.desc",
                "&sort=description.asc",
                "&sort=d.name.asc",
            ] {
                let page = get(r, &format!("/api/artifacts?{q}{sort}")).await;
                assert_eq!(refs(&page), want, "{name}: {q}{sort}");
                assert_eq!(page["total"], want.len(), "{name}: {q}{sort}");
            }
            // Paging without a total.
            let page = get(r, &format!("/api/artifacts?{q}&limit=2&offset=1")).await;
            assert_eq!(
                page["rows"].as_array().unwrap().len(),
                want.len().saturating_sub(1).min(2),
                "{name}: {q}"
            );
            // Scope of one description.
            for (d, enc) in [
                (D_ROWS, "android%2Forg.example.rows%2Frows"),
                (D_FILES, "android%2Forg.example.files%2Ffiles"),
            ] {
                let rows = get(r, &format!("/api/artifacts?{q}&description={enc}")).await;
                let want = f.records.iter().filter(|x| x.0 == d && keep(x.2)).count();
                assert_eq!(rows["total"], want, "{name}: {q} ({d})");
                assert_eq!(rows["rows"].as_array().unwrap().len(), want);
            }
            // Plus full text (every record contains "Eintrag").
            let hits = get(r, &format!("/api/artifacts?{q}&q=Eintrag")).await;
            assert_eq!(hits["total"], want.len(), "{name}: {q} (Volltext)");
            // The tree counts the same records.
            let tree = get(r, &format!("/api/tree?{q}")).await;
            let counted: i64 = tree["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| i["count"].as_i64().unwrap())
                .sum();
            assert_eq!(counted, want.len() as i64, "{name}: {q} (Baum)");
            let deleted: i64 = tree["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| i["deleted"].as_i64().unwrap())
                .sum();
            assert_eq!(
                deleted,
                want.iter().filter(|s| is_deleted(s)).count() as i64,
                "{name}: {q} (tree, deleted)"
            );
        }
    }
}

#[tokio::test]
async fn carved_records_are_deleted_and_counted_in_the_tree() {
    let f = fixture();
    for (name, r) in &f.routers {
        let all = get(r, "/api/artifacts?carved=only").await;
        assert!(
            all["rows"]
                .as_array()
                .unwrap()
                .iter()
                .all(|x| x["deleted"] == true),
            "{name}: carved files are deleted (Q3)"
        );
        let tree = get(r, "/api/tree").await;
        assert_eq!(tree_item(&tree, D_FILES), Some((11, 8)), "{name}");
        assert_eq!(tree_item(&tree, D_ROWS), Some((5, 2)), "{name}");
        let tree = get(r, "/api/tree?carved=only").await;
        assert_eq!(tree_item(&tree, D_FILES), Some((6, 6)), "{name}");
        assert_eq!(tree_item(&tree, D_ROWS), None, "{name}");
        let tree = get(r, "/api/tree?carved=exclude").await;
        assert_eq!(tree_item(&tree, D_FILES), Some((5, 2)), "{name}");
        assert_eq!(tree_item(&tree, D_ROWS), Some((5, 2)), "{name}");
        let tree = get(r, "/api/tree?carved=nofragments").await;
        assert_eq!(tree_item(&tree, D_FILES), Some((9, 6)), "{name}");
        let tree = get(r, "/api/tree?carved=exclude&deleted=only").await;
        assert_eq!(tree_item(&tree, D_FILES), Some((2, 2)), "{name}");
        // Time range and filter together (the tree then counts per description via the index).
        let tree = get(
            r,
            &format!(
                "/api/tree?carved=exclude&from={T0}&to={}",
                T0 + 4 * 3_600_000
            ),
        )
        .await;
        assert_eq!(tree_item(&tree, D_FILES), Some((4, 1)), "{name}");
    }
}

/// All ways (derived, live, schema 4) return the same JSON for the same request, also in
/// timeline, histogram and lanes.
#[tokio::test]
async fn carved_filter_is_the_same_on_all_paths() {
    let f = fixture();
    same_on_all_paths(&f).await;
    // The timeline only shows events of the matching records: carved ones have no time here.
    let ev = get(&f.routers[0].1, "/api/timeline/events?carved=only").await;
    assert_eq!(ev["total"], 0);
    let ev = get(&f.routers[0].1, "/api/timeline/events?carved=exclude").await;
    assert_eq!(ev["total"], 8);
}

async fn same_on_all_paths(f: &Fixture) {
    let mut uris = vec![];
    for c in ["only", "exclude", "nofragments"] {
        for rest in [
            "",
            "&deleted=only",
            "&q=Eintrag",
            "&timed=1",
            "&description=android%2Forg.example.files%2Ffiles",
            "&category=notes",
        ] {
            let q = format!("carved={c}{rest}");
            uris.push(format!("/api/tree?{q}"));
            uris.push(format!("/api/artifacts?{q}"));
            uris.push(format!("/api/artifacts?{q}&limit=3&offset=4"));
            for sort in [
                "description.asc",
                "description.desc",
                "path.asc",
                "path.desc",
                "ts.asc",
                "ts.desc",
            ] {
                uris.push(format!("/api/artifacts?{q}&sort={sort}"));
                uris.push(format!("/api/artifacts?{q}&sort={sort}&limit=3&offset=2"));
                uris.push(format!(
                    "/api/artifacts?{q}&sort={sort}&limit=4&offset=1&includeTotal=false"
                ));
            }
            uris.push(format!("/api/artifacts/histogram?{q}&buckets=6"));
            uris.push(format!("/api/timeline/events?{q}"));
            uris.push(format!(
                "/api/timeline/events?{q}&sort=ts.asc&limit=3&offset=1"
            ));
            uris.push(format!("/api/timeline/lanes?{q}&buckets=12"));
            uris.push(format!("/api/timeline?{q}&bucket=hour"));
        }
    }
    for uri in uris {
        let first = get(&f.routers[0].1, &uri).await;
        for (name, r) in &f.routers[1..] {
            assert_eq!(get(r, &uri).await, first, "{name}: {uri}");
        }
    }
}
