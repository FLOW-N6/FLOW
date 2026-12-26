//! Browser access to the cases of a case node (ADR 0079): sign-in, list of cases, FLOW Explore
//! under `/c/<handle>/`, and everything else of the machine staying out of reach.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use flown6_view::launcher::Hub;
use flown6_view::{App, ViewOptions};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tower::ServiceExt;

const PASSWORD: &str = "a long enough password";

fn repo() -> PathBuf {
    flown6_case::store::canonical_path(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
}

fn hub(config: &Path) -> Arc<Hub> {
    Hub::new(ViewOptions {
        app: App::Flow,
        catalog: Some(repo().join("catalog")),
        config_dir: Some(config.to_path_buf()),
        author: Some("local".into()),
        no_open: true,
        ..Default::default()
    })
    .unwrap()
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

struct Answer {
    status: StatusCode,
    cookie: Option<String>,
    body: Value,
}

async fn send(r: &axum::Router, req: Request<Body>) -> Answer {
    let resp = r.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let cookie = resp
        .headers()
        .get(header::SET_COOKIE)
        .map(|v| v.to_str().unwrap().to_string());
    let b = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    Answer {
        status,
        cookie,
        body: serde_json::from_slice(&b).unwrap_or(Value::Null),
    }
}

async fn get(r: &axum::Router, uri: &str, session: Option<&str>) -> Answer {
    let mut req = Request::get(uri);
    if let Some(s) = session {
        req = req.header(header::COOKIE, s);
    }
    send(r, req.body(Body::empty()).unwrap()).await
}

async fn post(r: &axum::Router, uri: &str, body: Value, session: Option<&str>) -> Answer {
    let mut req = Request::post(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::HOST, "flow.example:7347")
        .header(header::ORIGIN, "https://flow.example:7347");
    if let Some(s) = session {
        req = req.header(header::COOKIE, s);
    }
    send(r, req.body(Body::from(body.to_string())).unwrap()).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sign_in_cases_and_what_stays_out_of_reach() {
    let tmp = tempfile::tempdir().unwrap();
    let a = support::demo::build(&tmp.path().join("a").join("case.db"));
    let b = support::demo::build(&tmp.path().join("b").join("case.db"));
    let h = hub(&tmp.path().join("cfg"));
    let local = flown6_view::hub_router(h.clone());
    let browser = flown6_view::net::browser::router(h.clone());

    // Not set up: nobody gets anything but the page itself.
    let r = get(&browser, "/api/launcher/status", None).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(r.body["code"], "login");
    let r = post(
        &browser,
        "/api/auth/login",
        json!({ "user": "admin", "password": PASSWORD }),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    // ---- Set up on the machine itself: network mode, case node, browser access.
    let r = post(
        &local,
        "/api/net/config",
        json!({ "enabled": true, "name": "Case server", "serve": true, "port": free_port(), "roles": ["case"] }),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = post(
        &local,
        "/api/net/browser",
        json!({ "enabled": true, "port": free_port() }),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "nobody could sign in");
    let r = post(
        &local,
        "/api/net/browser",
        json!({ "admin": { "name": "admin", "password": "short" } }),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    let r = post(
        &local,
        "/api/net/browser",
        json!({
            "enabled": true,
            "port": free_port(),
            "admin": { "name": "Admin", "password": PASSWORD },
            "grants": [
                { "case": a.case, "principals": ["user:alice", "group:Forensics"] },
                { "case": b.case, "principals": [] },
            ],
        }),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["server"]["running"], true, "{}", r.body);
    assert_eq!(r.body["cases"].as_array().unwrap().len(), 2);
    let text = r.body.to_string();
    assert!(
        !text.contains("pbkdf2"),
        "the hash stays on the machine: {text}"
    );
    let stored = std::fs::read_to_string(tmp.path().join("cfg/net/browser.json")).unwrap();
    assert!(stored.contains("pbkdf2-sha256$") && !stored.contains(PASSWORD));

    // The test sign-in of the settings page tells who somebody is and what they would see.
    let r = post(
        &local,
        "/api/net/browser/test",
        json!({ "user": "admin", "password": PASSWORD }),
        None,
    )
    .await;
    assert_eq!(r.body["ok"], true, "{}", r.body);
    assert_eq!(r.body["cases"].as_array().unwrap().len(), 2);

    // ---- At the browser
    let r = post(
        &browser,
        "/api/auth/login",
        json!({ "user": "admin", "password": "wrong" }),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(r.body["code"], "login_failed");
    assert!(r.cookie.is_none());
    let r = post(
        &browser,
        "/api/auth/login",
        json!({ "user": "ADMIN", "password": PASSWORD }),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["user"]["admin"], true);
    let set = r.cookie.unwrap();
    for attr in ["HttpOnly", "Secure", "SameSite=Strict", "Path=/"] {
        assert!(set.contains(attr), "{set}");
    }
    // `__Host-` prefix: only valid with Secure, Path=/ and without Domain.
    assert!(set.starts_with("__Host-flow_session="), "{set}");
    assert!(!set.to_ascii_lowercase().contains("domain="), "{set}");
    let session = set.split(';').next().unwrap().to_string();
    let s = Some(session.as_str());

    // Sign-ins are throttled per (address, sign-in name): one person's typos lock out only that
    // name, not everyone behind the same proxy.
    for _ in 0..=flown6_net::pairing::FREE_WRONG {
        let r = post(
            &browser,
            "/api/auth/login",
            json!({ "user": "Somebody", "password": "wrong" }),
            None,
        )
        .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.body);
    }
    let r = post(
        &browser,
        "/api/auth/login",
        json!({ "user": "somebody", "password": "wrong" }),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "{}", r.body);
    assert_eq!(r.body["code"], "rate_limited");
    let r = post(
        &browser,
        "/api/auth/login",
        json!({ "user": "admin", "password": PASSWORD }),
        None,
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "another name signs in: {}",
        r.body
    );

    let r = get(&browser, "/api/launcher/status", s).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body["app"], "server");
    assert_eq!(r.body["server"]["user"]["login"], "admin");
    // The old cookie name is no longer accepted (sign in once more).
    let old = session.replacen("__Host-flow_session=", "flow_session=", 1);
    let r = get(&browser, "/api/cases", Some(old.as_str())).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    // Direct case links work before `/api/cases` is ever called (e.g. an open tab after a restart).
    let direct = flown6_view::cases::handle_of(&a.case);
    let r = get(&browser, &format!("/c/{direct}/api/meta"), s).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    let r = get(&browser, "/api/cases", s).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let cases = r.body["cases"].as_array().unwrap().clone();
    assert_eq!(cases.len(), 2);
    assert!(
        !r.body.to_string().contains(tmp.path().to_str().unwrap()),
        "no paths"
    );
    let handle = cases[0]["handle"].as_str().unwrap().to_string();
    let pre = format!("/c/{handle}");

    // FLOW Explore for the case: page, status, data.
    let page = browser
        .clone()
        .oneshot(Request::get(format!("{pre}/")).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    assert_eq!(
        page.headers()[header::STRICT_TRANSPORT_SECURITY],
        "max-age=31536000"
    );
    let r = get(&browser, &format!("{pre}/api/launcher/status"), s).await;
    assert_eq!(r.body["app"], "viewer");
    assert_eq!(r.body["open"]["handle"], handle.as_str());
    let r = get(&browser, &format!("{pre}/api/meta"), s).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["author"], "admin", "{}", r.body);
    // Routes of the case with their own path parameter work behind `/c/<handle>/`.
    let r = get(&browser, &format!("{pre}/api/artifacts/1"), s).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["id"], 1, "{}", r.body);
    // Percent-encoded control characters in a handle are rejected cleanly (no redirect panic).
    let bad = browser
        .clone()
        .oneshot(
            Request::get("/c/foo%0d%0aSet-Cookie:x=1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::NOT_FOUND);

    // What is tagged carries the name of the person who signed in.
    let r = post(
        &browser,
        &format!("{pre}/api/tags"),
        json!({ "name": "Relevant", "color": "#cc0000" }),
        s,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = get(&browser, &format!("{pre}/api/activity"), s).await;
    assert!(r.body.to_string().contains("\"admin\""), "{}", r.body);

    // Personal settings live on the server, per person.
    let r = post(
        &browser,
        &format!("{pre}/api/launcher/settings"),
        json!({ "lang": "de" }),
        s,
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r = get(&browser, "/api/launcher/status", s).await;
    assert_eq!(r.body["settings"]["lang"], "de");
    assert!(
        tmp.path()
            .join("cfg/net/users/admin.settings.json")
            .is_file()
    );

    // ---- Out of reach
    for uri in [
        format!("{pre}/api/meta"),
        format!("{pre}/media/00"),
        "/api/cases".to_string(),
    ] {
        let r = get(&browser, &uri, None).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{uri}");
        let r = get(&browser, &uri, Some("__Host-flow_session=0000")).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{uri}");
    }
    for uri in [
        format!("{pre}/api/launcher/fs?path=/"),
        format!("{pre}/api/net/browser"),
        format!("{pre}/api/net/config"),
        format!("{pre}/api/ai/config"),
        "/api/launcher/fs?path=/".to_string(),
        "/api/net/browser".to_string(),
        "/api/net/config".to_string(),
        "/api/meta".to_string(),
        "/c/0000000000000000/api/meta".to_string(),
    ] {
        let r = get(&browser, &uri, s).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{uri}: {}", r.body);
    }
    // A file of the server cannot be named.
    let r = post(
        &browser,
        &format!("{pre}/api/lists"),
        json!({ "name": "L", "kind": "hash", "path": "/etc/passwd" }),
        s,
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    // Another web page cannot act with the session.
    let foreign = Request::post(format!("{pre}/api/tags"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::HOST, "flow.example:7347")
        .header(header::ORIGIN, "https://evil.example")
        .header(header::COOKIE, &session)
        .body(Body::from(
            json!({ "name": "X", "color": "#000000" }).to_string(),
        ))
        .unwrap();
    assert_eq!(send(&browser, foreign).await.status, StatusCode::FORBIDDEN);

    // ---- Signing out and switching off end the access.
    let r = post(&browser, "/api/auth/logout", json!({}), s).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r = get(&browser, &format!("{pre}/api/meta"), s).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    let r = post(
        &browser,
        "/api/auth/login",
        json!({ "user": "admin", "password": PASSWORD }),
        None,
    )
    .await;
    let session = r.cookie.unwrap().split(';').next().unwrap().to_string();
    let r = get(&browser, "/api/cases", Some(&session)).await;
    assert_eq!(r.status, StatusCode::OK);

    // A new password of the administrator ends the sessions signed in with the old one.
    const NEW_PASSWORD: &str = "another long enough password";
    let r = post(
        &local,
        "/api/net/browser",
        json!({ "admin": { "name": "Admin", "password": NEW_PASSWORD } }),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = get(&browser, "/api/cases", Some(&session)).await;
    assert_eq!(
        r.status,
        StatusCode::UNAUTHORIZED,
        "old password, old session"
    );
    let r = post(
        &browser,
        "/api/auth/login",
        json!({ "user": "admin", "password": NEW_PASSWORD }),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let session = r.cookie.unwrap().split(';').next().unwrap().to_string();
    let r = get(&browser, "/api/cases", Some(&session)).await;
    assert_eq!(r.status, StatusCode::OK);
    let r = post(
        &local,
        "/api/net/browser",
        json!({ "enabled": false }),
        None,
    )
    .await;
    assert_eq!(r.body["server"]["running"], false, "{}", r.body);
    let r = get(&browser, "/api/cases", Some(&session)).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

/// A person who may only view a case: refused changes are in the audit log, repeats as one entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repeated_refusals_are_summed_up() {
    use sha2::Digest;
    let tmp = tempfile::tempdir().unwrap();
    let a = support::demo::build(&tmp.path().join("a").join("case.db"));
    let net = tmp.path().join("cfg/net");
    let h = hub(&tmp.path().join("cfg"));
    let local = flown6_view::hub_router(h.clone());
    let browser = flown6_view::net::browser::router(h.clone());
    let r = post(
        &local,
        "/api/net/config",
        json!({ "enabled": true, "name": "Case server", "serve": true, "port": free_port(), "roles": ["case"] }),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    // Directory accounts without a directory: their sessions as a previous run left them.
    let (alice, bob) = ("a1".repeat(32), "b0".repeat(32));
    let mut sessions = json!({});
    for (token, login) in [(&alice, "alice"), (&bob, "bob")] {
        let key = flown6_catalog::hex(&sha2::Sha256::digest(token.as_bytes()));
        sessions[key] = json!({
            "person": { "login": login, "name": login, "dn": "", "groups": [] },
            "localAdmin": false,
            "expires": 32_503_680_000u64,
        });
    }
    std::fs::write(net.join("browser-sessions.json"), sessions.to_string()).unwrap();
    let r = post(
        &local,
        "/api/net/browser",
        json!({
            "enabled": true,
            "port": free_port(),
            "ldap": {
                "url": "ldaps://127.0.0.1:1",
                "userBind": "uid={user},dc=example,dc=org",
                "baseDn": "dc=example,dc=org",
            },
            "grants": [{ "case": a.case, "principals": [], "readers": ["user:alice", "user:bob"] }],
        }),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let pre = format!("/c/{}", flown6_view::cases::handle_of(&a.case));
    let refused = || -> Vec<Value> {
        let text = std::fs::read_to_string(net.join("browser-audit.jsonl")).unwrap();
        flown6_view::net::browser::verify_audit_file(&text, String::new()).expect("chain");
        text.lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .filter(|v| v["event"] == "change refused (view only)")
            .collect()
    };
    let change = |who: &str, uri: &str| {
        let (browser, uri) = (browser.clone(), format!("{pre}/{uri}"));
        let cookie = format!("__Host-flow_session={who}");
        async move {
            let r = post(&browser, &uri, json!({ "name": "x" }), Some(&cookie)).await;
            assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
            assert_eq!(r.body["code"], "read_only");
        }
    };
    for _ in 0..20 {
        change(&alice, "api/tags").await;
    }
    change(&alice, "api/notes").await;
    for _ in 0..3 {
        change(&bob, "api/tags").await;
    }
    let l = refused();
    assert_eq!(l.len(), 3, "the first of each kind, at once: {l:?}");
    assert_eq!(l[0]["user"], "alice");
    assert_eq!(l[0]["request"], "POST api/tags");
    assert_eq!(l[0]["repeats"], Value::Null);
    let before = l.clone();

    // Alice signs out: her repeats are one entry, before the sign-out.
    let r = post(
        &browser,
        "/api/auth/logout",
        json!({}),
        Some(&format!("__Host-flow_session={alice}")),
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let l = refused();
    assert_eq!(l[..3], before[..], "written entries stay as they are");
    assert_eq!(l.len(), 4, "{l:?}");
    assert_eq!(l[3]["user"], "alice");
    assert_eq!(l[3]["repeats"], 19);
    assert!(l[3]["first"].as_str().unwrap() <= l[3]["last"].as_str().unwrap());

    // The program ends: Bob's as well.
    flown6_view::finish_logs();
    let l = refused();
    assert_eq!(l.len(), 5, "{l:?}");
    assert_eq!(
        (l[4]["user"].as_str(), l[4]["repeats"].as_u64()),
        (Some("bob"), Some(2))
    );
    flown6_view::finish_logs();
    assert_eq!(refused().len(), 5);
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

/// Directory changes reach people who are signed in (ADR 0079 addendum 2026-11-27): the directory
/// is asked again at most every ten minutes per session, before a case opens after that time and
/// otherwise beside the request; a lost group or a removed account ends the session, an
/// unreachable directory does not. Device verification's reviewer identity is for administrators.
/// Needs the test directory server of `tools/ldap-testserver-setup.sh` (as `ldap_live` in
/// flown6-net): `FLOWN6_TEST_LDAPS` and `FLOWN6_TEST_LDAP_CA`; without them the test does nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn directory_changes_reach_signed_in_people() {
    let (Some(url), Some(ca)) = (env("FLOWN6_TEST_LDAPS"), env("FLOWN6_TEST_LDAP_CA")) else {
        eprintln!("skipped: no test directory server");
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let a = support::demo::build(&tmp.path().join("a").join("case.db"));
    let h = hub(&tmp.path().join("cfg"));
    let local = flown6_view::hub_router(h.clone());
    let browser = flown6_view::net::browser::router(h.clone());
    let r = post(
        &local,
        "/api/net/config",
        json!({ "enabled": true, "name": "Case server", "serve": true, "port": free_port(), "roles": ["case"] }),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let ldap = |patch: Value| {
        let mut l = json!({
            "url": url,
            "caFile": ca,
            "bindDn": "cn=admin,dc=example,dc=org",
            "bindPassword": "adminpw",
            "baseDn": "dc=example,dc=org",
            "userFilter": "(uid={user})",
            "groupFilter": "(member={dn})",
        });
        for (k, v) in patch.as_object().unwrap() {
            if v.is_null() {
                l.as_object_mut().unwrap().remove(k);
            } else {
                l[k] = v.clone();
            }
        }
        json!({ "ldap": l })
    };
    let set = |patch: Value| {
        let local = local.clone();
        async move {
            let r = post(&local, "/api/net/browser", patch, None).await;
            assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        }
    };
    set(json!({
        "enabled": true,
        "port": free_port(),
        "ldap": ldap(json!({}))["ldap"],
        "grants": [{ "case": a.case, "principals": ["group:Forensics"] }],
    }))
    .await;
    let sign_in = || {
        let browser = browser.clone();
        async move {
            let r = post(
                &browser,
                "/api/auth/login",
                json!({ "user": "alice", "password": "alice-secret" }),
                None,
            )
            .await;
            assert_eq!(r.status, StatusCode::OK, "{}", r.body);
            r.cookie.unwrap().split(';').next().unwrap().to_string()
        }
    };
    let age = || flown6_view::net::browser::age_directory_checks(&h, 11 * 60);

    let session = sign_in().await;
    let s = Some(session.as_str());
    let r = get(&browser, "/api/cases", s).await;
    let handle = r.body["cases"][0]["handle"].as_str().unwrap().to_string();
    let open = format!("/c/{handle}/api/launcher/status");
    let r = get(&browser, &open, s).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // Device verification: the reviewer identity, its key and the sync belong to the node; a
    // person who may work on the case still cannot change them.
    for rest in ["reviewer", "sync"] {
        let r = post(
            &browser,
            &format!("/c/{handle}/api/verification/{rest}"),
            json!({ "alias": "alice-was-here", "name": "Alice Override" }),
            s,
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{rest}: {}", r.body);
        assert_eq!(r.body["code"], "admin_only");
    }

    // Alice loses the group the case is shared with. Within the interval nothing is asked.
    set(ldap(
        json!({ "groupFilter": "(&(member={dn})(cn=Case 17*))" }),
    ))
    .await;
    let r = get(&browser, &open, s).await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "asked again only after the interval"
    );
    // After it, opening the case asks the directory first: the session ends.
    age();
    let r = get(&browser, &open, s).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.body);
    let r = get(&browser, "/api/cases", s).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let audit = std::fs::read_to_string(tmp.path().join("cfg/net/browser-audit.jsonl")).unwrap();
    assert!(audit.contains("session ended (group removed)"), "{audit}");

    // The account is gone: other requests are answered at once and the look-up runs beside them;
    // the session is gone right after.
    set(ldap(json!({}))).await;
    let session = sign_in().await;
    let s = Some(session.as_str());
    set(ldap(
        json!({ "userFilter": "(&(uid={user})(description=no such entry))" }),
    ))
    .await;
    age();
    let r = get(&browser, &format!("/c/{handle}/api/meta"), s).await;
    assert_eq!(r.status, StatusCode::OK, "not held up by the directory");
    let mut ended = false;
    for _ in 0..200 {
        if get(&browser, "/api/cases", s).await.status == StatusCode::UNAUTHORIZED {
            ended = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(ended, "the session of a removed account ends");
    let audit = std::fs::read_to_string(tmp.path().join("cfg/net/browser-audit.jsonl")).unwrap();
    assert!(
        audit.contains("session ended (account removed or disabled)"),
        "{audit}"
    );

    // The directory cannot be reached: the session stays (asked again a minute later).
    set(ldap(json!({}))).await;
    let session = sign_in().await;
    let s = Some(session.as_str());
    set(ldap(json!({ "url": "ldaps://127.0.0.1:1" }))).await;
    age();
    let r = get(&browser, &open, s).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = get(&browser, &open, s).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // Without a service account (sign-in name pattern only) the directory cannot be asked after
    // the sign-in: the session lasts its hours.
    set(ldap(json!({}))).await;
    set(ldap(json!({
        "userBind": "uid={user},ou=people,dc=example,dc=org",
        "bindDn": null,
        "bindPassword": null,
    })))
    .await;
    let session = sign_in().await;
    let s = Some(session.as_str());
    set(ldap(json!({
        "userBind": "uid={user},ou=people,dc=example,dc=org",
        "bindDn": null,
        "bindPassword": null,
        "groupFilter": "(&(member={dn})(cn=Case 17*))",
    })))
    .await;
    age();
    let r = get(&browser, &open, s).await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "kept, with the groups of the sign-in: {}",
        r.body
    );
}

/// Without the setting nothing listens and nothing is created.
#[tokio::test]
async fn browser_access_is_off_by_default() {
    let tmp = tempfile::tempdir().unwrap();
    let h = hub(&tmp.path().join("cfg"));
    let local = flown6_view::hub_router(h);
    let r = get(&local, "/api/net/browser", None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body["config"]["enabled"], false);
    assert_eq!(r.body["active"], false);
    assert_eq!(r.body["server"]["running"], false);
    assert!(!tmp.path().join("cfg/net/browser.json").exists());
    assert!(!tmp.path().join("cfg/net/identity.json").exists());
}

/// Many people opening the same case at the same moment (all open tabs after a restart of the
/// server) open it once and share that state; a case nobody uses is closed again, and opens on
/// the next request.
#[test]
fn concurrent_first_opens_share_one_state_and_idle_cases_close() {
    use flown6_view::cases::OpenCases;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let tmp = tempfile::tempdir().unwrap();
    let case = tmp.path().join("a").join("case.db");
    support::demo::build(&case);
    let cases = Arc::new(OpenCases::default());
    let handle = cases.register(&case);
    let opened = Arc::new(AtomicUsize::new(0));
    let open = {
        let opened = opened.clone();
        move |p: PathBuf| {
            opened.fetch_add(1, Ordering::SeqCst);
            // Slow enough that everyone arrives while the first is still opening.
            std::thread::sleep(std::time::Duration::from_millis(300));
            let opts = ViewOptions {
                app: App::Viewer,
                case: p,
                catalog: Some(repo().join("catalog")),
                no_open: true,
                ..Default::default()
            };
            flown6_view::state::AppState::open_shared(&opts)
                .map_err(|e| flown6_view::api::ApiError::bad(&e.to_string()))
        }
    };
    let threads: Vec<_> = (0..12)
        .map(|_| {
            let (cases, handle, open) = (cases.clone(), handle.clone(), open.clone());
            std::thread::spawn(move || cases.router(&handle, open).is_ok())
        })
        .collect();
    for t in threads {
        assert!(t.join().unwrap());
    }
    assert_eq!(opened.load(Ordering::SeqCst), 1, "opened once for everyone");
    let first = cases.state(&handle).unwrap();

    assert_eq!(cases.close_idle(std::time::Duration::from_secs(3600)), 0);
    assert_eq!(cases.close_idle(std::time::Duration::ZERO), 1);
    assert!(cases.state(&handle).is_none(), "closed");
    assert!(cases.router(&handle, open).is_ok(), "opens again on use");
    assert_eq!(opened.load(Ordering::SeqCst), 2);
    assert!(!Arc::ptr_eq(&first, &cases.state(&handle).unwrap()));
}

// ------------------------------------------------------------------ HTTP/2 over TLS

/// TLS client that accepts the node's self-signed certificate and offers exactly `alpn`.
async fn tls_connect(
    addr: std::net::SocketAddr,
    alpn: &[&[u8]],
) -> tokio_rustls::client::TlsStream<tokio::net::TcpStream> {
    let id = flown6_net::Identity::generate().unwrap();
    let mut c = (*flown6_net::tls::client_config(&id, None).unwrap()).clone();
    c.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
    tokio_rustls::TlsConnector::from(Arc::new(c))
        .connect(flown6_net::tls::server_name(), tcp)
        .await
        .unwrap()
}

type Bytes = axum::body::Bytes;
type ReqBody = http_body_util::combinators::BoxBody<Bytes, std::convert::Infallible>;

fn h2_req(
    method: &str,
    uri: &str,
    cookie: Option<&str>,
    body: Option<Value>,
) -> hyper::Request<ReqBody> {
    let mut r = hyper::Request::builder()
        .method(method)
        .uri(uri)
        .header(header::ACCEPT_ENCODING, "gzip");
    if let Some(c) = cookie {
        r = r.header(header::COOKIE, c);
    }
    if body.is_some() {
        let origin = uri
            .split("/api/")
            .next()
            .unwrap()
            .split("/c/")
            .next()
            .unwrap();
        r = r
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ORIGIN, origin);
    }
    let b = body.map(|b| b.to_string()).unwrap_or_default();
    use http_body_util::BodyExt;
    r.body(http_body_util::Full::new(Bytes::from(b)).boxed())
        .unwrap()
}

async fn h2_json(r: hyper::Response<hyper::body::Incoming>) -> (StatusCode, Value) {
    use http_body_util::BodyExt;
    let status = r.status();
    let gz = r
        .headers()
        .get(header::CONTENT_ENCODING)
        .is_some_and(|v| v == "gzip");
    let b = r.into_body().collect().await.unwrap().to_bytes();
    let b = if gz {
        let mut out = Vec::new();
        std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(&b[..]), &mut out).unwrap();
        out
    } else {
        b.to_vec()
    };
    (status, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

/// The real browser listener over TLS on 127.0.0.1: browsers get HTTP/2 via ALPN, sign in, and
/// send many requests at once over one connection; a request that waits long (here a body that
/// never arrives, like a long-poll) holds up nobody. HTTP/1.1 still works on the same port.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn browser_listener_speaks_http2_and_http1() {
    let tmp = tempfile::tempdir().unwrap();
    let a = support::demo::build(&tmp.path().join("a").join("case.db"));
    let cfg = tmp.path().join("cfg");
    let net_dir = cfg.join("net");
    std::fs::create_dir_all(&net_dir).unwrap();
    flown6_net::NetConfig {
        enabled: true,
        serve: true,
        roles: vec![flown6_net::Role::Case],
        ..Default::default()
    }
    .save(&net_dir)
    .unwrap();
    flown6_net::browser::BrowserConfig {
        enabled: true,
        admin: Some(flown6_net::browser::LocalAdmin {
            name: "admin".into(),
            hash: flown6_net::browser::hash_password(PASSWORD),
        }),
        grants: vec![flown6_net::browser::Grant {
            case: a.case.display().to_string(),
            ..Default::default()
        }],
        ..Default::default()
    }
    .save(&net_dir)
    .unwrap();
    // FLOW Explore as the program: it does not start the node's own listener on 0.0.0.0.
    let h = Hub::new(ViewOptions {
        app: App::Viewer,
        catalog: Some(repo().join("catalog")),
        config_dir: Some(cfg.clone()),
        author: Some("local".into()),
        no_open: true,
        ..Default::default()
    })
    .unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let server = flown6_view::net::browser::serve_on(&h, listener).unwrap();
    let port = server.addr.port();
    // A name, not the loopback address: answers to remote hosts are compressed, which needs the
    // `Host` the server derives from the HTTP/2 request.
    let base = format!("https://flow.example:{port}");

    let io = tls_connect(server.addr, &[b"h2", b"http/1.1"]).await;
    assert_eq!(io.get_ref().1.alpn_protocol(), Some(&b"h2"[..]));
    let (send, conn) = hyper::client::conn::http2::handshake(
        hyper_util::rt::TokioExecutor::new(),
        hyper_util::rt::TokioIo::new(io),
    )
    .await
    .unwrap();
    tokio::spawn(conn);

    // Sign in (origin check against the `:authority` of the request).
    let mut s = send.clone();
    let r = s
        .send_request(h2_req(
            "POST",
            &format!("{base}/api/auth/login"),
            None,
            Some(json!({ "user": "admin", "password": PASSWORD })),
        ))
        .await
        .unwrap();
    assert_eq!(r.version(), hyper::Version::HTTP_2);
    let cookie = r
        .headers()
        .get(header::SET_COOKIE)
        .map(|v| v.to_str().unwrap().split(';').next().unwrap().to_string());
    let (status, body) = h2_json(r).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let cookie = cookie.expect("session cookie");

    // A request that waits long on its own stream (a body that never comes: read ahead for up to
    // 30 s) …
    let long = {
        let mut s = send.clone();
        let req = hyper::Request::post(format!("{base}/api/auth/logout"))
            .header(header::ORIGIN, base.as_str())
            .header(header::COOKIE, cookie.as_str())
            .header(header::CONTENT_LENGTH, "10")
            .body(http_body_util::BodyExt::boxed(Stalled))
            .unwrap();
        tokio::spawn(async move { s.send_request(req).await })
    };
    // … while many others run at the same time on the same connection.
    let handle = flown6_view::cases::handle_of(&a.case);
    let started = std::time::Instant::now();
    let many: Vec<_> = (0..24)
        .map(|i| {
            let mut s = send.clone();
            let uri = if i % 2 == 0 {
                format!("{base}/api/cases")
            } else {
                format!("{base}/c/{handle}/api/meta")
            };
            let req = h2_req("GET", &uri, Some(&cookie), None);
            tokio::spawn(async move { s.send_request(req).await })
        })
        .collect();
    let mut gzipped = 0;
    for (i, f) in many.into_iter().enumerate() {
        let r = tokio::time::timeout(std::time::Duration::from_secs(20), f)
            .await
            .expect("not held up by the long request")
            .unwrap()
            .unwrap();
        assert_eq!(r.version(), hyper::Version::HTTP_2);
        if r.headers().get(header::CONTENT_ENCODING).is_some() {
            gzipped += 1;
        }
        let (status, body) = h2_json(r).await;
        assert_eq!(status, StatusCode::OK, "{i}: {body}");
        if i % 2 == 0 {
            assert_eq!(body["cases"].as_array().unwrap().len(), 1, "{body}");
        } else {
            assert_eq!(body["author"], "admin", "{body}");
        }
    }
    assert!(gzipped > 0, "answers to a remote host are compressed");
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
    assert!(!long.is_finished(), "the long request is still waiting");
    long.abort();

    // HTTP/1.1 on the same port, same session.
    let io = tls_connect(server.addr, &[b"http/1.1"]).await;
    assert_eq!(io.get_ref().1.alpn_protocol(), Some(&b"http/1.1"[..]));
    let (mut send1, conn1) =
        hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(io))
            .await
            .unwrap();
    tokio::spawn(conn1);
    let req = hyper::Request::get("/api/cases")
        .header(header::HOST, format!("flow.example:{port}"))
        .header(header::COOKIE, cookie.as_str())
        .body(http_body_util::Full::new(Bytes::new()))
        .unwrap();
    let r = send1.send_request(req).await.unwrap();
    assert_eq!(r.version(), hyper::Version::HTTP_11);
    let (status, body) = h2_json(r).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["cases"].as_array().unwrap().len(), 1);
    server.stop();
}

/// A request body whose sender never sends anything.
struct Stalled;

impl hyper::body::Body for Stalled {
    type Data = Bytes;
    type Error = std::convert::Infallible;
    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<hyper::body::Frame<Bytes>, Self::Error>>> {
        std::task::Poll::Pending
    }
}
