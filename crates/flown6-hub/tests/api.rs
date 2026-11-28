//! Routes of the hub via the router (without a socket).

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use ed25519_dalek::SigningKey;
use flown6_case::verification::format::{
    Check, Deviation, Device, Identity, Outcome, ResultEntry, Reviewer, SUBMISSION_FORMAT,
    Submission, Tool, random_uuid, utc_seconds,
};
use serde_json::Value;
use tower::ServiceExt;

fn key(n: u8) -> SigningKey {
    SigningKey::from_bytes(&[n; 32])
}

fn entry(check: Check, sha: char, outcome: Outcome) -> ResultEntry {
    ResultEntry {
        check,
        description_id: Some("ios/net.example.chat/messages".into()),
        description_version: Some(3),
        description_sha256: Some(sha.to_string().repeat(64)),
        variant: None,
        app_version: Some("24.20.1".into()),
        outcome,
        deviation: (outcome == Outcome::Deviation).then_some(Deviation::Time),
        app_name: None,
    }
}

fn missing(app: &str) -> ResultEntry {
    ResultEntry {
        check: Check::AppMissing,
        description_id: None,
        description_version: None,
        description_sha256: None,
        variant: None,
        app_version: None,
        outcome: Outcome::Deviation,
        deviation: Some(Deviation::Missing),
        app_name: Some(app.into()),
    }
}

fn submission(alias: &str, name: &str, results: Vec<ResultEntry>) -> Submission {
    Submission {
        format: SUBMISSION_FORMAT.into(),
        id: random_uuid(),
        created_at: utc_seconds(1_794_000_000),
        tool: Tool {
            version: "0.1.0".into(),
            catalog_commit: "abc123".into(),
            catalog_content_hash: "sha256:00ff".into(),
        },
        device: Device {
            platform: "ios".into(),
            os_version: "18.1".into(),
        },
        reviewer: Reviewer {
            alias: alias.into(),
            public_key: String::new(),
            identity: Identity {
                name: name.into(),
                organisation: "Labor Geheim".into(),
                contact: "kontakt@example.org".into(),
            },
        },
        results,
        signature: None,
    }
}

fn signed(n: u8, alias: &str, results: Vec<ResultEntry>) -> Submission {
    let mut s = submission(alias, &format!("Person {n}"), results);
    s.sign(&key(n));
    s
}

fn app() -> Router {
    flown6_hub::web::router(flown6_hub::open_in_memory().expect("db"))
}

async fn call(r: &Router, method: &str, uri: &str, body: Vec<u8>) -> (StatusCode, Value, String) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(body))
        .expect("request");
    let resp = r.clone().oneshot(req).await.expect("response");
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("body");
    let text = String::from_utf8_lossy(&bytes).to_string();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        text,
    )
}

async fn post(r: &Router, s: &Submission) -> (StatusCode, Value, String) {
    call(r, "POST", "/api/v1/submissions", s.to_pretty().into_bytes()).await
}

#[tokio::test]
async fn valid_upload_and_idempotency() {
    let r = app();
    let s = signed(1, "lab-01", vec![entry(Check::Message, 'a', Outcome::Ok)]);
    let (st, v, _) = post(&r, &s).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    assert_eq!(v["id"], s.id.as_str());
    assert_eq!(v["reviewer"]["alias"], "lab-01");
    assert_eq!(v["reviewer"]["status"], "pending");
    // The same file, formatted differently: idempotent.
    let compact = serde_json::to_vec(&s).expect("json");
    let (st, v, _) = call(&r, "POST", "/api/v1/submissions", compact).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["id"], s.id.as_str());
}

