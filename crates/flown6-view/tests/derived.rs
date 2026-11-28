//! Derived structures (schema 5, ADR 0013) against the live queries: for the same requests
//! three ways must return the same JSON:
//! - the case file with `threads`, `events`, `time_counts` … (normal case),
//! - the same case file with `ViewOptions::live` (everything computed live),
//! - a copy downgraded to schema 4 (old case files, without the new tables and indexes).

#![allow(clippy::unwrap_used)]

mod support;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use flown6_view::ViewOptions;
use serde_json::Value;
use std::path::Path;
use support::demo::{self, T0};
use tower::ServiceExt;

const CHAT: &str = "android/org.example.chat/messages";
const DAY: i64 = 86_400_000;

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

async fn post(r: &axum::Router, uri: &str, body: Value) -> Value {
    let resp = r
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&body).unwrap_or(Value::Null)
}

/// Downgrades a case file to schema 4: without derived tables, with the indexes of schema 4.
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

/// Further to schema 3: without `record_key`, `time_raw` and media match (ADR 0012), which the
/// viewer then computes via compatibility views.
fn downgrade_to_3(path: &Path) {
    downgrade(path);
    let c = rusqlite::Connection::open(path).unwrap();
    c.execute_batch(
        "DROP INDEX artifacts_record_key; ALTER TABLE artifacts DROP COLUMN record_key; ALTER TABLE artifacts DROP COLUMN time_raw; \
         ALTER TABLE artifact_media DROP COLUMN match_method; ALTER TABLE artifact_media DROP COLUMN match_candidates; \
         UPDATE meta SET value = '3' WHERE key = 'schema_version'; VACUUM;",
    )
    .unwrap();
}

