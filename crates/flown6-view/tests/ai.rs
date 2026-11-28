//! AI enrichment (ADR 0071) end to end: a chat case with voice messages, OpenAI-compatible
//! transcription and LibreTranslate-compatible translation as local stubs (no network to the
//! outside), the run from the viewer, display, search, filter, discarding.
//!
//! `FLOWN6_AI_KEEP_CASE=<folder>` keeps the case there (e.g. to try `flowN6 enrich` with a real
//! model on it); `FLOWN6_AI_SPEECH=<wav>` uses this recording as the first voice message.

#![allow(clippy::unwrap_used)]

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use flown6_case::{ArtifactRow, CaseWriter, MediaMatch, MediaRow, SourceFileRow};
use flown6_view::ViewOptions;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

const CHAT: &str = r#"schema: 1
id: android/org.example.chat/messages
version: 1
title: Example Chat – messages
status: tested
app: { package: org.example.chat, name: Example Chat, versions: ["4.2.0"] }
platform: android
category: messaging
source:
  kind: sqlite
  path_glob: "data/data/org.example.chat/databases/chat.db"
  query: "SELECT m._id AS id, m.ts, c.title AS chat, m.sender, m.body, m.from_me, m.attachment FROM messages m JOIN chats c ON c._id = m.chat_id"
fields:
  id:         { from: id, type: string, key: true }
  timestamp:  { from: ts, type: datetime, format: unix_ms, tz: utc, label: Time }
  chat:       { from: chat, type: string, label: Conversation }
  sender:     { from: sender, type: string, label: Sender }
  body:       { from: body, type: string, label: Message }
  outgoing:   { from: from_me, type: boolean, label: Outgoing }
  attachment: { from: attachment, type: media_ref, nullable: true, label: Attachment }
views:
  chat: { thread: chat, sender: sender, body: body, time: timestamp, direction: outgoing, media: attachment }
fixtures: [fixtures/org.example.chat/4.2.0/chat.db]
ground_truth: [truth/org.example.chat/4.2.0/truth.jsonl]
"#;

/// 2026-03-01T08:00:00Z.
const T0: i64 = 1_772_352_000_000;

fn iso(ms: i64) -> String {
    let s = ms / 1000;
    let (h, m, sec) = ((s / 3600) % 24, (s / 60) % 60, s % 60);
    format!("2026-03-01T{h:02}:{m:02}:{sec:02}Z")
}

fn md5_hex(data: &[u8]) -> String {
    use md5::{Digest, Md5};
    flown6_catalog::hex(&Md5::digest(data))
}

/// A WAV with a tone (the stub does not listen; the local engine with a real model gets
/// `FLOWN6_AI_SPEECH`).
fn wav(seconds: f32, freq: f32) -> Vec<u8> {
    let n = (16_000.0 * seconds) as u32;
    let mut b = b"RIFF".to_vec();
    b.extend((36 + n * 2).to_le_bytes());
    b.extend(b"WAVEfmt ");
    b.extend(16u32.to_le_bytes());
    b.extend(1u16.to_le_bytes());
    b.extend(1u16.to_le_bytes());
    b.extend(16_000u32.to_le_bytes());
    b.extend(32_000u32.to_le_bytes());
    b.extend(2u16.to_le_bytes());
    b.extend(16u16.to_le_bytes());
    b.extend(b"data");
    b.extend((n * 2).to_le_bytes());
    for i in 0..n {
        let v = ((i as f32 * freq * 2.0 * std::f32::consts::PI / 16_000.0).sin() * 8000.0) as i16;
        b.extend(v.to_le_bytes());
    }
    b
}

struct Built {
    case: PathBuf,
    /// SHA-256 of the voice messages, in order.
    audio: Vec<String>,
}