/// The same ID with different content: only the same reviewer with a newer `created_at` replaces.
#[tokio::test]
async fn same_id_other_content_conflicts_unless_newer() {
    let r = app();
    let s = signed(
        1,
        "lab-01",
        vec![entry(Check::Message, 'a', Outcome::Deviation)],
    );
    assert_eq!(post(&r, &s).await.0, StatusCode::CREATED);

    // Same time, different content: not newer.
    let mut t = s.clone();
    t.results[0].outcome = Outcome::NotCheckable;
    t.results[0].deviation = None;
    t.sign(&key(1));
    let (st, v, _) = post(&r, &t).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(v["code"], "id_conflict");

    // Older: rejected.
    let mut older = t.clone();
    older.created_at = utc_seconds(1_793_000_000);
    older.sign(&key(1));
    let (st, v, _) = post(&r, &older).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(v["code"], "id_conflict");

    // Different key, newer: rejected.
    let mut other = s.clone();
    other.reviewer.alias = "lab-02".into();
    other.created_at = utc_seconds(1_795_000_000);
    other.sign(&key(2));
    let (st, v, _) = post(&r, &other).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(v["code"], "id_conflict");
}

/// Reopened session: the new version replaces the old one including its results.
#[tokio::test]
async fn newer_version_supersedes() {
    let r = app();
    let s = signed(
        1,
        "lab-01",
        vec![
            entry(Check::Message, 'a', Outcome::Deviation),
            entry(Check::Message, 'a', Outcome::Deviation),
        ],
    );
    let (st, v, _) = post(&r, &s).await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(v["replaced"], false);

    let mut t = s.clone();
    t.created_at = utc_seconds(1_794_000_600);
    t.results = vec![entry(Check::Message, 'a', Outcome::Ok)];
    t.sign(&key(1));
    let (st, v, _) = post(&r, &t).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["replaced"], true);
    assert_eq!(v["id"], s.id.as_str());

    let (_, cov, _) = call(&r, "GET", "/api/v1/coverage", vec![]).await;
    let e = &cov["entries"][0];
    assert_eq!(cov["entries"].as_array().map(Vec::len), Some(1));
    assert_eq!(
        (
            e["checks"].clone(),
            e["ok"].clone(),
            e["deviations"].clone()
        ),
        (1.into(), 1.into(), 0.into())
    );
    assert_eq!(e["pending_reviewers"], 1);
    assert_eq!(e["last_at"], t.created_at.as_str());

    // The replaced version does not come back; the new one is idempotent.
    assert_eq!(post(&r, &s).await.1["code"], "id_conflict");
    let (st, v, _) = post(&r, &t).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v["replaced"], false);
    let (_, st, _) = call(&r, "GET", "/api/v1/stats", vec![]).await;
    assert_eq!(st["totals"]["submissions"], 1);
}

/// A replaced version is not lost: its signed original stays in the hub (append-only).
#[test]
fn superseded_version_is_kept() {
    let mut db = flown6_hub::open_in_memory().expect("db");
    let s = signed(
        1,
        "lab-01",
        vec![entry(Check::Message, 'a', Outcome::Deviation)],
    );
    flown6_hub::submit(&mut db, s.to_pretty().as_bytes()).expect("first");
    let mut t = s.clone();
    t.created_at = utc_seconds(1_794_000_600);
    t.results = vec![entry(Check::Message, 'a', Outcome::Ok)];
    t.sign(&key(1));
    let a = flown6_hub::submit(&mut db, t.to_pretty().as_bytes()).expect("second");
    assert!(a.replaced);
    let old = flown6_hub::superseded(&db, &s.id).expect("history");
    assert_eq!(old.len(), 1);
    assert_eq!(old[0].created_at, s.created_at);
    assert_eq!(old[0].raw, s.to_pretty());
    // The kept original still verifies.
    assert!(Submission::parse_verified(old[0].raw.as_bytes()).is_ok());
}

