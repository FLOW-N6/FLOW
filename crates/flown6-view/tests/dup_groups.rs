//! Duplicate groups (ADR 0072): files with the same content (hash) are one row, the copies
//! open below it; the representative is the best-ranked record that matches the filters. Chat
//! messages are only duplicates with identical content (same conversation, sender, time, text).

#![allow(clippy::unwrap_used)]

use axum::body::Body;
use axum::http::{Request, StatusCode};
use flown6_catalog::{Catalog, Loaded, parse_yaml};
use flown6_view::ViewOptions;
use serde_json::Value;
use std::path::Path;
use std::time::{Duration, SystemTime};
use tower::ServiceExt;

const MEDIA: &str = include_str!("../../../catalog/descriptions/windows/filesystem/media.yaml");
const KITE: &[u8] =
    include_bytes!("../../../catalog/fixtures/filesystem/seed/Users/quorvin/Pictures/kite.png");

const CHAT: &str = r#"
schema: 1
id: windows/com.example.chat/messages
version: 1
app: { package: com.example.chat, versions: [] }
platform: windows
category: messaging
source: { kind: sqlite, path_glob: "Users/u/AppData/chat.db", query: "SELECT thread, sender, body, ts FROM msgs" }
fields:
  thread: { from: thread, type: string }
  sender: { from: sender, type: string }
  body: { from: body, type: string }
  ts: { from: ts, type: datetime, format: unix_s, tz: utc }
views:
  chat: { thread: thread, sender: sender, body: body, time: ts }
fixtures: [fixtures/x/a.db]
ground_truth: [truth/x/t.jsonl]
"#;

const MEDIA_ID: &str = "windows/filesystem/media";
const CHAT_ID: &str = "windows/com.example.chat/messages";

fn put(root: &Path, rel: &str, bytes: &[u8], age_days: u64) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, bytes).unwrap();
    let f = std::fs::File::options().write(true).open(&p).unwrap();
    f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 - age_days * 86_400))
        .unwrap();
}

fn build_image(root: &Path) {
    // The same picture three times: the oldest regular file is the representative, the copy in
    // a temporary folder comes last although it is the oldest.
    put(root, "Users/u/Pictures/kite.png", KITE, 10);
    put(root, "Users/u/Downloads/kite.png", KITE, 5);
    put(root, "Users/u/AppData/Local/Temp/kite.png", KITE, 30);
    let app = root.join("Users/u/AppData");
    let c = rusqlite::Connection::open(app.join("chat.db")).unwrap();
    // Two identical messages (e.g. main file and a copy), one with the same text at another time.
    c.execute_batch(
        "CREATE TABLE msgs(thread TEXT, sender TEXT, body TEXT, ts INTEGER);
         INSERT INTO msgs VALUES ('t1', 'Ada', 'Hallo', 1700000000), ('t1', 'Ada', 'Hallo', 1700000000),
                                 ('t1', 'Ada', 'Hallo', 1700000060);",
    )
    .unwrap();
}