fn uris() -> Vec<String> {
    let enc = |s: &str| {
        s.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    (b as char).to_string()
                }
                _ => format!("%{b:02X}"),
            })
            .collect::<String>()
    };
    let mut u: Vec<String> = vec![
        "/api/tree".into(),
        "/api/tree?dedupe=1".into(),
        "/api/tree?q=Nordtor".into(),
        "/api/tree?q=Nordtor&dedupe=1".into(),
        "/api/tree?q=nord&dedupe=1&group=communication".into(),
        format!("/api/tree?from={}&to={}", T0, T0 + DAY),
        // Time range only: from the time series, edges live (hours, days, remainders).
        format!(
            "/api/tree?from={}&to={}",
            T0 + 1_234_567,
            T0 + 3 * DAY + 999
        ),
        format!("/api/tree?from={}", T0 + 5_000),
        format!("/api/tree?to={}", T0 + 2 * DAY + 61_000),
        format!("/api/tree?from={}&deleted=exclude", T0 + 5_000),
        "/api/tree?tagMode=any".into(),
        "/api/tree?deleted=only".into(),
    ];
    let lists = [
        String::new(),
        "group=communication&limit=7&offset=3".into(),
        "q=nord".into(),
        format!("description={}", enc(CHAT)),
        "category=location".into(),
        format!("from={T0}&to={}", T0 + 7_200_000),
        format!("f.ts=@{T0}..{}", T0 + DAY),
        "errors=only".into(),
        "timed=1".into(),
        "hasMedia=1".into(),
        "hasMedia=1&dedupe=1".into(),
        "dedupe=1".into(),
        // The viewer's default folding (deep pages via the day counters).
        "dedupe=1&fileOnce=1".into(),
        "fileOnce=1".into(),
        "group=communication&dedupe=1".into(),
        "q=nord&dedupe=1".into(),
        "f.summary=Seil".into(),
        // Exact source file ("Show records from this file"): bounded by its jobs when derived.
        format!(
            "f.path={}",
            enc("=[\"data/data/org.example.chat/databases/chat.db\"]")
        ),
        format!(
            "f.path={}",
            enc(
                "=[\"data/data/org.example.chat/databases/chat.db\",\"data/data/org.example.maps/files/visits.json\"]"
            )
        ),
        format!("f.path={}", enc("=[\"databases/chat.db\"]")),
        "f.description=verlauf".into(),
        "tagMode=none".into(),
        "tagMode=any".into(),
        "tagMode=with&tags=1".into(),
        "tagMode=without&tags=1".into(),
        "commentMode=any".into(),
        "commentMode=none".into(),
        "bookmarked=only".into(),
        "deleted=only".into(),
        "deleted=exclude".into(),
        format!("thread={}", enc(&format!("{CHAT}|Bergtour Planung"))),
    ];
    let sorts = [
        "",
        "ts.asc",
        "ts.desc",
        "description.asc",
        "description.desc",
        "path.asc",
        "path.desc",
        "d.sender.asc",
        "summary.desc",
        "id.asc",
        "sha256.asc",
    ];
    for l in &lists {
        for s in sorts {
            let mut q = l.clone();
            if !s.is_empty() {
                q = format!("{q}&sort={s}");
            }
            u.push(format!("/api/artifacts?{q}"));
            u.push(format!("/api/artifacts?{q}&limit=9&offset=17"));
            u.push(format!(
                "/api/artifacts?{q}&limit=5&offset=40&includeTotal=false"
            ));
            // Pages running into and lying among the records without time.
            u.push(format!("/api/artifacts?{q}&limit=30&offset=55"));
            u.push(format!("/api/artifacts?{q}&limit=4&offset=80"));
        }
        u.push(format!("/api/artifacts/histogram?{l}"));
        u.push(format!("/api/artifacts/histogram?{l}&buckets=7"));
        u.push(format!("/api/locations?{l}"));
    }
    for ev in [
        String::new(),
        format!("description={}", enc(CHAT)),
        "group=locations".into(),
        "f.field=Ankunft".into(),
        "f.field=e".into(),
        format!("from={T0}&to={}", T0 + DAY),
        format!("f.ts=@{}..{}", T0 + 3_600_000, T0 + 2 * DAY),
        "q=nord".into(),
        "f.path=chat".into(),
        "tagMode=any".into(),
        "dedupe=1".into(),
        format!("dedupe=1&description={}", enc(CHAT)),
    ] {
        for s in [
            "",
            "ts.asc",
            "ts.desc",
            "field.asc",
            "field.desc",
            "description.asc",
            "path.desc",
        ] {
            let q = if s.is_empty() {
                ev.clone()
            } else {
                format!("{ev}&sort={s}")
            };
            u.push(format!("/api/timeline/events?{q}"));
            u.push(format!("/api/timeline/events?{q}&limit=11&offset=29"));
            u.push(format!(
                "/api/timeline/events?{q}&limit=4&offset=7&includeTotal=0"
            ));
        }
        for b in ["buckets=30", "buckets=24", "buckets=600", "buckets=10"] {
            u.push(format!("/api/timeline/lanes?{ev}&{b}"));
        }
        u.push(format!(
            "/api/timeline/lanes?{ev}&buckets=24&from={T0}&to={}",
            T0 + DAY
        ));
        u.push(format!(
            "/api/timeline/lanes?{ev}&buckets=37&from={}&to={}",
            T0 - 5 * DAY + 1234,
            T0 + 3 * DAY - 777
        ));
        for bucket in ["hour", "day"] {
            u.push(format!("/api/timeline?{ev}&bucket={bucket}"));
            u.push(format!(
                "/api/timeline?{ev}&bucket={bucket}&from={}&to={}",
                T0 + 1_800_000,
                T0 + 2 * DAY - 60_000
            ));
        }
    }
    for t in [
        String::new(),
        "q=Proviant".into(),
        "f.participants=Orla".into(),
        "f.participants=quill".into(),
        format!("f.lastActivity=@{T0}..{}", T0 + 3 * DAY),
        "f.path=chat".into(),
        "f.title=berg".into(),
        "f.messageCount=1".into(),
        "f.description=chat".into(),
        format!("from={T0}&to={}", T0 + DAY),
        "tagMode=any".into(),
        "tagMode=none".into(),
    ] {
        for s in [
            "",
            "participants.asc",
            "participants.desc",
            "path.desc",
            "title.asc",
            "messageCount.desc",
            "attachmentCount.asc",
            "lastActivity.asc",
            "description.desc",
        ] {
            let q = if s.is_empty() {
                t.clone()
            } else {
                format!("{t}&sort={s}")
            };
            u.push(format!("/api/threads?{q}"));
            u.push(format!("/api/threads?{q}&limit=1&offset=1"));
        }
    }
    for k in [
        "Bergtour Planung",
        "Zephyrine Moss",
        "Werkstatt +999 555 0142",
    ] {
        let key = enc(&format!("{CHAT}|{k}"));
        u.push(format!("/api/thread?key={key}"));
        u.push(format!("/api/thread/messages?key={key}"));
        u.push(format!("/api/thread/messages?key={key}&limit=3&offset=2"));
        u.push(format!("/api/thread/attachments?key={key}"));
    }
    u
}

