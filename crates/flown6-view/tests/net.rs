//! Network mode (ADR 0034) with real TLS on this machine: a node and an orchestrator with
//! configuration folders of their own and a shared "share".
//!
//! Checked: pairing (wrong codes are throttled per address, the right one registers both sides), foreign
//! certificates do not get through, forwarding of the sections, blocked window functions,
//! overview with version comparison, processing on the node with priority and section `execution`,
//! case node (new case, reservation of an exhibit from another machine, takeover only with
//! `force`) and FLOW Explore against the case node.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use flown6_view::launcher::Hub;
use flown6_view::{App, ViewOptions};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

fn repo() -> PathBuf {
    flown6_case::store::canonical_path(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
}

fn image() -> PathBuf {
    repo().join("catalog/fixtures/com.example.chat/14.3.2")
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let target = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &target);
        } else {
            std::fs::copy(e.path(), target).unwrap();
        }
    }
}

fn hub(config: &Path, app: App, author: &str) -> Arc<Hub> {
    Hub::new(ViewOptions {
        app,
        catalog: Some(repo().join("catalog")),
        config_dir: Some(config.to_path_buf()),
        author: Some(author.into()),
        no_open: true,
        ..Default::default()
    })
    .unwrap()
}

async fn send(r: &axum::Router, req: Request<Body>) -> (StatusCode, Value) {
    let resp = r.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let b = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

async fn get(r: &axum::Router, uri: &str) -> (StatusCode, Value) {
    send(r, Request::get(uri).body(Body::empty()).unwrap()).await
}

async fn post(r: &axum::Router, uri: &str, body: Value) -> (StatusCode, Value) {
    send(
        r,
        Request::post(uri)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
    )
    .await
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

async fn wait_job(r: &axum::Router, prefix: &str, id: u64) -> Value {
    for _ in 0..600 {
        let (s, v) = get(r, &format!("{prefix}/api/launcher/jobs/{id}")).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        if v["status"] != "running" && v["status"] != "queued" {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("run {id} does not end");
}

fn read_json(p: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn orchestrator_and_node_over_tls() {
    let tmp = tempfile::tempdir().unwrap();
    let share = tmp.path().join("share");
    std::fs::create_dir_all(&share).unwrap();
    let share_s = share.display().to_string();
    // Images for jobs on a node lie on a share (remote paths outside shares are refused).
    let shared_image = share.join("images/chat");
    copy_dir(&image(), &shared_image);
    let port = free_port();

    // ---- Node
    let node_hub = hub(&tmp.path().join("node"), App::Flow, "node-user");
    let node = flown6_view::hub_router(node_hub.clone());
    let (s, v) = post(
        &node,
        "/api/net/config",
        json!({
            "enabled": true, "name": "Node A", "serve": true, "port": port,
            "roles": ["imager", "processor", "agent", "case"], "processSlots": 1,
            "shares": [{ "name": "faelle", "path": share_s }],
        }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["server"]["running"], true, "{v}");
    let code1 = v["pairingCode"].as_str().unwrap().to_string();
    let node_id = v["identity"]["id"].as_str().unwrap().to_string();
    // The code is also available as a file for `flowN6 node code`.
    let code_file = tmp.path().join("node/net/pairing-code.txt");
    assert_eq!(std::fs::read_to_string(&code_file).unwrap(), code1);

    // ---- Orchestrator
    let orch_hub = hub(&tmp.path().join("orch"), App::Flow, "ermittlerin");
    let orch = flown6_view::hub_router(orch_hub.clone());
    let (s, v) = post(
        &orch,
        "/api/net/config",
        json!({ "enabled": true, "name": "Orchestrator 1", "shares": [{ "name": "faelle", "path": share_s }] }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["server"]["running"], false);
    let addr = format!("127.0.0.1:{port}");

    // Wrong codes: rejected, but a few wrong attempts do not invalidate the displayed code
    // (ADR 0034 addendum 2026-11-17); after `FREE_WRONG + 1` wrong attempts the address is locked.
    for _ in 0..=flown6_net::pairing::FREE_WRONG {
        let (s, v) = post(
            &orch,
            "/api/net/nodes",
            json!({ "addr": addr, "code": "AAAA-AAAA-AAAA" }),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    }
    assert_eq!(std::fs::read_to_string(&code_file).unwrap(), code1);
    let (s, v) = post(
        &orch,
        "/api/net/nodes",
        json!({ "addr": addr, "code": code1 }),
    )
    .await;
    assert_eq!(s, StatusCode::TOO_MANY_REQUESTS, "{v}");
    // Restarting the node server (here: another port and back) lifts lockouts and shows a new code.
    let (s, v) = post(&node, "/api/net/config", json!({ "port": port + 1 })).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (s, v) = post(&node, "/api/net/config", json!({ "port": port })).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let code3 = std::fs::read_to_string(&code_file).unwrap();
    // Right code.
    let (s, v) = post(
        &orch,
        "/api/net/nodes",
        json!({ "addr": addr, "code": code3.to_lowercase() }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["node"]["id"], node_id.as_str());
    assert_eq!(v["node"]["name"], "Node A");
    let (_, v) = get(&node, "/api/net/config").await;
    assert_eq!(v["peers"][0]["name"], "Orchestrator 1", "{v}");

    // A foreign certificate (not paired) does not get to the status.
    {
        let stranger = flown6_net::Client::new(Arc::new(flown6_net::Identity::generate().unwrap()));
        let fp = flown6_net::Fingerprint::parse(v["identity"]["fingerprint"].as_str().unwrap());
        let (s, body, _) = stranger
            .json(
                &addr,
                fp,
                http::Method::GET,
                "/api/node/status",
                None,
                &[],
                Duration::from_secs(5),
            )
            .await
            .unwrap();
        assert_eq!(s, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(body["code"], "not_paired");
        // A wrong fingerprint already fails in the TLS handshake.
        let wrong = flown6_net::Fingerprint([7; 32]);
        assert!(
            stranger
                .json(
                    &addr,
                    Some(wrong),
                    http::Method::GET,
                    "/api/node/hello",
                    None,
                    &[],
                    Duration::from_secs(5)
                )
                .await
                .is_err()
        );
    }

    // ---- Overview: node online and compatible (same engine, same catalog).
    // A slow machine may miss the wait of the page: then the check goes on in the background and
    // the next poll has its answer.
    let t0 = std::time::Instant::now();
    let v = loop {
        let (s, v) = get(&orch, "/api/net/overview").await;
        assert_eq!(s, StatusCode::OK);
        if v["nodes"][0]["checking"] != true || t0.elapsed() > Duration::from_secs(60) {
            break v;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let n = &v["nodes"][0];
    assert_eq!(n["online"], true, "{n}");
    assert_eq!(n["compatible"], true, "{n}");
    assert_eq!(n["status"]["slots"], 1);
    assert_eq!(n["status"]["shares"][0]["ok"], true, "{n}");
    assert!(v["self"]["versions"]["catalog"]["hash"].is_string());

    // ---- Forwarding
    let pre = format!("/api/net/n/{node_id}");
    let (s, v) = get(&orch, &format!("{pre}/api/launcher/status")).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["app"], "flow");
    let (s, v) = get(
        &orch,
        &format!("{pre}/api/launcher/fs?path={}", urlenc(&share_s)),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    // Remote callers see only the shares (ADR 0034 addendum 2026-11-17).
    let canon_share = share.canonicalize().unwrap().display().to_string();
    let (_, v) = get(&orch, &format!("{pre}/api/launcher/status")).await;
    assert_eq!(
        v["roots"],
        json!([{ "label": "faelle", "path": canon_share }]),
        "{v}"
    );
    assert_eq!(v["home"], canon_share.as_str());
    let (s, v) = get(&orch, &format!("{pre}/api/launcher/fs?path=")).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    // The listing shows the folder without the Windows `\\?\` prefix; the roots stay canonical.
    let shown_share = canon_share.strip_prefix(r"\\?\").unwrap_or(&canon_share);
    assert_eq!(v["path"], shown_share);
    let (s, v) = get(&orch, &format!("{pre}/api/launcher/fs?path=share%3Afaelle")).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    for outside in [
        "/".to_string(),
        tmp.path().display().to_string(),
        format!("{share_s}/../node"),
    ] {
        let (s, v) = get(
            &orch,
            &format!("{pre}/api/launcher/fs?path={}", urlenc(&outside)),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{outside}: {v}");
        assert_eq!(v["code"], "outside_shares");
    }
    let (s, v) = post(
        &orch,
        &format!("{pre}/api/launcher/mkdir"),
        json!({ "parent": tmp.path().display().to_string(), "name": "x" }),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    let (s, v) = post(
        &orch,
        &format!("{pre}/api/launcher/portable"),
        json!({ "case": format!("{share_s}/c/case.db"), "outDir": tmp.path().join("out").display().to_string() }),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    // Sessions of FLOW Identify that this orchestrator did not start are not visible.
    let (s, _) = post(
        &orch,
        &format!("{pre}/api/launcher/analyse/1/answer"),
        json!({ "text": "yes" }),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // Local callers keep full access.
    let (s, v) = get(
        &node,
        &format!(
            "/api/launcher/fs?path={}",
            urlenc(&tmp.path().display().to_string())
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    // Window functions and network settings of the node are blocked.
    for path in [
        "/api/launcher/settings",
        "/api/launcher/start",
        "/api/net/config",
    ] {
        let (s, v) = post(&orch, &format!("{pre}{path}"), json!({})).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{path}: {v}");
    }
    let (s, _) = get(&orch, "/api/net/n/unbekannt/api/launcher/status").await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // ---- The node has a cloud service for embeddings, approved in its own settings.
    let mut ai = flown6_ai::settings::AiSettings::default();
    ai.merge_from_ui(&json!({
        "enabled": true,
        "embeddings": { "provider": "endpoint", "endpoint": { "baseUrl": "https://a.invalid/v1", "model": "m" } },
    }))
    .unwrap();
    ai.set_consent("a.invalid", true, "node-user");
    ai.write(&tmp.path().join("node")).unwrap();

    // ---- Processing on the node: new case with the node as case node.
    let (s, v) = post(
        &orch,
        &format!("{pre}/api/launcher/run"),
        json!({
            "image": "share:faelle/images/chat",
            "outDir": "",
            "extractMedia": false,
            "docPreviews": false,
            "priority": "high",
            "embed": true,
            "embedCloudHosts": ["a.invalid"],
            "fall": { "dir": "share:faelle/Fall 1", "create": true, "name": "Fall 1", "caseNode": { "id": node_id, "name": "Node A" } },
        }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let id = v["id"].as_u64().unwrap();
    let job = wait_job(&orch, &pre, id).await;
    assert_eq!(job["status"], "done", "{job}");
    assert_eq!(job["priority"], "high");
    assert_eq!(job["submittedBy"]["orchestrator"], "Orchestrator 1");
    assert_eq!(job["submittedBy"]["user"], "ermittlerin");
    // An orchestrator cannot approve what the node sends; the log says who can.
    for r in [&job["summary"]["embed"], &job["summary"]["fall"]["embed"]] {
        let e = r["error"].as_str().unwrap_or_default();
        assert!(e.contains("person at that computer"), "{job}");
    }
    let fall_dir = share.join("Fall 1");
    let manifest = read_json(&fall_dir.join("fall.json"));
    assert_eq!(manifest["caseNode"]["id"], node_id.as_str(), "{manifest}");
    assert_eq!(manifest["exhibits"][0]["id"], "A1");
    let run = read_json(&fall_dir.join("asservate/A1/run.json"));
    assert_eq!(
        run["execution"]["node"]["id"],
        node_id.as_str(),
        "{}",
        run["execution"]
    );
    assert_eq!(
        run["execution"]["submittedBy"]["orchestrator"],
        "Orchestrator 1"
    );
    assert_eq!(
        run["execution"]["image"], "share:faelle/images/chat",
        "the image lies on the share"
    );

    // ---- Processing on the orchestrator into the same case: it is not the case node, so only
    // a reservation; the case node adds the exhibit.
    let (s, v) = post(
        &orch,
        "/api/launcher/run",
        json!({
            "image": image().display().to_string(),
            "outDir": "",
            "extractMedia": false,
            "docPreviews": false,
            "fall": { "dir": fall_dir.display().to_string(), "create": false, "exhibitName": "Zweites Gerät" },
        }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let job = wait_job(&orch, "", v["id"].as_u64().unwrap()).await;
    assert_eq!(job["status"], "done", "{job}");
    assert_eq!(job["summary"]["fall"]["pending"], true, "{job}");
    assert!(fall_dir.join("asservate/A2/exhibit.pending.json").is_file());
    assert_eq!(
        read_json(&fall_dir.join("fall.json"))["exhibits"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let (s, v) = post(&orch, &format!("{pre}/api/node/falls/scan"), json!({})).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let manifest = read_json(&fall_dir.join("fall.json"));
    assert_eq!(manifest["exhibits"][1]["id"], "A2", "{manifest}");
    assert_eq!(manifest["exhibits"][1]["name"], "Zweites Gerät");
    assert!(fall_dir.join("asservate/A2/exhibit.done.json").is_file());

    // ---- Takeover by another machine only with `force` (human decision).
    let (s, v) = post(
        &orch,
        "/api/net/falls/case-node",
        json!({ "fall": fall_dir.display().to_string(), "node": node_id }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "same node: unchanged ({v})");

    // ---- FLOW Explore on the orchestrator machine opens the case via the case node.
    let viewer = flown6_view::hub_router(hub(&tmp.path().join("orch"), App::Viewer, "ermittlerin"));
    let (s, v) = post(
        &viewer,
        "/api/launcher/open",
        json!({ "case": fall_dir.display().to_string() }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["remote"], true, "{v}");
    let (_, st) = get(&viewer, "/api/launcher/status").await;
    assert_eq!(st["open"]["remote"], true, "{st}");
    let (s, meta) = get(&viewer, "/api/meta").await;
    assert_eq!(s, StatusCode::OK, "{meta}");
    let (s, arts) = get(&viewer, "/api/artifacts?limit=5").await;
    assert_eq!(s, StatusCode::OK, "{arts}");
    // A note carries the user and the orchestrator as author.
    let (s, tag) = post(
        &viewer,
        "/api/tags",
        json!({ "name": "Netz", "color": "#3366cc" }),
    )
    .await;
    assert!(s.is_success(), "{tag}");
    let (_, act) = get(&viewer, "/api/activity").await;
    assert!(
        act.to_string().contains("ermittlerin@Orchestrator 1"),
        "{act}"
    );

    // Settings of the node and approvals of cloud services: not through the case either …
    for path in [
        "/api/agent/config",
        "/api/agent/reset",
        "/api/agent/consent",
        "/api/enrich/consent",
        "/api/embed/consent",
        "/api/map/config",
        "/api/verification/reviewer",
    ] {
        let (s, v) = post(&viewer, path, json!({ "on": true })).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{path}: {v}");
        let e = v["error"].as_str().unwrap_or_default();
        assert!(
            e.contains("Node A") && e.contains("at that computer"),
            "{e}"
        );
    }
    let (s, v) = post(&orch, &format!("{pre}/api/ai/consent"), json!({})).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    assert!(v["error"].as_str().unwrap().contains("Node A"), "{v}");
    let (_, st) = get(&viewer, "/api/embed/status").await;
    assert_eq!(st["caseMissingConsent"], json!(["a.invalid"]), "{st}");
    // … but the person at the node can, in FLOW Explore there.
    let at_node = flown6_view::hub_router(hub(&tmp.path().join("node"), App::Viewer, "node-user"));
    let (s, v) = post(
        &at_node,
        "/api/launcher/open",
        json!({ "case": fall_dir.display().to_string() }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_ne!(v["remote"], true, "{v}");
    let (s, v) = post(&at_node, "/api/embed/consent", json!({ "on": true })).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (s, v) = post(
        &at_node,
        "/api/agent/config",
        json!({ "provider": "local", "baseUrl": "http://127.0.0.1:9/v1", "model": "m" }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (_, st) = get(&viewer, "/api/embed/status").await;
    assert_eq!(st["caseMissingConsent"], json!([]), "{st}");

    // ---- The orchestrator itself becomes case node and wants to take over the case: the case belongs to
    // node A, so only with `force` (after a human check of an outage).
    let (s, v) = post(
        &orch,
        "/api/net/config",
        json!({ "serve": true, "port": free_port(), "roles": ["case"] }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let orch_id = v["identity"]["id"].as_str().unwrap().to_string();
    let fall_s = fall_dir.display().to_string();
    let (s, v) = post(
        &orch,
        "/api/net/falls/case-node",
        json!({ "fall": fall_s, "node": "self" }),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(
        read_json(&fall_dir.join("fall.json"))["caseNode"]["id"],
        node_id.as_str()
    );
    let (s, v) = post(
        &orch,
        "/api/net/falls/case-node",
        json!({ "fall": fall_s, "node": "self", "force": true }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["previous"]["name"], "Node A");
    assert_eq!(
        read_json(&fall_dir.join("fall.json"))["caseNode"]["id"],
        orch_id.as_str()
    );
    // Node A no longer manages the case.
    let (s, v) = post(
        &orch,
        &format!("{pre}/api/node/cases/open"),
        json!({ "path": "share:faelle/Fall 1" }),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");

    // ---- Switch the node off: forwarding fails cleanly.
    let (s, _) = post(&node, "/api/net/config", json!({ "serve": false })).await;
    assert_eq!(s, StatusCode::OK);
    let (s, v) = get(&orch, &format!("{pre}/api/launcher/status")).await;
    assert!(
        s == StatusCode::BAD_GATEWAY || s == StatusCode::SERVICE_UNAVAILABLE,
        "{s} {v}"
    );
}

fn urlenc(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_./".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// Without network mode: no server, no forwarding, runs start immediately as before.
#[tokio::test]
async fn network_mode_is_off_by_default() {
    let tmp = tempfile::tempdir().unwrap();
    let h = hub(&tmp.path().join("c"), App::Flow, "x");
    let r = flown6_view::hub_router(h);
    let (s, v) = get(&r, "/api/net/config").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["enabled"], false);
    assert_eq!(v["server"]["running"], false);
    assert_eq!(
        v["identity"],
        Value::Null,
        "no identity without network mode"
    );
    assert!(!tmp.path().join("c/net/identity.json").exists());
    let (s, _) = get(&r, "/api/net/n/x/api/launcher/status").await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (_, v) = get(&r, "/api/net/overview").await;
    assert_eq!(v["nodes"], json!([]));
    assert_eq!(v["self"]["slots"], 0, "without limit");
    // Other programs do not have the routes.
    let p = flown6_view::hub_router(hub(&tmp.path().join("c"), App::Processing, "x"));
    let (s, _) = get(&p, "/api/net/config").await;
    assert_eq!(s, StatusCode::CONFLICT, "falls back to no_case");
}

/// A case kept by the case node of another machine (ADR 0034) is never opened or changed here:
/// `flowN6 view <case>` (and a viewer started from the dashboard) refuses it while the node cannot
/// be reached, and the case management of FLOW (content index, exhibits, index) answers 409
/// instead of writing `fall.json` or index files into the shared folder.
#[tokio::test(flavor = "multi_thread")]
async fn a_case_of_another_case_node_is_not_opened_or_changed_here() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("share/cases/fallX");
    let mut f = flown6_case::fall::Fall::create(&dir, "Case X", None).unwrap();
    f.set_case_node(Some(flown6_case::fall::CaseNode::new(
        "00112233445566aa",
        "nodeB",
    )))
    .unwrap();
    let before = std::fs::read(dir.join("fall.json")).unwrap();
    let viewer = Hub::new(ViewOptions {
        app: App::Viewer,
        case: dir.clone(),
        catalog: Some(repo().join("catalog")),
        config_dir: Some(tmp.path().join("cfg")),
        no_open: true,
        ..Default::default()
    });
    let e = viewer.err().expect("refused").to_string();
    assert!(e.contains("nodeB"), "{e}");
    let r = flown6_view::hub_router(hub(&tmp.path().join("cfg"), App::Flow, "x"));
    let fall = dir.display().to_string();
    for (route, body) in [
        (
            "/api/launcher/fall/content-index",
            json!({ "fall": fall, "on": true }),
        ),
        ("/api/launcher/fall/index", json!({ "fall": fall })),
        (
            "/api/launcher/fall/remove",
            json!({ "fall": fall, "id": "1" }),
        ),
    ] {
        let (s, v) = post(&r, route, body).await;
        assert_eq!(s, StatusCode::CONFLICT, "{route}: {v}");
        assert!(v["error"].as_str().unwrap().contains("nodeB"), "{v}");
    }
    let (s, v) = post(&r, "/api/launcher/open-viewer", json!({ "case": fall })).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(std::fs::read(dir.join("fall.json")).unwrap(), before);
    let names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        !names.iter().any(|n| n.starts_with("fall.index.db")),
        "{names:?}"
    );
}

fn node_opts(config: &Path) -> ViewOptions {
    ViewOptions {
        catalog: Some(repo().join("catalog")),
        config_dir: Some(config.to_path_buf()),
        author: Some("node".into()),
        ..Default::default()
    }
}

/// `flowN6 node` without `--persist` switches network mode and sharing on for its own run only
/// (ADR 0034 addendum 2026-11-27): `net.json` is not touched by it, settings the running node
/// saves itself still go to the file, and FLOW started later does not listen in the LAN.
/// `--persist` keeps them, and then FLOW reports the LAN sharing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn node_settings_apply_only_while_the_node_runs() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("c");
    let net = cfg.join("net");
    let port = free_port();
    let setup = flown6_view::net::NodeSetup {
        name: Some("Night node".into()),
        port: Some(port),
        roles: Some(vec![flown6_net::Role::Case]),
        ..Default::default()
    };
    let node = flown6_view::net::start_node(node_opts(&cfg), setup.clone()).unwrap();
    assert_eq!(node.info["persisted"], false);
    assert!(
        node.info["addr"]
            .as_str()
            .unwrap()
            .ends_with(&format!(":{port}"))
    );
    let r = flown6_view::hub_router(node.hub.clone());
    let (_, live) = get(&r, "/api/net/config").await;
    assert_eq!(
        (live["enabled"].clone(), live["serve"].clone()),
        (json!(true), json!(true))
    );
    assert_eq!(live["name"], "Night node");
    assert_eq!(live["server"]["running"], true);
    let on_disk = flown6_net::NetConfig::load(&net);
    assert!(
        !on_disk.enabled && !on_disk.serve,
        "net.json does not switch sharing on"
    );
    assert_ne!(on_disk.port, port);
    assert!(flown6_view::net::lan_sharing(&node_opts(&cfg)).is_none());
    // What the running node saves itself is written; its run-only settings stay out of the file.
    let (s, _) = post(
        &r,
        "/api/net/config",
        json!({ "allowRemoteSystemDisk": true }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let on_disk = flown6_net::NetConfig::load(&net);
    assert!(on_disk.allow_remote_system_disk);
    assert!(!on_disk.enabled && !on_disk.serve);
    // GET rereads the file: the run's settings stay laid over it.
    let (_, live) = get(&r, "/api/net/config").await;
    assert_eq!(
        (live["enabled"].clone(), live["serve"].clone()),
        (json!(true), json!(true))
    );
    assert_eq!(live["allowRemoteSystemDisk"], true);
    assert!(net.join("pairing-code.txt").is_file());
    node.stop();
    assert!(
        !net.join("pairing-code.txt").exists(),
        "no running node is left announced"
    );
    // After the run: FLOW on this machine stays on 127.0.0.1.
    let flow = hub(&cfg, App::Flow, "x");
    let (_, v) = get(&flown6_view::hub_router(flow), "/api/net/config").await;
    assert_eq!(v["enabled"], false);
    assert_eq!(v["server"]["running"], false);

    // `--persist`: the same settings are saved, and FLOW reports the sharing.
    let tmp2 = tempfile::tempdir().unwrap();
    let cfg2 = tmp2.path().join("c");
    let node = flown6_view::net::start_node(
        node_opts(&cfg2),
        flown6_view::net::NodeSetup {
            port: Some(free_port()),
            persist: true,
            ..setup
        },
    )
    .unwrap();
    assert_eq!(node.info["persisted"], true);
    let on_disk = flown6_net::NetConfig::load(&cfg2.join("net"));
    assert!(on_disk.enabled && on_disk.serve);
    assert_eq!(on_disk.name, "Night node");
    let lan = flown6_view::net::lan_sharing(&node_opts(&cfg2)).unwrap();
    assert_eq!(lan["nodePort"], on_disk.port);
    assert_eq!(lan["browserPort"], Value::Null);
    node.stop();
    assert!(flown6_net::NetConfig::load(&cfg2.join("net")).enabled);
}

/// A node whose port cannot be bound leaves nothing behind (ADR 0034 addendum 2026-11-27): with
/// `--persist` `net.json` gets back exactly its previous bytes (or stays absent), without it the
/// run-only settings are dropped.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_node_start_leaves_net_json_as_it_was() {
    let busy = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
    let port = busy.local_addr().unwrap().port();
    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("c");
    let net = cfg.join("net");
    let setup = |persist| flown6_view::net::NodeSetup {
        port: Some(port),
        persist,
        ..Default::default()
    };

    // No net.json before: none after.
    for persist in [true, false] {
        let e = flown6_view::net::start_node(node_opts(&cfg), setup(persist))
            .err()
            .expect("the port is in use");
        assert!(e.to_string().contains(&port.to_string()), "{e}");
        assert!(!net.join("net.json").exists(), "persist {persist}");
    }

    // An existing net.json keeps its exact content.
    let mut before = flown6_net::NetConfig::load(&net);
    before.name = "Before".into();
    before.port = 7999;
    before.save(&net).unwrap();
    let bytes = std::fs::read(net.join("net.json")).unwrap();
    for persist in [true, false] {
        assert!(flown6_view::net::start_node(node_opts(&cfg), setup(persist)).is_err());
        assert_eq!(
            std::fs::read(net.join("net.json")).unwrap(),
            bytes,
            "persist {persist}"
        );
    }
    // Nothing of the failed run lingers in this process either.
    let flow = hub(&cfg, App::Flow, "x");
    let (_, v) = get(&flown6_view::hub_router(flow), "/api/net/config").await;
    assert_eq!(
        (v["enabled"].clone(), v["serve"].clone()),
        (json!(false), json!(false))
    );
    assert_eq!(v["port"], 7999);
    drop(busy);
}
