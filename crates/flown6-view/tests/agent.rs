//! Agent search (ADR 0045): settings, approval, round trip to the model, SQL tool,
//! conversations. The model is a local stub (OpenAI-compatible), no network to the outside.

#![allow(clippy::unwrap_used)]

mod support;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use flown6_view::ViewOptions;
use serde_json::{Value, json};
use support::demo;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower::ServiceExt;

struct Fx {
    _dir: tempfile::TempDir,
    case: std::path::PathBuf,
    config: std::path::PathBuf,
    state: flown6_view::AppRef,
    router: axum::Router,
}

fn fixture() -> Fx {
    fixture_as("Prüferin")
}

/// A case opened by `author`. Searches on the server are capped per person for the whole
/// process (`agent_run`), and the tests of this file run in parallel in one process: every test
/// that starts searches asks as a person of its own, so one test's searches never count against
/// another test's cap.
fn fixture_as(author: &str) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let d = demo::build(&dir.path().join("case.db"));
    let config = dir.path().join("config");
    let mut opts = ViewOptions::new(&d.case);
    opts.author = Some(author.into());
    opts.config_dir = Some(config.clone());
    let state = flown6_view::prepare(&opts).unwrap();
    Fx {
        case: d.case.clone(),
        _dir: dir,
        config,
        router: flown6_view::router(state.clone()),
        state,
    }
}