/// First difference of two JSON values as a path.
fn diff(a: &Value, b: &Value, path: &str) -> Option<String> {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            for (k, v) in x {
                match y.get(k) {
                    Some(w) => {
                        if let Some(d) = diff(v, w, &format!("{path}.{k}")) {
                            return Some(d);
                        }
                    }
                    None => return Some(format!("{path}.{k} missing on the right")),
                }
            }
            if x.len() != y.len() || x.keys().ne(y.keys()) {
                return Some(format!(
                    "{path}: keys {:?} ≠ {:?}",
                    x.keys().collect::<Vec<_>>(),
                    y.keys().collect::<Vec<_>>()
                ));
            }
            None
        }
        (Value::Array(x), Value::Array(y)) => {
            for (i, (v, w)) in x.iter().zip(y).enumerate() {
                if let Some(d) = diff(v, w, &format!("{path}[{i}]")) {
                    return Some(d);
                }
            }
            (x.len() != y.len()).then(|| format!("{path}: length {} ≠ {}", x.len(), y.len()))
        }
        _ => (a != b).then(|| format!("{path}: {a} ≠ {b}")),
    }
}

fn strip_meta(mut v: Value) -> Value {
    for k in [
        "caseSha256",
        "caseSha256Pending",
        "caseSha256Error",
        "path",
        "notes",
        "session",
        "store",
        "meta",
    ] {
        v.as_object_mut().unwrap().remove(k);
    }
    v
}

#[tokio::test]
async fn derived_tables_answer_like_live_queries() {
    let dir = tempfile::tempdir().unwrap();
    let d = demo::build(&dir.path().join("case.db"));
    let old = dir.path().join("old/case.db");
    std::fs::create_dir_all(old.parent().unwrap()).unwrap();
    std::fs::copy(&d.case, &old).unwrap();
    downgrade(&old);
    assert_eq!(flown6_case::check_case(&old).unwrap(), 4);
    let v3 = dir.path().join("v3/case.db");
    std::fs::create_dir_all(v3.parent().unwrap()).unwrap();
    std::fs::copy(&d.case, &v3).unwrap();
    downgrade_to_3(&v3);
    assert_eq!(flown6_case::check_case(&v3).unwrap(), 3);

    let fast = flown6_view::router(flown6_view::prepare(&ViewOptions::new(&d.case)).unwrap());
    let mut live_opts = ViewOptions::new(&d.case);
    live_opts.live = true;
    let live = flown6_view::router(flown6_view::prepare(&live_opts).unwrap());
    let mut old_opts = ViewOptions::new(&old);
    old_opts.store = Some(d.store.clone());
    let legacy = flown6_view::router(flown6_view::prepare(&old_opts).unwrap());
    let mut v3_opts = ViewOptions::new(&v3);
    v3_opts.store = Some(d.store.clone());
    let schema3 = flown6_view::router(flown6_view::prepare(&v3_opts).unwrap());

    // Annotations equal in both sidecars: tag 1 on two artifacts and one conversation,
    // one comment, one bookmark.
    for r in [&fast, &legacy, &schema3] {
        post(
            r,
            "/api/tags",
            serde_json::json!({ "name": "wichtig", "color": "#ff0000" }),
        )
        .await;
        post(
            r,
            "/api/tags",
            serde_json::json!({ "targets": ["a:3", "a:60", format!("t:{CHAT}|Zephyrine Moss")], "tagId": 1, "on": true }),
        )
        .await;
        post(
            r,
            "/api/notes",
            serde_json::json!({ "target": "a:12", "text": "prüfen" }),
        )
        .await;
        post(
            r,
            "/api/bookmarks",
            serde_json::json!({ "target": "a:5", "on": true }),
        )
        .await;
    }

    // Every page via the day counters where the list allows it (otherwise only deep pages).
    flown6_view::api::set_day_seek_min_offset(0);
    let mut checked = 0;
    for uri in uris() {
        let a = get(&fast, &uri).await;
        let b = get(&live, &uri).await;
        if let Some(d) = diff(&a, &b, "") {
            panic!("abgeleitet ≠ live: {uri}: {d}");
        }
        let c = get(&legacy, &uri).await;
        if let Some(d) = diff(&a, &c, "") {
            panic!("Schema 5 ≠ Schema 4: {uri}: {d}");
        }
        // Schema 3 knows no media match and no raw time values: leave these fields out.
        let strip = |v: &Value| {
            let mut s = v.to_string();
            for k in [
                "\"match\":\"name\"",
                "\"match\":\"exact\"",
                "\"match\":\"ancestor\"",
            ] {
                s = s.replace(k, "\"match\":null");
            }
            let mut v: Value = serde_json::from_str(&s).unwrap();
            fn clear(v: &mut Value) {
                match v {
                    Value::Object(o) => {
                        for (k, x) in o.iter_mut() {
                            if k == "timeRaw" || k == "candidates" {
                                *x = Value::Null;
                            } else {
                                clear(x);
                            }
                        }
                    }
                    Value::Array(a) => a.iter_mut().for_each(clear),
                    _ => {}
                }
            }
            clear(&mut v);
            v
        };
        let e = get(&schema3, &uri).await;
        if let Some(d) = diff(&strip(&a), &strip(&e), "") {
            panic!("Schema 5 ≠ Schema 3: {uri}: {d}");
        }
        checked += 1;
    }
    assert!(checked > 600, "{checked}");
    flown6_view::api::set_day_seek_min_offset(8192);
    let (a, b) = (
        get(&fast, "/api/meta").await,
        get(&legacy, "/api/meta").await,
    );
    if let Some(d) = diff(&strip_meta(a), &strip_meta(b), "") {
        panic!("meta: {d}");
    }
}