#[tokio::test]
async fn tampered_and_unknown_fields_rejected() {
    let r = app();
    let mut s = signed(1, "lab-01", vec![entry(Check::Message, 'a', Outcome::Ok)]);
    s.results[0].outcome = Outcome::NotCheckable; // changed after signing
    let (st, v, _) = post(&r, &s).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(v["code"], "validation_error");
    assert!(v["error"].as_str().is_some_and(|e| !e.is_empty()));

    let s = signed(1, "lab-01", vec![entry(Check::Message, 'a', Outcome::Ok)]);
    let mut j = serde_json::to_value(&s).expect("json");
    j["results"][0]["chat_name"] = Value::String("Familie".into());
    let (st, v, _) = call(
        &r,
        "POST",
        "/api/v1/submissions",
        j.to_string().into_bytes(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(v["code"], "validation_error");

    let (st, v, _) = call(&r, "POST", "/api/v1/submissions", b"not json".to_vec()).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(v["code"], "validation_error");

    let big = vec![b' '; 256 * 1024 + 1];
    let (st, v, _) = call(&r, "POST", "/api/v1/submissions", big).await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(v["code"], "payload_too_large");
}

#[tokio::test]
async fn alias_collision_and_identity_update() {
    let r = app();
    let a = signed(1, "lab-01", vec![entry(Check::Message, 'a', Outcome::Ok)]);
    assert_eq!(post(&r, &a).await.0, StatusCode::CREATED);
    let b = signed(2, "lab-01", vec![entry(Check::Message, 'a', Outcome::Ok)]);
    let (st, v, _) = post(&r, &b).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(v["code"], "alias_taken");
    // The same key may change alias and identity.
    let c = signed(
        1,
        "lab-01-neu",
        vec![entry(Check::Record, 'b', Outcome::Ok)],
    );
    let (st, v, _) = post(&r, &c).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    assert_eq!(v["reviewer"]["alias"], "lab-01-neu");
    // The old alias is now free.
    let d = signed(2, "lab-01", vec![entry(Check::Message, 'a', Outcome::Ok)]);
    assert_eq!(post(&r, &d).await.0, StatusCode::CREATED);
}

#[tokio::test]
async fn revoked_key_is_rejected_and_not_counted() {
    let path = tempfile::tempdir().expect("tmp");
    let db = path.path().join("hub.db");
    let r = flown6_hub::web::router(flown6_hub::open(&db).expect("db"));
    let s = signed(3, "lab-03", vec![entry(Check::Message, 'a', Outcome::Ok)]);
    assert_eq!(post(&r, &s).await.0, StatusCode::CREATED);
    let admin = flown6_hub::open(&db).expect("db");
    assert_eq!(
        flown6_hub::set_status(&admin, "lab-03", flown6_hub::Status::Revoked)
            .expect("set")
            .as_deref(),
        Some("lab-03")
    );
    assert!(
        flown6_hub::set_status(&admin, "unknown-node", flown6_hub::Status::Revoked)
            .expect("set")
            .is_none()
    );
    let t = signed(3, "lab-03", vec![entry(Check::Message, 'a', Outcome::Ok)]);
    let (st, v, _) = post(&r, &t).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(v["code"], "revoked");
    let (_, cov, _) = call(&r, "GET", "/api/v1/coverage", vec![]).await;
    assert_eq!(cov["entries"].as_array().map(Vec::len), Some(0));
}

#[tokio::test]
async fn coverage_counts_confirmed_and_pending() {
    let tmp = tempfile::tempdir().expect("tmp");
    let db = tmp.path().join("hub.db");
    let r = flown6_hub::web::router(flown6_hub::open(&db).expect("db"));
    // Reviewer 1 twice (counts once), reviewer 2 once, reviewer 3 gets revoked.
    for s in [
        signed(1, "lab-01", vec![entry(Check::Message, 'a', Outcome::Ok)]),
        signed(
            1,
            "lab-01",
            vec![
                entry(Check::Message, 'a', Outcome::Deviation),
                entry(Check::ThreadPresent, 'a', Outcome::NotCheckable),
                missing("Threema"),
            ],
        ),
        signed(2, "lab-02", vec![entry(Check::Message, 'a', Outcome::Ok)]),
        signed(3, "lab-03", vec![entry(Check::Message, 'a', Outcome::Ok)]),
        signed(4, "lab-04", vec![entry(Check::Record, 'b', Outcome::Ok)]),
    ] {
        assert_eq!(post(&r, &s).await.0, StatusCode::CREATED);
    }
    let admin = flown6_hub::open(&db).expect("db");
    flown6_hub::set_status(&admin, "lab-01", flown6_hub::Status::Confirmed).expect("set");
    flown6_hub::set_status(&admin, "lab-03", flown6_hub::Status::Revoked).expect("set");

    let (st, cov, _) = call(&r, "GET", "/api/v1/coverage", vec![]).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(cov["format"], "flown6-coverage/1");
    let c = flown6_case::verification::Coverage::parse(cov.to_string().as_bytes()).expect("parse");
    assert_eq!(c.entries.len(), 2);
    let a = c
        .entries
        .iter()
        .find(|e| e.description_sha256 == "a".repeat(64))
        .expect("a");
    assert_eq!(a.description_id, "ios/net.example.chat/messages");
    assert_eq!((a.platform.as_str(), a.os_major.as_str()), ("ios", "18"));
    assert_eq!(a.variant, None);
    assert_eq!(a.reviewers, 1);
    assert_eq!(a.pending_reviewers, 1);
    assert_eq!((a.checks, a.ok, a.deviations), (4, 2, 1));
    assert!(a.last_at.is_some());
    let b = c
        .entries
        .iter()
        .find(|e| e.description_sha256 == "b".repeat(64))
        .expect("b");
    assert_eq!((b.reviewers, b.pending_reviewers, b.checks), (0, 1, 1));
}

#[tokio::test]
async fn stats_never_contain_identity() {
    let tmp = tempfile::tempdir().expect("tmp");
    let db = tmp.path().join("hub.db");
    let r = flown6_hub::web::router(flown6_hub::open(&db).expect("db"));
    let subs = [
        signed(
            1,
            "lab-01",
            vec![entry(Check::Message, 'a', Outcome::Ok), missing("Threema")],
        ),
        signed(
            2,
            "lab-02",
            vec![entry(Check::Message, 'a', Outcome::Ok), missing("threema ")],
        ),
        signed(5, "lab-05", vec![missing("Signal")]),
    ];
    for s in &subs {
        assert_eq!(post(&r, s).await.0, StatusCode::CREATED);
    }
    let admin = flown6_hub::open(&db).expect("db");
    flown6_hub::set_status(&admin, "lab-01", flown6_hub::Status::Confirmed).expect("set");
    let (st, v, text) = call(&r, "GET", "/api/v1/stats", vec![]).await;
    assert_eq!(st, StatusCode::OK);
    for s in &subs {
        assert!(!text.contains(&s.reviewer.identity.name), "Name in {text}");
        assert!(!text.contains(&s.reviewer.public_key), "key in {text}");
    }
    assert!(!text.contains("Labor Geheim"));
    assert!(!text.contains("kontakt@example.org"));
    // Pending aliases do not appear.
    assert!(!text.contains("lab-02"));
    let d = &v["descriptions"][0];
    assert_eq!(d["description_id"], "ios/net.example.chat/messages");
    assert_eq!(d["aliases"], serde_json::json!(["lab-01"]));
    assert_eq!(d["reviewers"], 1);
    assert_eq!(d["pending_reviewers"], 1);
    assert_eq!(v["missing_apps"][0]["app_name"], "Threema");
    assert_eq!(v["missing_apps"][0]["reviewers"], 2);
    assert_eq!(v["missing_apps"][1]["app_name"], "Signal");
    assert_eq!(v["totals"]["submissions"], 3);
}

#[tokio::test]
async fn website_and_unknown_routes() {
    let r = app();
    let (st, _, html) = call(&r, "GET", "/", vec![]).await;
    assert_eq!(st, StatusCode::OK);
    assert!(html.contains("lang=\"en\""));
    assert!(html.contains("/api/v1/submissions"));
    // No external resources.
    assert!(!html.contains("http://") && !html.contains("https://"));
    let (st, v, _) = call(&r, "GET", "/nichts", vec![]).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(v["code"], "not_found");
}

/// The public overviews come from a cache; it is valid only as long as the database does not
/// change – neither through a submission nor through the operator (other connection).
#[tokio::test]
async fn cached_overviews_follow_every_change() {
    let tmp = tempfile::tempdir().expect("tmp");
    let db = tmp.path().join("hub.db");
    let r = flown6_hub::web::router(flown6_hub::open(&db).expect("db"));
    let reviewers = |v: &Value| {
        (
            v["entries"][0]["reviewers"].as_u64(),
            v["entries"][0]["pending_reviewers"].as_u64(),
        )
    };
    let s = signed(1, "lab-01", vec![entry(Check::Message, 'a', Outcome::Ok)]);
    assert_eq!(post(&r, &s).await.0, StatusCode::CREATED);
    let (_, first, text1) = call(&r, "GET", "/api/v1/coverage", vec![]).await;
    assert_eq!(reviewers(&first), (Some(0), Some(1)));
    // Unchanged: the same response, byte for byte.
    let (_, _, text2) = call(&r, "GET", "/api/v1/coverage", vec![]).await;
    assert_eq!(text1, text2);
    // The operator confirms the reviewer over another connection.
    let admin = flown6_hub::open(&db).expect("db");
    flown6_hub::set_status(&admin, "lab-01", flown6_hub::Status::Confirmed).expect("set");
    let (_, cov, _) = call(&r, "GET", "/api/v1/coverage", vec![]).await;
    assert_eq!(reviewers(&cov), (Some(1), Some(0)));
    let (_, st, _) = call(&r, "GET", "/api/v1/stats", vec![]).await;
    assert_eq!(st["totals"]["submissions"], 1);
    // A new submission over the same connection.
    let s = signed(2, "lab-02", vec![entry(Check::Message, 'a', Outcome::Ok)]);
    assert_eq!(post(&r, &s).await.0, StatusCode::CREATED);
    let (_, cov, _) = call(&r, "GET", "/api/v1/coverage", vec![]).await;
    assert_eq!(reviewers(&cov), (Some(1), Some(1)));
    let (_, st, _) = call(&r, "GET", "/api/v1/stats", vec![]).await;
    assert_eq!(st["totals"]["submissions"], 2);
}

/// Abuse limits (ADR 0024 addendum 2026-11-17): per-address rate limits, quota of unconfirmed
/// submissions per address, total cap of unconfirmed submissions, body limit.
#[tokio::test]
async fn rate_limits_and_pending_quotas() {
    use flown6_hub::web::{Config, router_with};
    let ok = |n: u8| {
        signed(
            n,
            &format!("lab-{n:02}"),
            vec![entry(Check::Message, 'a', Outcome::Ok)],
        )
    };

    // Submissions per minute.
    let r = router_with(
        flown6_hub::open_in_memory().expect("db"),
        Config {
            submissions_per_minute: 2,
            ..Config::default()
        },
    );
    assert_eq!(post(&r, &ok(1)).await.0, StatusCode::CREATED);
    assert_eq!(post(&r, &ok(2)).await.0, StatusCode::CREATED);
    let (st, v, _) = post(&r, &ok(3)).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS, "{v}");
    assert_eq!(v["code"], "rate_limited");
    // Reading is limited separately.
    assert_eq!(
        call(&r, "GET", "/api/v1/stats", vec![]).await.0,
        StatusCode::OK
    );

    // New submissions of unconfirmed reviewers per address; confirmed reviewers are not limited.
    let tmp = tempfile::tempdir().expect("tmp");
    let db = tmp.path().join("hub.db");
    let r = router_with(
        flown6_hub::open(&db).expect("db"),
        Config {
            pending_per_day: 1,
            ..Config::default()
        },
    );
    let first = ok(1);
    assert_eq!(post(&r, &first).await.0, StatusCode::CREATED);
    let (st, v, _) = post(&r, &ok(2)).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS, "{v}");
    // An unchanged resubmission is still answered.
    assert_eq!(post(&r, &first).await.0, StatusCode::OK);
    let admin = flown6_hub::open(&db).expect("db");
    flown6_hub::set_status(&admin, "lab-01", flown6_hub::Status::Confirmed).expect("set");
    assert_eq!(post(&r, &ok(1)).await.0, StatusCode::CREATED);

    // Total cap of stored unconfirmed submissions.
    let r = router_with(
        flown6_hub::open_in_memory().expect("db"),
        Config {
            max_pending_total: 1,
            ..Config::default()
        },
    );
    assert_eq!(post(&r, &ok(1)).await.0, StatusCode::CREATED);
    assert_eq!(post(&r, &ok(2)).await.0, StatusCode::TOO_MANY_REQUESTS);

    // Requests per minute (all routes).
    let r = router_with(
        flown6_hub::open_in_memory().expect("db"),
        Config {
            requests_per_minute: 2,
            ..Config::default()
        },
    );
    assert_eq!(call(&r, "GET", "/", vec![]).await.0, StatusCode::OK);
    assert_eq!(call(&r, "GET", "/", vec![]).await.0, StatusCode::OK);
    assert_eq!(
        call(&r, "GET", "/api/v1/coverage", vec![]).await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
}

/// Confirmed reviewers are not locked out when their address is over the limits (shared NAT,
/// another sender's flood); unconfirmed ones are.
#[tokio::test]
async fn confirmed_reviewers_pass_the_address_limits() {
    use flown6_hub::web::{Config, router_with};
    let sub = |n: u8, sha: char| {
        signed(
            n,
            &format!("lab-{n:02}"),
            vec![entry(Check::Message, sha, Outcome::Ok)],
        )
    };
    let tmp = tempfile::tempdir().expect("tmp");
    let db = tmp.path().join("hub.db");
    let r = router_with(
        flown6_hub::open(&db).expect("db"),
        Config {
            requests_per_minute: 3,
            submissions_per_minute: 1,
            ..Config::default()
        },
    );
    assert_eq!(post(&r, &sub(1, 'a')).await.0, StatusCode::CREATED);
    let (st, v, _) = post(&r, &sub(2, 'a')).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS, "{v}");
    assert_eq!(v["code"], "rate_limited");
    let admin = flown6_hub::open(&db).expect("db");
    flown6_hub::set_status(&admin, "lab-01", flown6_hub::Status::Confirmed).expect("set");
    // Over the submissions limit, then also over the requests limit.
    for sha in ['b', 'c', 'd'] {
        let (st, v, _) = post(&r, &sub(1, sha)).await;
        assert!(st.is_success(), "{st} {v}");
    }
    assert_eq!(
        post(&r, &sub(2, 'e')).await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
    // Other routes stay limited.
    assert_eq!(
        call(&r, "GET", "/api/v1/stats", vec![]).await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn oversized_submissions_are_refused() {
    let r = app();
    let max = flown6_case::verification::format::MAX_SUBMISSION_BYTES;
    let (st, v, _) = call(&r, "POST", "/api/v1/submissions", vec![b' '; max + 1]).await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE, "{v}");
    // Declared too large: refused before the body is read.
    let req = Request::builder()
        .method("POST")
        .uri("/api/v1/submissions")
        .header("content-length", (max + 1).to_string())
        .body(Body::empty())
        .expect("request");
    let resp = r.clone().oneshot(req).await.expect("response");
    assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
}