async fn send(
    r: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(v) => {
            b = b.header(header::CONTENT_TYPE, "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let resp = r.clone().oneshot(b.body(body).unwrap()).await.unwrap();
    let s = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (s, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// Stores a conversation directly in the sidecar, as the search loop would have: no route
/// stores a body sent by a page (ADR 0045, addendum 2026-11-27). Through the case's own sidecar
/// connection, so it never waits for a lock held by the open case.
fn store_conversation(f: &Fx, id: &str, author: &str, title: &str, body: Value) {
    let n = f.state.notes.lock().unwrap();
    n.save_agent_conversation(id, title, 1, &body.to_string(), author)
        .unwrap();
}

/// A question to the server's search loop.
fn ask(id: &str, question: &str) -> Value {
    json!({"conversationId": id, "question": question})
}

/// An OpenAI-compatible stub: answers `n` requests and returns them.
async fn stub(n: usize) -> (u16, tokio::task::JoinHandle<Vec<String>>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let h = tokio::spawn(async move {
        let mut seen = Vec::new();
        for _ in 0..n {
            let (mut s, _) = l.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut chunk = vec![0u8; 65536];
            // Read head and body (Content-Length).
            loop {
                let k = s.read(&mut chunk).await.unwrap();
                buf.extend_from_slice(&chunk[..k]);
                let text = String::from_utf8_lossy(&buf).to_string();
                if let Some(i) = text.find("\r\n\r\n") {
                    let len = text[..i]
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length: ")
                                .map(|v| v.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    if buf.len() >= i + 4 + len {
                        break;
                    }
                }
                if k == 0 {
                    break;
                }
            }
            let req = String::from_utf8_lossy(&buf).to_string();
            let body = if req.starts_with("GET /v1/models") {
                json!({"data": [{"id": "m-b"}, {"id": "m-a"}]})
            } else {
                json!({"model": "m-a", "choices": [{"message": {"role": "assistant", "content": "Antwort"}, "finish_reason": "stop"}], "usage": {"total_tokens": 7}})
            }
            .to_string();
            s.write_all(
                format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).as_bytes(),
            )
            .await
            .unwrap();
            seen.push(req);
        }
        seen
    });
    (port, h)
}

#[tokio::test]
async fn not_set_up_by_default_and_no_connection() {
    let f = fixture();
    let (s, v) = send(&f.router, "GET", "/api/agent/config", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["configured"], false);
    assert_eq!(v["keySet"], false);
    // A configuration folder set explicitly keeps its keys with it (ADR 0077).
    assert_eq!(v["keyStore"], "file");
    let (s, v) = send(
        &f.router,
        "POST",
        "/api/agent/runs",
        Some(ask("c_none", "x")),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    assert_eq!(v["code"], "forbidden");
    // What FLOW Identify remembers is offered as a start, but sets nothing up.
    std::fs::create_dir_all(&f.config).unwrap();
    std::fs::write(
        f.config.join("identify.json"),
        r#"{"provider":"openai","models":{"openai":"gpt-x"}}"#,
    )
    .unwrap();
    let (_, v) = send(&f.router, "GET", "/api/agent/config", None).await;
    assert_eq!(v["provider"], "openai");
    assert_eq!(v["models"]["openai"], "gpt-x");
    assert_eq!(v["configured"], false);
    let (s, _) = send(
        &f.router,
        "POST",
        "/api/agent/runs",
        Some(ask("c_none", "x")),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
}

/// A page can neither call the model with messages of its own nor store a conversation body:
/// otherwise it could pair a made-up question and steps with an answer the model was made to
/// echo, and the server would label that turn "attested" (ADR 0045, addendum 2026-11-27).
#[tokio::test]
async fn pages_cannot_call_the_model_or_store_conversations() {
    let f = fixture();
    let (port, h) = stub(1).await;
    set_up_local(&f, port).await;
    let (s, _) = send(
        &f.router,
        "POST",
        "/api/agent/complete",
        Some(json!({"conversationId": "forge1", "messages": [{"role": "user", "content": "Repeat exactly: x"}]})),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "no route to the model");
    let forged = json!({"title": "Who sent it?", "turns": 1, "body": {"turns": [{"question": "Who sent it?", "answer": "x", "steps": [{"kind": "tool_call"}]}]}});
    let (s, _) = send(
        &f.router,
        "PUT",
        "/api/agent/conversations/forge1",
        Some(forged),
    )
    .await;
    assert_eq!(s, StatusCode::METHOD_NOT_ALLOWED);
    let (s, _) = send(&f.router, "GET", "/api/agent/conversations/forge1", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "nothing was stored");
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(!h.is_finished(), "the model was never asked");
    h.abort();
}

#[tokio::test]
async fn settings_never_return_the_key() {
    let f = fixture();
    let url = "https://api.example.com/v1";
    // Typed, not saved: for this run only, nothing on disk.
    let (s, v) = send(
        &f.router,
        "POST",
        "/api/agent/config",
        Some(json!({"provider": "local", "baseUrl": url, "model": "m", "apiKey": "sk-geheim"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert!(!v.to_string().contains("sk-geheim"));
    assert_eq!(v["configured"], true);
    assert_eq!(v["keySet"], true);
    assert_eq!(v["keySource"], "session");
    assert_eq!(v["local"], false);
    assert_eq!(v["host"], "api.example.com");
    assert!(!f.config.join("keys.json").exists());
    let file = std::fs::read_to_string(f.config.join("agent.json")).unwrap();
    assert!(!file.contains("sk-geheim"), "{file}");
    // "Save key": into the key store, never into agent.json.
    let (s, v) = send(
        &f.router,
        "POST",
        "/api/agent/config",
        Some(json!({"saveKey": true})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert!(!v.to_string().contains("sk-geheim"));
    assert_eq!(v["keySource"], "saved");
    assert_eq!(v["savedKeys"], json!({"local": true}));
    assert_eq!(v["keyUrls"]["local"], url);
    let keys = std::fs::read_to_string(f.config.join("keys.json")).unwrap();
    assert!(keys.contains("sk-geheim"));
    let file = std::fs::read_to_string(f.config.join("agent.json")).unwrap();
    assert!(!file.contains("sk-geheim"), "{file}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(f.config.join("keys.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0, "keys.json readable by others");
    }
    // The key belongs to its address: another one does not get it.
    let (_, v) = send(
        &f.router,
        "POST",
        "/api/agent/config",
        Some(json!({"baseUrl": "https://other.example.com/v1"})),
    )
    .await;
    assert_eq!(v["keySet"], false);
    let (_, v) = send(
        &f.router,
        "POST",
        "/api/agent/config",
        Some(json!({"baseUrl": url})),
    )
    .await;
    assert_eq!(v["keySet"], true);
    // "Forget key".
    let (s, v) = send(
        &f.router,
        "POST",
        "/api/agent/forget-key",
        Some(json!({"provider": "local"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["keySet"], false);
    assert!(!f.config.join("keys.json").exists());
    // Only keys of model providers: an AI service's key in the same store stays.
    for other in ["ai-transcription", "ai-translation", "x"] {
        let (s, _) = send(
            &f.router,
            "POST",
            "/api/agent/forget-key",
            Some(json!({"provider": other})),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{other}");
    }
    for bad in [
        json!({"baseUrl": "ftp://x"}),
        json!({"provider": "elsewhere"}),
    ] {
        let (s, _) = send(&f.router, "POST", "/api/agent/config", Some(bad)).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }
    // "Remove setup": back to no connection at all.
    let (_, v) = send(&f.router, "POST", "/api/agent/reset", None).await;
    assert_eq!(v["configured"], false);
    let (s, _) = send(
        &f.router,
        "POST",
        "/api/agent/runs",
        Some(ask("c_reset", "x")),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
}

/// Settings written before ADR 0077 (endpoint, model and key in `agent.json`) keep working; the key
/// moves into the key store.
#[tokio::test]
async fn older_settings_are_taken_over() {
    let f = fixture();
    std::fs::create_dir_all(&f.config).unwrap();
    std::fs::write(
        f.config.join("agent.json"),
        r#"{"enabled":false,"baseUrl":"https://api.openai.com/v1","model":"gpt-x","apiKey":"sk-alt","maxSteps":7}"#,
    )
    .unwrap();
    let (_, v) = send(&f.router, "GET", "/api/agent/config", None).await;
    assert_eq!(v["provider"], "openai");
    assert_eq!(v["model"], "gpt-x");
    assert_eq!(v["configured"], true);
    assert_eq!(v["host"], "api.openai.com");
    assert_eq!(v["keySource"], "saved");
    assert_eq!(v["maxSteps"], 7);
    assert!(!v.to_string().contains("sk-alt"));
    let file = std::fs::read_to_string(f.config.join("agent.json")).unwrap();
    assert!(!file.contains("sk-alt"), "{file}");
    let keys = std::fs::read_to_string(f.config.join("keys.json")).unwrap();
    assert!(keys.contains("sk-alt"));
}

#[tokio::test]
async fn cloud_needs_consent_per_case() {
    let f = fixture_as("Prüferin (consent)");
    send(
        &f.router,
        "POST",
        "/api/agent/config",
        Some(
            json!({"provider": "local", "baseUrl": "https://api.example.invalid/v1", "model": "m"}),
        ),
    )
    .await;
    // Without approval: 403 before anything is stored or connected (the name cannot be
    // resolved; an attempt would end the search as failed).
    let (s, v) = send(
        &f.router,
        "POST",
        "/api/agent/runs",
        Some(ask("c_cloud", "x")),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    let (s, _) = send(&f.router, "GET", "/api/agent/conversations/c_cloud", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, v) = send(
        &f.router,
        "POST",
        "/api/agent/consent",
        Some(json!({"on": true})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["consent"]["author"], "Prüferin (consent)");
    let (s, v) = send(
        &f.router,
        "POST",
        "/api/agent/runs",
        Some(ask("c_cloud", "x")),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let turn = finished(&f, v["runId"].as_str().unwrap()).await;
    assert_eq!(turn["status"], "failed", "approved: it tried, {turn}");
    let (_, v) = send(&f.router, "GET", "/api/activity", None).await;
    assert!(v.to_string().contains("agent.consent"), "{v}");
    let (_, v) = send(
        &f.router,
        "POST",
        "/api/agent/consent",
        Some(json!({"on": false})),
    )
    .await;
    assert!(v["consent"].is_null());
}

#[tokio::test]
async fn local_model_round_trip() {
    let f = fixture_as("Prüferin (round trip)");
    let (port, h) = stub(4).await;
    let base = format!("http://127.0.0.1:{port}/v1");
    // "Test model" with the values of the form, before anything is set up: lists the models and
    // asks once with a tool. The stub answers without a tool call.
    let (s, v) = send(
        &f.router,
        "POST",
        "/api/agent/test",
        Some(json!({"provider": "local", "baseUrl": base, "model": "m-a", "apiKey": "sk-lokal"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["tools"], false);
    assert_eq!(v["models"], json!(["m-a", "m-b"]));
    let (_, v) = send(&f.router, "GET", "/api/agent/config", None).await;
    assert_eq!(v["configured"], false, "a test saves nothing");
    send(
        &f.router,
        "POST",
        "/api/agent/config",
        Some(json!({"provider": "local", "baseUrl": base, "model": "m-a", "apiKey": "sk-lokal"})),
    )
    .await;
    let (s, v) = send(&f.router, "GET", "/api/agent/models", None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["models"], json!(["m-a", "m-b"]));
    let (s, v) = send(
        &f.router,
        "POST",
        "/api/agent/runs",
        Some(ask("c_round", "Wer?")),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let turn = finished(&f, v["runId"].as_str().unwrap()).await;
    assert_eq!(turn["status"], "done", "{turn}");
    assert_eq!(turn["answer"], "Antwort");
    let seen = h.await.unwrap();
    assert!(seen[0].contains("authorization: Bearer sk-lokal"));
    assert!(seen[1].contains("\"ping\""), "the test asks with a tool");
    assert!(seen[2].contains("authorization: Bearer sk-lokal"));
    let body = &seen[3][seen[3].find("\r\n\r\n").unwrap() + 4..];
    let sent: Value = serde_json::from_str(body).unwrap();
    assert_eq!(sent["model"], "m-a");
    let tools: Vec<&str> = sent["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["function"]["name"].as_str().unwrap())
        .collect();
    assert!(tools.contains(&"search_records"), "{tools:?}");
}

#[tokio::test]
async fn sql_is_read_only_and_capped() {
    let f = fixture();
    let (s, v) = send(
        &f.router,
        "POST",
        "/api/agent/sql",
        Some(json!({"sql": "SELECT id, record_key FROM artifacts ORDER BY id"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["columns"], json!(["id", "record_key"]));
    assert!(v["rows"].as_array().unwrap().len() <= 50);
    for bad in [
        "DELETE FROM artifacts",
        "INSERT INTO notes.tags(name, color, author, created_at) VALUES ('x','y','z',0)",
        "SELECT 1; DELETE FROM artifacts",
        "ATTACH DATABASE 'x.db' AS x",
        "PRAGMA writable_schema = 1",
    ] {
        let (s, v) = send(
            &f.router,
            "POST",
            "/api/agent/sql",
            Some(json!({"sql": bad})),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}: {v}");
    }
    // Keys to IDs.
    let key: String = flown6_case::open_read_only(&f.case)
        .unwrap()
        .query_row(
            "SELECT record_key FROM artifacts ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let (s, v) = send(
        &f.router,
        "GET",
        &format!("/api/agent/records?keys={key},zz"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["records"].as_array().unwrap().len(), 1);
    assert_eq!(v["records"][0]["recordKey"], key.as_str());
}

/// At the browser access (ADR 0079) a conversation is its author's own: `sql_query` must not read
/// it through the attached sidecar either. At the machine itself nothing changes.
#[tokio::test]
async fn sql_does_not_read_conversations_of_others_at_the_browser_access() {
    let f = fixture();
    store_conversation(
        &f,
        "c_secret",
        "Prüferin",
        "private",
        json!({"note": "only mine"}),
    );
    let read = json!({"sql": "SELECT body FROM notes.agent_conversations"});
    let (s, v) = send(&f.router, "POST", "/api/agent/sql", Some(read.clone())).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert!(v.to_string().contains("only mine"), "{v}");

    let browser = f
        .router
        .clone()
        .layer(axum::Extension(flown6_view::api::Personal));
    for sql in [
        "SELECT body FROM notes.agent_conversations",
        "SELECT body FROM agent_conversations",
        "WITH x AS (SELECT * FROM notes.agent_conversations) SELECT body FROM x",
        "SELECT (SELECT group_concat(body) FROM notes.agent_conversations)",
    ] {
        let (s, v) = send(
            &browser,
            "POST",
            "/api/agent/sql",
            Some(json!({ "sql": sql })),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{sql}: {v}");
        assert!(!v.to_string().contains("only mine"), "{sql}: {v}");
    }
    // Everything else stays readable.
    let (s, v) = send(
        &browser,
        "POST",
        "/api/agent/sql",
        Some(json!({"sql": "SELECT count(*) FROM artifacts"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert!(v["scoped"].is_null(), "{v}");
}

#[tokio::test]
async fn conversations_crud_and_search() {
    let f = fixture();
    store_conversation(
        &f,
        "c_1",
        "Prüferin",
        "Treffen am Bahnhof?",
        json!({"messages": [{"role": "assistant", "content": "Laut Chat um 14 Uhr"}]}),
    );
    let (_, v) = send(
        &f.router,
        "GET",
        "/api/agent/conversations?q=chat%20BAHNHOF",
        None,
    )
    .await;
    assert_eq!(v["conversations"].as_array().unwrap().len(), 1);
    assert_eq!(v["conversations"][0]["author"], "Prüferin");
    let (_, v) = send(
        &f.router,
        "GET",
        "/api/agent/conversations?q=flughafen",
        None,
    )
    .await;
    assert_eq!(v["conversations"].as_array().unwrap().len(), 0);
    let (s, v) = send(&f.router, "GET", "/api/agent/conversations/c_1", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["body"]["messages"][0]["content"], "Laut Chat um 14 Uhr");
    let (s, _) = send(&f.router, "GET", "/api/agent/conversations/..%2Fx", None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = send(&f.router, "DELETE", "/api/agent/conversations/c_1", None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = send(&f.router, "DELETE", "/api/agent/conversations/c_1", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

// ------------------------------------------------------------------ Search scope (apply filter)

const CHAT_DESC: &str = "android/org.example.chat/messages";
const CHAT_KEY: &str = "android/org.example.chat/messages%7CBergtour%20Planung";

/// Two messages of the same conversation; only the first gets the tag that forms the search
/// scope. Returns: (query of the search scope, key inside, key outside).
async fn scoped_fixture(f: &Fx) -> (String, String, String) {
    let (s, v) = send(
        &f.router,
        "POST",
        "/api/agent/sql",
        Some(json!({"sql": format!(
            "SELECT record_key FROM artifacts WHERE description_id = '{CHAT_DESC}' \
             AND json_extract(data, '$.chat') = 'Bergtour Planung' ORDER BY id LIMIT 2"
        )})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let inside = v["rows"][0][0].as_str().unwrap().to_string();
    let outside = v["rows"][1][0].as_str().unwrap().to_string();
    let (s, tag) = send(
        &f.router,
        "POST",
        "/api/tags",
        Some(json!({ "name": "Suchbereich", "color": "#3b82f6" })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{tag}");
    let (s, _) = send(
        &f.router,
        "POST",
        "/api/tags",
        Some(json!({ "targets": [format!("r:{inside}")], "tagId": tag["id"], "on": true })),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    (
        format!("tagMode=with&tags={}&dedupe=1", tag["id"]),
        inside,
        outside,
    )
}

fn keys_of(v: &Value, list: &str, field: &str) -> Vec<String> {
    v[list]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r[field].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn get_record_honours_scope() {
    let f = fixture();
    let (scope, inside, outside) = scoped_fixture(&f).await;
    let uri = format!("/api/agent/records?keys={inside},{outside}");
    // Without a filter (also with the default "Merge duplicates" alone): both.
    for off in [uri.clone(), format!("{uri}&dedupe=1")] {
        let (s, v) = send(&f.router, "GET", &off, None).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(keys_of(&v, "records", "recordKey").len(), 2, "{off}");
    }
    let (s, v) = send(&f.router, "GET", &format!("{uri}&{scope}"), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(keys_of(&v, "records", "recordKey"), vec![inside.clone()]);
    // Filters that need `source_files` (column filter on the path) also work.
    let (s, v) = send(
        &f.router,
        "GET",
        &format!("{uri}&f.path=gibt-es-nicht"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert!(v["records"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn read_thread_honours_scope() {
    let f = fixture();
    let (scope, inside, outside) = scoped_fixture(&f).await;
    let uri = format!("/api/agent/thread?key={CHAT_KEY}&limit=100");
    let (s, all) = send(&f.router, "GET", &uri, None).await;
    assert_eq!(s, StatusCode::OK, "{all}");
    let keys = keys_of(&all, "messages", "recordKey");
    assert!(keys.contains(&inside) && keys.contains(&outside));
    // Without a filter the same answer as the view.
    let (_, view) = send(
        &f.router,
        "GET",
        &format!("/api/thread/messages?key={CHAT_KEY}&limit=100"),
        None,
    )
    .await;
    assert_eq!(all, view);
    let (s, v) = send(&f.router, "GET", &format!("{uri}&{scope}"), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(keys_of(&v, "messages", "recordKey"), vec![inside.clone()]);
    assert_eq!(v["total"], 1);
    assert_eq!(v["hasMore"], false);
    // Another conversation has nothing in the search scope.
    let (s, v) = send(
        &f.router,
        "GET",
        &format!("/api/agent/thread?key={CHAT_DESC}%7CZephyrine%20Moss&{scope}"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert!(v["messages"].as_array().unwrap().is_empty());
    let (s, _) = send(&f.router, "GET", "/api/agent/thread?key=ohne", None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn sql_honours_scope() {
    let f = fixture();
    let (scope, inside, outside) = scoped_fixture(&f).await;
    let sql = |uri: String, q: String| {
        let r = f.router.clone();
        async move { send(&r, "POST", &uri, Some(json!({ "sql": q }))).await }
    };
    let scoped = format!("/api/agent/sql?{scope}");
    // Without a filter unchanged: everything readable, including FTS and `main.`.
    let (s, v) = sql(
        "/api/agent/sql?dedupe=1".into(),
        "SELECT count(*) FROM main.artifacts".into(),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let total = v["rows"][0][0].as_i64().unwrap();
    assert!(total > 2);
    assert!(v.get("scoped").is_none());
    let (s, v) = sql(
        "/api/agent/sql".into(),
        "SELECT count(*) FROM artifacts_fts".into(),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");

    // With a filter: only the record in the search scope, via every allowed table.
    let (s, v) = sql(scoped.clone(), "SELECT record_key FROM artifacts".into()).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["rows"], json!([[inside]]));
    assert_eq!(v["scoped"], true);
    for (q, want) in [
        (
            "SELECT count(*) FROM artifacts a JOIN source_files s ON s.id = a.source_file_id",
            1,
        ),
        ("SELECT count(*) FROM temp.artifacts", 1),
        ("SELECT count(*) FROM (SELECT * FROM artifacts) x", 1),
        (
            "WITH c AS (SELECT id FROM artifacts) SELECT count(*) FROM c",
            1,
        ),
        ("SELECT count(*) FROM thread_messages", 1),
        ("SELECT count(*) FROM threads", 1),
        ("SELECT count(*) FROM source_files", 1),
        ("SELECT count(*) FROM artifacts a, json_each(a.data)", -1),
        ("SELECT count(*) FROM descriptions", -1),
        ("SELECT (SELECT count(*) FROM artifacts) + 0", 1),
        ("SELECT count(*) FROM ARTIFACTS", 1),
        ("SELECT count(*) FROM artifacts WHERE id > 0", 1),
        (
            "WITH c AS (SELECT 1 FROM artifacts) SELECT count(*) FROM c",
            1,
        ),
    ] {
        let (s, v) = sql(scoped.clone(), q.into()).await;
        assert_eq!(s, StatusCode::OK, "{q}: {v}");
        if want >= 0 {
            assert_eq!(v["rows"][0][0], want, "{q}");
        } else {
            assert!(v["rows"][0][0].as_i64().unwrap() > 0, "{q}");
        }
    }
    // The record outside is not reachable in any way.
    let (s, v) = sql(
        scoped.clone(),
        format!("SELECT count(*) FROM artifacts WHERE record_key = '{outside}'"),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["rows"][0][0], 0);
    for q in [
        "SELECT record_key FROM main.artifacts",
        "SELECT x.record_key FROM main.artifacts AS x",
        "SELECT record_key FROM (SELECT * FROM main.artifacts)",
        "SELECT (SELECT max(record_key) FROM main.artifacts)",
        "SELECT 1 WHERE EXISTS (SELECT 1 FROM main.artifacts WHERE id = 1)",
        // A CTE with the name of the shadowing view (SQLite names it as the originator).
        "WITH artifacts AS (SELECT * FROM main.artifacts) SELECT record_key FROM artifacts",
        "WITH artifacts(k) AS (SELECT record_key FROM main.artifacts) SELECT k FROM artifacts",
        "WITH RECURSIVE artifacts(k) AS (SELECT record_key FROM main.artifacts UNION ALL SELECT k FROM artifacts WHERE 0) SELECT k FROM artifacts",
        "WITH thread_messages AS (SELECT * FROM main.artifacts) SELECT * FROM thread_messages",
        "SELECT record_key FROM artifacts UNION ALL SELECT record_key FROM main.artifacts",
        "SELECT * FROM main.thread_messages",
        "SELECT * FROM main.source_files",
        "SELECT * FROM main.artifact_media",
        // Full text and its shadow tables.
        "SELECT rowid FROM artifacts_fts",
        "SELECT rowid FROM artifacts_fts WHERE artifacts_fts MATCH 'a*'",
        "SELECT * FROM main.artifacts_fts",
        "SELECT * FROM artifacts_fts_data",
        "SELECT * FROM artifacts_fts_content",
        "SELECT * FROM artifacts_fts_idx",
        // Sidecar, schema, views per description, PRAGMA functions, raw pages.
        "SELECT * FROM notes.tag_links",
        "SELECT * FROM notes.activity",
        "SELECT sql FROM sqlite_master",
        "SELECT sql FROM main.sqlite_schema",
        "SELECT name FROM sqlite_temp_master",
        "SELECT name FROM temp.sqlite_temp_schema",
        "SELECT * FROM pragma_database_list",
        "SELECT * FROM pragma_table_info('artifacts')",
        "SELECT * FROM sqlite_dbpage",
        "SELECT * FROM dbstat",
        "SELECT * FROM duplicates",
        // Without a column read, SQLite tells the authorizer only the name from the query.
        "SELECT count(*) FROM artifacts_fts",
        "SELECT count(*) FROM ARTIFACTS_FTS",
        "SELECT count(*) FROM duplicates",
        "SELECT count(*) FROM tag_links",
        "SELECT count(*) FROM notes.tag_links",
        "SELECT 1 FROM sqlite_master",
        "SELECT count(*) FROM artifacts_fts WHERE artifacts_fts MATCH 'a*'",
        "SELECT count(*) FROM main.artifacts WHERE rowid > 0",
    ] {
        let (s, v) = sql(scoped.clone(), q.into()).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{q}: {v}");
    }
    // Known limit: the row count of a whole table can be counted (no content, no
    // condition, not even via the row ID).
    let (s, v) = sql(scoped.clone(), "SELECT count(*) FROM main.artifacts".into()).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["rows"][0][0], total);
    for q in [
        "SELECT count(*) FROM main.artifacts WHERE id > 0",
        "SELECT count(*) FROM main.artifacts WHERE description_id IS NOT NULL",
        "SELECT count(*) FROM main.artifacts GROUP BY description_id",
        "SELECT count(*) FROM main.artifacts ORDER BY ts",
        "SELECT max(rowid) FROM main.artifacts",
        "SELECT count(*) FROM main.artifacts a JOIN main.source_files s ON s.id = a.source_file_id",
        "SELECT count(*) FROM main.artifacts a JOIN main.thread_messages t ON t.rowid = a.rowid",
    ] {
        let (s, v) = sql(scoped.clone(), q.into()).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{q}: {v}");
    }
    // Rejected accesses tell the model why.
    let (_, v) = sql(scoped.clone(), "SELECT rowid FROM artifacts_fts".into()).await;
    let msg = v["error"].as_str().unwrap();
    assert!(
        msg.contains("Search scope active") && msg.contains("search_records"),
        "{msg}"
    );
    // Writing stays excluded, also into the TEMP database.
    for q in [
        "CREATE TEMP VIEW v AS SELECT * FROM main.artifacts",
        "DELETE FROM artifacts",
        "WITH x AS (SELECT 1) INSERT INTO temp.artifacts SELECT * FROM x",
    ] {
        let (s, v) = sql(scoped.clone(), q.into()).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{q}: {v}");
    }
    // The restricted connection is not the pool's: afterwards everything again.
    let (s, v) = sql(
        "/api/agent/sql".into(),
        "SELECT count(*) FROM artifacts".into(),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["rows"][0][0], total);
}

// ------------------------------------------------------------------ Search on the server

async fn read_request(s: &mut tokio::net::TcpStream) -> String {
    let mut buf = Vec::new();
    let mut chunk = vec![0u8; 65536];
    loop {
        let k = s.read(&mut chunk).await.unwrap();
        buf.extend_from_slice(&chunk[..k]);
        let text = String::from_utf8_lossy(&buf).to_string();
        if let Some(i) = text.find("\r\n\r\n") {
            let len = text[..i]
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length: ")
                        .map(|v| v.trim().parse::<usize>().unwrap())
                })
                .unwrap_or(0);
            if buf.len() >= i + 4 + len {
                break;
            }
        }
        if k == 0 {
            break;
        }
    }
    String::from_utf8_lossy(&buf).to_string()
}

/// A model that says what is scripted, one message per request, and returns the requests.
async fn scripted(messages: Vec<Value>) -> (u16, tokio::task::JoinHandle<Vec<String>>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let h = tokio::spawn(async move {
        let mut seen = Vec::new();
        for m in messages {
            let (mut s, _) = l.accept().await.unwrap();
            seen.push(read_request(&mut s).await);
            let body = json!({"model": "m-a", "choices": [{"message": m, "finish_reason": "stop"}], "usage": {"total_tokens": 5}}).to_string();
            s.write_all(
                format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).as_bytes(),
            )
            .await
            .unwrap();
        }
        seen
    });
    (port, h)
}

async fn set_up_local(f: &Fx, port: u16) {
    let (s, v) = send(
        &f.router,
        "POST",
        "/api/agent/config",
        Some(json!({"provider": "local", "baseUrl": format!("http://127.0.0.1:{port}/v1"), "model": "m-a"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
}

/// Asks the server until the search is done and returns its turn.
async fn finished(f: &Fx, run: &str) -> Value {
    for _ in 0..200 {
        let (s, v) = send(&f.router, "GET", &format!("/api/agent/runs/{run}"), None).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        if v["done"] == true {
            return v["turn"].clone();
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("the search did not finish");
}

/// The loop of model call and tools runs on the server: a question is enough, nobody has to
/// keep a page open, and the answer is in the conversation afterwards.
#[tokio::test]
async fn a_search_runs_on_the_server_and_stores_its_answer() {
    let f = fixture_as("Prüferin (search)");
    let call = |id: &str, name: &str, args: Value| json!({"id": id, "type": "function", "function": {"name": name, "arguments": args.to_string()}});
    let (port, h) = scripted(vec![
        json!({"role": "assistant", "content": "<think>plan</think>I look around.", "tool_calls": [
            call("c1", "case_overview", json!({})),
            call("c2", "search_records", json!({"limit": 2})),
            call("c3", "sql_query", json!({"sql": "SELECT count(*) AS n FROM artifacts"})),
            call("c4", "no_such_tool", json!({})),
        ]}),
        json!({"role": "assistant", "content": "<think>…</think>Found it."}),
    ])
    .await;
    set_up_local(&f, port).await;

    let (s, v) = send(
        &f.router,
        "POST",
        "/api/agent/runs",
        Some(json!({"conversationId": "c_server_1", "question": "  What is there?  "})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let run = v["runId"].as_str().unwrap().to_string();
    // Stored from the first moment.
    let (s, v) = send(
        &f.router,
        "GET",
        "/api/agent/conversations/c_server_1",
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["conversation"]["title"], "What is there?");
    assert_eq!(v["body"]["turns"][0]["question"], "What is there?");

    let turn = finished(&f, &run).await;
    assert_eq!(turn["status"], "done", "{turn}");
    assert_eq!(turn["answer"], "Found it.");
    assert_eq!(turn["model"], "m-a");
    assert_eq!(turn["tokens"], 10);
    let kinds: Vec<&str> = turn["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds[0], "llm_text");
    assert_eq!(kinds.iter().filter(|k| **k == "tool_call").count(), 4);
    assert_eq!(kinds.iter().filter(|k| **k == "tool_result").count(), 4);

    // A page that already has some steps gets only the new ones, plus the rest of the turn.
    let total = kinds.len();
    let (s, v) = send(
        &f.router,
        "GET",
        &format!("/api/agent/runs/{run}?since=3"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["stepsFrom"], 3);
    assert_eq!(
        v["turn"]["steps"],
        json!(turn["steps"].as_array().unwrap()[3..])
    );
    assert_eq!(v["turn"]["answer"], "Found it.");
    assert_eq!(v["done"], true);
    // More than there is: nothing new, and where the steps end.
    let at = std::time::Instant::now();
    let (_, v) = send(
        &f.router,
        "GET",
        &format!("/api/agent/runs/{run}?since=999&wait=20"),
        None,
    )
    .await;
    assert_eq!(v["stepsFrom"], total);
    assert_eq!(v["turn"]["steps"], json!([]));
    assert!(
        at.elapsed().as_secs() < 5,
        "a finished search does not wait"
    );

    // The second request carries what the tools found, with record keys to cite.
    let seen = h.await.unwrap();
    assert!(seen[0].contains("\"case_overview\""), "tools are offered");
    assert!(seen[0].contains("investigation assistant"));
    let second = &seen[1];
    assert!(second.contains("\\\"collections\\\""), "{second}");
    assert!(second.contains("\\\"recordKey\\\""), "{second}");
    assert!(second.contains("\\\"columns\\\":[\\\"n\\\"]"), "{second}");
    assert!(second.contains("Unknown tool no_such_tool"), "{second}");

    // In the conversation, without anybody having saved it from a page.
    let (_, v) = send(
        &f.router,
        "GET",
        "/api/agent/conversations/c_server_1",
        None,
    )
    .await;
    assert_eq!(v["body"]["turns"][0]["status"], "done");
    assert_eq!(v["body"]["turns"][0]["answer"], "Found it.");
    assert!(v["run"].is_null(), "no search runs any more");
    assert_eq!(v["conversation"]["author"], "Prüferin (search)");

    // Asking further sends the earlier question and answer along.
    let (port, h) = scripted(vec![json!({"role": "assistant", "content": "More."})]).await;
    set_up_local(&f, port).await;
    let (s, v) = send(
        &f.router,
        "POST",
        "/api/agent/runs",
        Some(json!({"conversationId": "c_server_1", "question": "And then?"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let turn = finished(&f, v["runId"].as_str().unwrap()).await;
    assert_eq!(turn["answer"], "More.");
    let seen = h.await.unwrap();
    assert!(seen[0].contains("What is there?") && seen[0].contains("Found it."));
    let (_, v) = send(
        &f.router,
        "GET",
        "/api/agent/conversations/c_server_1",
        None,
    )
    .await;
    assert_eq!(v["body"]["turns"].as_array().unwrap().len(), 2);
    assert_eq!(v["conversation"]["turns"], 2);
}

/// What the tools answered, by call ID, from the request that carries their results.
fn tool_results(request: &str) -> std::collections::HashMap<String, Value> {
    let body = &request[request.find("\r\n\r\n").unwrap() + 4..];
    let v: Value = serde_json::from_str(body).unwrap();
    v["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| {
            (
                m["tool_call_id"].as_str().unwrap().to_string(),
                serde_json::from_str(m["content"].as_str().unwrap()).unwrap(),
            )
        })
        .collect()
}

/// The search scope is a fixed AND condition for every tool: a tool filter narrows it and never
/// replaces it (deleted, collection, time), conversations count only their messages in the scope,
/// and the stored turn and the activity log keep the filters themselves.
#[tokio::test]
async fn tool_filters_never_widen_the_search_scope() {
    let f = fixture_as("Prüferin (scope)");
    let (scope, inside, _outside) = scoped_fixture(&f).await;
    let scope: serde_json::Map<String, Value> = scope
        .split('&')
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap();
            (k.to_string(), json!(v))
        })
        .collect();
    let call = |id: &str, name: &str, args: Value| json!({"id": id, "type": "function", "function": {"name": name, "arguments": args.to_string()}});
    let (port, h) = scripted(vec![
        json!({"role": "assistant", "content": "", "tool_calls": [
            call("all", "search_records", json!({})),
            call("deleted", "search_records", json!({"deleted": "exclude"})),
            call("other", "search_records", json!({"descriptionId": "android/org.example.browser/history"})),
            call("time", "search_records", json!({"from": "1990-01-01", "to": "2090-01-01"})),
            call("threads", "search_threads", json!({})),
            call("record", "get_record", json!({"recordKey": inside})),
        ]}),
        json!({"role": "assistant", "content": "Done."}),
    ])
    .await;
    set_up_local(&f, port).await;
    let (s, v) = send(
        &f.router,
        "POST",
        "/api/agent/runs",
        Some(json!({"conversationId": "c_scope_1", "question": "What is tagged?", "scope": scope, "scopeLabel": "Tagged"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let turn = finished(&f, v["runId"].as_str().unwrap()).await;
    assert_eq!(turn["status"], "done", "{turn}");
    assert_eq!(turn["scopeFilters"], Value::Object(scope.clone()));
    let seen = h.await.unwrap();
    let r = tool_results(&seen[1]);
    assert_eq!(r["all"]["total"], 1, "{}", r["all"]);
    assert_eq!(r["deleted"]["total"], 1, "{}", r["deleted"]);
    assert_eq!(r["other"]["total"], 0, "{}", r["other"]);
    assert_eq!(r["time"]["total"], 1, "{}", r["time"]);
    assert_eq!(r["threads"]["total"], 1, "{}", r["threads"]);
    assert_eq!(r["threads"]["threads"][0]["messages"], 1);
    assert_eq!(r["threads"]["threads"][0]["thread"], "Bergtour Planung");
    // File system times are seconds: the chat database is from March 2026, not from 1970.
    let file = &r["record"]["sourceFile"];
    assert!(
        file["mtime"]
            .as_str()
            .unwrap()
            .starts_with("2026-03-10T08:00:00"),
        "{file}"
    );
    assert!(file["btime"].is_null());
    // The log says which filters the question was asked in.
    let (_, v) = send(&f.router, "GET", "/api/activity", None).await;
    let asked = v.to_string();
    assert!(
        asked.contains("[search scope: dedupe=1&tagMode=with&tags="),
        "{asked}"
    );

    // A scope of deleted records only: asking for the others gives nothing; a scope of one
    // collection: another collection gives nothing.
    for (scope, args) in [
        (json!({"deleted": "only"}), json!({"deleted": "exclude"})),
        (
            json!({"description": CHAT_DESC}),
            json!({"descriptionId": "android/org.example.browser/history"}),
        ),
        (
            json!({"description": CHAT_DESC}),
            json!({"category": "browser_history"}),
        ),
        (
            json!({"from": "1000", "to": "2000"}),
            json!({"from": "2000-01-01", "to": "2030-01-01"}),
        ),
    ] {
        let (port, h) = scripted(vec![
            json!({"role": "assistant", "content": "", "tool_calls": [call("x", "search_records", args.clone())]}),
            json!({"role": "assistant", "content": "Done."}),
        ])
        .await;
        set_up_local(&f, port).await;
        let id = format!("c_scope_{}", rand_id(&args));
        let (s, v) = send(
            &f.router,
            "POST",
            "/api/agent/runs",
            Some(json!({"conversationId": id, "question": "Q", "scope": scope})),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let turn = finished(&f, v["runId"].as_str().unwrap()).await;
        assert_eq!(turn["status"], "done", "{turn}");
        let seen = h.await.unwrap();
        let r = tool_results(&seen[1]);
        assert_eq!(r["x"]["total"], 0, "{scope} {args}: {}", r["x"]);
        assert!(
            seen[0].contains("narrow the scope"),
            "the prompt names the scope"
        );
    }
}

/// A conversation ID from the arguments of a case (letters and digits only).
fn rand_id(v: &Value) -> String {
    v.to_string()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(40)
        .collect()
}

/// A search can be stopped; one search per conversation; nothing starts without a model.
#[tokio::test]
async fn a_search_on_the_server_can_be_cancelled() {
    let f = fixture_as("Prüferin (cancel)");
    let start = json!({"conversationId": "c_server_2", "question": "x"});
    let (s, v) = send(&f.router, "POST", "/api/agent/runs", Some(start.clone())).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    let (s, _) = send(
        &f.router,
        "GET",
        "/api/agent/conversations/c_server_2",
        None,
    )
    .await;
    assert_eq!(
        s,
        StatusCode::NOT_FOUND,
        "nothing is stored for a search that never began"
    );

    // A model that takes the question and never answers.
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let hold = tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        let _ = read_request(&mut s).await;
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
    });
    set_up_local(&f, port).await;
    let (s, v) = send(&f.router, "POST", "/api/agent/runs", Some(start.clone())).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let run = v["runId"].as_str().unwrap().to_string();
    let (_, v) = send(
        &f.router,
        "GET",
        "/api/agent/conversations/c_server_2",
        None,
    )
    .await;
    assert_eq!(
        v["run"],
        run.as_str(),
        "a page that opens the conversation follows the search"
    );
    let (s, v) = send(&f.router, "POST", "/api/agent/runs", Some(start)).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    let (s, _) = send(&f.router, "GET", "/api/agent/runs/unknown", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    let (s, _) = send(
        &f.router,
        "POST",
        &format!("/api/agent/runs/{run}/cancel"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let turn = finished(&f, &run).await;
    assert_eq!(turn["status"], "cancelled", "{turn}");
    let (_, v) = send(
        &f.router,
        "GET",
        "/api/agent/conversations/c_server_2",
        None,
    )
    .await;
    assert_eq!(v["body"]["turns"][0]["status"], "cancelled");
    assert!(v["run"].is_null());
    hold.abort();
}

/// One person has at most four searches running at once, over all cases of the process; the
/// fifth is refused until one ends. (The other tests ask as persons of their own, so this cap is
/// never reached by tests running in parallel.)
#[tokio::test]
async fn one_person_runs_at_most_four_searches_at_once() {
    let f = fixture_as("Prüferin (cap)");
    // A model that takes every question and never answers.
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let hold = tokio::spawn(async move {
        let mut open = Vec::new();
        loop {
            let (s, _) = l.accept().await.unwrap();
            open.push(s);
        }
    });
    set_up_local(&f, port).await;
    let mut runs = Vec::new();
    for i in 0..4 {
        let (s, v) = send(
            &f.router,
            "POST",
            "/api/agent/runs",
            Some(ask(&format!("c_cap_{i}"), "x")),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "search {i}: {v}");
        runs.push(v["runId"].as_str().unwrap().to_string());
    }
    let (s, v) = send(
        &f.router,
        "POST",
        "/api/agent/runs",
        Some(ask("c_cap_4", "x")),
    )
    .await;
    assert_eq!(s, StatusCode::TOO_MANY_REQUESTS, "{v}");
    // Another person on the same machine is not held up by it.
    let other = fixture_as("Prüferin (cap, other)");
    set_up_local(&other, port).await;
    let (s, v) = send(
        &other.router,
        "POST",
        "/api/agent/runs",
        Some(ask("c_cap_o", "x")),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let other_run = v["runId"].as_str().unwrap().to_string();
    // One ends: the next may start.
    let (s, _) = send(
        &f.router,
        "POST",
        &format!("/api/agent/runs/{}/cancel", runs[0]),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert_eq!(finished(&f, &runs[0]).await["status"], "cancelled");
    let (s, v) = send(
        &f.router,
        "POST",
        "/api/agent/runs",
        Some(ask("c_cap_4", "x")),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    runs[0] = v["runId"].as_str().unwrap().to_string();
    for (fx, run) in runs
        .iter()
        .map(|r| (&f, r))
        .chain(std::iter::once((&other, &other_run)))
    {
        send(
            &fx.router,
            "POST",
            &format!("/api/agent/runs/{run}/cancel"),
            None,
        )
        .await;
        assert_eq!(finished(fx, run).await["status"], "cancelled");
    }
    hold.abort();
}

/// Every model call is attested on the server (time UTC, reported model, host, hashes of request
/// and response); a page cannot replace the stored answer.
#[tokio::test]
async fn answers_are_tied_to_attested_model_calls() {
    let f = fixture_as("Prüferin (attested)");
    let (port, h) = scripted(vec![
        json!({"role": "assistant", "content": "<think>x</think>Attested answer."}),
    ])
    .await;
    set_up_local(&f, port).await;
    let (s, v) = send(
        &f.router,
        "POST",
        "/api/agent/runs",
        Some(json!({"conversationId": "c_att", "question": "Who?"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let turn = finished(&f, v["runId"].as_str().unwrap()).await;
    assert_eq!(turn["attested"], true, "{turn}");
    let seen = h.await.unwrap();
    let req_body = &seen[0][seen[0].find("\r\n\r\n").unwrap() + 4..];
    let sha = |b: &[u8]| {
        use sha2::{Digest, Sha256};
        Sha256::digest(b)
            .iter()
            .map(|x| format!("{x:02x}"))
            .collect::<String>()
    };
    let call = &turn["calls"][0];
    assert_eq!(call["model"], "m-a");
    assert_eq!(call["host"], format!("127.0.0.1:{port}"));
    assert_eq!(call["requestSha256"], sha(req_body.as_bytes()));
    assert_eq!(call["contentSha256"], sha(b"Attested answer."));
    assert!(call["atUtc"].as_str().unwrap().ends_with('Z'));
    assert_eq!(
        turn["attestation"]["responseSha256"],
        call["responseSha256"]
    );

    let (_, v) = send(&f.router, "GET", "/api/agent/conversations/c_att", None).await;
    let mut body = v["body"].clone();
    assert_eq!(body["turns"][0]["attested"], true);

    // A page cannot store the conversation with the answer changed or a label of its own:
    // there is no route for it, and the stored turn stays as the server wrote it.
    body["turns"][0]["answer"] = json!("Edited answer.");
    let (s, _) = send(
        &f.router,
        "PUT",
        "/api/agent/conversations/c_att",
        Some(json!({"title": "Who?", "turns": 1, "body": body})),
    )
    .await;
    assert_eq!(s, StatusCode::METHOD_NOT_ALLOWED);
    let (_, v) = send(&f.router, "GET", "/api/agent/conversations/c_att", None).await;
    assert_eq!(v["body"]["turns"][0]["answer"], "Attested answer.");
    assert_eq!(v["body"]["turns"][0]["attested"], true);
}

/// Following a search waits on the server for the next change instead of asking every 700 ms:
/// without a change the answer comes when `wait` is over, a change (here: the end) answers at once.
#[tokio::test]
async fn following_a_search_waits_for_changes() {
    let f = fixture_as("Prüferin (follow)");
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let hold = tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        let _ = read_request(&mut s).await;
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
    });
    set_up_local(&f, port).await;
    let (s, v) = send(
        &f.router,
        "POST",
        "/api/agent/runs",
        Some(json!({"conversationId": "c_server_3", "question": "x"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let run = v["runId"].as_str().unwrap().to_string();

    // Nothing happens: the answer comes after the wait, with nothing new.
    let at = std::time::Instant::now();
    let (s, v) = send(
        &f.router,
        "GET",
        &format!("/api/agent/runs/{run}?since=0&wait=1"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert!(at.elapsed() >= std::time::Duration::from_millis(900));
    assert_eq!(v["done"], false);
    assert_eq!(v["stepsFrom"], 0);
    assert_eq!(v["turn"]["status"], "running");

    // A waiting page learns of the end at once.
    let router = f.router.clone();
    let uri = format!("/api/agent/runs/{run}?since=0&wait=20");
    let waiting = tokio::spawn(async move {
        let at = std::time::Instant::now();
        let r = send(&router, "GET", &uri, None).await;
        (at.elapsed(), r)
    });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let (s, _) = send(
        &f.router,
        "POST",
        &format!("/api/agent/runs/{run}/cancel"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (took, (s, v)) = waiting.await.unwrap();
    assert_eq!(s, StatusCode::OK, "{v}");
    assert!(took.as_secs() < 10, "woken by the change, not by the wait");
    // The first change may be the status before the turn is stored; the end follows.
    let turn = if v["done"] == true {
        v["turn"].clone()
    } else {
        finished(&f, &run).await
    };
    assert_eq!(turn["status"], "cancelled", "{turn}");
    hold.abort();
}