#[tokio::test]
async fn case_hash_arrives_in_background_and_etag_answers_304() {
    let dir = tempfile::tempdir().unwrap();
    let d = demo::build(&dir.path().join("case.db"));
    let state = flown6_view::prepare(&ViewOptions::new(&d.case)).unwrap();
    let sha = state.hash.wait().unwrap();
    assert_eq!(sha, flown6_case::file_sha256(&d.case).unwrap());
    let router = flown6_view::router(state.clone());
    let meta = get(&router, "/api/meta").await;
    assert_eq!(meta["caseSha256"], sha.as_str());
    assert_eq!(meta["caseSha256Pending"], false);

    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/tree")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let etag = resp.headers()["etag"].to_str().unwrap().to_string();
    assert!(etag.starts_with("W/\""), "{etag}");
    assert_eq!(resp.headers()["cache-control"], "private, no-cache");
    let again = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/tree")
                .header("if-none-match", &etag)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    // Background work right after opening (similarity) can bump the state once between the two
    // requests: then ask again with the new ETag.
    let (etag, again) = if again.status() == StatusCode::NOT_MODIFIED {
        (etag, again)
    } else {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let etag = again.headers()["etag"].to_str().unwrap().to_string();
        let again = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/tree")
                    .header("if-none-match", &etag)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        (etag, again)
    };
    assert_eq!(again.status(), StatusCode::NOT_MODIFIED);
    // A change in the sidecar invalidates the ETag.
    post(
        &router,
        "/api/tags",
        serde_json::json!({ "name": "neu", "color": "#00ff00" }),
    )
    .await;
    let after = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/tree")
                .header("if-none-match", &etag)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(after.status(), StatusCode::OK);
}

