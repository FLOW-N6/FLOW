//! Embeddings (ADR 0080) end to end against a stand-in for the embedding service: creating
//! them for a case, continuing, the two request forms, and search by meaning in the viewer.

#![allow(clippy::unwrap_used)]

mod support;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use flown6_ai::settings::AiSettings;
use flown6_view::ViewOptions;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use support::demo;
use tower::ServiceExt;

const DIM: usize = 96;

/// A direction per word: texts that share words lie close together.
fn bag(text: &str) -> Vec<f32> {
    let mut v = vec![0f32; DIM];
    for w in text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() > 1)
    {
        let mut h: u64 = 1469598103934665603;
        for b in w.to_lowercase().bytes() {
            h = (h ^ u64::from(b)).wrapping_mul(1099511628211);
        }
        v[(h % DIM as u64) as usize] += 1.0;
        v[((h >> 20) % DIM as u64) as usize] += 0.5;
    }
    if v.iter().all(|x| *x == 0.0) {
        v[0] = 1.0;
    }
    v
}

struct Service {
    port: u16,
    requests: Arc<AtomicUsize>,
    images: Arc<AtomicUsize>,
}

/// Minimal HTTP service with `/v1/embeddings`. `messages`: whether it knows that form.
fn service(messages: bool) -> Service {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(AtomicUsize::new(0));
    let images = Arc::new(AtomicUsize::new(0));
    let (r2, i2) = (requests.clone(), images.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let (r3, i3) = (r2.clone(), i2.clone());
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 8192];
                let (head, mut body) = loop {
                    let n = s.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break (
                            String::from_utf8_lossy(&buf[..at]).to_lowercase(),
                            buf[at + 4..].to_vec(),
                        );
                    }
                };
                let len: usize = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse().ok())
                    .unwrap_or(0);
                while body.len() < len {
                    let n = s.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    body.extend_from_slice(&tmp[..n]);
                }
                r3.fetch_add(1, Ordering::Relaxed);
                let req: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let (status, answer) = if let Some(m) = req.get("messages") {
                    if !messages {
                        (
                            400,
                            json!({ "error": { "message": "'input' is required" } }),
                        )
                    } else {
                        let part = &m[1]["content"][0];
                        let v = match part["type"].as_str() {
                            Some("image_url") => {
                                i3.fetch_add(1, Ordering::Relaxed);
                                bag(&part["image_url"]["url"].as_str().unwrap_or("")[..64])
                            }
                            _ => bag(part["text"].as_str().unwrap_or("")),
                        };
                        (200, json!({ "data": [{ "index": 0, "embedding": v }] }))
                    }
                } else {
                    let data: Vec<Value> = req["input"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .enumerate()
                                .map(|(i, t)| json!({ "index": i, "embedding": bag(t.as_str().unwrap_or("")) }))
                                .collect()
                        })
                        .unwrap_or_default();
                    (200, json!({ "data": data }))
                };
                let text = answer.to_string();
                let _ = write!(
                    s,
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
                    text.len()
                );
            });
        }
    });
    Service {
        port,
        requests,
        images,
    }
}

fn settings(cfg: &Path, port: u16, model: &str) -> AiSettings {
    let mut s = AiSettings::default();
    s.merge_from_ui(&json!({
        "enabled": true,
        "embeddings": {
            "provider": "endpoint",
            // No path: the usual `/v1` is added.
            "endpoint": { "baseUrl": format!("http://127.0.0.1:{port}"), "model": model, "parallel": 3 },
            "dimensions": 64,
            "minChars": 6,
        },
    }))
    .unwrap();
    std::fs::create_dir_all(cfg).unwrap();
    s.write(cfg).unwrap();
    s
}

fn embed(case: &Path, s: &AiSettings, redo: bool) -> flown6_ai::Result<flown6_ai::embed::Summary> {
    let vectors = flown6_case::vectors::default_vectors(case);
    let sidecar = flown6_case::store::default_notes(case);
    flown6_ai::embed::run(
        &flown6_ai::embed::Options {
            case,
            vectors: &vectors,
            sidecar: Some(&sidecar),
            settings: s,
            author: "tester",
            only: None,
            redo,
            limit: None,
            reuse: &[],
        },
        &mut |_| {},
        &mut |_| {},
        &AtomicBool::new(false),
    )
}

