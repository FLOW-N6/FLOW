//! `fileOnce=1` (each file once): if several descriptions see the same file as a whole
//! (media, trash, timestamps), search across all categories shows it once. Rows of a
//! database from the same source file stay separate. Runs with the real catalog descriptions
//! over a directory image.

#![allow(clippy::unwrap_used)]

use axum::body::Body;
use axum::http::{Request, StatusCode};
use flown6_catalog::{Catalog, Loaded, parse_yaml};
use flown6_view::ViewOptions;
use serde_json::Value;
use std::path::Path;
use tower::ServiceExt;

const MEDIA: &str = include_str!("../../../catalog/descriptions/windows/filesystem/media.yaml");
const TIMESTAMPS: &str =
    include_str!("../../../catalog/descriptions/windows/filesystem/timestamps.yaml");
const RECYCLE: &str = include_str!(
    "../../../catalog/descriptions/windows/Microsoft.Windows.RecycleBin/deleted_content.yaml"
);
const KITE: &[u8] =
    include_bytes!("../../../catalog/fixtures/filesystem/seed/Users/quorvin/Pictures/kite.png");

/// Several rows from one database (not a file description).
const NOTES: &str = r#"
schema: 1
id: windows/com.example.notes/notes
version: 1
app: { package: com.example.notes, versions: [] }
platform: windows
category: notes
source: { kind: sqlite, path_glob: "Users/u/AppData/notes.db", query: "SELECT id, title FROM notes" }
fields:
  id: { from: id, type: string, key: true }
  title: { from: title, type: string }
fixtures: [fixtures/x/a.db]
ground_truth: [truth/x/t.jsonl]
"#;

const SID: &str = "S-1-5-21-1000000001-1000000002-1000000003-1001";

fn build_image(root: &Path) {
    let bin = root.join("$Recycle.Bin").join(SID);
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("$R7OS9D.png"), KITE).unwrap();
    let pics = root.join("Users/u/Pictures");
    std::fs::create_dir_all(&pics).unwrap();
    // Different content than in the trash: a file of its own, a hash of its own.
    let mut other = KITE.to_vec();
    other.extend_from_slice(b"anders");
    std::fs::write(pics.join("drachen.png"), other).unwrap();
    let app = root.join("Users/u/AppData");
    std::fs::create_dir_all(&app).unwrap();
    let c = rusqlite::Connection::open(app.join("notes.db")).unwrap();
    c.execute_batch(
        "CREATE TABLE notes(id TEXT, title TEXT);
         INSERT INTO notes VALUES ('1', 'Notizblock eins'), ('2', 'Notizblock zwei');",
    )
    .unwrap();
}

fn catalog(dir: &Path) -> Catalog {
    Catalog {
        root: dir.join("catalog"),
        skipped: Vec::new(),
        descriptions: [MEDIA, TIMESTAMPS, RECYCLE, NOTES]
            .iter()
            .map(|y| Loaded {
                desc: parse_yaml(y).unwrap(),
                sha256: "0".repeat(64),
                yaml: (*y).into(),
                file: dir.join("x.yaml"),
            })
            .collect(),
    }
}

