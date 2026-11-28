//! Acceptance test 7 of the canonical data layer (Q1, ADR 0012): a tag on a record survives a
//! rerun into the same folder, even if the row IDs shift (different catalog, different thread
//! count). Plus raw time values and the kind of media match.

#![allow(clippy::unwrap_used)]

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use flown6_catalog::{Catalog, Loaded, parse_yaml};
use flown6_view::ViewOptions;
use serde_json::{Value, json};
use std::path::Path;
use tower::ServiceExt;

const NOTES: &str = r#"
schema: 1
id: android/com.example.notes/notes
version: 1
app: { package: com.example.notes, versions: [] }
platform: android
category: notes
source: { kind: sqlite, path_glob: "data/data/com.example.notes/databases/*.db", query: "SELECT id, ts, title, pic FROM notes" }
fields:
  id: { from: id, type: string, key: true }
  created: { from: ts, type: datetime, format: unix_ms, tz: utc }
  title: { from: title, type: string }
  pic: { from: pic, type: media_ref, nullable: true }
fixtures: [fixtures/x/a.db]
ground_truth: [truth/x/t.jsonl]
"#;

/// Runs before `NOTES` in the second run and pushes its row IDs back.
const FIRST: &str = r#"
schema: 1
id: android/com.example.aaa/first
version: 1
app: { package: com.example.aaa, versions: [] }
platform: android
category: notes
source: { kind: sqlite, path_glob: "data/data/com.example.notes/databases/*.db", query: "SELECT id, ts FROM notes" }
fields:
  id: { from: id, type: string, key: true }
  created: { from: ts, type: datetime, format: unix_ms, tz: utc }
fixtures: [fixtures/x/a.db]
ground_truth: [truth/x/t.jsonl]
"#;

fn build_image(root: &Path) {
    for (dir, name, body) in [
        ("sdcard/DCIM/a", "pic1.bin", "eins"),
        ("sdcard/Pictures", "pic1.bin", "eins-kopie"),
        ("data/data/com.example.notes/files", "pic2.bin", "zwei"),
    ] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
        std::fs::write(root.join(dir).join(name), body).unwrap();
    }
    let dbs = root.join("data/data/com.example.notes/databases");
    std::fs::create_dir_all(&dbs).unwrap();
    for f in 1..=2 {
        let conn = rusqlite::Connection::open(dbs.join(format!("n{f}.db"))).unwrap();
        conn.execute_batch("CREATE TABLE notes(id TEXT, ts INTEGER, title TEXT, pic TEXT)")
            .unwrap();
        for r in 0..6i64 {
            let pic = match r % 3 {
                0 => Some("/sdcard/DCIM/a/pic1.bin"),
                1 => Some("pic1.bin"),
                _ => Some("files/pic2.bin"),
            };
            conn.execute(
                "INSERT INTO notes VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![
                    format!("n{f}-{r}"),
                    1_700_000_000_123i64 + r,
                    format!("Notiz {r}"),
                    pic
                ],
            )
            .unwrap();
        }
    }
}