/// Chat case: 6 messages in Russian, French and German, three of them with a voice message; one
/// more audio file outside the chat (a ringtone, out of scope "voice").
fn build(dir: &Path) -> Built {
    let path = dir.join("case.db");
    let d = flown6_catalog::parse_yaml(CHAT).unwrap();
    let w = CaseWriter::create(&path).unwrap();
    for (k, v) in [
        ("engine_version", "test"),
        ("catalog_commit", "test"),
        ("image_hash", "00"),
        ("image_kind", "directory"),
        ("created_at", "2026-03-01T00:00:00Z"),
    ] {
        w.set_meta(k, v).unwrap();
    }
    w.add_description(
        &d.id,
        d.version,
        &flown6_catalog::sha256_hex(CHAT.as_bytes()),
        CHAT,
    )
    .unwrap();
    let store = flown6_case::store::default_store(&path);
    let source = |p: &str| {
        w.add_source_file(&SourceFileRow {
            path: p.into(),
            size: 1000,
            sha256: flown6_catalog::sha256_hex(p.as_bytes()),
            md5: md5_hex(p.as_bytes()),
            sha1: None,
            mtime: Some(T0 / 1000),
            ctime: None,
            atime: None,
            btime: None,
            inode: None,
            local_times: None,
            ..Default::default()
        })
        .unwrap()
    };
    let chat_db = source("data/data/org.example.chat/databases/chat.db");
    let speech = std::env::var_os("FLOWN6_AI_SPEECH").and_then(|p| std::fs::read(p).ok());
    let mut audio = vec![];
    let add_audio = |name: &str, bytes: Vec<u8>, mime: &str| -> String {
        let sha = flown6_catalog::sha256_hex(&bytes);
        let sf = source(name);
        w.add_media(&MediaRow {
            sha256: sha.clone(),
            md5: md5_hex(&bytes),
            sha1: None,
            mime: Some(mime.into()),
            size: bytes.len() as u64,
            source_file_id: Some(sf),
            offset: None,
            length: None,
            thumb: None,
            perceptual: None,
        })
        .unwrap();
        let p = flown6_case::store::media_path(&store, &sha).unwrap();
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, &bytes).unwrap();
        sha
    };
    let voice: Vec<String> = (0..3)
        .map(|i| {
            let bytes = match (&speech, i) {
                (Some(s), 0) => s.clone(),
                _ => wav(1.5 + i as f32, 300.0 + 50.0 * i as f32),
            };
            add_audio(
                &format!(
                    "media/0/Android/media/org.example.chat/Voice Notes/PTT-2026030{i}-WA000{i}.wav"
                ),
                bytes,
                "audio/wav",
            )
        })
        .collect();
    audio.extend(voice.iter().cloned());
    // A ringtone outside the chat: not a recording.
    let ring = add_audio(
        "system/media/audio/ringtones/Bell.wav",
        wav(2.0, 880.0),
        "audio/wav",
    );
    let messages: [(&str, &str, bool, Option<usize>); 6] = [
        ("Встреча завтра у вокзала", "Orla Quenby", false, None),
        ("", "Orla Quenby", false, Some(0)),
        (
            "Wir treffen uns morgen am Nordtor, bring die Karte mit.",
            "Quill Brightwater",
            true,
            None,
        ),
        (
            "Rendez-vous demain à la gare du nord",
            "Orla Quenby",
            false,
            Some(1),
        ),
        ("ok", "Quill Brightwater", true, None),
        ("Встреча завтра у вокзала", "Tobble Fenwick", false, Some(2)),
    ];
    for (n, (body, sender, out, att)) in messages.iter().enumerate() {
        let ts = T0 + n as i64 * 60_000;
        let data = json!({
            "id": format!("{}", 100 + n), "timestamp": iso(ts), "chat": "Bergtour",
            "sender": sender, "body": body, "outgoing": out,
            "attachment": att.map(|i| format!("Voice Notes/PTT-{i}.wav")),
        });
        let id = w
            .add_artifact(&ArtifactRow {
                description_id: d.id.clone(),
                source_file_id: chat_db,
                source_ref: format!("rowid:{}", 100 + n),
                ts: Some(ts * 1_000_000),
                data: data.to_string(),
                error: None,
                time_raw: None,
                raw_values: None,
                origin: None,
                ..Default::default()
            })
            .unwrap();
        if let Some(i) = att {
            w.link_media_via(id, &voice[*i], "attachment", Some((MediaMatch::Exact, 1)))
                .unwrap();
        }
    }
    let _ = ring;
    w.finish(&[&d]).unwrap();
    Built { case: path, audio }
}

