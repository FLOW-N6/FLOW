//! Verification on the device (ADR 0024) against the demo case file: plan, answers, finishing,
//! outbox, and that no contents of the case get into the submission.

#![allow(clippy::unwrap_used)]

mod support;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use flown6_case::verification::Submission;
use flown6_view::ViewOptions;
use serde_json::{Value, json};
use support::demo;
use tower::ServiceExt;

struct Fixture {
    dir: tempfile::TempDir,
    router: axum::Router,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let d = demo::build(&dir.path().join("case.db"));
    let mut opts = ViewOptions::new(&d.case);
    opts.author = Some("Prüferin".into());
    opts.config_dir = Some(dir.path().join("config"));
    let state = flown6_view::prepare(&opts).unwrap();
    Fixture {
        dir,
        router: flown6_view::router(state),
    }
}

async fn call(r: &axum::Router, req: Request<Body>) -> (StatusCode, Vec<u8>) {
    let resp = r.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    (status, body)
}

async fn get(r: &axum::Router, uri: &str) -> Value {
    let (s, b) = call(r, Request::get(uri).body(Body::empty()).unwrap()).await;
    let v = serde_json::from_slice(&b).unwrap_or(Value::Null);
    assert_eq!(s, StatusCode::OK, "{uri}: {v}");
    v
}

async fn post(r: &axum::Router, uri: &str, body: Value) -> (StatusCode, Value) {
    let req = Request::post(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let (s, b) = call(r, req).await;
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

async fn post_ok(r: &axum::Router, uri: &str, body: Value) -> Value {
    let (s, v) = post(r, uri, body).await;
    assert_eq!(s, StatusCode::OK, "{uri}: {v}");
    v
}

fn checks(session: &Value) -> Vec<(String, String, Option<String>)> {
    session["plan"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["id"].as_str().unwrap().to_string(),
                c["check"].as_str().unwrap().to_string(),
                c["descriptionId"].as_str().map(str::to_string),
            )
        })
        .collect()
}