async fn get(r: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let resp = r
        .clone()
        .oneshot(Request::get(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

async fn post(r: &axum::Router, uri: &str, body: Value) -> (StatusCode, Value) {
    let resp = r
        .clone()
        .oneshot(
            Request::post(uri)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

/// A language model that says what is scripted, one message per request; the request bodies.
fn model_stub(messages: Vec<Value>) -> (u16, Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let s2 = seen.clone();
    std::thread::spawn(move || {
        for m in messages {
            let Ok((mut s, _)) = listener.accept() else {
                return;
            };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 8192];
            let body = loop {
                let n = s.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    return;
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..at]).to_lowercase();
                    let len: usize = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse().ok())
                        .unwrap_or(0);
                    if buf.len() >= at + 4 + len {
                        break String::from_utf8_lossy(&buf[at + 4..at + 4 + len]).to_string();
                    }
                }
            };
            s2.lock().unwrap().push(body);
            let text = json!({"model": "m", "choices": [{"message": m, "finish_reason": "stop"}]})
                .to_string();
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
                text.len()
            );
        }
    });
    (port, seen)
}

fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn embeddings_are_created_continued_and_searched() {
    let dir = tempfile::tempdir().unwrap();
    let d = demo::build(&dir.path().join("case.db"));
    let cfg = dir.path().join("cfg");
    let svc = service(true);
    let s = settings(&cfg, svc.port, "mock-embed");
    let case = d.case.clone();
    let case_sha = |p: &Path| flown6_ai::sha256_hex(&std::fs::read(p).unwrap());
    let before = case_sha(&case);

    // No embeddings yet: the viewer says so and search answers 404.
    let mut opts = ViewOptions::new(&case);
    opts.config_dir = Some(cfg.clone());
    let router = flown6_view::router(flown6_view::prepare(&opts).unwrap());
    let (_, st) = get(&router, "/api/embed/status").await;
    assert_eq!(st["available"], false, "{st}");
    assert_eq!(st["configured"], true, "{st}");
    let (code, _) = get(&router, "/api/embed/search?q=anything").await;
    assert_eq!(code, StatusCode::NOT_FOUND);

    let (c2, s2) = (case.clone(), s.clone());
    let sum = tokio::task::spawn_blocking(move || embed(&c2, &s2, false))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(sum.format, "messages");
    assert_eq!(sum.dimensions, 64, "shortened to the wanted length");
    assert!(sum.texts_new > 5, "{sum:?}");
    assert_eq!(sum.errors, 0, "{sum:?}");
    assert_eq!(svc.images.load(Ordering::Relaxed) as u64, sum.images_new);
    assert_eq!(case_sha(&case), before, "the case file is only read");
    assert!(flown6_case::vectors::default_vectors(&case).is_file());

    // Again: nothing new is asked for (only the probe).
    let asked = svc.requests.load(Ordering::Relaxed);
    let (c2, s2) = (case.clone(), s.clone());
    let again = tokio::task::spawn_blocking(move || embed(&c2, &s2, false))
        .await
        .unwrap()
        .unwrap();
    assert_eq!((again.texts_new, again.images_new), (0, 0), "{again:?}");
    // Counted per record; several records can share one text.
    assert!(again.texts_known >= sum.texts_new, "{again:?}");
    assert_eq!(svc.requests.load(Ordering::Relaxed), asked + 1);

    // The viewer: status and search by a record's own words find that record first.
    let (_, st) = get(&router, "/api/embed/status").await;
    assert_eq!(st["available"], true, "{st}");
    assert_eq!(st["model"]["model"], "mock-embed");
    assert_eq!(st["counts"]["texts"], sum.texts_new);
    let (_, page) = get(&router, "/api/artifacts?limit=200").await;
    let pick = page["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| {
            let text = flown6_ai::embed::text_of(&r["data"], None, 6)?;
            (text.split_whitespace().count() >= 6).then(|| (r.clone(), text))
        })
        .next()
        .expect("a record with text");
    let (code, found) = get(
        &router,
        &format!("/api/embed/search?q={}&limit=5", enc(&pick.1)),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{found}");
    let hits = found["hits"].as_array().unwrap();
    assert!(!hits.is_empty());
    assert!(hits[0]["score"].as_f64().unwrap() > 0.95, "{found}");
    assert!(
        hits.iter().any(|h| h["recordKey"] == pick.0["recordKey"]),
        "{found}"
    );
    assert!(hits[0]["summary"].is_string() && hits[0]["id"].is_i64());
    let top = hits[0]["score"].as_f64().unwrap();
    assert!(
        hits.iter().all(|h| h["score"].as_f64().unwrap() <= top),
        "best first"
    );

    // The agent's `semantic_search` with a search scope: only hits within it, although the
    // record matches best in the whole case.
    let model = model_stub(vec![
        json!({"role": "assistant", "content": "", "tool_calls": [
            {"id": "s", "type": "function", "function": {"name": "semantic_search", "arguments": json!({"query": pick.1}).to_string()}},
        ]}),
        json!({"role": "assistant", "content": "Done."}),
    ]);
    let (code, v) = post(
        &router,
        "/api/agent/config",
        json!({"provider": "local", "baseUrl": format!("http://127.0.0.1:{}/v1", model.0), "model": "m"}),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let other = if pick.0["descriptionId"] == "android/org.example.notes/notes" {
        "android/org.example.browser/history"
    } else {
        "android/org.example.notes/notes"
    };
    let (code, v) = post(
        &router,
        "/api/agent/runs",
        json!({"conversationId": "c_sem", "question": "Q", "scope": {"description": other}}),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let run = v["runId"].as_str().unwrap().to_string();
    for _ in 0..400 {
        let (_, v) = get(&router, &format!("/api/agent/runs/{run}")).await;
        if v["done"] == true {
            assert_eq!(v["turn"]["status"], "done", "{v}");
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let seen = model.1.lock().unwrap().clone();
    assert_eq!(seen.len(), 2, "{seen:?}");
    let body: Value = serde_json::from_str(&seen[1]).unwrap();
    let result: Value = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .map(|m| serde_json::from_str(m["content"].as_str().unwrap()).unwrap())
        .unwrap();
    assert!(result["note"].is_string(), "{result}");
    let in_scope = |k: &Value| {
        page["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["recordKey"] == *k && r["descriptionId"] == other)
    };
    for h in result["hits"].as_array().unwrap() {
        assert!(h["recordKey"] != pick.0["recordKey"], "{result}");
        assert!(in_scope(&h["recordKey"]), "{h} lies outside {other}");
        assert!(h["score"].as_f64().unwrap() <= 1.0, "{h}");
    }

    // Similar to a record: from the stored vectors, the record itself is not listed.
    let key = pick.0["recordKey"].as_str().unwrap();
    let asked = svc.requests.load(Ordering::Relaxed);
    let (code, sim) = get(
        &router,
        &format!("/api/embed/similar?key={}&limit=5", enc(key)),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{sim}");
    assert!(
        sim["hits"]
            .as_array()
            .unwrap()
            .iter()
            .all(|h| h["recordKey"] != key)
    );
    // Without `kind`: only vectors of the record's own kind (here its text) are compared.
    assert!(
        sim["hits"]
            .as_array()
            .unwrap()
            .iter()
            .all(|h| h["kind"] == "text"),
        "{sim}"
    );
    // All kinds only when asked for explicitly.
    let (code, all) = get(
        &router,
        &format!("/api/embed/similar?key={}&limit=50&cross=1", enc(key)),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{all}");
    assert_eq!(
        svc.requests.load(Ordering::Relaxed),
        asked,
        "no request to the service"
    );
    let (code, _) = get(&router, "/api/embed/search?q=x&kind=video").await;
    assert_eq!(code, StatusCode::BAD_REQUEST);

    // Another model: refused until the embeddings are computed again.
    let other = settings(&cfg, svc.port, "another-model");
    let (c2, o2) = (case.clone(), other.clone());
    let err = tokio::task::spawn_blocking(move || embed(&c2, &o2, false))
        .await
        .unwrap()
        .unwrap_err();
    assert!(err.to_string().contains("mock-embed"), "{err}");
    let (code, e) = get(&router, "/api/embed/search?q=station").await;
    assert_eq!(
        code,
        StatusCode::CONFLICT,
        "settings name another model: {e}"
    );

    // A service that only knows `input`: texts in batches, images are left out with a reason.
    let plain = service(false);
    let s3 = settings(&cfg, plain.port, "text-only");
    let c2 = case.clone();
    let sum3 = tokio::task::spawn_blocking(move || embed(&c2, &s3, true))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(sum3.format, "input");
    assert_eq!(
        sum3.texts_new, sum.texts_new,
        "computed again for the new model"
    );
    assert_eq!(sum3.images_new, 0);
    assert!(sum3.images_note.is_some());
    assert!(
        (plain.requests.load(Ordering::Relaxed) as u64) < sum3.texts_new,
        "texts go in batches"
    );
    let (code, found) = get(
        &router,
        &format!("/api/embed/search?q={}&limit=3", enc(&pick.1)),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{found}");
    assert!(
        found["hits"][0]["score"].as_f64().unwrap() > 0.95,
        "{found}"
    );

    // What was sent where is in the activity log of the case.
    let (_, act) = get(&router, "/api/activity").await;
    assert!(act.to_string().contains("ai.embed"), "{act}");

    // `--limit` caps how many new vectors are created (also when smaller than one batch).
    let (c2, s4) = (case.clone(), s.clone());
    let limited = tokio::task::spawn_blocking(move || {
        let vectors = flown6_case::vectors::default_vectors(&c2);
        flown6_ai::embed::run(
            &flown6_ai::embed::Options {
                case: &c2,
                vectors: &vectors,
                sidecar: None,
                settings: &s4,
                author: "tester",
                only: None,
                redo: true,
                limit: Some(3),
                reuse: &[],
            },
            &mut |_| {},
            &mut |_| {},
            &AtomicBool::new(false),
        )
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(limited.texts_new + limited.images_new, 3, "{limited:?}");
}

/// A case folder with several exhibits gets one vector file next to its index. What an exhibit
/// already has is taken over, not asked from the service again; search by meaning then works
/// over all exhibits with the keys of the case.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_case_with_several_exhibits_takes_over_the_vectors_of_its_exhibits() {
    use flown6_case::fall::Fall;
    let dir = tempfile::tempdir().unwrap();
    let a = demo::build(&dir.path().join("a/case.db")).case.clone();
    let b = demo::build(&dir.path().join("b/case.db")).case.clone();
    let cfg = dir.path().join("cfg");
    let svc = service(true);
    let s = settings(&cfg, svc.port, "mock-embed");

    // Only the first exhibit has embeddings.
    let (a2, s2) = (a.clone(), s.clone());
    let first = tokio::task::spawn_blocking(move || embed(&a2, &s2, false))
        .await
        .unwrap()
        .unwrap();
    assert!(first.texts_new > 5, "{first:?}");

    let fall_dir = dir.path().join("fall");
    let mut f = Fall::create(&fall_dir, "Testfall", None).unwrap();
    f.add_exhibit("A1", "Gerät 1", &a, None, "test").unwrap();
    f.add_exhibit("A2", "Gerät 2", &b, None, "test").unwrap();
    f.build_index(&mut |_| {}).unwrap();

    let t = flown6_ai::embed::target(&fall_dir).unwrap();
    assert_eq!(t.case, f.index_path());
    assert_eq!(t.reuse.len(), 1, "one exhibit has a vector file");
    assert!(t.vectors.starts_with(&fall_dir));
    let asked = svc.requests.load(Ordering::Relaxed);
    let (t2, s2) = (
        (
            t.case.clone(),
            t.vectors.clone(),
            t.sidecar.clone(),
            t.reuse.clone(),
        ),
        s.clone(),
    );
    let sum = tokio::task::spawn_blocking(move || {
        flown6_ai::embed::run(
            &flown6_ai::embed::Options {
                case: &t2.0,
                vectors: &t2.1,
                sidecar: Some(&t2.2),
                settings: &s2,
                author: "tester",
                only: None,
                redo: false,
                limit: None,
                reuse: &t2.3,
            },
            &mut |_| {},
            &mut |_| {},
            &AtomicBool::new(false),
        )
    })
    .await
    .unwrap()
    .unwrap();
    // Both exhibits hold the same contents: everything comes from the first one's file.
    assert_eq!(sum.reused, first.texts_new + first.images_new, "{sum:?}");
    assert_eq!(
        (sum.texts_new, sum.images_new, sum.errors),
        (0, 0, 0),
        "{sum:?}"
    );
    assert_eq!(
        svc.requests.load(Ordering::Relaxed),
        asked + 1,
        "only the probe went to the service"
    );

    // The viewer on the case folder searches over both exhibits.
    let mut opts = ViewOptions::new(&fall_dir);
    opts.config_dir = Some(cfg.clone());
    let router = flown6_view::router(flown6_view::prepare(&opts).unwrap());
    let (_, st) = get(&router, "/api/embed/status").await;
    assert_eq!(st["available"], true, "{st}");
    assert_eq!(st["counts"]["texts"], first.texts_new);
    let (_, page) = get(&router, "/api/artifacts?limit=400").await;
    let rows = page["rows"].as_array().unwrap();
    let (row, text) = rows
        .iter()
        .filter_map(|r| {
            let text = flown6_ai::embed::text_of(&r["data"], None, 6)?;
            (text.split_whitespace().count() >= 6).then(|| (r.clone(), text))
        })
        .next()
        .expect("a record with text");
    let (code, found) = get(
        &router,
        &format!("/api/embed/search?q={}&limit=10", enc(&text)),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{found}");
    let hits = found["hits"].as_array().unwrap();
    assert!(
        hits.iter().any(|h| h["recordKey"] == row["recordKey"]),
        "{found}"
    );
    // The same text exists in both exhibits: two records of the case, one vector.
    let keys: std::collections::HashSet<&str> = rows
        .iter()
        .filter_map(|r| r["recordKey"].as_str())
        .collect();
    let best: Vec<&Value> = hits
        .iter()
        .filter(|h| h["score"].as_f64().unwrap() > 0.95)
        .collect();
    assert!(best.len() >= 2, "{found}");
    assert!(
        best.iter()
            .all(|h| keys.contains(h["recordKey"].as_str().unwrap())),
        "hits carry keys of the case, not of an exhibit"
    );
}

/// A service that accepts the connection and never answers: the run reports that it is asking
/// the service, and cancelling ends it at once instead of after the request timeout.
#[test]
fn cancelling_ends_a_run_stuck_on_a_silent_service() {
    let dir = tempfile::tempdir().unwrap();
    let case = demo::build(&dir.path().join("case.db")).case.clone();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let mut open = vec![];
        for s in listener.incoming().flatten() {
            open.push(s);
        }
    });
    let s = settings(&dir.path().join("cfg"), port, "silent");
    let cancel = Arc::new(AtomicBool::new(false));
    let c2 = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(800));
        c2.store(true, Ordering::Relaxed);
    });
    let started = std::time::Instant::now();
    let vectors = flown6_case::vectors::default_vectors(&case);
    let mut phases = vec![];
    let sum = flown6_ai::embed::run(
        &flown6_ai::embed::Options {
            case: &case,
            vectors: &vectors,
            sidecar: None,
            settings: &s,
            author: "tester",
            only: None,
            redo: false,
            limit: None,
            reuse: &[],
        },
        &mut |p| phases.push(p.phase.clone()),
        &mut |_| {},
        &cancel,
    )
    .unwrap();
    assert!(sum.cancelled, "{sum:?}");
    assert_eq!(phases, ["probe"]);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
}

/// A cloud embedding service needs the consent of this case for exactly its host: without it
/// neither a run nor a search text leaves the computer, whoever asks (ADR 0080 addendum
/// 2026-12-26). `.invalid` never resolves: an attempt to connect shows as an error of the service.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cloud_service_needs_the_consent_of_the_case() {
    let dir = tempfile::tempdir().unwrap();
    let case = demo::build(&dir.path().join("case.db")).case.clone();
    let cfg = dir.path().join("cfg");
    // Embeddings from a local service first: no consent needed, none asked for.
    let svc = service(true);
    let local = settings(&cfg, svc.port, "mock-embed");
    let mut opts = ViewOptions::new(&case);
    opts.config_dir = Some(cfg.clone());
    let r = flown6_view::router(flown6_view::prepare(&opts).unwrap());
    let (_, st) = get(&r, "/api/embed/status").await;
    assert_eq!(st["caseMissingConsent"], json!([]), "{st}");
    let c2 = case.clone();
    tokio::task::spawn_blocking(move || embed(&c2, &local, false))
        .await
        .unwrap()
        .unwrap();

    let cloud = |host: &str, approved: bool| {
        let mut s = AiSettings::read(Some(&cfg));
        s.merge_from_ui(
            &json!({ "embeddings": { "endpoint": { "baseUrl": format!("https://{host}/v1") } } }),
        )
        .unwrap();
        s.set_consent(host, approved, "admin");
        s.write(&cfg).unwrap();
        s
    };
    // Not approved in the settings.
    cloud("a.invalid", false);
    let (code, v) = post(&r, "/api/embed/run", json!({})).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "{v}");

    // Approved in the settings, not for this case.
    let s = cloud("a.invalid", true);
    let (_, st) = get(&r, "/api/embed/status").await;
    assert_eq!(st["missingConsent"], json!([]), "{st}");
    assert_eq!(st["caseMissingConsent"], json!(["a.invalid"]), "{st}");
    let refused = |v: &Value| {
        let e = v["error"].as_str().unwrap();
        assert!(
            e.contains("a.invalid") && e.contains("for this case"),
            "{e}"
        );
    };
    let (code, v) = post(&r, "/api/embed/run", json!({})).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "{v}");
    refused(&v);
    let (code, v) = get(&r, "/api/embed/search?q=harbour").await;
    assert_eq!(code, StatusCode::CONFLICT, "{v}");
    refused(&v);
    // The run itself refuses too (Processing, command line), also without a sidecar to ask.
    let (c2, s2) = (case.clone(), s.clone());
    let e = tokio::task::spawn_blocking(move || embed(&c2, &s2, false))
        .await
        .unwrap()
        .expect_err("no consent");
    assert!(e.to_string().contains("for this case"), "{e}");

    // The consent of the enrichment for the same host does not cover embeddings.
    let side = flown6_case::store::default_notes(&case);
    let n = flown6_case::notes::Notes::open_unbound(&side).unwrap();
    n.set_ai_consent("a.invalid", true, "pia").unwrap();
    let (code, _) = get(&r, "/api/embed/search?q=harbour").await;
    assert_eq!(code, StatusCode::CONFLICT);

    // Approved for this case: recorded and logged; now the service is asked.
    let (code, v) = post(&r, "/api/embed/consent", json!({ "on": true })).await;
    assert_eq!(code, StatusCode::OK, "{v}");
    assert_eq!(v["caseMissingConsent"], json!([]));
    assert!(n.embed_consent("a.invalid").unwrap().is_some());
    let (_, log) = get(&r, "/api/activity").await;
    assert!(
        log.to_string().contains("granted (search by meaning)"),
        "{log}"
    );
    let (code, v) = get(&r, "/api/embed/search?q=harbour").await;
    assert_eq!(code, StatusCode::BAD_GATEWAY, "{v}");

    // Another host asks again; revoking closes the first one.
    cloud("b.invalid", true);
    let (_, st) = get(&r, "/api/embed/status").await;
    assert_eq!(st["caseMissingConsent"], json!(["b.invalid"]), "{st}");
    let (code, _) = get(&r, "/api/embed/search?q=harbour").await;
    assert_eq!(code, StatusCode::CONFLICT);
    cloud("a.invalid", true);
    let (_, v) = post(&r, "/api/embed/consent", json!({ "on": false })).await;
    assert_eq!(v["caseMissingConsent"], json!(["a.invalid"]));
}