/// Optional content index (ADR 0067): the content filter returns exactly the same with the
/// trigram index as without, also for case and characters outside ASCII, short values and
/// wildcards (these go without the index).
#[tokio::test]
async fn content_index_answers_like_the_scan() {
    let dir = tempfile::tempdir().unwrap();
    let d = demo::build(&dir.path().join("case.db"));
    let tri = dir.path().join("tri/case.db");
    std::fs::create_dir_all(tri.parent().unwrap()).unwrap();
    std::fs::copy(&d.case, &tri).unwrap();
    {
        let c = rusqlite::Connection::open(&tri).unwrap();
        // Small chunks: the resumed build must cover all records.
        flown6_case::derived::content_index(&c, 7, &mut |_, _| {}, &|| false).unwrap();
        assert!(flown6_case::derived::content_index_complete(&c));
        // Nothing left to add.
        assert!(!flown6_case::derived::content_index(&c, 7, &mut |_, _| {}, &|| false).unwrap());
    }
    assert_eq!(
        flown6_case::content_hash(&d.case).unwrap(),
        flown6_case::content_hash(&tri).unwrap(),
        "the content index is not content"
    );
    let plain = flown6_view::router(flown6_view::prepare(&ViewOptions::new(&d.case)).unwrap());
    let mut o = ViewOptions::new(&tri);
    o.store = Some(d.store.clone());
    let indexed = flown6_view::router(flown6_view::prepare(&o).unwrap());
    // The same hits checked in sections of the record IDs at the same time (a large case).
    let split = flown6_view::router(flown6_view::prepare(&o).unwrap());

    let mut checked = 0;
    let mut hits = 0;
    for v in [
        "Nord", "nord", "NORDTOR", "berg", "Bergtour", "zzzqqq", "ab", "a", "ü", "über", "Über",
        "%or", "a_b", "e t", ".com", "\":\"", "2024", "\\",
    ] {
        let v: String = v
            .bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' => (b as char).to_string(),
                _ => format!("%{b:02X}"),
            })
            .collect();
        for (path, extra) in [
            ("/api/artifacts", ""),
            ("/api/artifacts", "&sort=ts.asc&limit=5&offset=2"),
            ("/api/artifacts", "&dedupe=1"),
            ("/api/artifacts", "&limit=1&offset=4"),
            ("/api/artifacts/histogram", ""),
            ("/api/timeline/events", ""),
            ("/api/timeline", "&bucket=day"),
        ] {
            let uri = format!("{path}?f.summary={v}{extra}");
            let a = get(&plain, &uri).await;
            let b = get(&indexed, &uri).await;
            if let Some(x) = diff(&a, &b, "") {
                panic!("content index ≠ scan: {uri}: {x}");
            }
            flown6_query::content_hits::set_split_min_candidates(1);
            let c = get(&split, &uri).await;
            flown6_query::content_hits::set_split_min_candidates(4096);
            if let Some(x) = diff(&a, &c, "") {
                panic!("content index in sections ≠ scan: {uri}: {x}");
            }
            if path == "/api/artifacts" && extra.is_empty() {
                hits += a["total"].as_i64().unwrap_or(0);
            }
            checked += 1;
        }
    }
    assert!(hits > 0, "the values must find something");
    assert!(checked > 100, "{checked}");
}

/// Full text with many hits in the timeline: total and lanes counted in sections of the hits'
/// IDs (each section reading only its part of the hit list) equal the live counts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_text_timeline_in_id_sections_counts_like_live() {
    let dir = tempfile::tempdir().unwrap();
    let d = demo::build(&dir.path().join("case.db"));
    let fast = flown6_view::router(flown6_view::prepare(&ViewOptions::new(&d.case)).unwrap());
    let mut live_opts = ViewOptions::new(&d.case);
    live_opts.live = true;
    let live = flown6_view::router(flown6_view::prepare(&live_opts).unwrap());
    let enc = |s: &str| {
        s.replace('/', "%2F")
            .replace('|', "%7C")
            .replace(' ', "%20")
    };
    // Split even this small case, and never start from the hits.
    flown6_view::api::set_scan_min_rows(0);
    flown6_view::api::set_timeline_fts_few_hits(0);
    let mut uris = vec![];
    for ev in [
        "q=nord".to_string(),
        "q=nord&dedupe=1".into(),
        "q=berg".into(),
        "q=data".into(),
        format!("q=nord&description={}", enc(CHAT)),
        "q=nord&f.field=Ankunft".into(),
        "q=nord&group=locations".into(),
        format!("q=nord&from={T0}&to={}", T0 + DAY),
        "q=nord&f.path=chat".into(),
        "q=zzzqqq".into(),
    ] {
        uris.push(format!("/api/timeline/events?{ev}"));
        uris.push(format!("/api/timeline/events?{ev}&limit=3&offset=2"));
        uris.push(format!("/api/timeline/events?{ev}&sort=ts.asc&limit=4"));
        for b in ["buckets=30", "buckets=7"] {
            uris.push(format!("/api/timeline/lanes?{ev}&{b}"));
        }
        uris.push(format!("/api/timeline?{ev}&bucket=day"));
    }
    let mut hits = 0;
    for uri in &uris {
        let a = get(&fast, uri).await;
        let b = get(&live, uri).await;
        if let Some(x) = diff(&a, &b, "") {
            panic!("sections ≠ live: {uri}: {x}");
        }
        if uri.starts_with("/api/timeline/events?") && !uri.contains("limit") {
            hits += a["total"].as_i64().unwrap_or(0);
        }
    }
    flown6_view::api::set_scan_min_rows(150_000);
    flown6_view::api::set_timeline_fts_few_hits(20_000);
    assert!(hits > 0, "the searches must find events");
}