#[derive(Default)]
struct Calls {
    transcriptions: Vec<String>,
    translations: Vec<Value>,
}

/// Stub services: `POST /v1/audio/transcriptions` (verbose_json) and `POST /translate`.
async fn stubs(calls: Arc<Mutex<Calls>>) -> String {
    use axum::routing::post;
    let c1 = calls.clone();
    let c2 = calls.clone();
    let app = axum::Router::new()
        .route(
            "/v1/audio/transcriptions",
            post(move |headers: axum::http::HeaderMap, body: axum::body::Bytes| {
                let calls = c1.clone();
                async move {
                    let ct = headers
                        .get(header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    let parts = flown6_ai::service::parse_multipart(&ct, &body).unwrap();
                    let file = parts.iter().find(|p| p.name == "file").unwrap();
                    let fmt = parts
                        .iter()
                        .find(|p| p.name == "response_format")
                        .map(|p| String::from_utf8_lossy(&p.data).to_string())
                        .unwrap_or_default();
                    assert_eq!(fmt, "verbose_json");
                    let name = file.filename.clone().unwrap_or_default();
                    calls.lock().unwrap().transcriptions.push(name.clone());
                    // The third recording "is silence" and only gets the typical hallucination.
                    let v = if name.contains("PTT-20260302") {
                        json!({"language": "english", "duration": 3.5, "text": "Thank you.",
                               "segments": [{"start": 0.0, "end": 3.5, "text": " Thank you.", "no_speech_prob": 0.8}]})
                    } else if name.contains("PTT-20260301") {
                        json!({"language": "french", "duration": 2.5, "text": "Apporte la corde rouge",
                               "segments": [{"start": 0.0, "end": 2.5, "text": " Apporte la corde rouge", "no_speech_prob": 0.01}]})
                    } else {
                        json!({"language": "russian", "duration": 1.5, "text": "Возьми деньги",
                               "segments": [{"start": 0.0, "end": 1.5, "text": " Возьми деньги", "no_speech_prob": 0.02}]})
                    };
                    axum::Json(v)
                }
            }),
        )
        .route(
            "/translate",
            post(move |axum::Json(b): axum::Json<Value>| {
                let calls = c2.clone();
                async move {
                    calls.lock().unwrap().translations.push(b.clone());
                    let map = |s: &str| match s {
                        "Встреча завтра у вокзала" => "Treffen morgen am Bahnhof",
                        "Rendez-vous demain à la gare du nord" => "Treffen morgen am Nordbahnhof",
                        "Возьми деньги" => "Nimm das Geld",
                        "Apporte la corde rouge" => "Bring das rote Seil",
                        _ => "???",
                    };
                    let out: Vec<Value> = b["q"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|q| json!(map(q.as_str().unwrap())))
                        .collect();
                    axum::Json(json!({"translatedText": out}))
                }
            }),
        );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(l, app).await.unwrap();
    });
    format!("http://{addr}")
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

