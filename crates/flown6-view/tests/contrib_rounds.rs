//! Analysis rounds in the case (ADR 0060): the supplement source waits for the verification, the
//! sample is limited to it, and after finishing the viewer writes the result including ground
//! truth to `contrib/<n>/private/verification.json` and calls `flowN6 round apply`.

// Unix only: the round runs a fake `flowN6` shell script.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

mod support;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use flown6_case::fall::Fall;
use flown6_view::ViewOptions;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(r: &axum::Router, req: Request<Body>) -> (StatusCode, Value) {
    let resp = r.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

async fn get(r: &axum::Router, uri: &str) -> Value {
    let (s, v) = call(r, Request::get(uri).body(Body::empty()).unwrap()).await;
    assert_eq!(s, StatusCode::OK, "{uri}: {v}");
    v
}

async fn post(r: &axum::Router, uri: &str, body: Value) -> Value {
    let req = Request::post(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let (s, v) = call(r, req).await;
    assert_eq!(s, StatusCode::OK, "{uri}: {v}");
    v
}

#[cfg(unix)]
#[tokio::test]
async fn supplement_round_is_verified_and_applied() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let a = root.join("einzeln/a/case.db");
    let b = root.join("einzeln/b/case.db");
    support::demo::build(&a);
    support::demo::build(&b);
    // The supplement comes from a local description (ADR 0060): `meta.local_descriptions`.
    let (local_id, _sha): (String, String) = {
        let c = rusqlite::Connection::open(&b).unwrap();
        let v = c
            .query_row(
                "SELECT d.id, d.sha256 FROM descriptions d WHERE EXISTS (SELECT 1 FROM artifacts a WHERE a.description_id = d.id) ORDER BY d.id LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        c.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES ('local_descriptions', ?1)",
            [json!([{ "id": v.0, "version": 1, "sha256": v.1 }]).to_string()],
        )
        .unwrap();
        v
    };
    let fall_dir = root.join("fall");
    let mut f = Fall::create(&fall_dir, "Testfall", None).unwrap();
    f.add_exhibit("A1", "Gerät", &a, None, "test").unwrap();
    // The supplement here is a second demo case file: this is about the flow, not the content.
    f.add_supplement("A1", 1, &b, "test").unwrap();
    f.build_index(&mut |_| {}).unwrap();
    let round_dir = fall_dir.join("contrib/1");
    std::fs::create_dir_all(&round_dir).unwrap();
    std::fs::write(
        round_dir.join("round.json"),
        json!({
            "format": "flown6-contrib-round/1", "round": 1, "exhibit": "A1",
            "package": "org.example.chat", "supplement": "A1-E1", "descriptions": [],
            "status": "pending", "attempts": 1, "feedback": [], "auto": true,
            "createdMs": 0, "updatedMs": 0, "log": [],
        })
        .to_string(),
    )
    .unwrap();

    // Stand-in for `flowN6 round apply`: sets the status and reports "passed".
    let cli = root.join("flowN6-stub.sh");
    std::fs::write(
        &cli,
        format!(
            // No `sed -i`: BSD sed (macOS) reads its argument differently.
            "#!/bin/sh\nf='{}'\nsed 's/\"status\":\"pending\"/\"status\":\"verified\"/' \"$f\" > \"$f.tmp\" && mv \"$f.tmp\" \"$f\"\necho '{{\"passed\":true,\"groundTruth\":{{\"matched\":3,\"entries\":3}}}}'\n",
            round_dir.join("round.json").display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    // SAFETY: only this test sets the variable.
    unsafe { std::env::set_var("FLOWN6_CLI", &cli) };

    let mut opts = ViewOptions::new(&fall_dir);
    opts.author = Some("Prüferin".into());
    opts.config_dir = Some(root.join("config"));
    let r = flown6_view::router(flown6_view::prepare(&opts).unwrap());

    let rounds = get(&r, "/api/contrib/rounds").await;
    let r1 = &rounds["rounds"][0];
    assert_eq!(r1["needsVerification"], true, "{rounds}");
    assert_eq!(r1["attached"], true);
    assert!(r1.get("log").is_none());
    let source = r1["source"].as_str().unwrap().to_string();

    // Records from the local description are marked (without an entry in the local
    // catalog of this machine: "local").
    let aid: i64 = {
        let c = rusqlite::Connection::open(fall_dir.join("fall.index.db")).unwrap();
        c.query_row(
            "SELECT id FROM artifacts WHERE description_id = ?1 LIMIT 1",
            [&local_id],
            |r| r.get(0),
        )
        .unwrap()
    };
    let d = get(&r, &format!("/api/artifacts/{aid}")).await;
    assert_eq!(d["description"]["local"], "local", "{}", d["description"]);

    // Sharing as a pull request only after a passed verification.
    let req = Request::post("/api/contrib/rounds/1/share")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({}).to_string()))
        .unwrap();
    let (st, body) = call(&r, req).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");

    // Sample only from the supplement, without app completeness.
    let s = post(
        &r,
        "/api/verification/start",
        json!({ "source": source, "platform": "android", "osVersion": "14", "timezone": "Europe/Zurich" }),
    )
    .await;
    let plan = s["plan"].as_array().unwrap();
    assert!(plan.iter().all(|c| c["check"] != "apps_complete"), "{s}");
    assert!(
        plan.iter().any(|c| c["check"] == "message"),
        "{:?}",
        plan.iter()
            .map(|c| (c["check"].clone(), c["descriptionId"].clone()))
            .collect::<Vec<_>>()
    );
    let id = s["id"].as_i64().unwrap();
    for c in plan {
        post(
            &r,
            &format!("/api/verification/{id}/answer"),
            json!({ "checkId": c["id"], "outcome": "ok" }),
        )
        .await;
    }
    post(
        &r,
        "/api/verification/reviewer",
        json!({ "alias": "lab-07", "name": "Erika Muster", "organisation": "Testlabor", "contact": "erika@example.org" }),
    )
    .await;
    post(&r, &format!("/api/verification/{id}/finish"), json!({})).await;

    let v = post(
        &r,
        "/api/contrib/rounds/1/apply",
        json!({ "sessionId": id }),
    )
    .await;
    assert_eq!(v["outcome"], "verified", "{v}");
    assert_eq!(v["status"], "verified");
    assert_eq!(v["passed"], true);
    // Ground truth from the confirmed records: text as `match`, time as `expect`.
    let input: Value = serde_json::from_slice(
        &std::fs::read(round_dir.join("private/verification.json")).unwrap(),
    )
    .unwrap();
    let truth = input["truth"].as_array().unwrap();
    assert!(truth.len() >= 2, "{input:#}");
    assert!(truth.iter().all(|t| t["origin"] == "device"));
    assert!(
        truth
            .iter()
            .all(|t| t["match"].as_object().is_some_and(|m| !m.is_empty()))
    );
    // The round no longer waits.
    let rounds = get(&r, "/api/contrib/rounds").await;
    assert_eq!(rounds["rounds"][0]["needsVerification"], false);

    // Now the viewer shares itself: `flowN6 pr --ui json` as a session with a dialog.
    let s = post(&r, "/api/contrib/rounds/1/share", json!({})).await;
    let sid = s["id"].as_u64().unwrap();
    let mut state = Value::Null;
    for _ in 0..50 {
        state = get(&r, &format!("/api/contrib/session/{sid}?since=0")).await;
        if state["status"] != "running" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_ne!(state["status"], "running", "{state}");

    // A session of another source does not belong to the round.
    let req = Request::post("/api/contrib/rounds/1/apply")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "sessionId": 9999 }).to_string()))
        .unwrap();
    let (st, _) = call(&r, req).await;
    assert_ne!(st, StatusCode::OK);
}
