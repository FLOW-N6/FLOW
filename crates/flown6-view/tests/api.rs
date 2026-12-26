//! Integration tests of the viewer API against the demo case file (router in-process).

#![allow(clippy::unwrap_used)]

mod support;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use flown6_view::ViewOptions;
use serde_json::{Value, json};
use std::path::Path;
use support::demo;
use tower::ServiceExt;

struct Fixture {
    _dir: tempfile::TempDir,
    demo: demo::Demo,
    router: axum::Router,
}

fn fixture_with(f: impl FnOnce(&Path, &mut ViewOptions)) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let d = demo::build(&dir.path().join("case.db"));
    let mut opts = ViewOptions::new(&d.case);
    opts.author = Some("Prüferin".into());
    // Never the settings of the person who runs the tests: some tests change them.
    opts.config_dir = Some(dir.path().join("cfg"));
    f(dir.path(), &mut opts);
    let state = flown6_view::prepare(&opts).unwrap();
    Fixture {
        _dir: dir,
        demo: d,
        router: flown6_view::router(state),
    }
}

fn record_key_of(case: &Path, id: i64) -> String {
    flown6_case::open_read_only(case)
        .unwrap()
        .query_row(
            "SELECT record_key FROM artifacts WHERE id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap()
}

fn fixture() -> Fixture {
    fixture_with(|_, _| {})
}

async fn call(
    r: &axum::Router,
    req: Request<Body>,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let resp = r.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    (status, headers, body)
}

async fn get(r: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let (s, _, b) = call(r, Request::get(uri).body(Body::empty()).unwrap()).await;
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

async fn get_ok(r: &axum::Router, uri: &str) -> Value {
    let (s, v) = get(r, uri).await;
    assert_eq!(s, StatusCode::OK, "{uri}: {v}");
    v
}

async fn post(r: &axum::Router, uri: &str, body: Value) -> (StatusCode, Value) {
    let req = Request::post(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let (s, _, b) = call(r, req).await;
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

#[tokio::test]
async fn meta_lists_descriptions_groups_and_seed() {
    let f = fixture();
    let m = get_ok(&f.router, "/api/meta").await;
    assert_eq!(m["descriptions"].as_array().unwrap().len(), 5);
    assert_eq!(m["totals"]["artifacts"], 109);
    assert_eq!(m["totals"]["errors"], 1);
    assert_eq!(m["mode"], "server");
    assert_eq!(m["meta"]["image_kind"], "directory");
    let notes = m["descriptions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["id"] == "android/org.example.notes/notes")
        .unwrap();
    assert_eq!(notes["seed"], true);
    assert_eq!(notes["group"], "documents");
    // The excerpt comes with a record's detail only (it was most of `meta` with a large catalog).
    assert!(notes.get("excerpt").is_none());
    let rows = get_ok(
        &f.router,
        "/api/artifacts?description=android%2Forg.example.notes%2Fnotes&limit=1",
    )
    .await;
    let id = rows["rows"][0]["id"].as_i64().unwrap();
    let detail = get_ok(&f.router, &format!("/api/artifacts/{id}")).await;
    assert!(
        detail["description"]["excerpt"]
            .as_str()
            .unwrap()
            .contains("source:")
    );
    let chat = m["descriptions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["id"] == "android/org.example.chat/messages")
        .unwrap();
    assert_eq!(chat["views"]["chat"]["thread"], "chat");
    assert_eq!(chat["count"], 42);
    assert_eq!(m["groups"].as_array().unwrap().len(), 8);
}

#[tokio::test]
async fn tree_and_paged_artifacts() {
    let f = fixture();
    let t = get_ok(&f.router, "/api/tree").await;
    let total: i64 = t["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["count"].as_i64().unwrap())
        .sum();
    assert_eq!(total, 109);

    let p = get_ok(
        &f.router,
        "/api/artifacts?group=communication&limit=10&offset=5",
    )
    .await;
    assert_eq!(p["total"], 42);
    assert_eq!(p["rows"].as_array().unwrap().len(), 10);
    let row = &p["rows"][0];
    assert_eq!(row["descriptionId"], "android/org.example.chat/messages");
    assert!(row["path"].as_str().unwrap().ends_with("chat.db"));
    assert_eq!(row["sourceSha256"].as_str().unwrap().len(), 64);
    // Default: time descending
    let ts: Vec<i64> = p["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["ts"].as_i64().unwrap())
        .collect();
    assert!(ts.windows(2).all(|w| w[0] >= w[1]));

    // Sorting by data field, column filter (partial word), time range
    let s = get_ok(&f.router, "/api/artifacts?description=android/org.example.browser/history&sort=d.visit_count.desc&limit=3").await;
    assert_eq!(s["rows"][0]["data"]["visit_count"], 4);
    let c = get_ok(
        &f.router,
        &format!(
            "/api/artifacts?description=android/org.example.chat/messages&{}={}",
            enc("f.d.chat"),
            enc("Bergtour")
        ),
    )
    .await;
    assert_eq!(c["total"], 14);
    let from = demo::T0;
    let to = demo::T0 + 3_600_000;
    let r = get_ok(&f.router, &format!("/api/artifacts?from={from}&to={to}")).await;
    for row in r["rows"].as_array().unwrap() {
        let t = row["ts"].as_i64().unwrap();
        assert!(t >= from && t < to);
    }
    // Date range on a datetime field of the data (ISO comparison)
    let d = get_ok(
        &f.router,
        &format!(
            "/api/artifacts?description=android/org.example.maps/visits&{}={}",
            enc("f.d.departed"),
            enc(&format!("@{}..{}", demo::T0, demo::T0 + 86_400_000))
        ),
    )
    .await;
    assert!(d["total"].as_i64().unwrap() > 0 && d["total"].as_i64().unwrap() < 24);

    // Error filter
    let e = get_ok(&f.router, "/api/artifacts?errors=only").await;
    assert_eq!(e["total"], 1);
    assert!(e["rows"][0]["ts"].is_null());

    // Media hang on the rows
    let g = get_ok(
        &f.router,
        "/api/artifacts?description=android/org.example.gallery/photos&hasMedia=1",
    )
    .await;
    assert_eq!(g["total"], 8);
    let m = &g["rows"][0]["media"][0];
    assert_eq!(m["mime"], "image/png");
    assert_eq!(m["hasThumb"], true);
    assert_eq!(m["blocked"], false);
}

/// Subcategories by file kind: "Media › Images" lists, besides the gallery, also the chat
/// attachments; the group "Documents" includes the notes.
#[tokio::test]
async fn kinds_cover_attachments_of_other_descriptions() {
    let f = fixture();
    let t = get_ok(&f.router, "/api/tree").await;
    assert_eq!(t["kinds"]["images"], 14, "{t}");
    assert!(t["kinds"]["video"].is_null(), "only file kinds with hits");
    assert_eq!(t["groups"]["media"], 14);
    assert_eq!(t["groups"]["documents"], 5);

    let images = get_ok(&f.router, "/api/artifacts?kind=images&limit=200").await;
    assert_eq!(images["total"], 14);
    let rows = images["rows"].as_array().unwrap();
    let from = |d: &str| rows.iter().filter(|r| r["descriptionId"] == d).count();
    assert_eq!(from("android/org.example.gallery/photos"), 8);
    assert_eq!(from("android/org.example.chat/messages"), 6);
    assert!(rows.iter().all(|r| {
        r["media"][0]["mime"]
            .as_str()
            .unwrap()
            .starts_with("image/")
    }));

    // Group as a whole and together with the scope of one description
    let media = get_ok(
        &f.router,
        "/api/artifacts?kind=images,video,audio,media-other",
    )
    .await;
    assert_eq!(media["total"], 14);
    let chat = get_ok(
        &f.router,
        "/api/artifacts?kind=images&description=android/org.example.chat/messages",
    )
    .await;
    assert_eq!(chat["total"], 6);
    let docs = get_ok(
        &f.router,
        "/api/artifacts?kind=word,excel,powerpoint,writer,calc,impress,pdf,text,documents-other,notes",
    )
    .await;
    assert_eq!(docs["total"], 5);
    // Unknown file kind: nothing, instead of skipping the filter
    assert_eq!(
        get_ok(&f.router, "/api/artifacts?kind=unbekannt").await["total"],
        0
    );
    // The counters follow the other filters
    let q = get_ok(&f.router, "/api/tree?q=Proviant").await;
    assert!(q["kinds"]["images"].as_i64().unwrap_or(0) < 14, "{q}");
}

#[tokio::test]
async fn fts_search() {
    let f = fixture();
    let a = get_ok(&f.router, "/api/artifacts?q=Nordtor").await;
    // 6 chat messages ("Nordtor?") + 4 visits "Nordtor"
    assert_eq!(a["total"], 10, "{a}");
    let b = get_ok(&f.router, "/api/artifacts?q=nord").await; // prefix, case-insensitive
    assert_eq!(b["total"], 10);
    let c = get_ok(&f.router, "/api/artifacts?q=Nordtor%20Karte").await; // AND
    assert_eq!(c["total"], 0);
    let d = get_ok(
        &f.router,
        &format!("/api/artifacts?q={}", enc("quill@example.org")),
    )
    .await;
    assert_eq!(d["total"], 6);
    let e = get_ok(
        &f.router,
        &format!("/api/artifacts?q={}", enc("\"); DROP TABLE x; --")),
    )
    .await;
    assert_eq!(e["total"], 0);
    // Search also applies to conversations
    let t = get_ok(&f.router, "/api/threads?q=Proviant").await;
    assert!(t["total"].as_i64().unwrap() >= 1);
}

#[tokio::test]
async fn artifact_detail_has_provenance_and_raw_hook() {
    let f = fixture();
    let d = get_ok(&f.router, "/api/artifacts/1").await;
    assert_eq!(d["descriptionId"], "android/org.example.gallery/photos");
    assert_eq!(
        d["sourceFile"]["path"],
        "data/data/org.example.gallery/databases/media.db"
    );
    assert_eq!(d["sourceFile"]["md5"].as_str().unwrap().len(), 32);
    assert_eq!(d["description"]["version"], 1);
    assert!(
        d["description"]["excerpt"]
            .as_str()
            .unwrap()
            .contains("path_glob")
    );
    assert_eq!(d["raw"]["available"], false);
    assert_eq!(d["sourceRef"], "rowid:500");
    let (s, _) = get(&f.router, "/api/artifacts/99999").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

/// People signed in at the browser access each have their own conversations with the agent;
/// the others see one only after its author shared it. At the machine itself everything in
/// the case is visible (a case that was handed on keeps its conversations).
#[tokio::test]
async fn agent_conversations_are_personal_at_the_browser_access() {
    use flown6_view::api::{Actor, Personal};
    // Stored as anna's search on the server would store it (no route stores a page's body),
    // before the case opens.
    let f = fixture_with(|_, opts| {
        flown6_case::notes::Notes::open_unbound(&flown6_case::store::default_notes(&opts.case))
            .unwrap()
            .save_agent_conversation(
                "anna-1",
                "Where was the phone?",
                1,
                r#"{"version":1,"turns":[]}"#,
                "anna",
            )
            .unwrap();
    });
    let as_person = |who: &'static str, method: &str, uri: &str, body: Option<Value>| {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
            .unwrap();
        req.extensions_mut().insert(Actor(who.into()));
        req.extensions_mut().insert(Personal);
        req
    };
    let ids = |b: &[u8]| -> Vec<String> {
        let v: Value = serde_json::from_slice(b).unwrap();
        v["conversations"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["id"].as_str().unwrap().to_string())
            .collect()
    };
    let one = "/api/agent/conversations/anna-1";

    let (_, _, b) = call(
        &f.router,
        as_person("anna", "GET", "/api/agent/conversations", None),
    )
    .await;
    assert_eq!(ids(&b), ["anna-1"]);
    let (_, _, b) = call(
        &f.router,
        as_person("ben", "GET", "/api/agent/conversations", None),
    )
    .await;
    assert!(ids(&b).is_empty(), "ben does not see anna's conversation");
    for (method, uri, body) in [
        ("GET", one.to_string(), None),
        ("DELETE", one.to_string(), None),
        (
            "POST",
            format!("{one}/share"),
            Some(json!({ "shared": true })),
        ),
    ] {
        let (s, _, _) = call(&f.router, as_person("ben", method, &uri, body)).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "ben: {method} {uri}");
    }

    let (s, _, _) = call(
        &f.router,
        as_person(
            "anna",
            "POST",
            &format!("{one}/share"),
            Some(json!({ "shared": true })),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, _, b) = call(
        &f.router,
        as_person("ben", "GET", "/api/agent/conversations", None),
    )
    .await;
    assert_eq!(ids(&b), ["anna-1"], "shared: ben reads it");
    let (s, _, _) = call(&f.router, as_person("ben", "GET", one, None)).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _, _) = call(&f.router, as_person("ben", "DELETE", one, None)).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "reading is not changing");

    // At the machine itself: everything in the case.
    let local = get_ok(&f.router, "/api/agent/conversations").await;
    assert_eq!(local["conversations"][0]["id"], "anna-1");
    assert_eq!(local["conversations"][0]["shared"], true);
}

/// A link to a record carries the stable key; the server says which row that is today.
#[tokio::test]
async fn a_record_is_found_by_its_stable_key() {
    let f = fixture();
    let rows = get_ok(&f.router, "/api/artifacts?limit=3").await;
    let row = &rows["rows"][2];
    let key = row["recordKey"].as_str().unwrap();
    let found = get_ok(&f.router, &format!("/api/records/by-key?key={}", enc(key))).await;
    assert_eq!(found["id"], row["id"]);
    let (s, _) = get(&f.router, "/api/records/by-key?key=nothing-like-this").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = get(&f.router, "/api/records/by-key").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

/// A medium whose bytes lie at several paths: every record shows the copy it points to (its own
/// provenance), not the one location stored per hash (`media.source_file_id`).
#[tokio::test]
async fn medium_shows_the_records_own_copy() {
    let own = "media/0/Download/copy-of-first.png";
    let f = fixture_with(|dir, _| {
        let c = rusqlite::Connection::open(dir.join("case.db")).unwrap();
        c.execute_batch(&format!(
            "INSERT INTO source_files(path, size, sha256, md5) \
               SELECT '{own}', m.size, m.sha256, m.md5 FROM artifact_media am JOIN media m ON m.sha256 = am.media_sha256 WHERE am.artifact_id = 1; \
             UPDATE source_files SET sha256 = (SELECT media_sha256 FROM artifact_media WHERE artifact_id = 1) \
               WHERE id = (SELECT m.source_file_id FROM artifact_media am JOIN media m ON m.sha256 = am.media_sha256 WHERE am.artifact_id = 1); \
             INSERT INTO artifacts(description_id, source_file_id, source_ref, ts, data, record_key) \
               SELECT description_id, source_file_id, 'rowid:9001', ts, json_set(data, '$.file', '{own}'), 'own-copy-test' FROM artifacts WHERE id = 1; \
             INSERT INTO artifact_media(artifact_id, media_sha256, field, match_method, match_candidates) \
               SELECT (SELECT id FROM artifacts WHERE record_key = 'own-copy-test'), media_sha256, field, 'exact', 1 FROM artifact_media WHERE artifact_id = 1;"
        ))
        .unwrap();
    });
    let first = get_ok(&f.router, "/api/artifacts/1").await;
    let stored = first["media"][0]["path"].as_str().unwrap().to_string();
    assert_eq!(stored, first["data"]["file"]);
    let id = get_ok(&f.router, "/api/records/by-key?key=own-copy-test").await["id"].clone();
    let copy = get_ok(&f.router, &format!("/api/artifacts/{id}")).await;
    assert_eq!(copy["media"][0]["sha256"], first["media"][0]["sha256"]);
    assert_eq!(copy["media"][0]["path"], own, "{}", copy["media"]);
    // The list carries the same provenance as the detail.
    let rows = get_ok(&f.router, "/api/artifacts?limit=500").await;
    let row = rows["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == id)
        .expect("row in list");
    assert_eq!(row["media"][0]["path"], own);
}

#[tokio::test]
async fn threads_messages_locations() {
    let f = fixture();
    let t = get_ok(&f.router, "/api/threads").await;
    assert_eq!(t["total"], 3);
    assert_eq!(t["all"], 3);
    assert_eq!(t["messages"], 42);
    let row = t["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["thread"] == "Bergtour Planung")
        .unwrap();
    assert_eq!(row["messageCount"], 14);
    assert!(
        row["participants"]
            .as_str()
            .unwrap()
            .contains("Quill Brightwater")
    );
    // The full number of participants, not the length of the (shortened) line.
    let line = row["participants"].as_str().unwrap().split(", ").count() as i64;
    assert_eq!(row["participantCount"].as_i64(), Some(line));
    let key = row["key"].as_str().unwrap().to_string();
    let one = get_ok(&f.router, &format!("/api/thread?key={}", enc(&key))).await;
    assert_eq!(one["messageCount"], 14);
    assert_eq!(one["participantCount"], row["participantCount"]);
    let msgs = get_ok(
        &f.router,
        &format!("/api/thread/messages?key={}", enc(&key)),
    )
    .await;
    assert_eq!(msgs["messages"].as_array().unwrap().len(), 14);
    assert_eq!(msgs["total"], 14);
    assert_eq!(msgs["hasMore"], false);
    // Paged, newest first: two pages give the same messages in the same order.
    let p1 = get_ok(
        &f.router,
        &format!("/api/thread/messages?key={}&limit=5", enc(&key)),
    )
    .await;
    let p2 = get_ok(
        &f.router,
        &format!("/api/thread/messages?key={}&limit=20&offset=5", enc(&key)),
    )
    .await;
    assert_eq!(p1["hasMore"], true);
    assert_eq!(p2["hasMore"], false);
    let ids = |v: &serde_json::Value| -> Vec<i64> {
        v["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_i64().unwrap())
            .collect()
    };
    let mut joined = ids(&p1);
    joined.extend(ids(&p2));
    assert_eq!(joined, ids(&msgs));
    // `around`: the page that contains a message opened from a list.
    let all = ids(&msgs);
    let target = all[10];
    let near = get_ok(
        &f.router,
        &format!(
            "/api/thread/messages?key={}&limit=6&around={target}",
            enc(&key)
        ),
    )
    .await;
    assert_eq!(near["focus"], target);
    let off = near["offset"].as_i64().unwrap() as usize;
    assert!(off <= 10 && off > 0);
    assert_eq!(ids(&near), all[off..(off + 6).min(all.len())].to_vec());
    let none = get_ok(
        &f.router,
        &format!("/api/thread/messages?key={}&limit=6&around=-1", enc(&key)),
    )
    .await;
    assert!(none["focus"].is_null());
    assert_eq!(none["offset"], 0);
    let ts: Vec<i64> = msgs["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["ts"].as_i64())
        .collect();
    assert!(ts.windows(2).all(|w| w[0] >= w[1]), "neueste zuerst");
    let att = get_ok(
        &f.router,
        &format!("/api/thread/attachments?key={}", enc(&key)),
    )
    .await;
    assert_eq!(
        att["attachments"].as_array().unwrap().len() as i64,
        row["attachmentCount"].as_i64().unwrap()
    );
    // Attachments come page by page (messages with media), newest first like the history.
    let n_att = att["messages"].as_i64().unwrap();
    let mut paged = 0;
    let mut last_ts = i64::MAX;
    for offset in 0..n_att {
        let p = get_ok(
            &f.router,
            &format!(
                "/api/thread/attachments?key={}&offset={offset}&limit=1",
                enc(&key)
            ),
        )
        .await;
        assert_eq!(p["hasMore"], offset + 1 < n_att);
        for m in p["attachments"].as_array().unwrap() {
            let ts = m["ts"].as_i64().unwrap_or(i64::MIN);
            assert!(ts <= last_ts, "attachments newest first");
            last_ts = ts;
            paged += 1;
        }
    }
    assert_eq!(paged, att["attachments"].as_array().unwrap().len());
    // `at`: the page with the oldest message at or after the time, that message as focus.
    let oldest = *ts.last().unwrap();
    let at = get_ok(
        &f.router,
        &format!(
            "/api/thread/messages?key={}&limit=6&at={}",
            enc(&key),
            oldest
        ),
    )
    .await;
    let focus = at["focus"].as_i64().expect("focus");
    let hit = at["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"].as_i64() == Some(focus))
        .expect("focused message in the page");
    assert!(hit["ts"].as_i64().unwrap() >= oldest);
    let late = get_ok(
        &f.router,
        &format!(
            "/api/thread/messages?key={}&limit=6&at={}",
            enc(&key),
            i64::MAX / 2_000_000
        ),
    )
    .await;
    assert_eq!(
        late["focus"], msgs["messages"][0]["id"],
        "after the newest: the newest"
    );
    let total_att: i64 = t["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["attachmentCount"].as_i64().unwrap())
        .sum();
    assert_eq!(total_att, 6);
    // Column filter participants
    let p = get_ok(
        &f.router,
        &format!("/api/threads?{}=Orla", enc("f.participants")),
    )
    .await;
    assert_eq!(p["total"], 1);
    // Sort by participants and path, filter on path
    for key in ["participants", "path"] {
        for dir in ["asc", "desc"] {
            let s = get_ok(&f.router, &format!("/api/threads?sort={key}.{dir}")).await;
            let vals: Vec<String> = s["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r[key].as_str().unwrap_or("").to_string())
                .collect();
            let mut sorted = vals.clone();
            sorted.sort();
            if dir == "desc" {
                sorted.reverse();
            }
            assert_eq!(vals, sorted, "sort={key}.{dir}");
        }
    }
    let path = row["path"].as_str().unwrap().to_string();
    let p = get_ok(
        &f.router,
        &format!("/api/threads?{}={}", enc("f.path"), enc(&path)),
    )
    .await;
    assert!(p["total"].as_i64().unwrap() >= 1);
    let p = get_ok(
        &f.router,
        &format!("/api/threads?{}=gibtsnicht", enc("f.path")),
    )
    .await;
    assert_eq!(p["total"], 0);

    // Column-wise: one array per field, strings via dictionaries, ids/times delta-coded.
    let l = get_ok(&f.router, "/api/locations?group=locations").await;
    let col = |k: &str| l[k].as_array().unwrap().clone();
    let (lat, lon, id, time, label) =
        (col("lat"), col("lon"), col("id"), col("time"), col("label"));
    assert_eq!(lat.len(), 24);
    assert!(
        [&lon, &id, &time, &label, &col("descriptionId")]
            .iter()
            .all(|c| c.len() == 24)
    );
    assert!(
        lat.iter()
            .zip(&lon)
            .all(|(a, o)| (0.0..=1.0).contains(&a.as_f64().unwrap())
                && (0.0..=1.0).contains(&o.as_f64().unwrap()))
    );
    let labels = col("labels");
    assert!(labels[label[0].as_u64().unwrap() as usize].is_string());
    assert_eq!(col("descriptionIds").len(), 1, "{l}");
    // Decoded ids are distinct records; times ascend (deltas never negative after the first).
    let mut acc = 0;
    let ids: std::collections::HashSet<i64> = id
        .iter()
        .map(|d| {
            acc += d.as_i64().unwrap();
            acc
        })
        .collect();
    assert_eq!(ids.len(), 24);
    assert!(time.iter().skip(1).flat_map(|t| t.as_i64()).all(|d| d >= 0));
}

/// G2: map points of a description without `views.map.subject: device` (the demo's visits)
/// are no positions of the device: the relations link no place to it.
#[tokio::test]
async fn relations_take_places_only_from_device_positions() {
    let f = fixture();
    let (s, v) = post(
        &f.router,
        "/api/relations",
        json!({ "mode": "top", "limit": 500 }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert!(
        v["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|n| n["type"] != "place"),
        "{v}"
    );
}

/// G15: the position of a record in the list (time descending and ascending, with a filter)
/// is its index in the listing; not in the list or another order: null.
#[tokio::test]
async fn record_position_matches_the_listing() {
    let f = fixture();
    for q in [
        "",
        "sort=ts.asc&",
        "sort=ts.desc&",
        "group=locations&",
        "dedupe=1&fileOnce=1&",
    ] {
        let page = get_ok(&f.router, &format!("/api/artifacts?{q}limit=500")).await;
        let rows = page["rows"].as_array().unwrap();
        assert!(rows.len() > 20, "{q}");
        for i in [0, 7, rows.len() / 2, rows.len() - 1] {
            let id = rows[i]["id"].as_i64().unwrap();
            let p = get_ok(&f.router, &format!("/api/artifacts/position?{q}id={id}")).await;
            assert_eq!(p["index"], i as i64, "{q} row {i}");
        }
    }
    let msg = get_ok(&f.router, "/api/artifacts?group=communication&limit=1").await;
    let id = msg["rows"][0]["id"].as_i64().unwrap();
    let p = get_ok(
        &f.router,
        &format!("/api/artifacts/position?group=locations&id={id}"),
    )
    .await;
    assert!(p["index"].is_null(), "{p}");
    let p = get_ok(
        &f.router,
        &format!("/api/artifacts/position?sort=path.asc&id={id}"),
    )
    .await;
    assert!(p["index"].is_null(), "{p}");
}

/// G1: above the cap the map gets the real total, a time-stratified sample (newest points
/// included, not only the oldest) and grid cells over all points; a box (`bbox`) reaches the
/// single points of an area again.
#[tokio::test]
async fn map_above_the_cap_is_sampled_over_time_with_cells() {
    const EXTRA: i64 = 30_000;
    let f = fixture_with(|dir, _| {
        let c = rusqlite::Connection::open(dir.join("case.db")).unwrap();
        let d: String = c
            .query_row("SELECT description_id FROM locations LIMIT 1", [], |r| {
                r.get(0)
            })
            .unwrap();
        let tx = c.unchecked_transaction().unwrap();
        for i in 0..EXTRA {
            // Two clusters: west (lon 10) and east (lon 20), times far after the demo points.
            let lon = if i % 2 == 0 { 10.0 } else { 20.0 };
            tx.execute(
                "INSERT INTO locations(artifact_id, description_id, lat, lon, t, label) VALUES (?1, ?2, ?3, ?4, ?5, NULL)",
                rusqlite::params![10_000_000 + i, d, 45.0 + (i % 100) as f64 * 1e-4, lon, 4_000_000_000_000i64 + i * 1000],
            )
            .unwrap();
        }
        tx.commit().unwrap();
    });
    let l = get_ok(&f.router, "/api/locations").await;
    let total = l["total"].as_i64().unwrap();
    assert_eq!(total, EXTRA + 24, "{}", l["total"]);
    assert_eq!(l["totalIsLowerBound"], true);
    assert_eq!(l["sampleEvery"], 2);
    let n = l["lat"].as_array().unwrap().len() as i64;
    assert_eq!(n, (total + 1) / 2);
    // The sample reaches the newest points (formerly the oldest 20 000 only).
    let last: i64 = l["time"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|t| t.as_i64())
        .sum();
    assert!(last >= 4_000_000_000_000 + (EXTRA - 2) * 1000, "{last}");
    let cells = l["cells"].as_array().unwrap();
    let counted: i64 = cells.iter().map(|c| c["count"].as_i64().unwrap()).sum();
    assert_eq!(counted, total);
    assert!(
        cells
            .iter()
            .all(|c| c["bounds"].as_array().unwrap().len() == 4)
    );
    // Smaller cells, more of them; a box around the west cluster: all its points, not truncated.
    let fine = get_ok(&f.router, "/api/locations?cell=0.001").await;
    assert!(fine["cells"].as_array().unwrap().len() > cells.len());
    let west = get_ok(&f.router, "/api/locations?bbox=9.5,44.5,10.5,45.5").await;
    assert_eq!(west["total"], EXTRA / 2);
    assert_eq!(west["totalIsLowerBound"], false);
    assert!(west.get("cells").is_none() && west.get("sampleEvery").is_none());
    assert_eq!(west["lat"].as_array().unwrap().len() as i64, EXTRA / 2);
    // A box across the date line, an invalid box (ignored).
    let across = get_ok(&f.router, "/api/locations?bbox=170,-10,-170,10").await;
    assert_eq!(across["total"], 0);
    let bad = get_ok(&f.router, "/api/locations?bbox=x,1").await;
    assert_eq!(bad["total"], total);
}

#[tokio::test]
async fn timeline_counts_all_timeline_fields() {
    let f = fixture();
    // 42 messages + 8 photos + 24 arrivals + 18 departures + 29 visits + 5 notes
    let e = get_ok(&f.router, "/api/timeline/events?limit=5").await;
    assert_eq!(e["total"], 126);
    assert!(e["rows"][0]["field"].is_string());
    let day = get_ok(&f.router, "/api/timeline?bucket=day").await;
    let sum: i64 = day["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["count"].as_i64().unwrap())
        .sum();
    assert_eq!(sum, 126);
    assert!(
        day["rows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["t"].as_i64().unwrap() % 86_400_000 == 0)
    );
    let hour = get_ok(
        &f.router,
        &format!(
            "/api/timeline?bucket=hour&from={}&to={}",
            demo::T0,
            demo::T0 + 86_400_000
        ),
    )
    .await;
    assert!(
        hour["rows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["t"].as_i64().unwrap() % 3_600_000 == 0)
    );
    let (s, _) = get(&f.router, "/api/timeline?bucket=week").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let lanes = get_ok(&f.router, "/api/timeline/lanes?buckets=20").await;
    let lane_sum: i64 = lanes["lanes"]
        .as_object()
        .unwrap()
        .values()
        .flat_map(|a| a.as_array().unwrap().iter().map(|v| v.as_i64().unwrap()))
        .sum();
    assert_eq!(lane_sum, 126);
    assert!(lanes["lanes"]["locations"].is_array());
    let h = get_ok(&f.router, "/api/artifacts/histogram?buckets=10").await;
    assert_eq!(
        h["counts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_i64().unwrap())
            .sum::<i64>(),
        108
    );
}

/// A truncated media ZIP: a medium whose bytes are cut off is not streamed with a body shorter
/// than announced; the others are delivered whole.
#[tokio::test]
async fn truncated_media_zip_is_no_short_response() {
    let mut originals: Vec<(String, Vec<u8>)> = vec![];
    let f = fixture_with(|dir, _| {
        let store = dir.join("case.media");
        for a in std::fs::read_dir(&store).unwrap() {
            for e in std::fs::read_dir(a.unwrap().path()).unwrap() {
                let p = e.unwrap().path();
                let name = p.file_name().unwrap().to_string_lossy().into_owned();
                originals.push((name, std::fs::read(&p).unwrap()));
            }
        }
        flown6_case::media_zip::pack_dir(&store, None, &mut |_, _| {}).unwrap();
        let zip = flown6_case::media_zip::zip_path(&store);
        let len = std::fs::metadata(&zip).unwrap().len();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&zip)
            .unwrap()
            .set_len(len / 2)
            .unwrap();
    });
    let mut cut = 0;
    for (sha, bytes) in &originals {
        let (s, h, b) = call(
            &f.router,
            Request::get(format!("/media/{sha}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        if s == StatusCode::OK {
            assert_eq!(&b, bytes, "{sha}");
            assert_eq!(h[header::CONTENT_LENGTH], bytes.len().to_string());
        } else {
            cut += 1;
        }
    }
    assert!(cut > 0, "the second half of the ZIP is missing");
}

/// Media store as an uncompressed ZIP (ADR 0036): same bytes, range as from the folder.
#[tokio::test]
async fn media_from_zipped_store() {
    let mut originals: Vec<(String, Vec<u8>)> = vec![];
    let f = fixture_with(|dir, _| {
        let store = dir.join("case.media");
        for a in std::fs::read_dir(&store).unwrap() {
            for e in std::fs::read_dir(a.unwrap().path()).unwrap() {
                let p = e.unwrap().path();
                let name = p.file_name().unwrap().to_string_lossy().into_owned();
                originals.push((name, std::fs::read(&p).unwrap()));
            }
        }
        flown6_case::media_zip::pack_dir(&store, None, &mut |_, _| {}).unwrap();
        assert!(!store.exists());
    });
    assert!(!originals.is_empty());
    for (sha, bytes) in &originals {
        let (s, _, b) = call(
            &f.router,
            Request::get(format!("/media/{sha}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{sha}");
        assert_eq!(&b, bytes);
        if bytes.len() > 24 {
            let (s, h, b) = call(
                &f.router,
                Request::get(format!("/media/{sha}"))
                    .header(header::RANGE, "bytes=8-23")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
            assert_eq!(s, StatusCode::PARTIAL_CONTENT);
            assert_eq!(b, bytes[8..24]);
            assert_eq!(
                h[header::CONTENT_RANGE].to_str().unwrap(),
                format!("bytes 8-23/{}", bytes.len())
            );
            let (s, _, b) = call(
                &f.router,
                Request::get(format!("/media/{sha}"))
                    .header(header::RANGE, "bytes=-10")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
            assert_eq!(s, StatusCode::PARTIAL_CONTENT);
            assert_eq!(b, bytes[bytes.len() - 10..]);
        }
    }
    let v = get_ok(&f.router, "/api/meta").await;
    assert_eq!(v["store"]["available"], true, "{v}");
    assert_eq!(v["store"]["zip"], true, "{v}");
}

#[tokio::test]
async fn media_store_range_thumb_and_404() {
    let f = fixture();
    let sha = f.demo.stored_media[0].clone();
    let bytes =
        std::fs::read(flown6_case::store::media_path(&f.demo.store, &sha).unwrap()).unwrap();

    let (s, h, b) = call(
        &f.router,
        Request::get(format!("/media/{sha}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b, bytes);
    assert_eq!(h[header::CONTENT_TYPE], "image/png");
    assert_eq!(h[header::ACCEPT_RANGES], "bytes");
    assert!(
        h[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .starts_with("inline")
    );

    // D7b: a download carries `<sha8>_<original name>`; an unknown medium stays a JSON error.
    let (s, h, b) = call(
        &f.router,
        Request::get(format!(
            "/media/{sha}?download=1&name=sub%2Fbild%20%C3%A4.png"
        ))
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b, bytes);
    assert_eq!(
        h[header::CONTENT_DISPOSITION].to_str().unwrap(),
        format!(
            "attachment; filename=\"{}_bild _.png\"; filename*=UTF-8''{}_bild%20%C3%A4.png",
            &sha[..8],
            &sha[..8]
        )
    );
    let (s, h, _) = call(
        &f.router,
        Request::get(format!("/media/{}?download=1&name=x.png", "0".repeat(64)))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert!(
        h.get(header::CONTENT_DISPOSITION)
            .is_none_or(|v| !v.to_str().unwrap().starts_with("attachment"))
    );

    let (s, h, b) = call(
        &f.router,
        Request::get(format!("/media/{sha}"))
            .header(header::RANGE, "bytes=8-23")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::PARTIAL_CONTENT);
    assert_eq!(b, bytes[8..24]);
    assert_eq!(
        h[header::CONTENT_RANGE].to_str().unwrap(),
        format!("bytes 8-23/{}", bytes.len())
    );
    assert_eq!(h[header::CONTENT_LENGTH], "16");

    let (s, _, b) = call(
        &f.router,
        Request::get(format!("/media/{sha}"))
            .header(header::RANGE, "bytes=-10")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::PARTIAL_CONTENT);
    assert_eq!(b, bytes[bytes.len() - 10..]);

    let (s, h, _) = call(
        &f.router,
        Request::get(format!("/media/{sha}"))
            .header(header::RANGE, format!("bytes={}-", bytes.len()))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(
        h[header::CONTENT_RANGE].to_str().unwrap(),
        format!("bytes */{}", bytes.len())
    );

    let (s, h, b) = call(
        &f.router,
        Request::get(format!("/media/{sha}/thumb"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(h[header::CONTENT_TYPE], "image/jpeg");
    assert!(b.starts_with(&[0xFF, 0xD8]));

    // Not in the store, no image: 404 with hash and path
    let (s, v) = get(&f.router, &format!("/media/{}", f.demo.missing_media)).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert_eq!(v["sha256"], f.demo.missing_media);
    assert!(
        v["paths"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p.as_str().unwrap().starts_with("media/0/DCIM/"))
    );
    assert_eq!(v["md5"].as_str().unwrap().len(), 32);

    let (s, _) = get(&f.router, &format!("/media/{}", "0".repeat(64))).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = get(&f.router, "/media/..%2F..%2Fetc%2Fpasswd").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn hashset_blocks_media_and_thumbs() {
    let blocked = std::sync::Mutex::new(String::new());
    let f = fixture_with(|dir, opts| {
        // The hash of the first photo is deterministic; hash set via --hashset.
        let img = demo::png(0, 48, 40);
        let sha = flown6_catalog::sha256_hex(&img);
        let p = dir.join("set.txt");
        std::fs::write(&p, format!("# Testset\n{}\n", sha.to_uppercase())).unwrap();
        opts.hashset = Some(p);
        *blocked.lock().unwrap() = sha;
    });
    let sha = blocked.lock().unwrap().clone();
    let (s, v) = get(&f.router, &format!("/media/{sha}")).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(v["blocked"], true);
    assert_eq!(v["sha256"], sha);
    let (s, _) = get(&f.router, &format!("/media/{sha}/thumb")).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let g = get_ok(
        &f.router,
        "/api/artifacts?description=android/org.example.gallery/photos&limit=50",
    )
    .await;
    let m = g["rows"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|r| r["media"].as_array().unwrap().clone())
        .find(|m| m["sha256"] == sha.as_str())
        .unwrap();
    assert_eq!(m["blocked"], true);
    assert!(m["available"].is_null());
    let meta = get_ok(&f.router, "/api/meta").await;
    assert_eq!(meta["hashset"]["count"], 1);
    // A given but missing hash set is an input error
    let dir = tempfile::tempdir().unwrap();
    let d = demo::build(&dir.path().join("case.db"));
    let mut o = ViewOptions::new(&d.case);
    o.hashset = Some(dir.path().join("fehlt.txt"));
    assert!(flown6_view::prepare(&o).err().unwrap().is_input_error());
}

#[tokio::test]
async fn sidecar_writes_leave_case_file_untouched() {
    let f = fixture();
    let case = f.demo.case.clone();
    let before = flown6_case::file_sha256(&case).unwrap();
    let mtime_before = std::fs::metadata(&case).unwrap().modified().unwrap();

    let (s, tag) = post(
        &f.router,
        "/api/tags",
        json!({ "name": "relevant", "color": "#3b82f6" }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{tag}");
    let tag_id = tag["id"].as_i64().unwrap();
    let (s, _) = post(&f.router, "/api/tags", json!({ "name": "relevant" })).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = post(
        &f.router,
        "/api/tags",
        json!({ "targets": ["a:1"], "tagId": 999_999, "on": true }),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = post(
        &f.router,
        "/api/reports",
        json!({ "tagIds": [999_999], "formats": ["pdf"], "provenance": false }),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = post(&f.router, "/api/tags", json!({ "targets": ["a:1", "a:2", "t:android/org.example.chat/messages|Bergtour Planung"], "tagId": tag_id, "on": true })).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = post(
        &f.router,
        "/api/tags",
        json!({ "targets": ["x:1"], "tagId": tag_id, "on": true }),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, note) = post(
        &f.router,
        "/api/notes",
        json!({ "target": "a:1", "text": "Sonnenaufgang prüfen" }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(note["author"], "Prüferin");
    let (s, _) = post(
        &f.router,
        "/api/bookmarks",
        json!({ "target": "a:2", "on": true }),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    // Media visible by default (ADR 0015); blurred only on request, then revealable one by one.
    let u = get_ok(&f.router, "/api/settings/unblur").await;
    assert_eq!(u["all"], true);
    let (s, u) = post(&f.router, "/api/settings/unblur", json!({ "all": false })).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(u["all"], false);
    let (s, u) = post(
        &f.router,
        "/api/settings/unblur",
        json!({ "image": f.demo.stored_media[0], "on": true }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(u["images"][0], f.demo.stored_media[0].as_str());
    let (s, rep) = post(
        &f.router,
        "/api/reports",
        json!({ "tagIds": [tag_id], "formats": ["pdf", "docx"], "provenance": true }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{rep}");
    // The list names who created the report.
    let list = get_ok(&f.router, "/api/reports").await;
    assert_eq!(list["reports"][0]["author"], "Prüferin");
    let (s, h, pdf) = call(
        &f.router,
        Request::get(format!("/api/reports/{}/file?format=pdf", rep["id"]))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(h[header::CONTENT_TYPE], "application/pdf");
    assert!(pdf.starts_with(b"%PDF"));
    assert!(support::pdf_text::pdf_text(&pdf).contains("Bergtour Planung"));

    // Reading via the attached sidecar
    let tagged = get_ok(
        &f.router,
        &format!("/api/artifacts?tagMode=with&tags={tag_id}"),
    )
    .await;
    assert_eq!(tagged["total"], 2);
    assert_eq!(
        tagged["rows"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["comments"] == 1)
            .count(),
        1
    );
    let untagged = get_ok(&f.router, "/api/artifacts?tagMode=none").await;
    assert_eq!(untagged["total"], 107);
    let commented = get_ok(&f.router, "/api/artifacts?commentMode=any").await;
    assert_eq!(commented["total"], 1);
    let bm = get_ok(&f.router, "/api/artifacts?bookmarked=only").await;
    assert_eq!(bm["rows"][0]["bookmarked"], true);
    let threads = get_ok(
        &f.router,
        &format!("/api/threads?tagMode=with&tags={tag_id}"),
    )
    .await;
    assert_eq!(threads["total"], 1);
    // The bookmark is the tag "Lesezeichen"; "relevant" has three targets.
    let tags = get_ok(&f.router, "/api/tags").await;
    let relevant = tags["tags"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "relevant")
        .unwrap();
    assert_eq!(relevant["count"], 3);
    let notes = get_ok(&f.router, "/api/notes?target=a:1").await;
    assert_eq!(notes["notes"][0]["text"], "Sonnenaufgang prüfen");

    let (s, _, _) = call(
        &f.router,
        Request::delete(format!("/api/notes/{}", note["id"]))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);

    assert_eq!(
        flown6_case::file_sha256(&case).unwrap(),
        before,
        "case.db must never be written"
    );
    assert_eq!(
        std::fs::metadata(&case).unwrap().modified().unwrap(),
        mtime_before
    );
    assert!(flown6_case::store::default_notes(&case).is_file());
    for suffix in ["-wal", "-journal", "-shm"] {
        assert!(!Path::new(&format!("{}{suffix}", case.display())).exists());
    }
}

#[tokio::test]
async fn frontend_is_embedded_with_strict_csp() {
    let f = fixture();
    let (s, h, b) = call(&f.router, Request::get("/").body(Body::empty()).unwrap()).await;
    assert_eq!(s, StatusCode::OK);
    assert!(String::from_utf8_lossy(&b).contains("<div id=\"root\">"));
    let csp = h[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
    assert!(csp.contains("default-src 'self'") && csp.contains("connect-src 'self'"));
    let (s, _) = get(&f.router, "/api/gibtsnicht").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[test]
fn binds_only_to_loopback() {
    let l = flown6_view::bind_localhost(None).unwrap();
    let addr = l.local_addr().unwrap();
    assert_eq!(
        addr.ip(),
        std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
    );
    assert_ne!(addr.port(), 0);
    // fixed port likewise only on 127.0.0.1
    let port = addr.port();
    drop(l);
    let l = flown6_view::bind_localhost(Some(port)).unwrap();
    assert_eq!(
        l.local_addr().unwrap().to_string(),
        format!("127.0.0.1:{port}")
    );
}

#[test]
fn html_export_is_self_contained() {
    let dir = tempfile::tempdir().unwrap();
    let d = demo::build(&dir.path().join("case.db"));
    // Sidecar with a tag so that notes.json is created
    {
        let state = flown6_view::prepare(&ViewOptions::new(&d.case)).unwrap();
        // Binding (and the one-time rewrite of old `a:` targets) runs in the background after
        // hashing: wait for it, or it could rewrite the old target inserted below.
        let _ = state.notes_warning();
        let n = state.notes.lock().unwrap();
        let t = n.create_tag("export", "#10b981", "x").unwrap();
        n.set_tag(
            &[format!("r:{}", record_key_of(&d.case, 3))],
            t.id,
            true,
            "x",
        )
        .unwrap();
    }
    // An old target `a:<id>` (row number) in the sidecar of the same case file: appears in the export
    // as `r:<record_key>`; the sidecar stays unchanged.
    let sidecar = flown6_case::store::default_notes(&d.case);
    rusqlite::Connection::open(&sidecar)
        .unwrap()
        .execute(
            "INSERT INTO tag_links(target, artifact_id, tag_id, author, created_at) VALUES ('a:4', 4, 1, 'x', 0)",
            [],
        )
        .unwrap();
    let before = flown6_case::file_sha256(&d.case).unwrap();
    let out = dir.path().join("html");
    let report =
        flown6_view::export_html(&d.case, &out, flown6_view::HtmlExportOptions::default()).unwrap();
    assert_eq!(
        flown6_case::file_sha256(&out.join("case.db")).unwrap(),
        before
    );
    assert_eq!(flown6_case::file_sha256(&d.case).unwrap(), before);
    assert_eq!(report.media_copied, 7);
    assert_eq!(report.media_missing, vec![d.missing_media.clone()]);
    assert!(report.notes_exported);
    let notes: Value =
        serde_json::from_slice(&std::fs::read(out.join("notes.json")).unwrap()).unwrap();
    let mut targets: Vec<String> = notes["links"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["target"].as_str().unwrap().to_string())
        .collect();
    targets.sort();
    let mut want = vec![
        format!("r:{}", record_key_of(&d.case, 3)),
        format!("r:{}", record_key_of(&d.case, 4)),
    ];
    want.sort();
    assert_eq!(targets, want);
    let legacy: i64 = rusqlite::Connection::open(&sidecar)
        .unwrap()
        .query_row(
            "SELECT count(*) FROM tag_links WHERE target = 'a:4'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(legacy, 1, "export does not write into the sidecar");
    let html = std::fs::read_to_string(out.join("index.html")).unwrap();
    assert!(html.contains("id=\"flown6-export\""));
    assert!(html.contains("id=\"flown6-sqljs-wasm\""));
    assert!(
        html.contains("AGFzbQ"),
        "WebAssembly (\\0asm) embedded as Base64"
    );
    assert!(!html.contains("src=\"/assets"), "no external scripts");
    assert!(!html.contains("href=\"/assets"), "no external styles");
    assert!(!html.contains("url(/fonts"), "Schriften eingebettet");
    assert!(html.contains("Content-Security-Policy"));
    for e in std::fs::read_dir(out.join("media")).unwrap() {
        let e = e.unwrap();
        assert_eq!(
            format!("{}.bin", flown6_case::file_sha256(&e.path()).unwrap()),
            e.file_name().to_string_lossy()
        );
    }

    // Size limit: above it only hash and path
    let out2 = dir.path().join("html2");
    let r2 = flown6_view::export_html(
        &d.case,
        &out2,
        flown6_view::HtmlExportOptions {
            max_media_bytes: 10,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(r2.media_copied, 0);
    assert_eq!(r2.media_too_large.len(), 8);
    // Export into the directory of the case file itself is rejected
    assert!(
        flown6_view::export_html(
            &d.case,
            dir.path(),
            flown6_view::HtmlExportOptions::default()
        )
        .is_err()
    );
}

/// Deleted (recovered) records, Q3: marked, counted, filterable; shown by default.
#[tokio::test]
async fn deleted_records_are_marked_counted_and_filterable() {
    let f = fixture();
    let hist = "android%2Forg.example.browser%2Fhistory";
    let all = get_ok(&f.router, &format!("/api/artifacts?description={hist}")).await;
    assert_eq!(all["total"], 30);
    let rows = all["rows"].as_array().unwrap();
    let marked: Vec<&Value> = rows.iter().filter(|r| r["deleted"] == true).collect();
    assert_eq!(marked.len(), 4);
    assert!(
        marked
            .iter()
            .all(|r| r["sourceRef"].as_str().unwrap().starts_with("recovered:"))
    );
    assert!(
        rows.iter()
            .filter(|r| r["deleted"] == false)
            .all(|r| r["sourceRef"].as_str().unwrap().starts_with("rowid:"))
    );
    let only = get_ok(
        &f.router,
        &format!("/api/artifacts?description={hist}&deleted=only"),
    )
    .await;
    assert_eq!(only["total"], 4);
    let without = get_ok(
        &f.router,
        &format!("/api/artifacts?description={hist}&deleted=exclude"),
    )
    .await;
    assert_eq!(without["total"], 26);
    let tree = get_ok(&f.router, "/api/tree").await;
    let item = tree["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["descriptionId"] == "android/org.example.browser/history")
        .unwrap();
    assert_eq!(item["count"], 30);
    assert_eq!(item["deleted"], 4);
    let chat = tree["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["descriptionId"] != "android/org.example.browser/history")
        .unwrap();
    assert_eq!(chat["deleted"], 0);
    let d = get_ok(&f.router, &format!("/api/artifacts/{}", marked[0]["id"])).await;
    assert_eq!(d["deleted"], true);
}

/// Waits until no list match is running any more.
async fn wait_lists(r: &axum::Router) -> Value {
    for _ in 0..500 {
        let v = get_ok(r, "/api/lists").await;
        let busy = v["lists"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| matches!(l["status"].as_str(), Some("matching" | "new" | "stale")));
        if !busy {
            return v;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("list match does not end");
}

/// G4: the full-text index covers the raw JSON; a word that is only a key name or `null` must
/// not hit every record of a kind, neither in the search nor in a keyword list. Real values
/// (also a prefix of a key name) still hit.
#[tokio::test]
async fn search_and_keyword_lists_match_values_not_key_names() {
    let f = fixture();
    let total = |q: &str| {
        let r = &f.router;
        let q = q.to_string();
        async move {
            get_ok(r, &format!("/api/artifacts?q={q}&limit=1")).await["total"]
                .as_i64()
                .unwrap()
        }
    };
    assert_eq!(total("visit_count").await, 0);
    assert_eq!(total("null").await, 0);
    assert_eq!(total("caption").await, 0);
    assert!(total("Proviant").await > 0);
    // The same hits in the tree counts and the timeline as in the list.
    let tree = get_ok(&f.router, "/api/tree?q=visit_count").await;
    let n: i64 = tree["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["count"].as_i64())
        .sum();
    assert_eq!(n, 0, "{tree}");
    let (s, v) = post(
        &f.router,
        "/api/lists",
        json!({ "name": "Keys", "kind": "keyword", "raw": "visit_count\nnull\nProviant\n" }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let id = v["list"]["id"].as_i64().unwrap();
    wait_lists(&f.router).await;
    let m = get_ok(&f.router, &format!("/api/lists/{id}/matches")).await;
    let values: Vec<&str> = m["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["value"].as_str().unwrap())
        .collect();
    assert_eq!(values, ["Proviant"], "{m}");
}

/// G10: list filters through the kept ID sets give exactly what the SQL gives (lists with and
/// without, alerts, known), and a new match of the list is seen at once (revision).
#[tokio::test]
async fn list_filter_id_sets_match_the_sql() {
    use flown6_query::list_sets::set_fast_min_hits;
    let f = fixture();
    let sha = flown6_catalog::sha256_hex(&demo::png(0, 48, 40));
    let mut ids = vec![];
    for (name, policy, raw) in [
        ("A", "alert", sha.clone()),
        ("K", "known", sha.clone()),
        ("W", "alert", "Proviant\n".to_string()),
    ] {
        let (s, v) = post(
            &f.router,
            "/api/lists",
            json!({ "name": name, "kind": if name == "W" { "keyword" } else { "hash" }, "policy": policy, "raw": raw }),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        ids.push(v["list"]["id"].as_i64().unwrap());
    }
    wait_lists(&f.router).await;
    let queries = [
        format!("lists={}", ids[2]),
        format!("lists={},{}", ids[0], ids[2]),
        format!("lists={}&listMode=without", ids[2]),
        "alerts=only".to_string(),
        "known=exclude".to_string(),
        "known=only".to_string(),
        format!("lists={}&group=communication", ids[2]),
    ];
    let page = |r: &Value| -> (i64, Vec<i64>) {
        (
            r["total"].as_i64().unwrap(),
            r["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x["id"].as_i64().unwrap())
                .collect(),
        )
    };
    let mut by_sql = vec![];
    set_fast_min_hits(i64::MAX);
    for q in &queries {
        by_sql.push(page(
            &get_ok(&f.router, &format!("/api/artifacts?{q}&limit=500")).await,
        ));
    }
    set_fast_min_hits(0);
    for (q, want) in queries.iter().zip(&by_sql) {
        let got = page(&get_ok(&f.router, &format!("/api/artifacts?{q}&limit=500")).await);
        assert_eq!(&got, want, "{q}");
        assert!(want.0 > 0, "{q}");
    }
    // Another policy of a list: the sets by policy follow at once (revision).
    let (s, _, _) = call(
        &f.router,
        Request::patch(format!("/api/lists/{}", ids[0]))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "name": "A", "policy": "known" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert!(s.is_success(), "{s}");
    let alerts = page(&get_ok(&f.router, "/api/artifacts?alerts=only&limit=500").await);
    set_fast_min_hits(i64::MAX);
    let want = page(&get_ok(&f.router, "/api/artifacts?alerts=only&limit=500").await);
    set_fast_min_hits(flown6_query::list_sets::FAST_MIN_HITS);
    assert_eq!(alerts, want);
    assert!(want.0 < by_sql[3].0, "{want:?}");
}

#[tokio::test]
async fn list_matching_marks_filters_and_blocks() {
    let f = fixture();
    let sha = flown6_catalog::sha256_hex(&demo::png(0, 48, 40));
    let total = get_ok(&f.router, "/api/artifacts?limit=1").await["total"]
        .as_i64()
        .unwrap();

    // Hash list "Highlight": the photo and the message with this attachment.
    let (s, v) = post(
        &f.router,
        "/api/lists",
        json!({ "name": "Fallbilder", "kind": "hash", "policy": "alert",
                "raw": format!("{} Foto 0\nkein-hash\n", sha.to_uppercase()) }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["rejected"], 1);
    let alert_id = v["list"]["id"].as_i64().unwrap();
    let lists = wait_lists(&f.router).await;
    let l = &lists["lists"][0];
    assert_eq!(l["status"], "ready", "{l}");
    assert_eq!(l["fileHits"], 1);
    assert_eq!(l["hits"], 2);

    let only = get_ok(&f.router, "/api/artifacts?alerts=only&limit=50").await;
    assert_eq!(only["total"], 2);
    for r in only["rows"].as_array().unwrap() {
        assert_eq!(r["lists"], json!([alert_id]), "{r}");
    }
    let by_list = get_ok(
        &f.router,
        &format!("/api/artifacts?lists={alert_id}&limit=1"),
    )
    .await;
    assert_eq!(by_list["total"], 2);
    let without = get_ok(
        &f.router,
        &format!("/api/artifacts?lists={alert_id}&listMode=without&limit=1"),
    )
    .await;
    assert_eq!(without["total"].as_i64().unwrap(), total - 2);
    let tree = get_ok(&f.router, "/api/tree").await;
    let alerts: i64 = tree["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["alerts"].as_i64())
        .sum();
    assert_eq!(alerts, 2);
    let id = only["rows"][0]["id"].as_i64().unwrap();
    let d = get_ok(&f.router, &format!("/api/artifacts/{id}")).await;
    assert_eq!(d["listHits"][0]["name"], "Fallbilder");
    assert_eq!(d["listHits"][0]["value"], sha.as_str());
    let m = get_ok(&f.router, &format!("/api/lists/{alert_id}/matches")).await;
    assert_eq!(m["matches"][0]["records"], 2);
    assert_eq!(m["matches"][0]["files"], 1);
    assert_eq!(m["matches"][0]["label"], "Foto 0");
    assert_eq!(m["matches"][0]["samples"].as_array().unwrap().len(), 2);

    // "Known": hide or show only.
    let (s, _) = post(
        &f.router,
        "/api/lists",
        json!({ "name": "Bekannt", "kind": "hash", "policy": "known", "raw": sha }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    wait_lists(&f.router).await;
    let ex = get_ok(&f.router, "/api/artifacts?known=exclude&limit=1").await;
    assert_eq!(ex["total"].as_i64().unwrap(), total - 2);
    let kn = get_ok(&f.router, "/api/artifacts?known=only&limit=1").await;
    assert_eq!(kn["total"], 2);

    // Term list: the same hits as the search.
    let q = get_ok(&f.router, "/api/artifacts?q=Proviant&limit=1").await["total"]
        .as_i64()
        .unwrap();
    assert!(q > 0);
    let (s, v) = post(
        &f.router,
        "/api/lists",
        json!({ "name": "Begriffe", "kind": "keyword", "raw": "Proviant\n/quill@example\\.org/\n" }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let kw = v["list"]["id"].as_i64().unwrap();
    // Pasted text: its SHA-256 is the provenance of the list.
    let pasted = "Proviant\n/quill@example\\.org/\n";
    assert_eq!(
        v["list"]["sourceSha256"],
        flown6_catalog::sha256_hex(pasted.as_bytes()),
        "{v}"
    );
    wait_lists(&f.router).await;
    let hits = get_ok(&f.router, &format!("/api/artifacts?lists={kw}&limit=1")).await;
    assert!(hits["total"].as_i64().unwrap() >= q);
    let m = get_ok(&f.router, &format!("/api/lists/{kw}/matches")).await;
    let re = m["matches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["value"] == "/quill@example\\.org/")
        .unwrap();
    assert!(re["records"].as_i64().unwrap() > 0);
    // Term lists always highlight.
    let (s, _) = post(
        &f.router,
        "/api/lists",
        json!({ "name": "x", "kind": "keyword", "policy": "known", "raw": "a" }),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // "Block": media not revealable, as with the hash set.
    let (s, _) = post(
        &f.router,
        "/api/lists",
        json!({ "name": "Sperre", "kind": "hash", "policy": "block", "raw": sha }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    wait_lists(&f.router).await;
    let (s, _) = get(&f.router, &format!("/media/{sha}/thumb")).await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    // Deleting removes hits and block.
    let lists = get_ok(&f.router, "/api/lists").await;
    for l in lists["lists"].as_array().unwrap() {
        let (s, _, _) = call(
            &f.router,
            Request::delete(format!("/api/lists/{}", l["id"]))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
    }
    let only = get_ok(&f.router, "/api/artifacts?alerts=only&limit=1").await;
    assert_eq!(only["total"], 0);
    let (s, _) = get(&f.router, &format!("/media/{sha}/thumb")).await;
    assert_ne!(s, StatusCode::FORBIDDEN);
}

/// Waits until the similarity index is ready.
async fn wait_similarity(r: &axum::Router) -> Value {
    for _ in 0..500 {
        let v = get_ok(r, "/api/similarity").await;
        if v["state"] != "running" {
            return v;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("similarity index does not end");
}

#[tokio::test]
async fn similarity_index_copies_and_pdq_lists() {
    let f = fixture();
    let s = wait_similarity(&f.router).await;
    assert_eq!(s["state"], "current", "{s}");
    assert_eq!(s["inCaseFile"], true);
    assert_eq!(s["indexed"], s["images"]);
    let img = demo::png(0, 48, 40);
    let sha = flown6_catalog::sha256_hex(&img);
    let c = get_ok(&f.router, &format!("/api/media/{sha}/copies")).await;
    assert_eq!(c["indexed"], true, "{c}");
    assert_eq!(c["tooUniform"], false, "{c}");
    assert!(s["tooUniform"].is_u64(), "{s}");
    // Photo in the gallery and as an attachment of a message.
    assert_eq!(c["locationsTotal"], 2, "{c}");
    let fields: Vec<&str> = c["locations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["field"].as_str().unwrap())
        .collect();
    assert!(
        fields.contains(&"file") && fields.contains(&"attachment"),
        "{c}"
    );
    // PDQ list: the same image hits with distance 0.
    let p = flown6_case::pdq::from_bytes(&img).unwrap();
    assert!(p.quality >= flown6_case::pdq::MIN_QUALITY, "{}", p.quality);
    let (st, v) = post(
        &f.router,
        "/api/lists",
        json!({ "name": "Bekannte Bilder", "kind": "pdq", "policy": "alert", "raw": format!("{} Vorlage\n", p.pdq) }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let id = v["list"]["id"].as_i64().unwrap();
    let l = wait_lists(&f.router).await;
    assert_eq!(l["lists"][0]["status"], "ready", "{l}");
    let m = get_ok(&f.router, &format!("/api/lists/{id}/matches")).await;
    let hit = &m["matches"][0];
    assert_eq!(hit["value"], p.pdq.as_str());
    assert_eq!(hit["minDistance"], 0, "{m}");
    assert!(hit["records"].as_i64().unwrap() >= 2, "{m}");
}

#[tokio::test]
async fn similarity_is_computed_into_sidecar_for_older_cases() {
    let f = fixture_with(|dir, _| {
        // Case file as before schema 7: without hashes.
        let c = rusqlite::Connection::open(dir.join("case.db")).unwrap();
        c.execute_batch(
            "DELETE FROM perceptual; UPDATE meta SET value = '6' WHERE key = 'schema_version';",
        )
        .unwrap();
    });
    let s = wait_similarity(&f.router).await;
    assert_eq!(s["state"], "missing", "{s}");
    assert_eq!(s["canCompute"], true, "{s}");
    let (st, _) = post(&f.router, "/api/similarity/compute", json!({})).await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let mut s = Value::Null;
    for _ in 0..500 {
        s = wait_similarity(&f.router).await;
        if s["state"] != "missing" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    // Only media in the store are readable without an image; the rest counts as not readable.
    assert_eq!(
        s["indexed"].as_i64().unwrap(),
        f.demo.stored_media.len() as i64,
        "{s}"
    );
    assert_eq!(s["state"], "current", "{s}");
    let sha = &f.demo.stored_media[0];
    let c = get_ok(&f.router, &format!("/api/media/{sha}/copies")).await;
    assert_eq!(c["indexed"], true);
}

#[tokio::test]
async fn relations_connect_owner_and_participants() {
    let f = fixture();
    let r = get_ok(&f.router, "/api/relations").await;
    let nodes = r["nodes"].as_array().unwrap();
    // Focus: the device and its user (derived), plus the strongest counterparts.
    assert!(nodes.iter().any(|n| n["id"] == "person:nutzer"), "{r}");
    assert!(nodes.iter().any(|n| n["id"] == "geraet"), "{r}");
    assert!(r["messages"].as_i64().unwrap() >= 42, "{r}");
    let edges = r["edges"].as_array().unwrap();
    assert!(!edges.is_empty());
    // Every message of the device user connects him with the participants of his conversation.
    assert!(
        edges
            .iter()
            .any(|e| (e["a"] == "person:nutzer" || e["b"] == "person:nutzer")
                && e["kinds"]["message"].as_i64().unwrap_or(0) > 0),
        "{r}"
    );
    // Filters apply: only one conversation via the search.
    let q = get_ok(&f.router, "/api/relations?q=Proviant").await;
    assert!(q["messages"].as_i64().unwrap() < r["messages"].as_i64().unwrap());
}

#[tokio::test]
async fn dedupe_keeps_one_record_per_identical_content() {
    let f = fixture_with(|dir, _| {
        // One message additionally as "recovered" with the same content.
        let c = rusqlite::Connection::open(dir.join("case.db")).unwrap();
        c.execute_batch(
            "INSERT INTO artifacts(description_id, source_file_id, source_ref, ts, data, error, record_key, time_raw) \
             SELECT description_id, source_file_id, 'recovered:wal1:' || source_ref, ts, data, error, record_key || '.9', time_raw \
             FROM artifacts WHERE description_id = 'android/org.example.chat/messages' ORDER BY id LIMIT 1; \
             UPDATE description_stats SET n = n + 1, deleted = deleted + 1 \
             WHERE description_id = 'android/org.example.chat/messages';",
        )
        .unwrap();
        // A record with media, recovered with the same content: with its timeline events
        // and media links (derived counters updated as the writer would).
        c.execute_batch(
            "CREATE TEMP TABLE orig AS SELECT min(artifact_id) AS id FROM artifact_media; \
             INSERT INTO artifacts(description_id, source_file_id, source_ref, ts, data, error, record_key, time_raw) \
             SELECT description_id, source_file_id, 'recovered:wal1:' || source_ref, ts, data, error, record_key || '.9', time_raw \
             FROM artifacts WHERE id = (SELECT id FROM orig); \
             CREATE TEMP TABLE dupl AS SELECT max(id) AS id FROM artifacts; \
             INSERT INTO artifact_media(artifact_id, media_sha256, field) \
             SELECT (SELECT id FROM dupl), media_sha256, field FROM artifact_media WHERE artifact_id = (SELECT id FROM orig); \
             INSERT INTO events(t, artifact_id, f) \
             SELECT t, (SELECT id FROM dupl), f FROM events WHERE artifact_id = (SELECT id FROM orig); \
             UPDATE event_fields SET n = n + 1, max_id = (SELECT id FROM dupl) \
             WHERE id IN (SELECT f FROM events WHERE artifact_id = (SELECT id FROM dupl)); \
             UPDATE description_stats SET n = n + 1, deleted = deleted + 1 \
             WHERE description_id = (SELECT description_id FROM artifacts WHERE id = (SELECT id FROM dupl));",
        )
        .unwrap();
        // Recompute duplicates as at the end of the run (schema 8).
        c.execute_batch("DELETE FROM duplicates; DELETE FROM dup_groups; DELETE FROM media_sets")
            .unwrap();
        flown6_case::derived::duplicates(&c, &[]).unwrap();
        flown6_case::derived::media_sets(&c, "main", "", None, None).unwrap();
        // The search index as the writer would have it for the records added here.
        c.execute_batch(
            "INSERT INTO artifacts_fts(rowid, data) SELECT a.id, a.data FROM duplicates d \
             JOIN artifacts a ON a.id = d.artifact_id \
             WHERE a.id NOT IN (SELECT id FROM artifacts_fts_docsize)",
        )
        .unwrap();
    });
    // Timeline and "with media" with "Merge duplicates" come from precomputed numbers: the same
    // as counted directly.
    {
        let c = flown6_case::open_read_only(&f.demo.case).unwrap();
        let n = |sql: &str| -> i64 { c.query_row(sql, [], |r| r.get(0)).unwrap() };
        let not_dup = "NOT EXISTS (SELECT 1 FROM duplicates d WHERE d.artifact_id = x)";
        let events = n(&format!(
            "SELECT count(*) FROM events e WHERE {}",
            not_dup.replace('x', "e.artifact_id")
        ));
        let media = n(&format!(
            "SELECT count(DISTINCT am.artifact_id) FROM artifact_media am WHERE {}",
            not_dup.replace('x', "am.artifact_id")
        ));
        let all_media = n("SELECT count(DISTINCT artifact_id) FROM artifact_media");
        assert!(media < all_media, "the duplicate has media");
        let tl = get_ok(&f.router, "/api/timeline/events?dedupe=1&limit=1").await;
        let tl0 = get_ok(&f.router, "/api/timeline/events?limit=1").await;
        assert_eq!(tl["total"], events);
        assert!(tl["total"].as_i64() < tl0["total"].as_i64());
        // Lanes: the duplicates' events fewer, over the same span.
        let lanes = |v: &Value| -> i64 {
            v["lanes"]
                .as_object()
                .unwrap()
                .values()
                .flat_map(|a| a.as_array().unwrap().iter().map(|n| n.as_i64().unwrap()))
                .sum()
        };
        let all_events = n("SELECT count(*) FROM events");
        let (from, to) = (
            n("SELECT min(t) FROM events"),
            n("SELECT max(t) FROM events") + 1,
        );
        let l1 = get_ok(
            &f.router,
            &format!("/api/timeline/lanes?dedupe=1&buckets=50&from={from}&to={to}"),
        )
        .await;
        let l0 = get_ok(
            &f.router,
            &format!("/api/timeline/lanes?buckets=50&from={from}&to={to}"),
        )
        .await;
        assert_eq!(lanes(&l0), all_events);
        assert_eq!(lanes(&l1), events, "{l1}");
        let m = get_ok(&f.router, "/api/artifacts?hasMedia=1&dedupe=1&limit=1").await;
        assert_eq!(m["total"], media);
        let m0 = get_ok(&f.router, "/api/artifacts?hasMedia=1&limit=1").await;
        assert_eq!(m0["total"], all_media);
    }
    let d = "android/org.example.chat/messages";
    // The inserted row is deleted and a duplicate.
    let del = get_ok(
        &f.router,
        &format!("/api/artifacts?description={d}&deleted=only&limit=1"),
    )
    .await;
    assert_eq!(del["total"], 1);
    let one = get_ok(
        &f.router,
        &format!("/api/artifacts?description={d}&dedupe=1&limit=500"),
    )
    .await;
    assert_eq!(one["total"], 42);
    // Without merging both; navigation via the counters minus the duplicates.
    let both = get_ok(
        &f.router,
        &format!("/api/artifacts?description={d}&limit=1"),
    )
    .await;
    assert_eq!(both["total"], 43);
    let tree = get_ok(&f.router, "/api/tree?dedupe=1").await;
    let item = tree["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["descriptionId"] == d)
        .unwrap();
    assert_eq!(
        (item["count"].as_i64(), item["deleted"].as_i64()),
        (Some(42), Some(0)),
        "{tree}"
    );
    // The same numbers as live over all records (list without scope).
    let all_live = get_ok(&f.router, "/api/artifacts?dedupe=1&q=&limit=1").await;
    let all_plain = get_ok(&f.router, "/api/artifacts?limit=1").await;
    assert_eq!(
        all_live["total"].as_i64().unwrap() + 2,
        all_plain["total"].as_i64().unwrap()
    );
    // Histogram: two records (the two duplicates) fewer than without merging.
    let h1 = get_ok(&f.router, "/api/artifacts/histogram?dedupe=1").await;
    let h0 = get_ok(&f.router, "/api/artifacts/histogram").await;
    let sum = |h: &Value| {
        h["counts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n.as_i64().unwrap())
            .sum::<i64>()
    };
    assert_eq!(sum(&h1) + 2, sum(&h0));
    assert_eq!((&h1["min"], &h1["max"]), (&h0["min"], &h0["max"]));
    // The non-deleted one stays.
    assert!(
        one["rows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["deleted"] == false)
    );
    // With a search the counts, the tree and the histogram are computed without the clause and
    // the matching duplicates taken off: the same numbers as `NOT EXISTS` over every hit.
    let c = flown6_case::open_read_only(&f.demo.case).unwrap();
    let data: String = c
        .query_row(
            "SELECT a.data FROM duplicates d JOIN artifacts a ON a.id = d.artifact_id LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let body: Value = serde_json::from_str(&data).unwrap();
    let word = body
        .as_object()
        .unwrap()
        .values()
        .filter_map(Value::as_str)
        .flat_map(|s| s.split(|ch: char| !ch.is_alphanumeric()))
        .find(|w| w.chars().count() >= 4 && w.chars().all(char::is_alphabetic))
        .unwrap()
        .to_string();
    let fts = flown6_view::query::fts_query(&word).unwrap();
    let count = |sql: &str| -> i64 { c.query_row(sql, [&fts], |r| r.get(0)).unwrap() };
    let hits = "a.id IN (SELECT rowid FROM artifacts_fts WHERE artifacts_fts MATCH ?1)";
    let kept = "NOT EXISTS (SELECT 1 FROM duplicates x WHERE x.artifact_id = a.id)";
    let want = count(&format!(
        "SELECT count(*) FROM artifacts a WHERE {hits} AND {kept}"
    ));
    let all = count(&format!("SELECT count(*) FROM artifacts a WHERE {hits}"));
    assert!(
        want < all,
        "the duplicate matches {word}: {want} of {all}, {data}"
    );
    let q = enc(&word);
    let list = get_ok(
        &f.router,
        &format!("/api/artifacts?q={q}&dedupe=1&limit=500"),
    )
    .await;
    assert_eq!(list["total"], want, "{word}");
    assert_eq!(list["rows"].as_array().unwrap().len() as i64, want);
    let tree = get_ok(&f.router, &format!("/api/tree?q={q}&dedupe=1")).await;
    let sum: i64 = tree["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["count"].as_i64().unwrap())
        .sum();
    assert_eq!(sum, want, "{tree}");
    let timed = count(&format!(
        "SELECT count(*) FROM artifacts a WHERE {hits} AND {kept} AND a.ts IS NOT NULL"
    ));
    let h = get_ok(
        &f.router,
        &format!("/api/artifacts/histogram?q={q}&dedupe=1"),
    )
    .await;
    assert_eq!(
        h["counts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n.as_i64().unwrap())
            .sum::<i64>(),
        timed
    );
    // Sorted by type or path: the ID runs without the duplicates, in the order without merging.
    let dups: Vec<i64> = c
        .prepare("SELECT artifact_id FROM duplicates")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    for sort in [
        "path.asc",
        "path.desc",
        "description.asc",
        "description.desc",
    ] {
        let ids = |v: &Value| -> Vec<i64> {
            v["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["id"].as_i64().unwrap())
                .collect()
        };
        let plain = get_ok(&f.router, &format!("/api/artifacts?sort={sort}&limit=5000")).await;
        let expect: Vec<i64> = ids(&plain)
            .into_iter()
            .filter(|id| !dups.contains(id))
            .collect();
        let merged = get_ok(
            &f.router,
            &format!("/api/artifacts?sort={sort}&dedupe=1&limit=5000"),
        )
        .await;
        assert_eq!(ids(&merged), expect, "{sort}");
        for offset in [0usize, 7, 40, expect.len() - 3] {
            let page = get_ok(
                &f.router,
                &format!("/api/artifacts?sort={sort}&dedupe=1&limit=9&offset={offset}"),
            )
            .await;
            let want: Vec<i64> = expect.iter().skip(offset).take(9).copied().collect();
            assert_eq!(ids(&page), want, "{sort} {offset}");
        }
    }
}

#[tokio::test]
async fn filesystem_view_from_case_paths() {
    let f = fixture();
    let root = get_ok(&f.router, "/api/files").await;
    assert_eq!(root["source"], "case");
    let dirs: Vec<&str> = root["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["name"].as_str().unwrap())
        .collect();
    assert!(dirs.contains(&"data") && dirs.contains(&"media"), "{root}");
    let cam = get_ok(&f.router, "/api/files?dir=media/0/DCIM/Camera").await;
    let files = cam["files"].as_array().unwrap();
    assert_eq!(files.len(), 8, "{cam}");
    assert!(
        files
            .iter()
            .all(|x| x["inCase"] == true && x["sha256"].is_string())
    );
    // Content without an image: only from the media store, with range.
    let stored = files
        .iter()
        .find(|x| x["media"].as_str() == Some(f.demo.stored_media[0].as_str()))
        .unwrap();
    let path = stored["path"].as_str().unwrap();
    let (s, h, b) = call(
        &f.router,
        Request::get(format!("/api/files/content?path={}", enc(path)))
            .header(header::RANGE, "bytes=0-7")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::PARTIAL_CONTENT);
    assert_eq!(b, b"\x89PNG\r\n\x1a\n");
    assert!(
        h[header::CONTENT_RANGE]
            .to_str()
            .unwrap()
            .starts_with("bytes 0-7/")
    );
    let (s, _) = get(
        &f.router,
        &format!(
            "/api/files/content?path={}",
            enc("data/data/org.example.chat/databases/chat.db")
        ),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // Search over paths
    let q = get_ok(&f.router, "/api/files?q=chat.db").await;
    assert_eq!(q["totalFiles"], 1);
}

#[tokio::test]
async fn filesystem_view_live_from_image() {
    let f = fixture_with(|dir, opts| {
        let img = dir.join("img");
        std::fs::create_dir_all(img.join("data/other")).unwrap();
        std::fs::write(img.join("data/other/notiz.txt"), b"Hallo Welt").unwrap();
        std::fs::write(img.join("readme.md"), b"# x").unwrap();
        opts.image = Some(img);
    });
    let root = get_ok(&f.router, "/api/files").await;
    assert_eq!(root["source"], "image");
    assert_eq!(root["imageFiles"], 2);
    // With an image the detail click does not re-read the source row (half a second per click
    // out of a zip); the source tab fetches it.
    let d = get_ok(&f.router, "/api/artifacts/1").await;
    assert_eq!(d["raw"]["deferred"], true);
    let raw = get_ok(&f.router, "/api/artifacts/1/raw").await;
    assert!(raw.get("deferred").is_none(), "{raw}");
    let d = get_ok(&f.router, "/api/files?dir=data/other").await;
    assert_eq!(d["files"][0]["name"], "notiz.txt");
    assert_eq!(d["files"][0]["inCase"], false);
    let (s, _, b) = call(
        &f.router,
        Request::get("/api/files/content?path=data/other/notiz.txt")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b, b"Hallo Welt");
}

/// The Explorer's OneNote tab (ADR 0092): a section read from the image into pages and the
/// paths of its embedded files; something else is refused, not shown as an empty notebook.
#[tokio::test]
async fn onenote_section_for_the_viewer() {
    let f = fixture_with(|dir, opts| {
        let img = dir.join("img");
        std::fs::create_dir_all(img.join("notes")).unwrap();
        let one = flown6_onenote::build::section(&[flown6_onenote::build::PageSpec {
            title: "Seite".into(),
            paragraphs: vec!["Hallo OneNote".into()],
            time: 1_796_652_522,
            attachment: Some(("a.txt".into(), b"Anhang".to_vec(), ".txt".into())),
            ..Default::default()
        }]);
        std::fs::write(img.join("notes/Abschnitt.one"), one).unwrap();
        std::fs::write(img.join("notes/plain.one"), b"no onenote here").unwrap();
        opts.image = Some(img);
    });
    let doc = get_ok(&f.router, "/api/files/onenote?path=notes/Abschnitt.one").await;
    assert_eq!(doc["kind"], "section");
    assert_eq!(doc["pages"][0]["title"], "Seite");
    assert_eq!(doc["pages"][0]["paragraphs"][0]["text"], "Hallo OneNote");
    assert_eq!(doc["filePaths"][0], "001 Seite/a.txt");
    let (s, _) = get(&f.router, "/api/files/onenote?path=notes/plain.one").await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, _) = get(&f.router, "/api/files/onenote?path=notes/missing.one").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

/// A file read straight from the image (not in the case) is hashed before it is served: the
/// hash set blocks it like a case file (SHA-256 or MD5), other image files stay readable.
#[tokio::test]
async fn hashset_blocks_image_file_not_in_case() {
    use md5::Digest;
    let md5 = flown6_catalog::hex(&md5::Md5::digest(b"geheim"));
    let f = fixture_with(|dir, opts| {
        let img = dir.join("img");
        std::fs::create_dir_all(img.join("data/other")).unwrap();
        std::fs::write(img.join("data/other/secret.txt"), b"geheim").unwrap();
        std::fs::write(img.join("data/other/plain.txt"), b"offen").unwrap();
        opts.image = Some(img);
        let p = dir.join("set.txt");
        std::fs::write(&p, format!("{md5}\n")).unwrap();
        opts.hashset = Some(p);
    });
    for _ in 0..2 {
        // The second request is answered from the per-session hash cache.
        let (s, _, b) = call(
            &f.router,
            Request::get("/api/files/content?path=data/other/secret.txt")
                .header(header::RANGE, "bytes=0-1")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert!(!b.starts_with(b"ge"));
    }
    let (s, _, b) = call(
        &f.router,
        Request::get("/api/files/content?path=data/other/plain.txt")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b, b"offen");
}

/// Someone at the browser access (ADR 0079) cannot name a file on the server as map; clearing
/// the setting is allowed.
#[tokio::test]
async fn map_config_refuses_server_path_from_browser() {
    let f = fixture();
    let req = |body: Value| {
        let mut r = Request::post("/api/map/config")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        r.extensions_mut().insert(flown6_view::api::NoLocalPaths);
        r
    };
    let (s, _, b) = call(&f.router, req(json!({ "pmtiles": "/etc/passwd" }))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{}", String::from_utf8_lossy(&b));
    let (s, _, _) = call(&f.router, req(json!({ "pmtiles": "" }))).await;
    assert_ne!(s, StatusCode::FORBIDDEN);
}

/// G13: "never go online" switches the online map off: status says so, the probe and the
/// tiles do not leave the machine, the detail map setting stays; only this computer may switch
/// it on again.
#[tokio::test]
async fn map_never_online_blocks_probe_and_tiles() {
    let f = fixture_with(|dir, opts| opts.config_dir = Some(dir.join("cfg")));
    let req = |body: Value, browser: bool| {
        let mut r = Request::post("/api/map/config")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        if browser {
            r.extensions_mut().insert(flown6_view::api::NoLocalPaths);
        }
        r
    };
    let st = get_ok(&f.router, "/api/map/status").await;
    assert_eq!(st["neverOnline"], false);
    let (s, _, b) = call(&f.router, req(json!({ "neverOnline": true }), true)).await;
    assert_eq!(s, StatusCode::OK, "{}", String::from_utf8_lossy(&b));
    let st = get_ok(&f.router, "/api/map/status").await;
    assert_eq!(st["neverOnline"], true);
    let on = get_ok(&f.router, "/api/map/online").await;
    assert_eq!(
        (on["osm"].as_bool(), on["neverOnline"].as_bool()),
        (Some(false), Some(true))
    );
    let (s, _, _) = call(
        &f.router,
        Request::get("/api/map/osm/0/0/0.png")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // Clearing the detail map leaves the switch; switching on again only locally.
    let (s, _, _) = call(&f.router, req(json!({ "pmtiles": null }), false)).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        get_ok(&f.router, "/api/map/status").await["neverOnline"],
        true
    );
    let (s, _, _) = call(&f.router, req(json!({ "neverOnline": false }), true)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, _) = call(&f.router, req(json!({ "neverOnline": false }), false)).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        get_ok(&f.router, "/api/map/status").await["neverOnline"],
        false
    );
}

#[tokio::test]
async fn report_shows_chats_thumbnails_and_limit() {
    let f = fixture();
    let (_, tag) = post(
        &f.router,
        "/api/tags",
        json!({ "name": "fall", "color": "#3b82f6" }),
    )
    .await;
    let tag_id = tag["id"].as_i64().unwrap();
    let photos = get_ok(
        &f.router,
        "/api/artifacts?description=android/org.example.gallery/photos&limit=3",
    )
    .await;
    let mut targets: Vec<String> = photos["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| format!("r:{}", r["recordKey"].as_str().unwrap()))
        .collect();
    targets.push("t:android/org.example.chat/messages|Bergtour Planung".into());
    let (s, _) = post(
        &f.router,
        "/api/tags",
        json!({ "targets": targets, "tagId": tag_id, "on": true }),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, rep) = post(
        &f.router,
        "/api/reports",
        json!({ "tagIds": [tag_id], "formats": ["pdf", "docx"], "provenance": true,
                "display": { "media": "thumbs", "messaging": "chat" }, "limit": 2 }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{rep}");
    let (s, _, pdf) = call(
        &f.router,
        Request::get(format!("/api/reports/{}/file?format=pdf", rep["id"]))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    // Thumbnails embedded (JPEG, unchanged), limit stated (3 photos, at most 2).
    assert!(pdf.windows(9).any(|w| w == b"DCTDecode"));
    let text = support::pdf_text::pdf_text(&pdf);
    assert!(text.contains("more not in the report"), "{text}");
    // Chat history: messages of the tagged conversation, likewise limited.
    assert!(text.contains("more messages not in the report"), "{text}");
    let (s, _, docx) = call(
        &f.router,
        Request::get(format!("/api/reports/{}/file?format=docx", rep["id"]))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let mut z = zip::ZipArchive::new(std::io::Cursor::new(docx)).unwrap();
    assert!(z.by_name("word/media/image1.jpeg").is_ok());
}

/// Comments on the reported assignments are in the PDF and the DOCX (with author), individually
/// tagged messages appear under the conversation they belong to, the outline endpoint counts
/// like the report, and deleting a tag with comments needs a confirmation.
#[tokio::test]
async fn report_carries_comments_and_names_conversations() {
    let f = fixture();
    let (_, tag) = post(
        &f.router,
        "/api/tags",
        json!({ "name": "Evidence", "color": "#3b82f6" }),
    )
    .await;
    let tag_id = tag["id"].as_i64().unwrap();
    let msgs = get_ok(
        &f.router,
        "/api/artifacts?description=android/org.example.chat/messages&limit=1",
    )
    .await;
    let msg = format!("r:{}", msgs["rows"][0]["recordKey"].as_str().unwrap());
    let thread = "t:android/org.example.chat/messages|Bergtour Planung";
    let (s, _) = post(
        &f.router,
        "/api/tags",
        json!({ "targets": [msg, thread], "tagId": tag_id, "on": true }),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    for (target, text) in [
        (&msg, "UNIQUECOMMENTXYZ suspect confirms"),
        (&thread.to_string(), "Whole chat relevant"),
    ] {
        let (s, v) = post(
            &f.router,
            "/api/notes",
            json!({ "target": target, "text": text, "tagId": tag_id }),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
    }
    // A comment on another tag of the same record is not part of this tag's section.
    let (s, _) = post(
        &f.router,
        "/api/notes",
        json!({ "target": msg, "text": "OTHERTAGCOMMENT" }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);

    let outline = get_ok(&f.router, &format!("/api/reports/outline?tag={tag_id}")).await;
    assert_eq!(
        outline["items"],
        json!([{ "descriptionId": "android/org.example.chat/messages", "count": 1 }])
    );

    let (s, rep) = post(
        &f.router,
        "/api/reports",
        json!({ "tagIds": [tag_id], "formats": ["pdf", "docx"], "provenance": true,
                "display": { "messaging": "chat" } }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{rep}");
    let (_, _, pdf) = call(
        &f.router,
        Request::get(format!("/api/reports/{}/file?format=pdf", rep["id"]))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    let text = support::pdf_text::pdf_text(&pdf);
    assert!(text.contains("UNIQUECOMMENTXYZ suspect confirms"), "{text}");
    assert!(text.contains("Whole chat relevant"), "{text}");
    assert!(text.contains("Prüferin"), "{text}");
    assert!(!text.contains("OTHERTAGCOMMENT"), "{text}");
    // The individually tagged message names its conversation.
    let thread_of_msg = msgs["rows"][0]["data"]["chat"].as_str().unwrap();
    assert!(
        text.contains(&format!("Conversation {thread_of_msg} · ")),
        "{text}"
    );
    let (_, _, docx) = call(
        &f.router,
        Request::get(format!("/api/reports/{}/file?format=docx", rep["id"]))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    let mut z = zip::ZipArchive::new(std::io::Cursor::new(docx)).unwrap();
    let mut xml = String::new();
    std::io::Read::read_to_string(&mut z.by_name("word/document.xml").unwrap(), &mut xml).unwrap();
    assert!(xml.contains("UNIQUECOMMENTXYZ suspect confirms"));
    assert!(xml.contains("Whole chat relevant"));

    // Without comments (report option): none, and the header says so.
    let (s, rep) = post(
        &f.router,
        "/api/reports",
        json!({ "tagIds": [tag_id], "formats": ["pdf"], "provenance": false, "comments": false }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{rep}");
    let (_, _, pdf) = call(
        &f.router,
        Request::get(format!("/api/reports/{}/file?format=pdf", rep["id"]))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    let text = support::pdf_text::pdf_text(&pdf);
    assert!(!text.contains("UNIQUECOMMENTXYZ"), "{text}");
    assert!(
        text.contains("Comments of the examiner not included"),
        "{text}"
    );

    // Deleting the tag would delete the comments: 409 first, then with confirmation.
    let del = |q: &'static str| {
        Request::delete(format!("/api/tags/{tag_id}{q}"))
            .body(Body::empty())
            .unwrap()
    };
    let (s, _, b) = call(&f.router, del("")).await;
    assert_eq!(s, StatusCode::CONFLICT);
    let v: Value = serde_json::from_slice(&b).unwrap();
    assert_eq!(v["code"], "comments");
    assert_eq!(v["comments"], 2);
    assert_eq!(
        get_ok(&f.router, "/api/tags").await["tags"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let (s, _, _) = call(&f.router, del("?deleteComments=true")).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    // A new tag does not take the deleted tag's ID (the reports still name it).
    let (_, t2) = post(&f.router, "/api/tags", json!({ "name": "Unrelated-new" })).await;
    assert!(t2["id"].as_i64().unwrap() > tag_id, "{t2}");
}

/// annotate-09: rename and recolour a tag (logged), delete a used tag only after the 409
/// that names its assignments.
#[tokio::test]
async fn tags_rename_recolour_and_confirmed_delete() {
    let f = fixture();
    let (_, tag) = post(
        &f.router,
        "/api/tags",
        json!({ "name": "Typo x", "color": "#ef4444" }),
    )
    .await;
    let id = tag["id"].as_i64().unwrap();
    let patch = |uri: String, body: Value| {
        Request::patch(uri)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let (s, _, b) = call(
        &f.router,
        patch(
            format!("/api/tags/{id}"),
            json!({ "name": " Checked ", "color": "#3B82F6" }),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{}", String::from_utf8_lossy(&b));
    let t: Value = serde_json::from_slice(&b).unwrap();
    assert_eq!(
        (t["name"].as_str(), t["color"].as_str()),
        (Some("Checked"), Some("#3b82f6"))
    );
    // Bad input, unknown tag, reserved names.
    for (uri, body, want) in [
        (
            format!("/api/tags/{id}"),
            json!({}),
            StatusCode::BAD_REQUEST,
        ),
        (
            format!("/api/tags/{id}"),
            json!({ "name": "" }),
            StatusCode::BAD_REQUEST,
        ),
        (
            format!("/api/tags/{id}"),
            json!({ "color": "red" }),
            StatusCode::BAD_REQUEST,
        ),
        (
            format!("/api/tags/{id}"),
            json!({ "name": "Lesezeichen" }),
            StatusCode::BAD_REQUEST,
        ),
        (
            "/api/tags/999999".to_string(),
            json!({ "name": "y" }),
            StatusCode::NOT_FOUND,
        ),
    ] {
        let (s, _, b) = call(&f.router, patch(uri.clone(), body.clone())).await;
        assert_eq!(s, want, "{uri} {body}: {}", String::from_utf8_lossy(&b));
    }
    let actions: Vec<(String, String)> = get_ok(&f.router, "/api/activity").await["activity"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|x| x["action"].as_str().unwrap().starts_with("tag.re"))
        .map(|x| {
            (
                x["action"].as_str().unwrap().into(),
                x["detail"].as_str().unwrap().into(),
            )
        })
        .collect();
    assert_eq!(
        actions,
        [
            (
                "tag.recolor".to_string(),
                "Checked: #ef4444 → #3b82f6".to_string()
            ),
            ("tag.rename".to_string(), "Typo x → Checked".to_string()),
        ]
    );
    // Assigned (no comments): DELETE answers 409 with the number of assignments first.
    let key = record_key_of(&f.demo.case, 1);
    let (s, _) = post(
        &f.router,
        "/api/tags",
        json!({ "targets": [format!("r:{key}")], "tagId": id, "on": true }),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let del = |q: &str| {
        Request::delete(format!("/api/tags/{id}{q}"))
            .body(Body::empty())
            .unwrap()
    };
    let (s, _, b) = call(&f.router, del("")).await;
    assert_eq!(s, StatusCode::CONFLICT);
    let v: Value = serde_json::from_slice(&b).unwrap();
    assert_eq!(
        (
            v["code"].as_str(),
            v["assignments"].as_i64(),
            v["comments"].as_i64()
        ),
        (Some("assignments"), Some(1), Some(0)),
        "{v}"
    );
    let (s, _, _) = call(&f.router, del("?confirm=true")).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _, _) = call(&f.router, del("?confirm=true")).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // An unused tag goes at once.
    let (_, t2) = post(&f.router, "/api/tags", json!({ "name": "unused" })).await;
    let (s, _, _) = call(
        &f.router,
        Request::delete(format!("/api/tags/{}", t2["id"]))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn activity_log_records_annotations_and_exports() {
    let f = fixture();
    let (_, tag) = post(
        &f.router,
        "/api/tags",
        json!({ "name": "prüfen", "color": "#3b82f6" }),
    )
    .await;
    let key = record_key_of(&f.demo.case, 1);
    let (s, _) = post(
        &f.router,
        "/api/tags",
        json!({ "targets": [format!("r:{key}")], "tagId": tag["id"], "on": true }),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _, _) = call(
        &f.router,
        Request::get("/api/artifacts/export.csv?limit=5")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let a = get_ok(&f.router, "/api/activity").await;
    let actions: Vec<&str> = a["activity"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["action"].as_str().unwrap())
        .collect();
    assert_eq!(actions, ["export.csv", "tag.set", "tag.create"], "{a}");
    assert_eq!(a["activity"][1]["target"], format!("r:{key}"));
    assert_eq!(a["activity"][1]["author"], "Prüferin");
    assert!(
        a["activity"][0]["detail"]
            .as_str()
            .unwrap()
            .starts_with("CSV SHA-256 ")
    );
}

#[tokio::test]
async fn merged_case_has_sources_filter_and_moved_annotations() {
    let dir = tempfile::tempdir().unwrap();
    let a = demo::build(&dir.path().join("a/case.db"));
    let b = demo::build(&dir.path().join("b/case.db"));
    // A tag in the sidecar of source A
    {
        let n =
            flown6_case::notes::Notes::open_unbound(&flown6_case::store::default_notes(&a.case))
                .unwrap();
        let tag = n.create_tag("aus A", "#3b82f6", "Prüferin").unwrap();
        n.set_tag(
            &[format!("r:{}", record_key_of(&a.case, 1))],
            tag.id,
            true,
            "Prüferin",
        )
        .unwrap();
        n.set_tag(
            &["t:android/org.example.chat/messages|Bergtour Planung".to_string()],
            tag.id,
            true,
            "Prüferin",
        )
        .unwrap();
    }
    let out = dir.path().join("fall/case.db");
    std::fs::create_dir_all(out.parent().unwrap()).unwrap();
    let report = flown6_case::merge::merge(
        &[
            flown6_case::merge::Source {
                name: "Gerät A".into(),
                case: a.case.clone(),
            },
            flown6_case::merge::Source {
                name: "Gerät B".into(),
                case: b.case.clone(),
            },
        ],
        &out,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(report.annotations, 2);
    let state = flown6_view::prepare(&ViewOptions::new(&out)).unwrap();
    let r = flown6_view::router(state);
    let one = get_ok(&r, "/api/artifacts?sources=Gerät%20A&limit=1").await["total"]
        .as_i64()
        .unwrap();
    let all = get_ok(&r, "/api/artifacts?limit=1").await["total"]
        .as_i64()
        .unwrap();
    assert_eq!(all, 2 * one);
    let meta = get_ok(&r, "/api/meta").await;
    assert_eq!(meta["sources"].as_array().unwrap().len(), 2);
    // Conversations of the same name on both devices stay separate; the tag hangs on the one from A.
    let threads = get_ok(&r, "/api/threads?limit=200").await;
    let single_threads = get_ok(&r, "/api/threads?limit=200&sources=Gerät%20B").await;
    assert_eq!(
        threads["total"].as_i64().unwrap(),
        2 * single_threads["total"].as_i64().unwrap(),
        "{threads}"
    );
    let keys: Vec<&str> = threads["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["key"].as_str())
        .collect();
    assert!(
        keys.contains(&"android/org.example.chat/messages|Gerät A · Bergtour Planung"),
        "{keys:?}"
    );
    assert!(
        keys.contains(&"android/org.example.chat/messages|Gerät B · Bergtour Planung"),
        "{keys:?}"
    );
    let tagged_threads = get_ok(&r, "/api/threads?tagMode=any").await;
    assert_eq!(tagged_threads["total"], 1, "{tagged_threads}");
    assert_eq!(
        tagged_threads["rows"][0]["key"],
        "android/org.example.chat/messages|Gerät A · Bergtour Planung"
    );
    let one_thread = get_ok(&r, "/api/artifacts?thread=android/org.example.chat/messages%7CGer%C3%A4t%20A%20%C2%B7%20Bergtour%20Planung&limit=1").await;
    let both = get_ok(&r, "/api/threads?limit=200&q=Proviant").await;
    assert!(one_thread["total"].as_i64().unwrap() > 0 && both["total"].as_i64().unwrap() >= 1);
    let tagged = get_ok(&r, "/api/artifacts?tagMode=any&limit=5").await;
    assert_eq!(tagged["total"], 1);
    assert!(
        tagged["rows"][0]["path"]
            .as_str()
            .unwrap()
            .starts_with("Gerät A/")
    );
    let root = get_ok(&r, "/api/files").await;
    let names: Vec<&str> = root["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Gerät A", "Gerät B"]);
    // Same identifiers on both devices: one node, messages from both sources.
    let rel = get_ok(&r, "/api/relations").await;
    let single = get_ok(&r, "/api/relations?sources=Gerät%20B").await;
    assert_eq!(
        rel["messages"].as_i64().unwrap(),
        2 * single["messages"].as_i64().unwrap()
    );
}

#[tokio::test]
async fn html_export_carries_list_hits_without_entries_and_blocks() {
    let f = fixture();
    let sha0 = flown6_catalog::sha256_hex(&demo::png(0, 48, 40));
    let sha1 = flown6_catalog::sha256_hex(&demo::png(1, 56, 44));
    let unused = "ab".repeat(32);
    for (name, kind, policy, raw) in [
        ("Fallbilder", "hash", "alert", format!("{sha0}\n{unused}\n")),
        ("Gesperrt", "hash", "block", format!("{sha1}\n")),
        (
            "Begriffe",
            "keyword",
            "alert",
            "Nordtor\ngeheimbegriffxyz\n".to_string(),
        ),
    ] {
        let (s, v) = post(
            &f.router,
            "/api/lists",
            json!({ "name": name, "kind": kind, "policy": policy, "raw": raw }),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
    }
    wait_lists(&f.router).await;
    let out = f._dir.path().join("html");
    let report = flown6_view::export_html(
        &f.demo.case,
        &out,
        flown6_view::HtmlExportOptions::default(),
    )
    .unwrap();
    assert!(
        report.media_blocked.contains(&sha1),
        "{:?}",
        report.media_blocked
    );
    assert!(!out.join("media").join(format!("{sha1}.bin")).exists());
    assert!(out.join("media").join(format!("{sha0}.bin")).exists());
    let text = std::fs::read_to_string(out.join("notes.json")).unwrap();
    // Hits yes, entries without hits no.
    assert!(!text.contains(&unused));
    assert!(!text.contains("geheimbegriffxyz"));
    let n: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(n["lists"].as_array().unwrap().len(), 3);
    assert!(
        n["lists"]
            .as_array()
            .unwrap()
            .iter()
            .all(|l| l["source"].is_null())
    );
    let hits = n["listHits"].as_array().unwrap();
    assert!(hits.iter().any(|h| h[2] == sha0.as_str()));
    assert!(hits.iter().any(|h| {
        h[2].as_str()
            .is_some_and(|v| v.eq_ignore_ascii_case("nordtor"))
    }));
    assert!(
        n["listFileHits"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h[1] == sha1.as_str())
    );
}

#[tokio::test]
async fn gallery_stack_sizes_cover_the_whole_selection() {
    let f = fixture();
    let sha0 = flown6_catalog::sha256_hex(&demo::png(0, 48, 40));
    let v = get_ok(
        &f.router,
        &format!("/api/stacks?mode=identical&keys={sha0},kein-hash"),
    )
    .await;
    // Photo and message with this attachment; invalid keys are dropped.
    assert_eq!(v["counts"], json!({ sha0.clone(): 2 }), "{v}");
    let one = get_ok(
        &f.router,
        &format!("/api/stacks?mode=normal&group=media&keys={sha0}"),
    )
    .await;
    assert_eq!(one["counts"][&sha0], 1, "{one}");
    // Two keys of the same stack: both name its size.
    let _ = wait_similarity(&f.router).await;
    let keys: Vec<String> = (0..12)
        .map(|i| flown6_catalog::sha256_hex(&demo::png(i, 48, 40)))
        .collect();
    let all = get_ok(
        &f.router,
        &format!("/api/stacks?mode=normal&keys={}", keys.join(",")),
    )
    .await;
    for k in &keys {
        let single = get_ok(&f.router, &format!("/api/stacks?mode=normal&keys={k}")).await;
        assert_eq!(all["counts"][k], single["counts"][k], "{k} {all}");
    }
}

/// Hostile request parameters never result in an internal error (500) or a crash.
#[tokio::test]
async fn hostile_parameters_do_not_break_queries() {
    let f = fixture();
    // Both ways: derived structures and live queries.
    let live = fixture_with(|_, o| o.live = true);
    let mut failures = vec![];
    for uri in [
        // Identifiers and JSON paths from `sort` and `f.d.<field>`
        format!("/api/artifacts?sort={}", enc("d.a\\.asc")),
        format!("/api/artifacts?sort={}", enc("d.a\"b.desc")),
        format!("/api/artifacts?sort={}", enc("d.x') OR 1=1 --.asc")),
        format!("/api/artifacts?{}=1", enc("f.d.a\\")),
        format!(
            "/api/artifacts?{}=1",
            enc("f.d.a\"]; DROP TABLE artifacts; --")
        ),
        format!("/api/artifacts?{}={}", enc("f.path"), enc("100%_\\")),
        format!("/api/artifacts?q={}", enc("a\u{0}b \"x\" NEAR( * ^ :")),
        format!("/api/threads?q={}", enc("a\u{0}b AND OR NOT")),
        "/api/artifacts?limit=0&offset=-5".to_string(),
        "/api/artifacts?limit=999999999999999999999&offset=99999999999999999999".to_string(),
        "/api/artifacts?from=-1e300&to=1e300".to_string(),
        "/api/timeline/lanes?from=-1e300&to=1e300".to_string(),
        "/api/timeline/lanes?from=-9223372036854775808&to=9223372036854775807&buckets=600"
            .to_string(),
        "/api/timeline/lanes?from=5&to=1".to_string(),
        "/api/timeline?bucket=hour&from=-1e300&to=1e300".to_string(),
        format!(
            "/api/timeline/events?{}={}",
            enc("f.ts"),
            enc("@-1e300..1e300")
        ),
        "/api/artifacts/histogram?buckets=999999999&from=-1e300&to=1e300".to_string(),
        "/api/timeline/events?sort=ts.asc&offset=999999999999".to_string(),
    ] {
        for (live, r) in [(false, &f.router), (true, &live.router)] {
            let (s, v) = get(r, &uri).await;
            if s != StatusCode::OK {
                failures.push(format!("{uri} (live={live}): {s} {v}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    // A time range that is not a number is refused: ignored, everything would pass for the result.
    for r in [&f.router, &live.router] {
        let (s, v) = get(r, "/api/artifacts?from=NaN&to=inf").await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
        assert_eq!(v["code"], "validation_error", "{v}");
    }
    // The table still exists.
    assert_eq!(
        get_ok(&f.router, "/api/artifacts?limit=1").await["total"],
        109
    );
    // A field that cannot exist filters everything out; the default applies as sort order.
    let none = get_ok(&f.router, &format!("/api/artifacts?{}=1", enc("f.d.a\\"))).await;
    assert_eq!(none["total"], 0);
    // Control characters in the search text separate words like whitespace.
    let q = get_ok(
        &f.router,
        &format!("/api/artifacts?q={}", enc("Nordtor\u{0}Karte")),
    )
    .await;
    assert_eq!(q["total"], 0, "„Nordtor“ UND „Karte“");
    let q = get_ok(
        &f.router,
        &format!("/api/artifacts?q={}", enc("\u{0}Nordtor")),
    )
    .await;
    assert_eq!(q["total"], 10);
}

/// The block also applies to the file content of the file system view, via the hash of the file
/// itself (`source_files`), not only via that of the media item.
#[tokio::test]
async fn hashset_blocks_file_content_by_source_file_hash() {
    let path = "media/0/DCIM/Camera/IMG_20260301_0100.png";
    let f = fixture_with(|dir, opts| {
        // Hash of the source file in the demo case: SHA-256 over `demo:<path>` (not that of the media item).
        let sha = flown6_catalog::sha256_hex(format!("demo:{path}").as_bytes());
        let p = dir.join("set.txt");
        std::fs::write(&p, format!("{sha}\n")).unwrap();
        opts.hashset = Some(p);
    });
    let (s, v) = get(&f.router, &format!("/api/files/content?path={}", enc(path))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    let (s, _, b) = call(
        &f.router,
        Request::get(format!("/api/files/content?path={}", enc(path)))
            .header(header::RANGE, "bytes=0-7")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert!(!b.starts_with(b"\x89PNG"));
    // Another file stays readable, with the headers against execution in the viewer's origin.
    let other = "media/0/DCIM/Camera/IMG_20260301_0101.png";
    let (s, h, _) = call(
        &f.router,
        Request::get(format!("/api/files/content?path={}", enc(other)))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(h[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert!(
        h[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .contains("sandbox")
    );
}

/// CSV export larger than one chunk (streamed, constant memory): complete, in the
/// order of the query, and the SHA-256 in the activity log is that of the whole file.
#[tokio::test]
async fn csv_export_streams_large_result_completely() {
    use sha2::{Digest, Sha256};
    const YAML: &str = r#"
schema: 1
id: android/com.example.chat/messages
version: 1
app: { package: com.example.chat, versions: [] }
platform: android
category: messaging
source: { kind: sqlite, path_glob: "a.db", query: "SELECT 1 AS id, 2 AS ts" }
fields:
  id: { from: id, type: string, key: true }
  body: { from: id, type: string }
  timestamp: { from: ts, type: datetime, format: unix_ms, tz: utc }
fixtures: [fixtures/x/a.db]
ground_truth: [truth/x/t.jsonl]
"#;
    const N: i64 = 4000;
    let dir = tempfile::tempdir().unwrap();
    let case = dir.path().join("case.db");
    let d = flown6_catalog::parse_yaml(YAML).unwrap();
    let w = flown6_case::CaseWriter::create(&case).unwrap();
    w.set_meta("created_at", "2026-11-14T00:00:00Z").unwrap();
    w.add_description(&d.id, 1, "abc", YAML).unwrap();
    let sf = w
        .add_source_file(&flown6_case::SourceFileRow {
            path: "a.db".into(),
            size: 1,
            sha256: "s".into(),
            md5: "m".into(),
            sha1: None,
            mtime: Some(1),
            ctime: None,
            atime: None,
            btime: None,
            inode: None,
            local_times: None,
            ..Default::default()
        })
        .unwrap();
    for i in 0..N {
        w.add_artifact(&flown6_case::ArtifactRow {
            description_id: d.id.clone(),
            source_file_id: sf,
            source_ref: format!("rowid:{i}"),
            ts: Some(i * 1_000_000),
            data: format!(
                r#"{{"id":"{i}","body":"=Zeile {i}; \"zitiert\" {}","timestamp":"1970-01-01T00:00:00Z"}}"#,
                "x".repeat(40)
            ),
            error: None,
            time_raw: None,
            raw_values: None,
            origin: None,
            ..Default::default()
        })
        .unwrap();
    }
    w.finish(&[&d]).unwrap();
    let mut opts = ViewOptions::new(&case);
    opts.author = Some("Prüferin".into());
    let router = flown6_view::router(flown6_view::prepare(&opts).unwrap());
    let (s, h, body) = call(
        &router,
        Request::get("/api/artifacts/export.csv?columns=ts,d.body&sort=ts.asc")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(h[header::CONTENT_TYPE], "text/csv; charset=utf-8");
    assert!(body.len() > 3 * 64 * 1024, "{} Bytes", body.len());
    let text = String::from_utf8(body.clone()).unwrap();
    assert!(text.starts_with("\u{feff}ts;d.body\r\n"), "{}", &text[..40]);
    let lines: Vec<&str> = text.trim_end_matches("\r\n").split("\r\n").collect();
    assert_eq!(lines.len() as i64, N + 1);
    // Formula protection and quotes as before, order of the query.
    assert!(
        lines[1].ends_with(r#";"'=Zeile 0; ""zitiert"" xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx""#),
        "{}",
        lines[1]
    );
    assert!(lines[N as usize].contains(&format!("=Zeile {}", N - 1)));
    let a = get_ok(&router, "/api/activity").await;
    assert_eq!(a["activity"][0]["action"], "export.csv");
    // Hash of the whole file, then the rows and the query behind it.
    let detail = a["activity"][0]["detail"].as_str().unwrap();
    assert!(
        detail.starts_with(&format!(
            "CSV SHA-256 {} · {N} rows · ",
            flown6_catalog::hex(&Sha256::digest(&body))
        )),
        "{detail}"
    );
    // The selected rows only (`ids`), sent as a form: a selection does not fit into an address.
    let all = get_ok(&router, "/api/artifacts?sort=ts.asc&limit=3").await;
    let picked: Vec<String> = [0, 2]
        .iter()
        .map(|i| all["rows"][*i]["id"].as_i64().unwrap().to_string())
        .collect();
    let (s, _, part) = call(
        &router,
        Request::post("/api/artifacts/export.csv")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(format!(
                "columns=id&sort=ts.asc&ids={}",
                picked.join("%2C")
            )))
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        String::from_utf8(part).unwrap(),
        format!("\u{feff}id\r\n{}\r\n{}\r\n", picked[0], picked[1])
    );
    // Nothing usable in `ids` selects nothing (never everything).
    let none = get_ok(&router, "/api/artifacts?ids=x").await;
    assert_eq!(none["total"], 0);
}

/// Responses to a series of requests that are computed split up depending on the case size.
async fn scan_responses(r: &axum::Router) -> Vec<(String, Value)> {
    let meta = get_ok(r, "/api/meta").await;
    let mut uris: Vec<String> = vec![];
    for filter in [
        "f.summary=a",
        "f.summary=e&sort=sourceRef.asc",
        "f.summary=a&sort=ts.asc",
        "f.summary=a&sort=description.desc&offset=3",
        "f.summary=zzzqqq",
        "f.path=a&sort=path.desc",
        "f.sourceRef=1",
        "deleted=exclude",
        "deleted=only",
        "errors=only",
        "deleted=exclude&dedupe=1&fileOnce=1",
        "q=a",
        "q=a&sort=description.asc",
        "q=e&dedupe=1&fileOnce=1&sort=path.asc",
        "q=a&f.summary=e&sort=id.asc",
        "q=s&deleted=exclude",
        "hasMedia=1&f.summary=a",
        "tagMode=none&f.summary=a",
        "sort=summary.desc",
        "sort=summary.asc&offset=5&includeTotal=false",
    ] {
        uris.push(format!("/api/artifacts?{filter}&limit=9"));
        uris.push(format!("/api/artifacts/histogram?{filter}&buckets=12"));
        uris.push(format!("/api/tree?{filter}"));
        // Timeline: time sections, or starting from the full-text hits.
        uris.push(format!("/api/timeline/events?{filter}&limit=9"));
        uris.push(format!("/api/timeline/lanes?{filter}&buckets=20"));
        uris.push(format!("/api/timeline?bucket=day&{filter}"));
        if !filter.contains("sort=") {
            uris.push(format!(
                "/api/timeline/events?{filter}&limit=5&offset=2&sort=ts.asc&includeTotal=false"
            ));
            uris.push(format!(
                "/api/timeline/events?{filter}&limit=5&offset=3&sort=ts.desc"
            ));
        }
    }
    // Sorting by every field of every description with records, both directions.
    for d in meta["descriptions"].as_array().unwrap() {
        if d["count"].as_i64().unwrap_or(0) == 0 {
            continue;
        }
        let id = d["id"].as_str().unwrap();
        let first = get_ok(
            r,
            &format!("/api/artifacts?description={}&limit=1", enc(id)),
        )
        .await;
        let Some(data) = first["rows"][0]["data"].as_object() else {
            continue;
        };
        for field in data.keys() {
            for (dir, extra) in [("asc", ""), ("desc", "&offset=2&includeTotal=false")] {
                uris.push(format!(
                    "/api/artifacts?description={}&sort={}.{dir}&limit=6{extra}",
                    enc(id),
                    enc(&format!("d.{field}"))
                ));
            }
        }
        uris.push(format!(
            "/api/artifacts?description={}&f.summary=a&sort=summary.desc&limit=6",
            enc(id)
        ));
    }
    let mut out = vec![];
    for u in uris {
        let v = get_ok(r, &u).await;
        out.push((u, v));
    }
    out
}

/// Split queries (ID sections on several connections, sorting of the keys in the
/// server) return the same as the unsplit ones.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_queries_match_single_pass() {
    // Two cases: otherwise counts and histograms sit in the cache of the first pass.
    let (a, b) = (fixture(), fixture());
    flown6_view::api::set_scan_min_rows(i64::MAX);
    let single = scan_responses(&a.router).await;
    flown6_view::api::set_scan_min_rows(0);
    let split = scan_responses(&b.router).await;
    // A second time: now with counts from the cache (the way via the hit density).
    let again = scan_responses(&b.router).await;
    flown6_view::api::set_scan_min_rows(150_000);
    assert!(single.len() > 100, "{}", single.len());
    assert!(
        single
            .iter()
            .any(|(u, v)| u.contains("f.summary=a") && v["total"].as_i64().unwrap_or(0) > 5),
        "filters without hits check nothing"
    );
    for ((u, x), ((_, y), (_, z))) in single.iter().zip(split.iter().zip(again.iter())) {
        assert_eq!(x, y, "{u}");
        assert_eq!(x, z, "{u} (zweiter Aufruf)");
    }
}

/// The counters of the subcategories in the tree with filters (one pass over the media) match
/// the lists that the same filter and the file kind give.
#[tokio::test]
async fn tree_kind_counts_match_filtered_lists() {
    let f = fixture();
    let media = "images,video,audio,media-other";
    let documents = "word,excel,powerpoint,writer,calc,impress,pdf,text,documents-other";
    let mut checked = 0;
    for filter in [
        "q=a",
        "q=e",
        "q=Proviant",
        "deleted=exclude",
        "deleted=exclude&q=s",
        "hasMedia=1",
        "tagMode=none",
        "errors=only",
    ] {
        let t = get_ok(&f.router, &format!("/api/tree?{filter}")).await;
        let total = |kind: &str| {
            let uri = format!("/api/artifacts?{filter}&kind={kind}&limit=1");
            let r = f.router.clone();
            async move { get_ok(&r, &uri).await["total"].as_i64().unwrap() }
        };
        for kind in media.split(',').chain(documents.split(',')) {
            let want = total(kind).await;
            assert_eq!(
                t["kinds"][kind].as_i64().unwrap_or(0),
                want,
                "{filter} {kind}: {t}"
            );
            checked += want;
        }
        assert_eq!(t["groups"]["media"], total(media).await, "{filter}: {t}");
        assert_eq!(
            t["groups"]["documents"],
            total(&format!("{documents},notes")).await,
            "{filter}: {t}"
        );
    }
    assert!(checked > 10, "no filter hit a media item");
}

/// One case state serves several users: the author comes from the request
/// (`flown6_view::api::Actor`), and a change by one user is visible to the other at once.
#[tokio::test]
async fn author_comes_from_the_request_not_from_the_case_state() {
    use flown6_view::api::Actor;
    let f = fixture();
    let as_user = |user: &str, mut req: Request<Body>| {
        req.extensions_mut().insert(Actor(user.to_string()));
        req
    };
    let post_as = |user: &str, uri: &str, body: Value| {
        as_user(
            user,
            Request::post(uri)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
    };
    let json_of = |b: Vec<u8>| serde_json::from_slice::<Value>(&b).unwrap();

    // Without an actor in the request it is the user of this machine.
    let meta = get_ok(&f.router, "/api/meta").await;
    assert_eq!(meta["author"], "Prüferin");
    let (_, _, b) = call(
        &f.router,
        as_user(
            "anna@lab",
            Request::get("/api/meta").body(Body::empty()).unwrap(),
        ),
    )
    .await;
    assert_eq!(json_of(b)["author"], "anna@lab");

    let (s, _, b) = call(
        &f.router,
        post_as(
            "anna@lab",
            "/api/notes",
            json!({ "target": "a:1", "text": "von Anna" }),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(json_of(b)["author"], "anna@lab");
    let (s, _, b) = call(
        &f.router,
        post_as(
            "ben@lab",
            "/api/notes",
            json!({ "target": "a:1", "text": "von Ben" }),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(json_of(b)["author"], "ben@lab");

    // Both comments on the same record, each with its own author, read by a third user.
    let key = record_key_of(&f.demo.case, 1);
    let notes = get_ok(&f.router, &format!("/api/notes?target=r:{key}")).await;
    let mut authors: Vec<&str> = notes["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["author"].as_str().unwrap())
        .collect();
    authors.sort_unstable();
    assert_eq!(authors, ["anna@lab", "ben@lab"]);
}

/// Value rules of the canonical data layer (docs/canonical-data-layer.md) on the API answers;
/// the field mapping is checked in `src/api/canonical.rs`. Q1: every record has a stable key
/// (32 hex digits, `.n` on identical inputs). Q3: `deleted` is a boolean, never null. Q4:
/// provenance (`sourceRef`, `path`) is present. 4.2: `ts` is the millisecond part of the exact
/// `tsNs`. 3.3: a conversation's last activity is the time of one of its messages.
#[tokio::test]
async fn answers_follow_the_value_rules_of_the_canonical_layer() {
    let f = fixture();
    let page = get_ok(&f.router, "/api/artifacts?limit=1000").await;
    let rows = page["rows"].as_array().unwrap();
    assert!(!rows.is_empty());
    for r in rows {
        let key = r["recordKey"].as_str().unwrap_or_default();
        let base = key.split('.').next().unwrap_or_default();
        assert!(
            base.len() == 32 && base.chars().all(|c| c.is_ascii_hexdigit()),
            "Q1: recordKey {key:?}"
        );
        assert!(r["deleted"].is_boolean(), "Q3: deleted {}", r["deleted"]);
        assert!(
            !r["sourceRef"].as_str().unwrap_or_default().is_empty(),
            "Q4: sourceRef"
        );
        assert!(
            !r["path"].as_str().unwrap_or_default().is_empty(),
            "Q4: path"
        );
        if let (Some(ms), Some(ns)) = (r["ts"].as_i64(), r["tsNs"].as_str()) {
            let ns: i128 = ns.parse().expect("tsNs is an integer");
            assert_eq!(
                ns.div_euclid(1_000_000),
                i128::from(ms),
                "4.2: ts is ms of tsNs"
            );
        }
    }
    let threads = get_ok(&f.router, "/api/threads").await;
    for t in threads["rows"].as_array().unwrap() {
        let Some(last) = t["lastActivity"].as_i64() else {
            continue;
        };
        let key = t["key"].as_str().unwrap();
        let msgs = get_ok(
            &f.router,
            &format!("/api/thread/messages?key={}&limit=1000", enc(key)),
        )
        .await;
        let times: Vec<i64> = msgs["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|m| m["ts"].as_i64())
            .collect();
        assert!(
            times.contains(&last),
            "3.3: lastActivity {last} of {key} not a message time"
        );
    }
}

/// Meta once the case file's SHA-256 is computed.
async fn meta_hashed(r: &axum::Router) -> Value {
    for _ in 0..200 {
        let m = get_ok(r, "/api/meta").await;
        if m["caseSha256Pending"] != true {
            return m;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("hash not computed in time");
}

#[tokio::test]
async fn case_file_is_checked_against_its_run_report() {
    let run_json = |dir: &Path, sha: &str| {
        std::fs::write(
            dir.join("run.json"),
            json!({ "case": { "path": "/elsewhere/case.db", "sha256": sha } }).to_string(),
        )
        .unwrap();
    };
    // Matching run report.
    let f = fixture_with(|dir, _| {
        let sha = flown6_case::file_sha256(&dir.join("case.db")).unwrap();
        run_json(dir, &sha);
    });
    let m = meta_hashed(&f.router).await;
    assert_eq!(m["caseSha256Verified"], true, "{m}");
    assert_eq!(m["caseSha256Expected"], m["caseSha256"]);
    assert_eq!(m["caseHealth"]["message"], Value::Null);
    // Run report with a different hash: shown as a problem, never silently accepted.
    let wrong = "ab".repeat(32);
    let f = fixture_with(|dir, _| run_json(dir, &wrong));
    let m = meta_hashed(&f.router).await;
    assert_eq!(m["caseSha256Verified"], false, "{m}");
    let msg = m["caseHealth"]["problems"][0].as_str().unwrap();
    assert!(msg.contains(&wrong) && msg.contains("run.json"), "{msg}");
    // No run report: nothing to compare with.
    let f = fixture();
    let m = meta_hashed(&f.router).await;
    assert_eq!(m["caseSha256Verified"], Value::Null);
    assert_eq!(m["caseSha256Expected"], Value::Null);
}

/// Composed columns (`p.*`) of the picture, audio and file tables carry the record's values.
#[tokio::test]
async fn csv_export_fills_composed_columns() {
    let f = fixture();
    // Some of the pictures with coordinates and dimensions, as the picture table expects them.
    rusqlite::Connection::open(&f.demo.case)
        .unwrap()
        .execute(
            "UPDATE artifacts SET data = json_set(data, '$.latitude', -0.5 - id / 1000.0, '$.longitude', 0.25, \
             '$.width', 640, '$.height', 480) \
             WHERE description_id = 'android/org.example.gallery/photos' AND id % 2 = 0",
            [],
        )
        .unwrap();
    let sel = "description=android/org.example.gallery/photos&sort=ts.asc";
    let (s, _, csv) = call(
        &f.router,
        Request::get(format!(
            "/api/artifacts/export.csv?{sel}&columns=id,p.place,p.pixels,p.audioName,p.audioSize"
        ))
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let csv = String::from_utf8(csv.to_vec()).unwrap();
    let page = get_ok(&f.router, &format!("/api/artifacts?{sel}&limit=500")).await;
    let rows = page["rows"].as_array().unwrap();
    let lines: Vec<&str> = csv.trim_end().split("\r\n").skip(1).collect();
    assert_eq!(lines.len(), rows.len());
    let mut filled = [0; 4];
    for (line, r) in lines.iter().zip(rows) {
        let cells: Vec<&str> = line.split(';').collect();
        assert_eq!(cells[0], r["id"].to_string());
        let n = |k: &str| r["data"][k].as_f64();
        let want = match (n("latitude"), n("longitude")) {
            (Some(a), Some(b)) => format!("{a}, {b}"),
            _ => String::new(),
        };
        assert_eq!(cells[1].trim_start_matches('\''), want, "{line}");
        let want = match (n("width"), n("height")) {
            (Some(a), Some(b)) => format!("{a} × {b}"),
            _ => String::new(),
        };
        assert_eq!(cells[2], want, "{line}");
        // No audio in this selection: the first medium, with the path of the record's own copy.
        let m = &r["media"][0];
        let path = m["path"].as_str().or(r["path"].as_str()).unwrap();
        assert_eq!(cells[3], path.rsplit('/').next().unwrap(), "{line}");
        assert_eq!(
            cells[4],
            m["size"]
                .as_i64()
                .map(|n| n.to_string())
                .unwrap_or_default()
        );
        for i in 0..4 {
            filled[i] += usize::from(!cells[i + 1].is_empty());
        }
    }
    assert!(
        filled.iter().all(|n| *n > 0) && filled[0] < rows.len(),
        "{filled:?}\n{csv}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn csv_export_at_the_row_limit_says_it_is_truncated() {
    let dir = tempfile::tempdir().unwrap();
    let d = demo::build(&dir.path().join("case.db"));
    let mut opts = ViewOptions::new(&d.case);
    opts.author = Some("Prüferin".into());
    let st = flown6_view::prepare(&opts).unwrap();
    let run = |max: usize| {
        let st = st.clone();
        move || {
            let (tx, mut rx) = tokio::sync::mpsc::channel(1024);
            let conn = st.pool.get().unwrap();
            let p: std::collections::HashMap<String, String> =
                [("q".to_string(), String::new())].into();
            let cols = vec!["id".to_string()];
            flown6_view::api::write_csv_limited(
                &conn,
                &st,
                "Prüferin",
                &p,
                &cols,
                &cols,
                &mut None,
                &tx,
                max,
            )
            .unwrap();
            drop(tx);
            let mut out = String::new();
            while let Ok(Ok(b)) = rx.try_recv() {
                out.push_str(std::str::from_utf8(&b).unwrap());
            }
            out
        }
    };
    let cut = tokio::task::spawn_blocking(run(3)).await.unwrap();
    let lines: Vec<&str> = cut.trim_end().split("\r\n").collect();
    // Header, three rows, the notice.
    assert_eq!(lines.len(), 5, "{cut}");
    assert_eq!(lines[4], flown6_view::api::csv_truncated_line(3));
    let full = tokio::task::spawn_blocking(run(1_000_000)).await.unwrap();
    assert!(!full.contains("truncated"), "{full}");
    let n = st.notes.lock().unwrap();
    let log = n.activity(2, None).unwrap();
    assert!(
        log[1]
            .detail
            .as_deref()
            .unwrap()
            .contains("3 rows (truncated)"),
        "{log:?}"
    );
    assert!(
        !log[0].detail.as_deref().unwrap().contains("truncated"),
        "{log:?}"
    );
}

/// Schema 11 (ADR 0088) in the record detail: raw values, WAL origin, local file-system times and
/// the incomplete file from `description_files`; an older case file without the columns still
/// opens and shows none of them.
#[tokio::test]
async fn detail_shows_raw_values_origin_local_times_and_incomplete_file() {
    const YAML: &str = r#"
schema: 1
id: android/com.example.chat/messages
version: 1
app: { package: com.example.chat, versions: [] }
platform: android
category: messaging
source: { kind: sqlite, path_glob: "a.db", query: "SELECT 1 AS id, 2 AS dir" }
fields:
  id: { from: id, type: string, key: true }
  dir: { from: dir, type: string, values: {2: incoming} }
fixtures: [fixtures/x/a.db]
ground_truth: [truth/x/t.jsonl]
"#;
    let dir = tempfile::tempdir().unwrap();
    let case = dir.path().join("case.db");
    let d = flown6_catalog::parse_yaml(YAML).unwrap();
    let w = flown6_case::CaseWriter::create(&case).unwrap();
    w.set_meta("created_at", "2026-11-26T00:00:00Z").unwrap();
    w.add_description(&d.id, 1, "abc", YAML).unwrap();
    let sf = w
        .add_source_file(&flown6_case::SourceFileRow {
            path: "a.db".into(),
            size: 1,
            sha256: "s".into(),
            md5: "m".into(),
            sha1: None,
            mtime: Some(1_700_000_000),
            ctime: None,
            atime: Some(1_700_000_000),
            btime: None,
            inode: None,
            local_times: Some("mtime,atime".into()),
            ..Default::default()
        })
        .unwrap();
    let id = w
        .add_artifact(&flown6_case::ArtifactRow {
            description_id: d.id.clone(),
            source_file_id: sf,
            source_ref: "rowid:1".into(),
            ts: None,
            data: r#"{"id":"1","dir":"incoming"}"#.into(),
            error: None,
            time_raw: None,
            raw_values: Some(r#"{"dir":2}"#.into()),
            origin: Some("wal".into()),
            ..Default::default()
        })
        .unwrap();
    w.add_description_file(
        &d.id,
        sf,
        None,
        false,
        Some(r#"{"error":"time limit exceeded","notes":["WAL: capped"]}"#),
    )
    .unwrap();
    w.finish(&[&d]).unwrap();
    let router = flown6_view::router(flown6_view::prepare(&ViewOptions::new(&case)).unwrap());
    let a = get_ok(&router, &format!("/api/artifacts/{id}")).await;
    assert_eq!(a["rawValues"], json!({ "dir": 2 }));
    assert_eq!(a["origin"], "wal");
    assert_eq!(a["sourceFile"]["localTimes"], json!(["mtime", "atime"]));
    assert_eq!(
        a["extraction"],
        json!({ "variant": null, "uncovered": false, "error": "time limit exceeded", "notes": ["WAL: capped"] })
    );
    // Lists stay as they were: the detail-only fields are not on list rows.
    let list = get_ok(&router, "/api/artifacts?limit=5").await;
    assert!(list["rows"][0].get("rawValues").is_none());

    // A copy of the case file as an older schema: columns and table row gone.
    drop(router);
    let old_dir = tempfile::tempdir().unwrap();
    let case = old_dir.path().join("case.db");
    std::fs::copy(dir.path().join("case.db"), &case).unwrap();
    {
        let c = rusqlite::Connection::open(&case).unwrap();
        c.execute_batch(
            "ALTER TABLE artifacts DROP COLUMN raw_values; ALTER TABLE artifacts DROP COLUMN origin; \
             ALTER TABLE source_files DROP COLUMN local_times; DELETE FROM description_files; \
             UPDATE meta SET value = '10' WHERE key = 'schema_version';",
        )
        .unwrap();
    }
    let router = flown6_view::router(flown6_view::prepare(&ViewOptions::new(&case)).unwrap());
    let a = get_ok(&router, &format!("/api/artifacts/{id}")).await;
    assert!(
        a.get("rawValues").is_none() && a.get("origin").is_none(),
        "{a}"
    );
    assert_eq!(a["sourceFile"]["localTimes"], json!([]));
    assert_eq!(a["extraction"], Value::Null);
}

/// One user's tag must not empty the caches and ETags of everybody else's views that do not
/// filter by tags (server mode, ADR 0079); views filtered by tags must see it at once.
#[tokio::test]
async fn tagging_keeps_caches_of_views_without_annotation_filters() {
    let f = fixture();
    let etag = |uri: &'static str| {
        let r = f.router.clone();
        async move {
            let (s, h, _) = call(&r, Request::get(uri).body(Body::empty()).unwrap()).await;
            assert_eq!(s, StatusCode::OK, "{uri}");
            h.get(header::ETAG).unwrap().to_str().unwrap().to_string()
        }
    };
    let (_, tag) = post(
        &f.router,
        "/api/tags",
        json!({ "name": "hot", "color": "#ff0000" }),
    )
    .await;
    let tag_id = tag["id"].as_i64().unwrap();
    let tagged = format!("/api/artifacts?tags={tag_id}&tagMode=with&includeTotal=1");
    assert_eq!(get_ok(&f.router, &tagged).await["total"], 0);
    let plain_hist = etag("/api/artifacts/histogram").await;
    let plain_timeline = etag("/api/timeline").await;
    let tagged_hist = format!("/api/artifacts/histogram?tags={tag_id}&tagMode=with");
    let (_, h, _) = call(
        &f.router,
        Request::get(&tagged_hist).body(Body::empty()).unwrap(),
    )
    .await;
    let tagged_hist_etag = h.get(header::ETAG).unwrap().to_str().unwrap().to_string();

    let (s, _) = post(
        &f.router,
        "/api/tags",
        json!({ "targets": ["a:1"], "tagId": tag_id, "on": true }),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);

    // Without an annotation filter: the same ETag (a 304 for the browser, the cache stays).
    assert_eq!(etag("/api/artifacts/histogram").await, plain_hist);
    assert_eq!(etag("/api/timeline").await, plain_timeline);
    // With one: a new ETag and the new count.
    let (_, h, _) = call(
        &f.router,
        Request::get(&tagged_hist).body(Body::empty()).unwrap(),
    )
    .await;
    assert_ne!(
        h.get(header::ETAG).unwrap().to_str().unwrap(),
        tagged_hist_etag
    );
    assert_eq!(get_ok(&f.router, &tagged).await["total"], 1);
    // Rows still show the tag (rows are never cached).
    let all = get_ok(&f.router, "/api/artifacts?limit=500").await;
    let row = all["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == 1)
        .unwrap();
    assert_eq!(row["tags"], json!([tag_id]));
}

/// Media from the image of any size are streamed; the first request for the whole item is
/// hashed while it streams: a matching item arrives complete, a
/// tampered one only as an aborted transfer, never as a complete response.
#[tokio::test]
async fn image_media_are_hashed_while_streaming() {
    let f = fixture();
    let (s, v) = get(&f.router, &format!("/media/{}", f.demo.missing_media)).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let path = v["paths"][0].as_str().unwrap().to_string();
    // The demo's missing photo is `png(7, …)` (support/demo.rs).
    let good = support::demo::png(7, 48 + 7 * 8, 40 + 7 * 4);
    assert_eq!(flown6_catalog::sha256_hex(&good), f.demo.missing_media);
    let sha = f.demo.missing_media.clone();

    for tampered in [false, true] {
        let content = if tampered {
            let mut b = good.clone();
            let n = b.len();
            b[n - 1] ^= 0xFF;
            b
        } else {
            good.clone()
        };
        let p = path.clone();
        let c = content.clone();
        let f = fixture_with(move |dir, opts| {
            let img = dir.join("img");
            let file = img.join(&p);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, &c).unwrap();
            opts.image = Some(img);
        });
        // Whole item, as a video element asks for it (`bytes=0-`).
        let resp = f
            .router
            .clone()
            .oneshot(
                Request::get(format!("/media/{sha}"))
                    .header(header::RANGE, "bytes=0-")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            resp.headers()[header::CONTENT_LENGTH],
            good.len().to_string()
        );
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await;
        if tampered {
            assert!(body.is_err(), "a tampered item must not arrive complete");
            // A part of it is not delivered either (checked first, no match: 404).
            let (s, _, _) = call(
                &f.router,
                Request::get(format!("/media/{sha}"))
                    .header(header::RANGE, "bytes=8-23")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
            assert_eq!(s, StatusCode::NOT_FOUND);
        } else {
            assert_eq!(&body.unwrap()[..], &good[..]);
            // Verified now: a range comes directly.
            let (s, _, b) = call(
                &f.router,
                Request::get(format!("/media/{sha}"))
                    .header(header::RANGE, "bytes=8-23")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
            assert_eq!(s, StatusCode::PARTIAL_CONTENT);
            assert_eq!(b, good[8..24]);
        }
    }
}

/// JSON answers are compressed for clients that accept it; media, file contents and ranges are
/// never (they keep `Content-Length` and range support).
#[tokio::test]
async fn json_is_compressed_media_and_ranges_are_not() {
    use std::io::Read;
    let f = fixture_with(|dir, opts| {
        let img = dir.join("img");
        std::fs::create_dir_all(img.join("docs")).unwrap();
        std::fs::write(img.join("docs/long.txt"), "Hello world ".repeat(2000)).unwrap();
        opts.image = Some(img);
    });
    // The local viewer (127.0.0.1) never compresses: it would only cost CPU.
    let (_, h, _) = call(
        &f.router,
        Request::get("/api/meta")
            .header(header::ACCEPT_ENCODING, "gzip, br")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert!(h.get(header::CONTENT_ENCODING).is_none());
    // Browser access wraps the case router in the compression layer.
    let compressed = f.router.clone().layer(flown6_view::assets::compression());
    let plain = call(
        &f.router,
        Request::get("/api/meta").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(plain.0, StatusCode::OK);
    assert!(plain.1.get(header::CONTENT_ENCODING).is_none());

    for enc in ["gzip", "br"] {
        let (s, h, b) = call(
            &compressed,
            Request::get("/api/meta")
                .header(header::ACCEPT_ENCODING, enc)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(h[header::CONTENT_ENCODING], enc);
        assert!(
            h[header::VARY]
                .to_str()
                .unwrap()
                .contains("accept-encoding")
        );
        assert!(
            b.len() < plain.2.len() / 2,
            "{enc}: {} of {}",
            b.len(),
            plain.2.len()
        );
        if enc == "gzip" {
            let mut out = vec![];
            flate2::read::GzDecoder::new(&b[..])
                .read_to_end(&mut out)
                .unwrap();
            let a: Value = serde_json::from_slice(&out).unwrap();
            let b: Value = serde_json::from_slice(&plain.2).unwrap();
            assert_eq!(a["descriptions"], b["descriptions"]);
        }
    }

    // Media: whole and range, uncompressed with exact length.
    let sha = f.demo.stored_media[0].clone();
    for range in [None, Some("bytes=8-23")] {
        let mut req =
            Request::get(format!("/media/{sha}")).header(header::ACCEPT_ENCODING, "gzip, br");
        if let Some(r) = range {
            req = req.header(header::RANGE, r);
        }
        let (s, h, b) = call(&compressed, req.body(Body::empty()).unwrap()).await;
        assert!(s == StatusCode::OK || s == StatusCode::PARTIAL_CONTENT);
        assert!(h.get(header::CONTENT_ENCODING).is_none(), "{range:?}");
        assert_eq!(h[header::CONTENT_LENGTH], b.len().to_string());
    }
    // A text file's content: text/plain, but a file content – never compressed.
    let (s, h, b) = call(
        &compressed,
        Request::get("/api/files/content?path=docs/long.txt")
            .header(header::ACCEPT_ENCODING, "gzip")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert!(h.get(header::CONTENT_ENCODING).is_none());
    assert_eq!(b.len(), 24_000);
    assert_eq!(h[header::CONTENT_LENGTH], "24000");
}

/// Waits until a job of `/api/annotate/query` is neither counting nor writing.
async fn wait_annotate(r: &axum::Router, id: i64) -> Value {
    for _ in 0..1000 {
        let j = get_ok(r, &format!("/api/annotate/query/{id}")).await;
        if j["state"] != "counting" && j["state"] != "running" {
            return j;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("job {id} did not finish");
}

/// Counts, waits for, starts and waits for a job; returns the finished job.
async fn annotate_all(r: &axum::Router, body: Value, delete_comments: bool) -> Value {
    let (s, j) = post(r, "/api/annotate/query", body).await;
    assert_eq!(s, StatusCode::OK, "{j}");
    let id = j["id"].as_i64().unwrap();
    let ready = wait_annotate(r, id).await;
    assert_eq!(ready["state"], "ready", "{ready}");
    let (s, started) = post(
        r,
        &format!("/api/annotate/query/{id}/start"),
        json!({ "deleteComments": delete_comments }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{started}");
    let done = wait_annotate(r, id).await;
    assert_eq!(done["state"], "done", "{done}");
    assert_eq!(done["done"], ready["total"]);
    done
}

async fn total(r: &axum::Router, query: &str) -> i64 {
    get_ok(r, &format!("/api/artifacts?limit=1&{query}")).await["total"]
        .as_i64()
        .unwrap()
}

/// Tagging all hits of a filter server-side: counted first (exact number to confirm), written
/// in chunks, comments on the assignment, removal asks about comments, cancel, one job per
/// person, log entries.
#[tokio::test]
async fn tag_all_hits_of_a_query() {
    let f = fixture();
    let r = &f.router;
    let d = "android/org.example.chat/messages";
    let (_, tag) = post(r, "/api/tags", json!({ "name": "bulk" })).await;
    let tag_id = tag["id"].as_i64().unwrap();
    let hits = total(r, &format!("description={}", enc(d))).await;
    assert!(hits > 10);
    let tagged = |id: i64| format!("tagMode=with&tags={id}");

    // Set: every hit of the filter, nothing else.
    let done = annotate_all(
        r,
        json!({ "query": { "description": d, "sort": "ts.asc", "limit": 50 }, "tagId": tag_id, "on": true }),
        false,
    )
    .await;
    assert_eq!(done["total"], hits);
    assert_eq!(done["hits"], hits);
    assert_eq!(done["duplicates"], 0);
    assert_eq!(done["changed"], hits);
    assert_eq!(done["tag"], "bulk");
    assert_eq!(total(r, &tagged(tag_id)).await, hits);
    let tags = get_ok(r, "/api/tags").await;
    let bulk = tags["tags"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == tag_id)
        .unwrap();
    assert_eq!(bulk["count"], hits);
    // Again: nothing changes.
    let again = annotate_all(
        r,
        json!({ "query": { "description": d }, "tagId": tag_id, "on": true }),
        false,
    )
    .await;
    assert_eq!(again["changed"], 0);

    // A comment hangs on each assignment of the comment tag (no tag named).
    let few = format!("description={}&q=Bergtour", enc(d));
    let n_few = total(r, &few).await;
    assert!(n_few > 0 && n_few < hits);
    let done = annotate_all(
        r,
        json!({ "query": { "description": d, "q": "Bergtour" }, "on": true, "text": "check route" }),
        false,
    )
    .await;
    assert_eq!(done["comments"], n_few);
    let comment_tag = done["tagId"].as_i64().unwrap();
    assert_eq!(total(r, "commentMode=any").await, n_few);
    assert_eq!(total(r, &tagged(comment_tag)).await, n_few);

    // Removal: the comments that would go along are counted and must be confirmed.
    let (_, j) = post(
        r,
        "/api/annotate/query",
        json!({ "query": { "description": d }, "tagId": comment_tag, "on": false }),
    )
    .await;
    let id = j["id"].as_i64().unwrap();
    let ready = wait_annotate(r, id).await;
    assert_eq!(ready["commentLoss"]["comments"], n_few, "{ready}");
    let (s, e) = post(r, &format!("/api/annotate/query/{id}/start"), json!({})).await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(e["code"], "comments");
    let (s, _) = post(
        r,
        &format!("/api/annotate/query/{id}/start"),
        json!({ "deleteComments": true }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let done = wait_annotate(r, id).await;
    assert_eq!(done["state"], "done");
    assert_eq!(done["changed"], n_few);
    assert_eq!(done["comments"], n_few);
    assert_eq!(total(r, "commentMode=any").await, 0);
    assert_eq!(total(r, &tagged(comment_tag)).await, 0);

    // Filter on the tag itself: removing it from all records that have it.
    let done = annotate_all(
        r,
        json!({ "query": { "tagMode": "with", "tags": tag_id.to_string() }, "tagId": tag_id, "on": false }),
        false,
    )
    .await;
    assert_eq!(done["changed"], hits);
    assert_eq!(total(r, &tagged(tag_id)).await, 0);

    // Cancel before the start: nothing is written, the job cannot start any more.
    let (_, j) = post(
        r,
        "/api/annotate/query",
        json!({ "query": {}, "tagId": tag_id, "on": true }),
    )
    .await;
    let id = j["id"].as_i64().unwrap();
    wait_annotate(r, id).await;
    let (s, c) = post(r, &format!("/api/annotate/query/{id}/cancel"), json!({})).await;
    assert_eq!((s, &c["state"]), (StatusCode::OK, &json!("cancelled")));
    let (s, _) = post(r, &format!("/api/annotate/query/{id}/start"), json!({})).await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(total(r, &tagged(tag_id)).await, 0);
    // A new job of the same person replaces one not started; the old one is gone.
    let (_, a) = post(
        r,
        "/api/annotate/query",
        json!({ "query": {}, "tagId": tag_id, "on": true }),
    )
    .await;
    let (_, b) = post(
        r,
        "/api/annotate/query",
        json!({ "query": {}, "tagId": tag_id, "on": true }),
    )
    .await;
    let (s, _) = get(r, &format!("/api/annotate/query/{}", a["id"])).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let cur = get_ok(r, "/api/annotate/query").await;
    assert_eq!(cur["job"]["id"], b["id"]);
    // The whole case: the total of the unfiltered list.
    let all = wait_annotate(r, b["id"].as_i64().unwrap()).await;
    assert_eq!(all["total"], total(r, "").await);

    // Invalid requests.
    for body in [
        json!({ "query": {}, "on": true }),
        json!({ "query": {}, "tagId": tag_id, "on": false, "text": "x" }),
    ] {
        let (s, _) = post(r, "/api/annotate/query", body).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }
    let (s, _) = post(
        r,
        "/api/annotate/query",
        json!({ "query": {}, "tagId": 999_999, "on": true }),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // Log: start and end with the filter and the numbers; per record only what changed.
    let log = get_ok(r, "/api/activity?limit=5000").await;
    let entries = log["activity"].as_array().unwrap();
    let of = |a: &str| entries.iter().filter(|e| e["action"] == a).count();
    assert_eq!(of("tag.query.start"), 5);
    assert_eq!(of("tag.query.end"), 5);
    let first_end = entries
        .iter()
        .rev()
        .find(|e| e["action"] == "tag.query.end")
        .unwrap();
    let detail = first_end["detail"].as_str().unwrap();
    assert!(detail.contains(&format!("description={d}")), "{detail}");
    assert!(
        detail.contains(&format!("{hits} of {hits} records")),
        "{detail}"
    );
    assert_eq!(first_end["author"], "Prüferin");
    assert_eq!(
        of("tag.set") as i64,
        // the hits once, the commented ones on the comment tag once
        hits + n_few
    );
}

/// With merged duplicates (`dedupe=1`) the records merged behind the rows are tagged too, as a
/// tag on a merged row applies to its group (ADR 0072).
#[tokio::test]
async fn tag_all_hits_includes_merged_duplicates() {
    let f = fixture_with(|dir, _| {
        let c = rusqlite::Connection::open(dir.join("case.db")).unwrap();
        c.execute_batch(
            "INSERT INTO artifacts(description_id, source_file_id, source_ref, ts, data, error, record_key, time_raw) \
             SELECT description_id, source_file_id, 'recovered:wal1:' || source_ref, ts, data, error, record_key || '.9', time_raw \
             FROM artifacts WHERE description_id = 'android/org.example.chat/messages' ORDER BY id LIMIT 1; \
             UPDATE description_stats SET n = n + 1, deleted = deleted + 1 \
             WHERE description_id = 'android/org.example.chat/messages'; \
             DELETE FROM duplicates; DELETE FROM dup_groups;",
        )
        .unwrap();
        flown6_case::derived::duplicates(&c, &[]).unwrap();
    });
    let r = &f.router;
    let d = enc("android/org.example.chat/messages");
    let shown = total(r, &format!("description={d}&dedupe=1")).await;
    let all = total(r, &format!("description={d}")).await;
    assert_eq!(all, shown + 1);
    let (_, tag) = post(r, "/api/tags", json!({ "name": "group" })).await;
    let tag_id = tag["id"].as_i64().unwrap();
    let done = annotate_all(
        r,
        json!({ "query": { "description": "android/org.example.chat/messages", "dedupe": "1" }, "tagId": tag_id, "on": true }),
        false,
    )
    .await;
    assert_eq!(
        (&done["hits"], &done["duplicates"], &done["total"]),
        (&json!(shown), &json!(1), &json!(all))
    );
    assert_eq!(
        total(r, &format!("description={d}&tagMode=with&tags={tag_id}")).await,
        all
    );
}

/// Waits until an undo job (`/api/annotate/runs/{id}/undo`) has finished.
async fn undo_run(r: &axum::Router, run: &Value) -> Value {
    let (s, j) = post(r, &format!("/api/annotate/runs/{run}/undo"), json!({})).await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["kind"], "undo");
    let done = wait_annotate(r, j["id"].as_i64().unwrap()).await;
    assert_eq!(done["state"], "done", "{done}");
    done
}

/// Tags and comments (text, author, time) of records, as the API shows them.
async fn annotations_of(r: &axum::Router, targets: &[String]) -> Vec<Value> {
    let mut out = Vec::new();
    for t in targets {
        let notes = get_ok(r, &format!("/api/notes?target={}", enc(t))).await;
        out.push(notes);
    }
    out
}

/// Undo of a bulk run (ADR 0046): reverts exactly the run's changes, keeps what was there
/// before, restores removed assignments with their comments, skips what changed since, refuses
/// a second undo; the activity view folds the run's per-record entries into one line, and the
/// CSV export of the log keeps every line.
#[tokio::test]
async fn undo_of_a_bulk_run_restores_the_prior_state() {
    let f = fixture();
    let r = &f.router;
    let d = "android/org.example.chat/messages";
    let (_, tag) = post(r, "/api/tags", json!({ "name": "bulk" })).await;
    let tag_id = tag["id"].as_i64().unwrap();
    let tagged = format!("tagMode=with&tags={tag_id}");
    let hits = total(r, &format!("description={}", enc(d))).await;
    let rows = get_ok(
        r,
        &format!("/api/artifacts?description={}&limit=4&sort=id.asc", enc(d)),
    )
    .await;
    let targets: Vec<String> = rows["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| {
            format!(
                "r:{}",
                record_key_of(&f.demo.case, x["id"].as_i64().unwrap())
            )
        })
        .collect();
    // Before: two records tagged by hand, one of them with a comment on the assignment.
    let (s, _) = post(
        r,
        "/api/tags",
        json!({ "targets": &targets[..2], "tagId": tag_id, "on": true }),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = post(
        r,
        "/api/notes",
        json!({ "target": &targets[0], "text": "mine", "tagId": tag_id }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let before = annotations_of(r, &targets).await;

    // Set with a comment on every hit, then undo: the state before, exactly.
    let set = annotate_all(
        r,
        json!({ "query": { "description": d }, "tagId": tag_id, "on": true, "text": "bulk note" }),
        false,
    )
    .await;
    assert_eq!(set["changed"], hits - 2);
    let set_run = set["run"].clone();
    assert!(set_run.is_i64(), "{set}");
    assert_eq!(total(r, &tagged).await, hits);
    let u = undo_run(r, &set_run).await;
    assert_eq!(
        (&u["done"], &u["changed"], &u["skipped"]),
        (&json!(hits), &json!(hits), &json!(0))
    );
    assert_eq!(total(r, &tagged).await, 2);
    assert_eq!(annotations_of(r, &targets).await, before);
    let run = get_ok(r, &format!("/api/annotate/runs/{set_run}")).await;
    assert_eq!(run["undo"]["state"], "undone", "{run}");
    assert_eq!(run["undoable"], false);
    let (s, e) = post(r, &format!("/api/annotate/runs/{set_run}/undo"), json!({})).await;
    assert_eq!(s, StatusCode::CONFLICT, "{e}");

    // Removal that deletes the comment, then undo: assignment and comment come back unchanged.
    let removed = annotate_all(
        r,
        json!({ "query": { "description": d }, "tagId": tag_id, "on": false }),
        true,
    )
    .await;
    assert_eq!(
        (&removed["changed"], &removed["comments"]),
        (&json!(2), &json!(1))
    );
    assert_eq!(total(r, &tagged).await, 0);
    let u = undo_run(r, &removed["run"]).await;
    assert_eq!(
        (&u["changed"], &u["skipped"], &u["comments"]),
        (&json!(2), &json!(0), &json!(1))
    );
    assert_eq!(total(r, &tagged).await, 2);
    assert_eq!(annotations_of(r, &targets).await, before);

    // Changes after the run are left alone and counted as skipped.
    let set = annotate_all(
        r,
        json!({ "query": { "description": d }, "tagId": tag_id, "on": true }),
        false,
    )
    .await;
    let (s, _) = post(
        r,
        "/api/tags",
        json!({ "targets": [&targets[2]], "tagId": tag_id, "on": false }),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = post(
        r,
        "/api/notes",
        json!({ "target": &targets[3], "text": "later", "tagId": tag_id }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let u = undo_run(r, &set["run"]).await;
    assert_eq!(
        (&u["done"], &u["skipped"]),
        (&json!(hits - 2), &json!(2)),
        "{u}"
    );
    // The two tagged before, and the one commented since.
    assert_eq!(total(r, &tagged).await, 3);
    let run = get_ok(r, &format!("/api/annotate/runs/{}", set["run"])).await;
    assert_eq!(
        (&run["undo"]["state"], &run["undo"]["skipped"]),
        (&json!("undone"), &json!(2))
    );
    assert_eq!(run["undo"]["by"], "Prüferin");

    // The list of recent runs, newest first, each with its undo state.
    let runs = get_ok(r, "/api/annotate/runs").await;
    let runs = runs["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 3);
    assert!(
        runs.iter()
            .all(|x| x["kind"] == "tag" && x["blocked"] == "undone")
    );
    assert_eq!(runs[0]["id"], set["run"]);

    // Activity: the grouped view shows each run as one headline entry with its summary.
    let grouped = get_ok(r, "/api/activity/grouped?limit=5000").await;
    let entries = grouped["activity"].as_array().unwrap();
    let of = |a: &str| entries.iter().filter(|e| e["action"] == a).count();
    assert_eq!((of("tag.query.start"), of("tag.query.undo.start")), (3, 3));
    assert_eq!(of("tag.query.end"), 0);
    // Only the changes by hand remain as single lines.
    assert_eq!(of("tag.set"), 2, "{grouped}");
    let head = entries
        .iter()
        .find(|e| e["action"] == "tag.query.start")
        .unwrap();
    let id = head["target"]
        .as_str()
        .unwrap()
        .strip_prefix("run:")
        .unwrap()
        .to_string();
    assert_eq!(grouped["runs"][&id]["kind"], "tag");
    // The run's own entries, paged.
    let first = get_ok(r, &format!("/api/activity/runs/{set_run}?limit=5")).await;
    let page = first["activity"].as_array().unwrap();
    assert_eq!(page.len(), 5);
    let mut all = page.len();
    let mut after = page.last().unwrap()["id"].as_i64().unwrap();
    loop {
        let next = get_ok(
            r,
            &format!("/api/activity/runs/{set_run}?limit=7&after={after}"),
        )
        .await;
        let n = next["activity"].as_array().unwrap();
        if n.is_empty() {
            break;
        }
        all += n.len();
        after = n.last().unwrap()["id"].as_i64().unwrap();
    }
    // A tag.set and a note.add per newly tagged record, a note.add on the two tagged before,
    // and the end.
    assert_eq!(all as i64, 2 * (hits - 2) + 2 + 1);
    let (s, _) = get(r, "/api/activity/runs/999999").await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // The CSV export keeps every line of the log.
    let flat = get_ok(r, "/api/activity?limit=5000").await["activity"]
        .as_array()
        .unwrap()
        .len();
    let (s, h, b) = call(
        r,
        Request::get("/api/activity/export.csv")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert!(
        h[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/csv")
    );
    let text = String::from_utf8(b).unwrap();
    assert!(text.starts_with("\u{feff}Time (UTC);Author;Action;Target;Detail\r\n"));
    assert_eq!(text.matches("\r\n").count(), flat + 1);
    assert!(text.contains(";tag.query.undo.end;run:"));
}

/// Time ascending is the exact mirror of the default order within the timed and the untimed
/// block (empty times last): every page equals the slice of that order, so deep pages can be
/// served from the default order's seek anchors.
#[tokio::test]
async fn ts_asc_pages_mirror_the_default_order() {
    let f = fixture();
    for filter in ["", "&dedupe=1", "&group=communication", "&q=a"] {
        let desc = get_ok(&f.router, &format!("/api/artifacts?limit=5000{filter}")).await;
        let rows = desc["rows"].as_array().unwrap();
        let id = |r: &Value| r["id"].as_i64().unwrap();
        let mut want: Vec<i64> = rows.iter().filter(|r| !r["ts"].is_null()).map(id).collect();
        want.reverse();
        let mut untimed: Vec<i64> = rows.iter().filter(|r| r["ts"].is_null()).map(id).collect();
        untimed.reverse();
        want.extend(untimed);
        assert!(!want.is_empty(), "{filter}");
        for take in [1usize, 7, 40] {
            for offset in 0..=want.len() {
                for total in ["", "&includeTotal=false"] {
                    let page = get_ok(
                        &f.router,
                        &format!(
                            "/api/artifacts?sort=ts.asc&limit={take}&offset={offset}{filter}{total}"
                        ),
                    )
                    .await;
                    let got: Vec<i64> = page["rows"].as_array().unwrap().iter().map(id).collect();
                    let exp: Vec<i64> = want.iter().skip(offset).take(take).copied().collect();
                    assert_eq!(got, exp, "{filter} offset {offset} take {take}{total}");
                }
            }
        }
    }
}

/// A time column filter that is not a range is an error, not silently ignored (`f.ts`) or searched
/// as text in the stored date (`f.d.<datetime field>`): the list must not look filtered while it
/// is not.
#[tokio::test]
async fn time_filter_that_is_no_range_is_rejected() {
    let f = fixture();
    for q in ["f.ts=Jan%202025", "f.d.taken=Jan%202025%20-%202200"] {
        for ep in [
            "/api/artifacts",
            "/api/artifacts/histogram",
            "/api/tree",
            "/api/artifacts/folded",
        ] {
            let (s, v) = get(&f.router, &format!("{ep}?{q}&dedupe=1")).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{ep}?{q}: {v}");
        }
    }
    // Ranges, empty values and text fields stay as they were.
    for q in [
        "f.ts=@0..1",
        "f.ts=",
        "f.d.taken=@0..99999999999999",
        "f.d.body=Jan",
    ] {
        get_ok(&f.router, &format!("/api/artifacts?{q}")).await;
    }
}

/// Case schema 12 (ADR 0088 addendum): local field times and the fallback time field reach the
/// list and the detail (`localTimes`, `tsField`); the detail's source file carries milliseconds,
/// NTFS `$FILE_NAME` times and the hash note.
#[tokio::test]
async fn schema_12_times_and_hash_notes_reach_the_api() {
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
    let dir = tempfile::tempdir().unwrap();
    let case = dir.path().join("case.db");
    let d = flown6_catalog::parse_yaml(YAML).unwrap();
    let w = flown6_case::CaseWriter::create(&case).unwrap();
    w.set_meta("created_at", "2026-11-27T00:00:00Z").unwrap();
    w.add_description(&d.id, 1, "abc", YAML).unwrap();
    let sf = w
        .add_source_file(&flown6_case::SourceFileRow {
            path: "log.txt".into(),
            size: 1 << 40,
            sha256: "a".repeat(64),
            md5: "b".repeat(32),
            mtime: Some(1_700_000_000),
            times_ms: [Some(1_700_000_000_123), None, None, None],
            fn_times: [Some(1_600_000_000_000), None, None, Some(1_600_000_000_000)],
            hash_note: Some("partial: implausible size".into()),
            hashed_bytes: Some(4096),
            ..Default::default()
        })
        .unwrap();
    w.add_artifact(&flown6_case::ArtifactRow {
        description_id: d.id.clone(),
        source_file_id: sf,
        source_ref: "0:1".into(),
        ts: Some(1_772_052_215_000_000_000),
        data: r#"{"id":"1","start":null,"end":"2026-02-25T20:43:35Z"}"#.into(),
        local_times: Some("end".into()),
        ts_field: Some("end".into()),
        ..Default::default()
    })
    .unwrap();
    w.finish(&[&d]).unwrap();
    let router = flown6_view::router(flown6_view::prepare(&ViewOptions::new(&case)).unwrap());
    let list = get_ok(&router, "/api/artifacts?limit=5").await;
    let row = &list["rows"][0];
    assert_eq!(row["localTimes"], serde_json::json!(["end"]), "{row}");
    assert_eq!(row["tsField"], "end");
    let id = row["id"].as_i64().unwrap();
    let det = get_ok(&router, &format!("/api/artifacts/{id}")).await;
    assert_eq!(det["tsField"], "end");
    assert_eq!(det["localTimes"], serde_json::json!(["end"]));
    let sf = &det["sourceFile"];
    assert_eq!(sf["mtimeMs"], 1_700_000_000_123_i64, "{sf}");
    assert!(sf.get("ctimeMs").is_none());
    assert_eq!(sf["fnMtime"], 1_600_000_000_000_i64);
    assert_eq!(sf["fnBtime"], 1_600_000_000_000_i64);
    assert_eq!(sf["hashNote"], "partial: implausible size");
    assert_eq!(sf["hashedBytes"], 4096);

    // CSV: a local time without zone carries no `Z`, neither as record time nor as field.
    let (s, _, csv) = call(
        &router,
        Request::get("/api/artifacts/export.csv?columns=ts,d.end")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let csv = String::from_utf8(csv.to_vec()).unwrap();
    assert!(csv.contains("2026-02-25T20:43:35"), "{csv}");
    assert!(
        !csv.contains("20:43:35Z") && !csv.contains(".000Z"),
        "{csv}"
    );

    // Report: the time is marked, and the partial hash says what it covers.
    let (_, tag) = post(&router, "/api/tags", json!({ "name": "t" })).await;
    let (s, _) = post(
        &router,
        "/api/tags",
        json!({ "targets": [format!("a:{id}")], "tagId": tag["id"], "on": true }),
    )
    .await;
    assert!(s.is_success(), "{s}");
    let (s, rep) = post(
        &router,
        "/api/reports",
        json!({ "tagIds": [tag["id"]], "formats": ["pdf"], "provenance": true }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{rep}");
    let (_, _, pdf) = call(
        &router,
        Request::get(format!("/api/reports/{}/file?format=pdf", rep["id"]))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    let text = support::pdf_text::pdf_text(&pdf)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(text.contains("local time, zone unknown"), "{text}");
    assert!(text.contains("covers only the first 4096 bytes"), "{text}");
    assert!(text.contains("wall-clock times as recorded"), "{text}");
}

/// A malformed time filter is refused by every query, not ignored (which passes off everything as
/// the filtered result).
#[tokio::test]
async fn malformed_time_filters_are_refused_everywhere() {
    let f = fixture();
    let t = get_ok(&f.router, "/api/threads?limit=1").await["rows"][0]["key"]
        .as_str()
        .unwrap()
        .to_string();
    for uri in [
        "/api/artifacts?limit=1".to_string(),
        "/api/artifacts/histogram?buckets=5".into(),
        "/api/artifacts/export.csv?columns=ts".into(),
        "/api/tree?x=1".into(),
        "/api/threads?limit=1".into(),
        format!("/api/thread/messages?key={}&limit=1", enc(&t)),
        "/api/timeline?x=1".into(),
        "/api/timeline/events?limit=1".into(),
        "/api/locations?x=1".into(),
        "/api/relations?x=1".into(),
        "/api/stacks?mode=identical".into(),
    ] {
        let status = |uri: String| {
            let r = f.router.clone();
            async move {
                call(&r, Request::get(uri).body(Body::empty()).unwrap())
                    .await
                    .0
            }
        };
        assert_eq!(status(uri.clone()).await, StatusCode::OK, "{uri}");
        for bad in ["from=2026-01-01", "to=x", "f.ts=yesterday"] {
            let uri = format!("{uri}&{bad}");
            assert_eq!(status(uri.clone()).await, StatusCode::BAD_REQUEST, "{uri}");
        }
    }
}

/// A search word that is also a field name finds conversations by their values only, with the
/// precomputed tables as without them.
#[tokio::test]
async fn thread_search_does_not_match_field_names() {
    let f = fixture();
    let live = fixture_with(|_, o| o.live = true);
    let all = get_ok(&f.router, "/api/threads?limit=100").await["total"]
        .as_i64()
        .unwrap();
    let mut fewer = false;
    for q in ["body", "timestamp", "sender", "thread", "a", "Bergtour"] {
        let records = get_ok(&f.router, &format!("/api/artifacts?limit=1000&q={q}")).await;
        let any = records["total"].as_i64().unwrap() > 0;
        for r in [&f.router, &live.router] {
            let v = get_ok(r, &format!("/api/threads?limit=100&q={q}")).await;
            let n = v["total"].as_i64().unwrap();
            assert!(any || n == 0, "{q}: {v}");
            fewer |= n < all && q != "Bergtour";
        }
        let of = |v: Value| v["total"].clone();
        assert_eq!(
            of(get_ok(&f.router, &format!("/api/threads?limit=100&q={q}")).await),
            of(get_ok(&live.router, &format!("/api/threads?limit=100&q={q}")).await),
            "{q}"
        );
    }
    assert!(fewer, "field names still match");
    let v = get_ok(&f.router, "/api/threads?limit=100&q=Bergtour").await;
    assert!(v["total"].as_i64().unwrap() > 0, "{v}");
}

/// Entries replaced right after a match started: in the end the new ones are matched.
#[tokio::test(flavor = "multi_thread")]
async fn replaced_list_entries_are_always_matched() {
    let f = fixture();
    let (s, v) = post(
        &f.router,
        "/api/lists",
        json!({ "name": "L", "kind": "keyword", "policy": "alert", "raw": "nordtor\n" }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let id = v["list"]["id"].as_i64().unwrap();
    for i in 0..12 {
        let word = if i % 2 == 0 { "Bergtour" } else { "nordtor" };
        let (s, v) = post(
            &f.router,
            &format!("/api/lists/{id}/entries"),
            json!({ "raw": format!("{word}\n") }),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        if i % 3 != 0 {
            continue;
        }
        let l = wait_lists(&f.router).await;
        assert_eq!(l["lists"][0]["status"], "ready", "{l}");
        let m = get_ok(&f.router, &format!("/api/lists/{id}/matches")).await;
        assert!(!m["matches"].as_array().unwrap().is_empty(), "{m}");
        for x in m["matches"].as_array().unwrap() {
            assert_eq!(x["value"], word, "{m}");
        }
    }
}

/// Opening a record and its conversation is in the activity log, with the stable record key
/// (ADR 0091 phase 6); listing records is not.
#[tokio::test]
async fn opening_a_record_is_recorded() {
    let f = fixture();
    let _ = get_ok(&f.router, "/api/artifacts?limit=5").await;
    let _ = get_ok(&f.router, "/api/artifacts/1").await;
    let _ = get_ok(&f.router, "/api/artifacts/1").await;
    let a = get_ok(&f.router, "/api/activity").await;
    let views: Vec<&Value> = a["activity"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|x| x["action"].as_str().unwrap().starts_with("view."))
        .collect();
    assert_eq!(views.len(), 1, "{views:?}");
    assert_eq!(views[0]["action"], "view.record");
    let key = record_key_of(&f.demo.case, 1);
    assert_eq!(views[0]["target"], format!("r:{key}"));
}