fn catalog(dir: &Path, yamls: &[&str]) -> Catalog {
    Catalog {
        root: dir.join("catalog"),
        skipped: Vec::new(),
        descriptions: yamls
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

fn run(img: &Path, cat: &Catalog, out: &Path, threads: usize) {
    let image = flown6_image::open_image(img).unwrap();
    let opts = flown6_engine::RunOptions {
        created_at: Some("2026-11-04T00:00:00Z".into()),
        threads,
        ..Default::default()
    };
    flown6_engine::run(cat, image.as_ref(), out, &opts, &mut |_| {}).unwrap();
}

async fn send(r: &axum::Router, req: Request<Body>) -> (StatusCode, Value) {
    let resp = r.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

async fn get(r: &axum::Router, uri: &str) -> Value {
    let (s, v) = send(r, Request::get(uri).body(Body::empty()).unwrap()).await;
    assert_eq!(s, StatusCode::OK, "{uri}: {v}");
    v
}

async fn post(r: &axum::Router, uri: &str, body: Value) -> (StatusCode, Value) {
    let req = Request::post(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    send(r, req).await
}

fn by_source_id<'a>(rows: &'a Value, id: &str) -> &'a Value {
    rows["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["data"]["id"] == id)
        .unwrap()
}

#[tokio::test]
async fn tags_survive_a_rerun_with_shifted_row_ids() {
    let dir = tempfile::tempdir().unwrap();
    let img = dir.path().join("img");
    build_image(&img);
    let out = dir.path().join("fall/case.db");
    run(&img, &catalog(dir.path(), &[NOTES]), &out, 1);

    let (tag_id, key, old_id, legacy_key) = {
        let router = flown6_view::router(flown6_view::prepare(&ViewOptions::new(&out)).unwrap());
        let rows = get(
            &router,
            "/api/artifacts?description=android%2Fcom.example.notes%2Fnotes&limit=100",
        )
        .await;
        assert_eq!(rows["total"], 12);
        let a = by_source_id(&rows, "n1-3");
        let key = a["recordKey"].as_str().unwrap().to_string();
        assert_eq!(key.len(), 32);
        // Q2: raw value next to the converted ISO text, not in `data`.
        assert_eq!(a["timeRaw"], json!({ "created": 1_700_000_000_126i64 }));
        assert_eq!(a["data"]["created"], "2023-11-14T22:13:20.126Z");
        // Media match: exact, via an ancestor, via the file name (2 candidates).
        assert_eq!(a["media"][0]["match"], "exact");
        assert_eq!(a["media"][0]["candidates"], 1);
        let b = by_source_id(&rows, "n1-4");
        assert_eq!(b["media"][0]["match"], "name");
        assert_eq!(b["media"][0]["candidates"], 2);
        assert_eq!(b["media"][0]["path"], "sdcard/DCIM/a/pic1.bin");
        let c = by_source_id(&rows, "n2-5");
        assert_eq!(c["media"][0]["match"], "ancestor");

        let (s, tag) = post(&router, "/api/tags", json!({ "name": "relevant" })).await;
        assert_eq!(s, StatusCode::OK, "{tag}");
        let tag_id = tag["id"].as_i64().unwrap();
        let (s, _) = post(
            &router,
            "/api/tags",
            json!({ "targets": [format!("r:{key}")], "tagId": tag_id, "on": true }),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let (s, _) = post(
            &router,
            "/api/notes",
            json!({ "target": format!("r:{key}"), "text": "prüfen", "tagId": tag_id }),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        // A sidecar from an older version: target via the row number.
        let legacy = by_source_id(&rows, "n2-1");
        let sidecar = flown6_case::store::default_notes(&out);
        rusqlite::Connection::open(&sidecar)
            .unwrap()
            .execute(
                "INSERT INTO tag_links(target, artifact_id, tag_id, author, created_at) VALUES (?1, ?2, ?3, 'x', 0)",
                rusqlite::params![format!("a:{}", legacy["id"]), legacy["id"].as_i64(), tag_id],
            )
            .unwrap();
        (
            tag_id,
            key,
            a["id"].as_i64().unwrap(),
            legacy["recordKey"].as_str().unwrap().to_string(),
        )
    };

    // Rerun into the same folder: different catalog (one description before it), different thread count.
    run(&img, &catalog(dir.path(), &[FIRST, NOTES]), &out, 8);

    let state = flown6_view::prepare(&ViewOptions::new(&out)).unwrap();
    assert!(
        state.notes_warning().is_none(),
        "{:?}",
        state.notes_warning()
    );
    let router = flown6_view::router(state);
    let tagged = get(
        &router,
        &format!("/api/artifacts?tagMode=with&tags={tag_id}"),
    )
    .await;
    assert_eq!(tagged["total"], 2, "{tagged}");
    let a = by_source_id(&tagged, "n1-3");
    assert_eq!(a["descriptionId"], "android/com.example.notes/notes");
    assert_eq!(a["recordKey"], key.as_str());
    assert_ne!(
        a["id"].as_i64().unwrap(),
        old_id,
        "Zeilen-ID hat sich verschoben"
    );
    assert_eq!(a["tags"], json!([tag_id]));
    assert_eq!(a["comments"], 1);
    let b = by_source_id(&tagged, "n2-1");
    assert_eq!(b["recordKey"], legacy_key.as_str());
    let notes = get(&router, &format!("/api/notes?target=r:{key}")).await;
    assert_eq!(notes["notes"][0]["text"], "prüfen");
    // ADR 0046: the comment hangs on "relevant"; removing asks first (409), then both go.
    assert_eq!(notes["notes"][0]["tagName"], "relevant");
    let unset = json!({ "targets": [format!("r:{key}")], "tagId": tag_id, "on": false });
    let (s, body) = post(&router, "/api/tags", unset.clone()).await;
    assert_eq!(s, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        (
            body["code"].as_str(),
            body["targets"].as_i64(),
            body["comments"].as_i64()
        ),
        (Some("comments"), Some(1), Some(1))
    );
    let mut confirmed = unset;
    confirmed["deleteComments"] = json!(true);
    let (s, _) = post(&router, "/api/tags", confirmed).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let notes = get(&router, &format!("/api/notes?target=r:{key}")).await;
    assert_eq!(notes["notes"], json!([]));
}

#[tokio::test]
async fn row_targets_of_another_case_stay_unattached() {
    let dir = tempfile::tempdir().unwrap();
    let img = dir.path().join("img");
    build_image(&img);
    let out = dir.path().join("fall/case.db");
    run(&img, &catalog(dir.path(), &[NOTES]), &out, 1);
    // Sidecar that belongs to a different case file, with a target via the row number.
    let sidecar = flown6_case::store::default_notes(&out);
    {
        let n = flown6_case::notes::Notes::open(&sidecar, &"f".repeat(64)).unwrap();
        n.create_tag("alt", "#111111", "x").unwrap();
    }
    rusqlite::Connection::open(&sidecar)
        .unwrap()
        .execute(
            "INSERT INTO tag_links(target, artifact_id, tag_id, author, created_at) VALUES ('a:1', 1, 1, 'x', 0)",
            [],
        )
        .unwrap();
    let state = flown6_view::prepare(&ViewOptions::new(&out)).unwrap();
    let warning = state.notes_warning().unwrap();
    assert!(warning.contains("different case file"), "{warning}");
    assert!(warning.contains("row numbers"), "{warning}");
    let router = flown6_view::router(state);
    let tagged = get(&router, "/api/artifacts?tagMode=any").await;
    assert_eq!(tagged["total"], 0, "not guessed");
    let left: String = rusqlite::Connection::open(&sidecar)
        .unwrap()
        .query_row("SELECT target FROM tag_links", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, "a:1");
}