#[tokio::test]
async fn full_session_ends_in_signed_outbox_file_without_case_content() {
    let f = fixture();
    let r = &f.router;
    let o = get(r, "/api/verification").await;
    assert_eq!(o["available"], true, "{o}");
    assert_eq!(o["sources"][0]["status"], "none");
    assert_eq!(o["sources"][0]["platform"], "android");
    assert!(o["reviewer"].is_null());

    let s = post_ok(
        r,
        "/api/verification/start",
        json!({ "platform": "android", "osVersion": "14", "timezone": "Europe/Zurich" }),
    )
    .await;
    let plan = checks(&s);
    assert_eq!(plan[0].1, "apps_complete");
    let apps = s["plan"][0]["hint"]["apps"].as_array().unwrap();
    assert_eq!(apps.len(), 1, "{apps:?}");
    assert_eq!(apps[0]["package"], "org.example.chat");
    // Communication first: the chat checks follow directly.
    let kinds: Vec<&str> = plan.iter().map(|c| c.1.as_str()).collect();
    assert_eq!(
        &kinds[1..6],
        &[
            "thread_present",
            "thread_count",
            "message",
            "message",
            "message_lookup"
        ]
    );
    assert!(kinds.contains(&"record"));
    assert!(plan.len() <= flown6_view::verification::MAX_CHECKS);
    // Selected messages point to real records and a conversation.
    let msg = &s["plan"][3];
    assert!(msg["target"].as_str().unwrap().starts_with("r:"));
    assert!(msg["artifactId"].as_i64().is_some());
    assert!(msg["thread"].as_str().unwrap().contains('|'));
    let id = s["id"].as_i64().unwrap();

    // Answers: everything fine except one time deviation, one check left open.
    for (i, (cid, _, _)) in plan.iter().enumerate() {
        if i == plan.len() - 1 {
            break;
        }
        let body = if i == 3 {
            json!({ "checkId": cid, "outcome": "deviation", "deviation": "time", "note": "NOTIZ-NUR-LOKAL-7781" })
        } else {
            json!({ "checkId": cid, "outcome": "ok" })
        };
        post_ok(r, &format!("/api/verification/{id}/answer"), body).await;
    }
    let (s400, _) = post(
        r,
        &format!("/api/verification/{id}/answer"),
        json!({ "checkId": "c1", "outcome": "vielleicht" }),
    )
    .await;
    assert_eq!(s400, StatusCode::BAD_REQUEST);
    post_ok(
        r,
        &format!("/api/verification/{id}/app-version"),
        json!({ "app": "org.example.chat", "version": "4.2.1" }),
    )
    .await;
    post_ok(
        r,
        &format!("/api/verification/{id}/missing-apps"),
        json!({ "apps": ["Threema"] }),
    )
    .await;

    // No finishing without a reviewer.
    let (s400, v) = post(r, &format!("/api/verification/{id}/finish"), json!({})).await;
    assert_eq!(s400, StatusCode::BAD_REQUEST, "{v}");
    post_ok(
        r,
        "/api/verification/reviewer",
        json!({ "alias": "lab-07", "name": "Erika Muster", "organisation": "Testlabor", "contact": "erika@example.org" }),
    )
    .await;
    let pre = get(r, &format!("/api/verification/{id}/preview")).await;
    let pre: Submission = serde_json::from_str(pre["submission"].as_str().unwrap()).unwrap();
    assert_eq!(pre.results.len(), plan.len());
    let o = get(r, "/api/verification").await;
    assert_eq!(o["outbox"], 0, "preview saves nothing");
    let done = post_ok(r, &format!("/api/verification/{id}/finish"), json!({})).await;
    assert_eq!(done["status"], "done");
    assert_eq!(done["submissionState"], "outbox");
    assert_eq!(done["summary"]["deviations"], 1);
    assert_eq!(done["summary"]["missingApps"], 1);
    let outbox = std::path::PathBuf::from(done["outboxPath"].as_str().unwrap());
    assert!(
        outbox.starts_with(
            f.dir
                .path()
                .join("config")
                .join("verification")
                .join("outbox")
        )
    );
    let bytes = std::fs::read(&outbox).unwrap();
    let sub = Submission::parse_verified(&bytes).unwrap();
    assert_eq!(sub.device.os_version, "14");
    assert_eq!(sub.reviewer.alias, "lab-07");
    assert_eq!(sub.results.len(), plan.len()); // one open, plus one missing app
    let chat = sub
        .results
        .iter()
        .find(|x| x.description_id.as_deref() == Some("android/org.example.chat/messages"))
        .unwrap();
    assert_eq!(chat.app_version.as_deref(), Some("4.2.1"));

    // No contents: texts, participants, conversations, paths, notes, keys, case name.
    let text = String::from_utf8(bytes.clone()).unwrap();
    for forbidden in [
        "Nordtor",
        "NOTIZ-NUR-LOKAL",
        "quill@",
        "chat.db",
        "data/data",
        "r:",
        "case.db",
        "Prüferin",
        "rowid",
    ] {
        assert!(!text.contains(forbidden), "{forbidden} in {text}");
    }

    // Download of the same file; the overview shows the status.
    let (st, file) = call(
        r,
        Request::get(format!("/api/verification/{id}/submission.json"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(file, bytes);
    let o = get(r, "/api/verification").await;
    assert_eq!(o["sources"][0]["status"], "done");
    assert_eq!(o["outbox"], 1);
    assert_eq!(o["reviewer"]["alias"], "lab-07");

    // Report: section "Verification on the device" with a deviation, without notes.
    let tag = post_ok(
        r,
        "/api/tags",
        json!({ "name": "Bericht", "color": "#336699" }),
    )
    .await;
    let target = s["plan"][3]["target"].as_str().unwrap().to_string();
    let (st, _) = post(
        r,
        "/api/tags",
        json!({ "targets": [target], "tagId": tag["id"], "on": true }),
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let rep = post_ok(
        r,
        "/api/reports",
        json!({ "tagIds": [tag["id"]], "formats": ["pdf"], "provenance": false }),
    )
    .await;
    let (st, pdf) = call(
        r,
        Request::get(format!("/api/reports/{}/file?format=pdf", rep["id"]))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let pdf = support::pdf_text::pdf_text(&pdf);
    assert!(
        pdf.contains("Verification on the device"),
        "section missing"
    );
    assert!(pdf.contains("Deviation in message"));
    assert!(pdf.contains("Threema"));
    assert!(!pdf.contains("NOTIZ-NUR-LOKAL"), "note in the report");

    // Finished: no more answers; reopening works.
    let (s400, _) = post(
        r,
        &format!("/api/verification/{id}/answer"),
        json!({ "checkId": "c1", "outcome": "ok" }),
    )
    .await;
    assert_eq!(s400, StatusCode::BAD_REQUEST);
    post_ok(r, &format!("/api/verification/{id}/reopen"), json!({})).await;
    let o = get(r, "/api/verification").await;
    assert_eq!(o["sources"][0]["status"], "open");

    // Activity log
    let a = get(r, "/api/activity").await;
    let actions: Vec<&str> = a["activity"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|x| x["action"].as_str())
        .collect();
    for want in [
        "verification.start",
        "verification.done",
        "verification.export",
    ] {
        assert!(actions.contains(&want), "{want} missing in {actions:?}");
    }
}

#[tokio::test]
async fn coverage_moves_well_covered_descriptions_back_and_not_possible_is_a_status() {
    let f = fixture();
    let r = &f.router;
    // Snapshot: the chat is already well covered.
    let sha = {
        let c = flown6_case::open_read_only(&f.dir.path().join("case.db")).unwrap();
        c.query_row(
            "SELECT sha256 FROM descriptions WHERE id = 'android/org.example.chat/messages'",
            [],
            |r| r.get::<_, String>(0),
        )
        .unwrap()
    };
    let snapshot = json!({
        "format": "flown6-coverage/1",
        "generated_at": "2026-11-09T18:00:00Z",
        "entries": [{
            "description_id": "android/org.example.chat/messages", "description_sha256": sha,
            "variant": null, "platform": "android", "os_major": "14",
            "reviewers": 4, "pending_reviewers": 0, "checks": 40, "ok": 40, "deviations": 0, "last_at": null
        }]
    });
    let req = Request::post("/api/verification/coverage")
        .body(Body::from(snapshot.to_string()))
        .unwrap();
    let (s, b) = call(r, req).await;
    assert_eq!(s, StatusCode::OK, "{}", String::from_utf8_lossy(&b));
    let (s, _) = call(
        r,
        Request::post("/api/verification/coverage")
            .body(Body::from("{\"format\":\"x\"}"))
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    let s = post_ok(
        r,
        "/api/verification/start",
        json!({ "platform": "android", "osVersion": "14.1", "timezone": "UTC" }),
    )
    .await;
    let plan = checks(&s);
    let first_desc = plan.iter().find_map(|c| c.2.clone()).unwrap();
    assert_ne!(first_desc, "android/org.example.chat/messages");
    // Same seed, same sample: the plan is stored in the session.
    let again = get(r, &format!("/api/verification/{}", s["id"])).await;
    assert_eq!(again["plan"], s["plan"]);

    // Different major version: the snapshot does not apply, chat in front again.
    let s = post_ok(
        r,
        "/api/verification/start",
        json!({ "platform": "android", "osVersion": "15", "timezone": "UTC" }),
    )
    .await;
    let first_desc = checks(&s).iter().find_map(|c| c.2.clone()).unwrap();
    assert_eq!(first_desc, "android/org.example.chat/messages");
    // A new session replaces the open one.
    let o = get(r, "/api/verification").await;
    assert_eq!(o["sources"][0]["session"]["id"], s["id"]);

    let (s400, _) = post(
        r,
        "/api/verification/start",
        json!({ "platform": "android", "osVersion": "Android", "timezone": "UTC" }),
    )
    .await;
    assert_eq!(s400, StatusCode::BAD_REQUEST);

    let np = post_ok(
        r,
        "/api/verification/not-possible",
        json!({ "reason": "Gerät zurückgegeben" }),
    )
    .await;
    assert_eq!(np["status"], "not_possible");
    let o = get(r, "/api/verification").await;
    assert_eq!(o["sources"][0]["status"], "not_possible");
    assert_eq!(o["sources"][0]["session"]["reason"], "Gerät zurückgegeben");
    // Sync without a server: a clear message instead of network access.
    if flown6_view::verification::server_url().is_none() {
        let (s, v) = post(r, "/api/verification/sync", json!({})).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert!(v["error"].as_str().unwrap().contains("website"), "{v}");
    }
}

/// A snapshot over 2 MiB (axum's per-request limit without an explicit setting) can be imported.
#[tokio::test]
async fn large_coverage_snapshot_is_accepted() {
    let f = fixture();
    let entries: Vec<Value> = (0..12_000)
        .map(|i| {
            json!({
                "description_id": format!("android/org.example.app{i}/messages"),
                "description_sha256": format!("{i:064x}"),
                "variant": null, "platform": "android", "os_major": "14",
                "reviewers": 1, "pending_reviewers": 0, "checks": 3, "ok": 3, "deviations": 0, "last_at": null
            })
        })
        .collect();
    let body = json!({ "format": "flown6-coverage/1", "generated_at": "2026-11-09T18:00:00Z", "entries": entries })
        .to_string();
    assert!(body.len() > 2 << 20, "{}", body.len());
    let (s, b) = call(
        &f.router,
        Request::post("/api/verification/coverage")
            .body(Body::from(body))
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{}", String::from_utf8_lossy(&b));
    let v: Value = serde_json::from_slice(&b).unwrap();
    assert_eq!(v["entries"], 12_000);
}
