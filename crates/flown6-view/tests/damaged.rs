//! Hardening: the viewer opens damaged case files (truncated, missing tables, only
//! `.partial`, garbage in the data columns, absurd times, broken media store) in restricted
//! mode and answers every request without crashing.

#![allow(clippy::unwrap_used)]

mod support;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use flown6_view::ViewOptions;
use serde_json::Value;
use std::path::{Path, PathBuf};
use support::demo;
use tower::ServiceExt;

async fn get(r: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let resp = r
        .clone()
        .oneshot(Request::get(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let s = resp.status();
    let b = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

/// All reading views: none may fail with 5xx (except 503 = time budget) or crash the
/// router.
const VIEWS: &[&str] = &[
    "/api/meta",
    "/api/tree",
    "/api/artifacts",
    "/api/artifacts?sort=ts.desc",
    "/api/artifacts?sort=ts.asc&limit=5000",
    "/api/artifacts?q=nachricht",
    "/api/artifacts?from=-9223372036854775808&to=9223372036854775807",
    "/api/artifacts/histogram",
    "/api/artifacts/export.csv",
    "/api/artifacts/1",
    "/api/artifacts/999999999",
    "/api/threads",
    "/api/locations",
    "/api/timeline",
    "/api/timeline/events",
    "/api/timeline/lanes",
    "/api/tags",
    "/api/notes",
    "/api/bookmarks",
    "/api/activity",
    "/api/reports",
    "/api/files",
    "/media/..%2F..%2F..%2Fetc%2Fpasswd",
    "/media/0000000000000000000000000000000000000000000000000000000000000000",
    "/media/0000000000000000000000000000000000000000000000000000000000000000/thumb",
    "/media/0000000000000000000000000000000000000000000000000000000000000000/frame/-1",
];

async fn sweep(r: &axum::Router) -> Vec<(String, StatusCode)> {
    let mut bad = vec![];
    for v in VIEWS {
        let (s, body) = get(r, v).await;
        if s.is_server_error() && s != StatusCode::SERVICE_UNAVAILABLE {
            bad.push((format!("{v}: {body}"), s));
        }
    }
    bad
}

fn demo_case(dir: &Path) -> PathBuf {
    demo::build(&dir.join("case.db")).case
}

fn open(case: &Path) -> (flown6_view::AppRef, axum::Router) {
    let mut opts = ViewOptions::new(case);
    opts.author = Some("Prüferin".into());
    let st = flown6_view::prepare(&opts).unwrap();
    let r = flown6_view::router(st.clone());
    (st, r)
}

#[tokio::test]
async fn intact_case_is_healthy() {
    let dir = tempfile::tempdir().unwrap();
    let case = demo_case(dir.path());
    let (_st, r) = open(&case);
    let (_, m) = get(&r, "/api/meta").await;
    assert_eq!(m["caseHealth"]["degraded"], false, "{}", m["caseHealth"]);
    assert_eq!(m["caseHealth"]["message"], Value::Null);
    assert!(sweep(&r).await.is_empty());
}

#[tokio::test]
async fn truncated_case_opens_salvaged() {
    let dir = tempfile::tempdir().unwrap();
    let case = demo_case(dir.path());
    let len = std::fs::metadata(&case).unwrap().len();
    for frac in [35u64, 60, 85] {
        let q = dir.path().join(format!("cut{frac}.db"));
        std::fs::copy(&case, &q).unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&q)
            .unwrap()
            .set_len(len * frac / 100 / 4096 * 4096 + 100)
            .unwrap();
        let mut opts = ViewOptions::new(&q);
        opts.author = Some("x".into());
        let st = match flown6_view::prepare(&opts) {
            Ok(s) => s,
            // Nothing readable (schema destroyed): a clear message instead of a crash.
            Err(e) => {
                assert!(e.to_string().to_lowercase().contains("salvag"), "{e}");
                continue;
            }
        };
        let r = flown6_view::router(st);
        let (s, m) = get(&r, "/api/meta").await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(m["caseHealth"]["salvaged"], true, "{}", m["caseHealth"]);
        assert!(
            m["caseHealth"]["message"]
                .as_str()
                .unwrap()
                .to_lowercase()
                .contains("salvag")
        );
        let bad = sweep(&r).await;
        assert!(bad.is_empty(), "{frac}%: {bad:?}");
    }
}

/// Records whose source file row is lost stay visible, searchable and exportable; everywhere it is
/// said that their file is unknown, without a made-up size or hash (ADR 0065).
#[tokio::test]
async fn records_without_source_file_stay_and_say_so() {
    let dir = tempfile::tempdir().unwrap();
    let case = demo_case(dir.path());
    let (before, keys) = {
        let (_st, r) = open(&case);
        let (_, all) = get(&r, "/api/artifacts?limit=5000&sort=ts.asc").await;
        let keys: Vec<Value> = all["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x["recordKey"].clone())
            .collect();
        (all["total"].as_i64().unwrap(), keys)
    };
    {
        let c = rusqlite::Connection::open(&case).unwrap();
        // The dropped table makes the viewer salvage the file.
        c.execute_batch(
            "PRAGMA foreign_keys = OFF; DROP TABLE locations; DELETE FROM source_files;",
        )
        .unwrap();
    }
    let (_st, r) = open(&case);
    let (_, m) = get(&r, "/api/meta").await;
    assert_eq!(m["caseHealth"]["salvaged"], true);
    let kept = format!("Kept without source file: {before} records");
    let notes = m["caseHealth"]["notes"].to_string();
    assert!(notes.contains(&kept), "{notes}");

    let (_, all) = get(&r, "/api/artifacts?limit=5000&sort=ts.asc").await;
    assert_eq!(all["total"], before);
    let rows = all["rows"].as_array().unwrap();
    // The keys are the stored ones: annotations stay with their records.
    let now: Vec<Value> = rows.iter().map(|x| x["recordKey"].clone()).collect();
    assert_eq!(now, keys);
    for x in rows {
        let path = x["path"].as_str().unwrap();
        assert!(path.starts_with("[source file unknown]/"), "{path}");
        assert_eq!(x["sourceSha256"], "");
    }
    let (_, found) = get(&r, "/api/artifacts?q=Bergtour").await;
    assert!(found["total"].as_i64().unwrap() > 0, "{found}");

    let id = rows[0]["id"].as_i64().unwrap();
    let (s, d) = get(&r, &format!("/api/artifacts/{id}")).await;
    assert_eq!(s, StatusCode::OK, "{d}");
    assert_eq!(d["sourceFile"]["sha256"], "");
    assert_eq!(
        d["sourceFile"]["hashNote"],
        flown6_case::UNKNOWN_SOURCE_NOTE
    );
    assert_eq!(d["raw"]["available"], false);
    assert!(d["raw"]["reason"].as_str().unwrap().contains("unknown"));

    let (_, files) = get(&r, "/api/files?dir=%5Bsource%20file%20unknown%5D").await;
    let list = files["files"].as_array().unwrap();
    assert!(!list.is_empty(), "{files}");
    for f in list {
        assert_eq!(f["contentUnknown"], true, "{f}");
        assert_eq!(f["sha256"], Value::Null);
    }

    let bytes = |uri: String| {
        let r = r.clone();
        async move {
            let resp = r
                .oneshot(Request::get(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap()
        }
    };
    let csv = bytes("/api/artifacts/export.csv".into()).await;
    let csv = String::from_utf8_lossy(&csv);
    assert!(csv.contains("[source file unknown]/"), "{csv}");

    let post = |uri: &'static str, body: Value| {
        let r = r.clone();
        async move {
            let req = Request::post(uri)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            let resp = r.oneshot(req).await.unwrap();
            let s = resp.status();
            let b = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            assert!(s.is_success(), "{uri}: {s} {b:?}");
            serde_json::from_slice::<Value>(&b).unwrap_or(Value::Null)
        }
    };
    let tag = post("/api/tags", serde_json::json!({ "name": "relevant" })).await;
    let target = format!("a:{id}");
    post(
        "/api/tags",
        serde_json::json!({ "targets": [target], "tagId": tag["id"], "on": true }),
    )
    .await;
    let rep = post(
        "/api/reports",
        serde_json::json!({ "tagIds": [tag["id"]], "formats": ["pdf"], "provenance": true }),
    )
    .await;
    let pdf = bytes(format!("/api/reports/{}/file?format=pdf", rep["id"])).await;
    let text = support::pdf_text::pdf_text(&pdf);
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        text.contains("lost through damage to the case file"),
        "{text}"
    );
    assert!(!text.contains("not hashed"), "{text}");
}

#[tokio::test]
async fn missing_tables_are_added_empty() {
    let dir = tempfile::tempdir().unwrap();
    let case = demo_case(dir.path());
    {
        let c = rusqlite::Connection::open(&case).unwrap();
        c.execute_batch("PRAGMA foreign_keys = OFF; DROP TABLE locations; DROP TABLE threads; DROP TABLE media;")
            .unwrap();
    }
    let (_st, r) = open(&case);
    let (_, m) = get(&r, "/api/meta").await;
    assert_eq!(m["caseHealth"]["salvaged"], true);
    assert!(m["totals"]["artifacts"].as_i64().unwrap() > 0);
    let bad = sweep(&r).await;
    assert!(bad.is_empty(), "{bad:?}");
}

#[tokio::test]
async fn only_partial_file_present() {
    let dir = tempfile::tempdir().unwrap();
    let case = demo_case(dir.path());
    let partial = dir.path().join("case.db.partial");
    std::fs::rename(&case, &partial).unwrap();
    let (_st, r) = open(&case);
    let (_, m) = get(&r, "/api/meta").await;
    assert_eq!(m["caseHealth"]["degraded"], true);
    assert!(
        m["caseHealth"]["message"]
            .as_str()
            .unwrap()
            .contains(".partial")
    );
    assert!(sweep(&r).await.is_empty());
}

#[tokio::test]
async fn garbage_in_data_columns() {
    let dir = tempfile::tempdir().unwrap();
    let case = demo_case(dir.path());
    {
        let c = rusqlite::Connection::open(&case).unwrap();
        // No UTF-8, NUL bytes, broken JSON, wrong types, absurd times, huge text.
        c.execute_batch(
            "PRAGMA foreign_keys = OFF; UPDATE artifacts SET data = CAST(x'ff00fe7b22' AS TEXT) WHERE id % 7 = 0; \
             UPDATE artifacts SET data = '{\"a\":\"x' || char(0) || 'y\"' WHERE id % 7 = 1; \
             UPDATE artifacts SET data = 42, time_raw = '{kaputt' WHERE id % 7 = 2; \
             UPDATE artifacts SET data = x'00ff' WHERE id % 7 = 3; \
             UPDATE artifacts SET ts = 9223372036854775807 WHERE id % 5 = 0; \
             UPDATE artifacts SET ts = -9223372036854775808 WHERE id % 5 = 1; \
             UPDATE artifacts SET ts = 'gestern' WHERE id % 11 = 0; \
             UPDATE artifacts SET data = '{\"t\":\"' || hex(randomblob(3000000)) || '\"}' WHERE id = 4; \
             UPDATE artifacts SET source_ref = CAST(x'c3' AS TEXT) WHERE id % 3 = 0; \
             UPDATE meta SET value = CAST(x'ff' AS TEXT) WHERE key = 'image_kind'; \
             UPDATE meta SET value = '{nicht json' WHERE key = 'created_at'; \
             UPDATE source_files SET path = CAST(x'2e2e2fff' AS TEXT) || id;",
        )
        .unwrap();
        // The case file is otherwise unchanged; the probe at the start finds nothing.
    }
    let (_st, r) = open(&case);
    let bad = sweep(&r).await;
    assert!(bad.is_empty(), "{bad:?}");
    let (s, list) = get(&r, "/api/artifacts?limit=500").await;
    assert_eq!(s, StatusCode::OK, "{list}");
    for id in 1..30 {
        let (s, v) = get(&r, &format!("/api/artifacts/{id}")).await;
        assert!(
            s == StatusCode::OK || s == StatusCode::NOT_FOUND,
            "{id}: {s} {v}"
        );
    }
}

#[tokio::test]
async fn broken_media_store() {
    let dir = tempfile::tempdir().unwrap();
    let case = demo_case(dir.path());
    let store = flown6_case::store::default_store(&case);
    // Folder gone, instead a broken ZIP and an index of garbage.
    std::fs::remove_dir_all(&store).unwrap();
    std::fs::write(
        flown6_case::media_zip::zip_path(&store),
        b"PK\x03\x04garbage-garbage-garbage",
    )
    .unwrap();
    std::fs::write(
        flown6_case::media_zip::index_path(&store),
        vec![0xFFu8; 4096],
    )
    .unwrap();
    let (_st, r) = open(&case);
    let (_, list) = get(&r, "/api/artifacts?limit=500").await;
    let mut shas = vec![];
    for a in list["items"].as_array().cloned().unwrap_or_default() {
        for m in a["media"].as_array().cloned().unwrap_or_default() {
            if let Some(s) = m["sha256"].as_str() {
                shas.push(s.to_string());
            }
        }
    }
    for s in shas.iter().take(20) {
        for suffix in ["", "/thumb", "/frame/0", "/frame/999999"] {
            let (st, _) = get(&r, &format!("/media/{s}{suffix}")).await;
            assert!(!st.is_server_error(), "{s}{suffix}: {st}");
        }
    }
    assert!(sweep(&r).await.is_empty());
}

#[tokio::test]
async fn corruption_found_later_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let case = demo_case(dir.path());
    let (st, r) = open(&case);
    st.note_corruption("Test");
    let (_, m) = get(&r, "/api/meta").await;
    assert_eq!(m["caseHealth"]["degraded"], true);
    drop(r);
    drop(st);
    // The next open in the same process rescues immediately.
    let (_st, r) = open(&case);
    let (_, m) = get(&r, "/api/meta").await;
    assert_eq!(m["caseHealth"]["salvaged"], true, "{}", m["caseHealth"]);
    assert_eq!(m["totals"]["artifacts"], 109);
}