fn catalog(dir: &Path) -> Catalog {
    Catalog {
        root: dir.join("catalog"),
        skipped: Vec::new(),
        descriptions: [MEDIA, CHAT]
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

async fn post(r: &axum::Router, uri: &str, body: Value) -> StatusCode {
    let req = Request::post(uri)
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    r.clone().oneshot(req).await.unwrap().status()
}

async fn text(r: &axum::Router, uri: &str) -> String {
    let resp = r
        .clone()
        .oneshot(Request::get(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "{uri}");
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    String::from_utf8(body.to_vec()).unwrap()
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

fn paths(v: &Value) -> Vec<String> {
    v["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["path"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn files_by_hash_messages_by_content() {
    let dir = tempfile::tempdir().unwrap();
    let img = dir.path().join("img");
    build_image(&img);
    let out = dir.path().join("fall/case.db");
    let image = flown6_image::open_image(&img).unwrap();
    let opts = flown6_engine::RunOptions {
        created_at: Some("2026-11-17T00:00:00Z".into()),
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

    // Files: one row, the regular file with the earliest time; two further copies.
    let all = get(
        &r,
        &format!("/api/artifacts?description={MEDIA_ID}&limit=50"),
    )
    .await;
    assert_eq!(all["total"], 3, "{all}");
    let one = get(
        &r,
        &format!("/api/artifacts?description={MEDIA_ID}&dedupe=1&limit=50"),
    )
    .await;
    assert_eq!(paths(&one), ["Users/u/Pictures/kite.png"], "{one}");
    assert_eq!(one["total"], 1);
    assert_eq!(one["rows"][0]["duplicateCount"], 2);
    // The status line learns how many records the folding hides.
    let folded = get(
        &r,
        &format!("/api/artifacts/folded?description={MEDIA_ID}&dedupe=1&limit=50"),
    )
    .await;
    assert_eq!(folded["folded"], 2, "{folded}");
    assert_eq!(folded["total"], 3, "{folded}");
    let unfolded = get(&r, &format!("/api/artifacts/folded?description={MEDIA_ID}")).await;
    assert_eq!(unfolded["folded"], 0, "{unfolded}");
    let filtered = get(
        &r,
        &format!("/api/artifacts/folded?description={MEDIA_ID}&dedupe=1&f.path=Downloads"),
    )
    .await;
    assert_eq!(filtered["folded"], 0, "{filtered}");
    // The tree counts the merged view.
    let tree = get(&r, "/api/tree?dedupe=1").await;
    let n = tree["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["descriptionId"] == MEDIA_ID)
        .map(|i| i["count"].clone());
    assert_eq!(n, Some(Value::from(1)), "{tree}");
    // Opening the group: the other copies in the order of the group (temporary folder last).
    let id = one["rows"][0]["id"].as_i64().unwrap();
    let dups = get(&r, &format!("/api/artifacts/{id}/duplicates")).await;
    assert_eq!(
        paths(&dups),
        [
            "Users/u/Downloads/kite.png",
            "Users/u/AppData/Local/Temp/kite.png"
        ],
        "{dups}"
    );
    // A filter that only a copy satisfies: that copy represents the group.
    let dl = get(
        &r,
        &format!("/api/artifacts?description={MEDIA_ID}&dedupe=1&f.path=Downloads&limit=50"),
    )
    .await;
    assert_eq!(paths(&dl), ["Users/u/Downloads/kite.png"], "{dl}");
    let tmp = get(
        &r,
        &format!("/api/artifacts?description={MEDIA_ID}&dedupe=1&q=kite&limit=50"),
    )
    .await;
    assert_eq!(paths(&tmp), ["Users/u/Pictures/kite.png"], "{tmp}");

    // CSV: the column "duplicates" counts the further records of the group.
    let csv = text(
        &r,
        &format!("/api/artifacts/export.csv?description={MEDIA_ID}&dedupe=1&columns=duplicates,path&labels=D%1FP"),
    )
    .await;
    assert!(csv.contains("2;Users/u/Pictures/kite.png"), "{csv}");

    // A tag on the merged row with `duplicates: true` reaches the whole group.
    let key = one["rows"][0]["recordKey"].as_str().unwrap();
    assert_eq!(
        post(
            &r,
            "/api/tags",
            serde_json::json!({ "name": "Relevant", "color": "#ef4444" })
        )
        .await,
        StatusCode::OK
    );
    let tag = get(&r, "/api/tags").await["tags"][0]["id"]
        .as_i64()
        .unwrap();
    let st = post(
        &r,
        "/api/tags",
        serde_json::json!({ "targets": [format!("r:{key}")], "tagId": tag, "on": true, "duplicates": true }),
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let tagged = get(
        &r,
        &format!("/api/artifacts?description={MEDIA_ID}&limit=50"),
    )
    .await;
    let n = tagged["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|x| {
            x["tags"]
                .as_array()
                .is_some_and(|t| t.contains(&Value::from(tag)))
        })
        .count();
    assert_eq!(n, 3, "{tagged}");

    // Chat messages: only the identical pair is merged, the same text at another time stays.
    let chat = get(
        &r,
        &format!("/api/artifacts?description={CHAT_ID}&dedupe=1&limit=50"),
    )
    .await;
    assert_eq!(chat["total"], 2, "{chat}");
    let counts: Vec<Value> = chat["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["duplicateCount"].clone())
        .collect();
    assert!(
        counts.contains(&Value::from(1)) && counts.contains(&Value::Null),
        "{chat}"
    );

    // Timeline: copies of a file have their own times and stay; identical messages merge.
    let tl = |q: &'static str| {
        let r = r.clone();
        async move { get(&r, &format!("/api/timeline/events?{q}&limit=1")).await["total"].clone() }
    };
    let (with, without) = (
        tl("dedupe=1").await.as_i64().unwrap(),
        tl("x=1").await.as_i64().unwrap(),
    );
    assert_eq!(
        without - with,
        1,
        "only the identical message is merged in the timeline"
    );
}

/// Older case files (schema 8/9) without `dup_groups`: the duplicates of a record come from the
/// precomputed `duplicates` (per description and identical content), with shortcuts for
/// descriptions without duplicates and for representatives; the result stays the same.
#[tokio::test]
async fn duplicates_of_older_case_files() {
    let dir = tempfile::tempdir().unwrap();
    let img = dir.path().join("img");
    build_image(&img);
    let out = dir.path().join("fall/case.db");
    let image = flown6_image::open_image(&img).unwrap();
    let opts = flown6_engine::RunOptions {
        created_at: Some("2026-11-17T00:00:00Z".into()),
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
    {
        let c = rusqlite::Connection::open(&out).unwrap();
        c.execute_batch(
            "DROP TABLE dup_groups; DELETE FROM duplicates;
             INSERT INTO duplicates(artifact_id) SELECT id FROM artifacts EXCEPT
               SELECT min(id) FROM artifacts GROUP BY description_id, data;
             UPDATE description_stats SET duplicates = (SELECT count(*) FROM duplicates u
               JOIN artifacts a ON a.id = u.artifact_id WHERE a.description_id = description_stats.description_id);
             UPDATE meta SET value = '9' WHERE key = 'schema_version';",
        )
        .unwrap();
    }
    let r = flown6_view::router(flown6_view::prepare(&ViewOptions::new(&out)).unwrap());
    let rows = |v: &Value| -> Vec<i64> {
        v["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_i64().unwrap())
            .collect()
    };
    let msgs = get(
        &r,
        &format!("/api/artifacts?description={CHAT_ID}&sort=id.asc&limit=50"),
    )
    .await;
    let ids = rows(&msgs);
    assert_eq!(ids.len(), 3, "{msgs}");
    // The two identical messages point at each other, the third has none.
    let (a, b, c) = (ids[0], ids[1], ids[2]);
    let dups = |id: i64| {
        let r = r.clone();
        async move { rows(&get(&r, &format!("/api/artifacts/{id}/duplicates")).await) }
    };
    let pair: Vec<i64> = [a, b, c]
        .into_iter()
        .filter(|&x| {
            let d = msgs["rows"].as_array().unwrap();
            d.iter()
                .filter(|r| r["data"] == d.iter().find(|y| y["id"] == x).unwrap()["data"])
                .count()
                == 2
        })
        .collect();
    assert_eq!(pair.len(), 2, "{msgs}");
    assert_eq!(dups(pair[0]).await, vec![pair[1]]);
    assert_eq!(dups(pair[1]).await, vec![pair[0]]);
    let single = [a, b, c].into_iter().find(|x| !pair.contains(x)).unwrap();
    assert!(dups(single).await.is_empty());
    // Files at different paths have different content per description: no duplicates.
    let files = get(
        &r,
        &format!("/api/artifacts?description={MEDIA_ID}&limit=50"),
    )
    .await;
    for id in rows(&files) {
        assert!(dups(id).await.is_empty(), "{id}");
    }
    assert!(dups(999_999).await.is_empty());
}