async fn get(r: &axum::Router, uri: &str) -> Value {
    let resp = r
        .clone()
        .oneshot(Request::get(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    assert_eq!(status, StatusCode::OK, "{uri}: {v}");
    v
}

fn descs(v: &Value) -> Vec<String> {
    let mut d: Vec<String> = v["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["descriptionId"].as_str().unwrap().to_string())
        .collect();
    d.sort();
    d
}

#[tokio::test]
async fn search_shows_each_file_once() {
    let dir = tempfile::tempdir().unwrap();
    let img = dir.path().join("img");
    build_image(&img);
    let out = dir.path().join("fall/case.db");
    let image = flown6_image::open_image(&img).unwrap();
    let opts = flown6_engine::RunOptions {
        created_at: Some("2026-11-11T00:00:00Z".into()),
        threads: 1,
        ..Default::default()
    };
    flown6_engine::run(
        &catalog(dir.path()),
        image.as_ref(),
        &out,
        &opts,
        &mut |_| {},
    )
    .unwrap();
    let r = flown6_view::router(flown6_view::prepare(&ViewOptions::new(&out)).unwrap());

    // Without merging: the same file as media item, in the trash and with timestamps.
    let all = get(&r, "/api/artifacts?q=R7OS9D&limit=50").await;
    assert_eq!(
        descs(&all),
        [
            "windows/Microsoft.Windows.RecycleBin/deleted_content",
            "windows/filesystem/media",
            "windows/filesystem/timestamps"
        ],
        "{all}"
    );
    // Each file once: the trash view (app-specific) stays; the counter matches.
    let one = get(&r, "/api/artifacts?q=R7OS9D&fileOnce=1&limit=50").await;
    assert_eq!(
        descs(&one),
        ["windows/Microsoft.Windows.RecycleBin/deleted_content"],
        "{one}"
    );
    assert_eq!(one["total"], 1);
    // Outside the trash: the media item before the timestamps.
    let kite = get(&r, "/api/artifacts?q=drachen&fileOnce=1&limit=50").await;
    assert_eq!(descs(&kite), ["windows/filesystem/media"], "{kite}");
    // With a scope (category) it has no effect: "Media" keeps showing the image in the trash.
    let media = get(
        &r,
        "/api/artifacts?q=R7OS9D&category=media&fileOnce=1&limit=50",
    )
    .await;
    assert_eq!(descs(&media), ["windows/filesystem/media"], "{media}");
    // If only a lower-ranked view matches the filter, it stays: `atime` only has "Timestamps".
    let at = get(
        &r,
        "/api/artifacts?q=R7OS9D&fileOnce=1&f.d.atime=%400..99999999999999&limit=50",
    )
    .await;
    assert_eq!(descs(&at), ["windows/filesystem/timestamps"], "{at}");
    // Rows of a database are not file views: both notes stay.
    let notes = get(&r, "/api/artifacts?q=Notizblock&fileOnce=1&limit=50").await;
    assert_eq!(notes["total"], 2, "{notes}");
    // The navigation still counts every view per category.
    let tree = get(&r, "/api/tree?q=R7OS9D&fileOnce=1").await;
    assert_eq!(tree["items"].as_array().unwrap().len(), 3, "{tree}");
}

/// Precomputed "Each file once" (`file_once`) returns the same as the live query, with and
/// without "Merge duplicates", also on later pages and in counters.
#[tokio::test]
async fn precomputed_file_once_matches_live() {
    let dir = tempfile::tempdir().unwrap();
    let img = dir.path().join("img");
    build_image(&img);
    let out = dir.path().join("fall/case.db");
    let image = flown6_image::open_image(&img).unwrap();
    let opts = flown6_engine::RunOptions {
        created_at: Some("2026-11-11T00:00:00Z".into()),
        threads: 1,
        ..Default::default()
    };
    flown6_engine::run(
        &catalog(dir.path()),
        image.as_ref(),
        &out,
        &opts,
        &mut |_| {},
    )
    .unwrap();
    let hidden: i64 = rusqlite::Connection::open(&out)
        .unwrap()
        .query_row("SELECT count(*) FROM file_once", [], |r| r.get(0))
        .unwrap();
    assert!(hidden > 0, "file_once leer");
    let pre = flown6_view::router(flown6_view::prepare(&ViewOptions::new(&out)).unwrap());
    let mut live_opts = ViewOptions::new(&out);
    live_opts.live = true;
    let live = flown6_view::router(flown6_view::prepare(&live_opts).unwrap());
    // Pages of the default order via the day counters minus the folded records, from the
    // first page on (otherwise only deep pages of large lists).
    flown6_view::api::set_day_seek_min_offset(0);
    for uri in [
        "/api/artifacts?fileOnce=1&dedupe=1&limit=2&offset=1",
        "/api/artifacts?fileOnce=1&dedupe=1&limit=3&offset=4",
        "/api/artifacts?fileOnce=1&limit=2&offset=3",
        "/api/artifacts?fileOnce=1&limit=50&offset=1",
        "/api/artifacts?fileOnce=1&limit=50",
        "/api/artifacts?fileOnce=1&dedupe=1&limit=50",
        "/api/artifacts?fileOnce=1&dedupe=1&limit=3&offset=2",
        "/api/artifacts?fileOnce=1&sort=ts.asc&limit=50",
        // Sort by type or path: ID runs minus the folded records (fast path) = the live order.
        "/api/artifacts?fileOnce=1&dedupe=1&sort=description.asc&limit=50",
        "/api/artifacts?fileOnce=1&dedupe=1&sort=description.desc&limit=3&offset=2",
        "/api/artifacts?fileOnce=1&sort=path.asc&limit=50",
        "/api/artifacts?fileOnce=1&dedupe=1&sort=path.desc&limit=4&offset=1",
        "/api/artifacts/histogram?fileOnce=1&dedupe=1&buckets=12",
        "/api/timeline/events?fileOnce=1&dedupe=1&limit=50",
    ] {
        // Image stacks only exist with derived structures: rows and counters are compared.
        let strip = |v: Value| -> Value {
            match v.get("rows").and_then(Value::as_array) {
                Some(rows) => serde_json::json!({
                    "total": v["total"],
                    "hasMore": v["hasMore"],
                    "ids": rows.iter().map(|r| r["id"].clone()).collect::<Vec<_>>(),
                }),
                None => v,
            }
        };
        let a = strip(get(&pre, uri).await);
        let b = strip(get(&live, uri).await);
        assert_eq!(a, b, "{uri}");
    }
    flown6_view::api::set_day_seek_min_offset(8192);
    // With the folder filter (ADR 0069): it holds for all views of a file alike, so the
    // precomputed table stays valid; also with split queries restricted to the folder's IDs.
    let ids = |v: &Value| -> Vec<i64> {
        let mut x: Vec<i64> = v["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_i64().unwrap())
            .collect();
        x.sort_unstable();
        x
    };
    let mut hid_some = false;
    for split in [false, true] {
        flown6_view::api::set_scan_min_rows(if split { 0 } else { i64::MAX });
        for folder in ["%24Recycle.Bin", "Users%2Fu", "Users%2Fu%2FPictures"] {
            for mode in ["include", "exclude"] {
                let f = format!("folders=%5B%22{folder}%22%5D&foldersMode={mode}");
                for once in ["fileOnce=1", "fileOnce=1&dedupe=1"] {
                    let uri = format!("/api/artifacts?{f}&{once}&limit=500");
                    let a = get(&pre, &uri).await;
                    let b = get(&live, &uri).await;
                    assert_eq!(
                        (&a["total"], ids(&a)),
                        (&b["total"], ids(&b)),
                        "split={split} {uri}"
                    );
                    assert_eq!(a["total"].as_i64().unwrap(), ids(&a).len() as i64, "{uri}");
                    // = the folder applied to the result without it.
                    let plain = ids(&get(&pre, &format!("/api/artifacts?{f}&limit=500")).await);
                    let all = ids(&get(&pre, &format!("/api/artifacts?{once}&limit=500")).await);
                    let want: Vec<i64> = all.into_iter().filter(|i| plain.contains(i)).collect();
                    hid_some |= want.len() < plain.len();
                    assert_eq!(ids(&a), want, "split={split} {uri}");
                }
            }
        }
    }
    flown6_view::api::set_scan_min_rows(150_000);
    assert!(hid_some, "the folders hide views of the same file");
}

/// A case index of two exhibits: histogram and the default list of one exhibit with "each file
/// once" (counters per exhibit, the folded records of its ID range taken off) equal the live
/// computation; deep pages of the whole index via the day counters too.
#[tokio::test]
async fn file_once_of_one_exhibit_matches_live() {
    let dir = tempfile::tempdir().unwrap();
    let img = dir.path().join("img");
    build_image(&img);
    let image = flown6_image::open_image(&img).unwrap();
    let opts = flown6_engine::RunOptions {
        created_at: Some("2026-11-11T00:00:00Z".into()),
        threads: 1,
        ..Default::default()
    };
    let mut cases = vec![];
    for name in ["a", "b"] {
        let out = dir.path().join(format!("{name}/case.db"));
        flown6_engine::run(
            &catalog(dir.path()),
            image.as_ref(),
            &out,
            &opts,
            &mut |_| {},
        )
        .unwrap();
        cases.push(out);
    }
    let mut f = flown6_case::fall::Fall::create(&dir.path().join("fall"), "Fall", None).unwrap();
    for (id, case) in ["A1", "A2"].iter().zip(&cases) {
        f.add_exhibit(id, id, case, None, "test").unwrap();
    }
    let pre = flown6_view::router(flown6_view::prepare(&ViewOptions::new(f.dir.clone())).unwrap());
    let hidden: i64 = rusqlite::Connection::open(f.index_path())
        .unwrap()
        .query_row(
            "SELECT count(*) FROM file_once WHERE t IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(hidden > 0, "file_once without times");
    let mut live_opts = ViewOptions::new(f.dir.clone());
    live_opts.live = true;
    let live = flown6_view::router(flown6_view::prepare(&live_opts).unwrap());
    flown6_view::api::set_day_seek_min_offset(0);
    let mut uris = vec![];
    for p in ["sources=A1&", "sources=A2&", ""] {
        for once in ["fileOnce=1", "fileOnce=1&dedupe=1", "dedupe=1"] {
            uris.push(format!("/api/artifacts/histogram?{p}{once}&buckets=12"));
            uris.push(format!("/api/artifacts/histogram?{p}{once}"));
            uris.push(format!("/api/artifacts?{p}{once}&limit=3&offset=2"));
            uris.push(format!("/api/artifacts?{p}{once}&limit=50"));
        }
    }
    for uri in &uris {
        let strip = |v: Value| -> Value {
            match v.get("rows").and_then(Value::as_array) {
                Some(rows) => serde_json::json!({
                    "total": v["total"],
                    "hasMore": v["hasMore"],
                    "ids": rows.iter().map(|r| r["id"].clone()).collect::<Vec<_>>(),
                }),
                None => v,
            }
        };
        let a = strip(get(&pre, uri).await);
        let b = strip(get(&live, uri).await);
        assert_eq!(a, b, "{uri}");
    }
    flown6_view::api::set_day_seek_min_offset(8192);
}

/// With further filters the total and the histogram count what the list shows, and a file whose
/// better-ranked view is folded away by "Merge duplicates" within the filter shows once.
#[tokio::test]
async fn file_once_counts_with_filters_equal_the_list() {
    let dir = tempfile::tempdir().unwrap();
    let img = dir.path().join("img");
    build_image(&img);
    // The file of the trash once more: a duplicate group across the folders.
    std::fs::write(img.join("Users/u/Pictures/kite.png"), KITE).unwrap();
    let out = dir.path().join("fall/case.db");
    let image = flown6_image::open_image(&img).unwrap();
    let opts = flown6_engine::RunOptions {
        created_at: Some("2026-11-11T00:00:00Z".into()),
        threads: 1,
        ..Default::default()
    };
    flown6_engine::run(
        &catalog(dir.path()),
        image.as_ref(),
        &out,
        &opts,
        &mut |_| {},
    )
    .unwrap();
    let r = flown6_view::router(flown6_view::prepare(&ViewOptions::new(&out)).unwrap());
    let mut hid = false;
    for filter in [
        "deleted=hide",
        "deleted=only",
        "sources=x",
        "f.ts=%400..99999999999999",
        "f.path=Users",
        "f.path=png",
        "q=png",
        "q=kite",
        "f.d.atime=%400..99999999999999",
    ] {
        let plain = get(&r, &format!("/api/artifacts?{filter}&limit=100")).await;
        for once in ["fileOnce=1", "fileOnce=1&dedupe=1"] {
            let uri = format!("/api/artifacts?{filter}&{once}&limit=100");
            let v = get(&r, &uri).await;
            let rows = v["rows"].as_array().unwrap();
            assert_eq!(v["total"], rows.len(), "{uri}");
            hid |= rows.len() < plain["rows"].as_array().unwrap().len();
            let files: std::collections::BTreeSet<&str> = rows
                .iter()
                .filter(|r| r["descriptionId"] != "windows/com.example.notes/notes")
                .map(|r| r["path"].as_str().unwrap())
                .collect();
            let shown = rows
                .iter()
                .filter(|r| r["descriptionId"] != "windows/com.example.notes/notes")
                .count();
            assert_eq!(shown, files.len(), "a file twice: {uri} {v}");
            let timed = rows.iter().filter(|r| !r["ts"].is_null()).count() as i64;
            let h = get(
                &r,
                &format!("/api/artifacts/histogram?{filter}&{once}&buckets=8"),
            )
            .await;
            let sum: i64 = h["counts"]
                .as_array()
                .unwrap()
                .iter()
                .map(|n| n.as_i64().unwrap())
                .sum();
            assert_eq!(sum, timed, "{uri} {h}");
        }
    }
    assert!(hid, "the filters hide views of the same file");
}