async fn wait_done(r: &axum::Router) -> Value {
    for _ in 0..200 {
        let (_, s) = send(r, "GET", "/api/enrich/status", None).await;
        if s["job"]["status"] != "running" {
            return s;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("enrichment did not finish");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn enrich_view_search_filter_clear() {
    let dir = tempfile::tempdir().unwrap();
    let built = build(dir.path());
    let calls = Arc::new(Mutex::new(Calls::default()));
    let base = stubs(calls.clone()).await;
    let config = dir.path().join("config");
    let mut opts = ViewOptions::new(&built.case);
    opts.author = Some("Prüferin".into());
    opts.config_dir = Some(config.clone());
    let st = flown6_view::prepare(&opts).unwrap();
    let r = flown6_view::router(st);

    // Switched off: no run, no connection.
    let (s, _) = send(&r, "POST", "/api/enrich/run", Some(json!({}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert!(calls.lock().unwrap().transcriptions.is_empty());

    let mut ai = flown6_ai::settings::AiSettings::default();
    ai.merge_from_ui(&json!({
        "enabled": true,
        "transcription": {"provider": "endpoint", "endpoint": {"baseUrl": format!("{base}/v1"), "model": "whisper-test"}},
        "translation": {"provider": "endpoint", "api": "libretranslate", "endpoint": {"baseUrl": base}, "target": "de"},
    }))
    .unwrap();
    ai.write(&config).unwrap();

    let (s, v) = send(&r, "POST", "/api/enrich/run", Some(json!({}))).await;
    assert_eq!(s, StatusCode::ACCEPTED, "{v}");
    let status = wait_done(&r).await;
    assert_eq!(status["job"]["status"], "done", "{status}");
    // Three voice messages, not the ringtone.
    let mut tr = calls.lock().unwrap().transcriptions.clone();
    tr.sort();
    assert_eq!(tr.len(), 3, "{tr:?}");
    assert!(tr.iter().all(|n| n.starts_with("PTT-")), "{tr:?}");
    assert_eq!(status["counts"]["transcripts"]["ok"], 2, "{status}");
    // "Thank you." over silence is removed by the plausibility check.
    assert_eq!(status["counts"]["transcripts"]["empty"], 1, "{status}");
    // Russian (twice, translated once), French message, two transcripts; German and "ok" not.
    let sent: Vec<String> = calls
        .lock()
        .unwrap()
        .translations
        .iter()
        .flat_map(|b| {
            b["q"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        })
        .collect();
    assert_eq!(sent.len(), 4, "{sent:?}");
    assert_eq!(sent.iter().filter(|s| s.contains("вокзала")).count(), 1);
    assert!(!sent.iter().any(|s| s.contains("Nordtor") || s == "ok"));

    // Display: transcripts by medium, translations by record.
    let (_, page) = send(&r, "GET", "/api/artifacts?limit=50&sort=ts.asc", None).await;
    let rows = page["rows"].as_array().unwrap();
    let keys: Vec<String> = rows
        .iter()
        .map(|x| x["recordKey"].as_str().unwrap().to_string())
        .collect();
    let (s, l) = send(
        &r,
        "POST",
        "/api/enrich/lookup",
        Some(json!({"media": built.audio, "records": keys})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{l}");
    let t0 = &l["transcripts"][&built.audio[0]];
    assert_eq!(t0["text"], "Возьми деньги");
    assert_eq!(t0["language"], "ru");
    assert_eq!(t0["provenance"]["engine"], "openai");
    assert_eq!(t0["provenance"]["model"], "whisper-test");
    assert_eq!(t0["translation"]["translated"], "Nimm das Geld");
    assert_eq!(t0["enriched"]["kind"], "transcript");
    let t2 = &l["transcripts"][&built.audio[2]];
    assert_eq!(t2["status"], "empty");
    assert!(t2["flags"].to_string().contains("removed-thanks"), "{t2}");
    let first = &l["translations"][&keys[0]]["body"];
    assert_eq!(first["translated"], "Treffen morgen am Bahnhof");
    assert_eq!(first["enriched"]["kind"], "translation");
    assert!(
        l["translations"][&keys[2]].is_null(),
        "German text is not translated"
    );
    // The second Russian message (same text) points to the same translation.
    assert_eq!(
        l["translations"][&keys[5]]["body"]["translated"],
        "Treffen morgen am Bahnhof"
    );

    // Search finds words of transcripts and translations; the filter only enriched records.
    let (_, s1) = send(&r, "GET", "/api/artifacts?q=Seil", None).await;
    assert_eq!(s1["total"], 1, "{s1}");
    assert_eq!(s1["rows"][0]["recordKey"], keys[3]);
    let (_, s2) = send(&r, "GET", "/api/artifacts?q=Bahnhof", None).await;
    assert_eq!(s2["total"], 2, "{s2}");
    let (_, s3) = send(&r, "GET", "/api/artifacts?q=Nordtor", None).await;
    assert_eq!(s3["total"], 1, "original text still found");
    let (_, f1) = send(&r, "GET", "/api/artifacts?enriched=transcript", None).await;
    assert_eq!(f1["total"], 2, "{f1}");
    let (_, f2) = send(&r, "GET", "/api/artifacts?enriched=translation", None).await;
    assert_eq!(f2["total"], 3, "{f2}");
    let (_, th) = send(&r, "GET", "/api/threads?q=Geld", None).await;
    assert_eq!(th["total"], 1, "{th}");

    // A second run sends nothing again.
    let before = calls.lock().unwrap().transcriptions.len();
    send(&r, "POST", "/api/enrich/run", Some(json!({}))).await;
    let st2 = wait_done(&r).await;
    assert_eq!(calls.lock().unwrap().transcriptions.len(), before);
    assert_eq!(st2["job"]["summary"]["transcripts"]["kept"], 3, "{st2}");

    // Activity log names the run.
    let (_, act) = send(&r, "GET", "/api/activity", None).await;
    assert!(act.to_string().contains("ai.enrich"), "{act}");

    // Discard: search and filter fall back.
    let (s, c) = send(
        &r,
        "POST",
        "/api/enrich/clear",
        Some(json!({"what": "all"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{c}");
    let (_, s4) = send(&r, "GET", "/api/artifacts?q=Seil", None).await;
    assert_eq!(s4["total"], 0);
    let (_, f3) = send(&r, "GET", "/api/artifacts?enriched=transcript", None).await;
    assert_eq!(f3["total"], 0);

    // The case file itself was not changed by any of this.
    let c = flown6_case::open_read_only(&built.case).unwrap();
    let n: i64 = c
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE name LIKE 'ai_%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 0);

    if let Some(keep) = std::env::var_os("FLOWN6_AI_KEEP_CASE") {
        let keep = PathBuf::from(keep);
        std::fs::create_dir_all(&keep).unwrap();
        std::fs::copy(&built.case, keep.join("case.db")).unwrap();
        let src = flown6_case::store::default_store(&built.case);
        let dst = flown6_case::store::default_store(&keep.join("case.db"));
        copy_dir(&src, &dst);
    }
}

fn copy_dir(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for e in std::fs::read_dir(src).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            copy_dir(&p, &dst.join(e.file_name()));
        } else {
            std::fs::copy(&p, dst.join(e.file_name())).unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cloud_service_needs_consent() {
    let dir = tempfile::tempdir().unwrap();
    let built = build(dir.path());
    let config = dir.path().join("config");
    let mut ai = flown6_ai::settings::AiSettings::default();
    ai.merge_from_ui(&json!({
        "enabled": true,
        "transcription": {"provider": "endpoint", "endpoint": {"baseUrl": "https://api.example.com/v1", "model": "whisper-1"}},
    }))
    .unwrap();
    ai.write(&config).unwrap();
    let mut opts = ViewOptions::new(&built.case);
    opts.config_dir = Some(config.clone());
    let r = flown6_view::router(flown6_view::prepare(&opts).unwrap());
    let (s, v) = send(&r, "POST", "/api/enrich/run", Some(json!({}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    assert!(v["error"].as_str().unwrap().contains("api.example.com"));
    let (_, st) = send(&r, "GET", "/api/enrich/status", None).await;
    assert_eq!(st["settings"]["missingConsent"][0], "api.example.com");

    // Approved in the settings, but not for this case: still refused (ADR 0071 addendum).
    ai.set_consent("api.example.com", true, "admin");
    ai.write(&config).unwrap();
    let (s, v) = send(&r, "POST", "/api/enrich/run", Some(json!({}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    assert!(
        v["error"].as_str().unwrap().contains("for this case"),
        "{v}"
    );
    let (_, st) = send(&r, "GET", "/api/enrich/status", None).await;
    assert_eq!(st["settings"]["missingConsent"], json!([]));
    assert_eq!(
        st["settings"]["caseMissingConsent"],
        json!(["api.example.com"])
    );
    // Consent for this case: recorded and logged; then nothing is missing any more.
    let (s, v) = send(&r, "POST", "/api/enrich/consent", Some(json!({"on": true}))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["caseMissingConsent"], json!([]));
    let side = flown6_case::store::default_notes(&built.case);
    let n = flown6_case::notes::Notes::open_unbound(&side).unwrap();
    assert!(n.ai_consent("api.example.com").unwrap().is_some());
    // Revoked again.
    let (_, v) = send(
        &r,
        "POST",
        "/api/enrich/consent",
        Some(json!({"on": false})),
    )
    .await;
    assert_eq!(v["caseMissingConsent"], json!(["api.example.com"]));
}
