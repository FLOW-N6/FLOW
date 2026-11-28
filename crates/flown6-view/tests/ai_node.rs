//! AI machine in the FLOW network (ADR 0071): a node with the role "AI" offers its local engine
//! over the mutual TLS of network mode; a paired machine uses it as "AI machine in the network".
//!
//! Checked: the service answers only paired machines, only with the role and only when offered;
//! `/models` lists the node's models; errors of the engine reach the client. With
//! `FLOWN6_AI_TEST_MODELS=<models folder with whisper-tiny>` additionally a real transcription
//! through the node.

#![allow(clippy::unwrap_used)]

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use flown6_view::launcher::Hub;
use flown6_view::{App, ViewOptions};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use tower::ServiceExt;

fn hub(config: &Path) -> Arc<Hub> {
    Hub::new(ViewOptions {
        app: App::Flow,
        config_dir: Some(config.to_path_buf()),
        author: Some("tester".into()),
        no_open: true,
        ..Default::default()
    })
    .unwrap()
}

async fn post(r: &axum::Router, uri: &str, body: Value) -> (StatusCode, Value) {
    let resp = r
        .clone()
        .oneshot(
            Request::post(uri)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let s = resp.status();
    let b = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn wav(seconds: f32) -> Vec<u8> {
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
    b.extend(std::iter::repeat_n(0u8, (n * 2) as usize));
    b
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ai_node_serves_paired_machines() {
    let tmp = tempfile::tempdir().unwrap();
    let port = free_port();
    let node_cfg = tmp.path().join("gpu");
    let client_cfg = tmp.path().join("cpu");

    // ---- AI node: network mode with the role "AI"; models folder with a (fake) own model.
    let node_hub = hub(&node_cfg);
    let node = flown6_view::hub_router(node_hub.clone());
    let (s, v) = post(
        &node,
        "/api/net/config",
        json!({ "enabled": true, "name": "GPU", "serve": true, "port": port, "roles": ["processor", "ai"], "processSlots": 1 }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let code = v["pairingCode"].as_str().unwrap().to_string();
    let node_id = v["identity"]["id"].as_str().unwrap().to_string();
    let models = std::env::var_os("FLOWN6_AI_TEST_MODELS").map(std::path::PathBuf::from);
    let real = models
        .as_deref()
        .is_some_and(|d| flown6_ai::models::installed(d, "whisper-tiny").is_some());
    let models_dir = match &models {
        Some(d) if real => d.clone(),
        _ => {
            let d = tmp.path().join("models");
            let src = tmp.path().join("own");
            std::fs::create_dir_all(&src).unwrap();
            std::fs::write(src.join("config.json"), b"{}").unwrap();
            std::fs::write(src.join("tokenizer.json"), b"{}").unwrap();
            std::fs::write(src.join("model.safetensors"), b"not really").unwrap();
            flown6_ai::models::import_own(
                &d,
                &src,
                "whisper-tiny",
                flown6_ai::catalog::Engine::Whisper,
            )
            .unwrap();
            d
        }
    };
    let (s, v) = post(
        &node,
        "/api/ai/config",
        json!({
            "enabled": true, "modelsDir": models_dir.display().to_string(),
            "transcription": {"provider": "local", "localModel": "whisper-tiny"},
            "serve": {"enabled": false, "parallel": 1},
        }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");

    // ---- Processing machine: pairs with the AI node.
    let client_hub = hub(&client_cfg);
    let client = flown6_view::hub_router(client_hub.clone());
    let (s, v) = post(
        &client,
        "/api/net/config",
        json!({ "enabled": true, "name": "CPU 1" }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (s, v) = post(
        &client,
        "/api/net/nodes",
        json!({ "addr": format!("127.0.0.1:{port}"), "code": code }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert!(v["node"]["roles"].to_string().contains("ai"), "{v}");
    // The AI settings of the processing machine list the node.
    let (s, v) = post(
        &client,
        "/api/ai/config",
        json!({ "enabled": true, "transcription": {"provider": "node", "node": node_id} }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["nodes"][0]["id"], node_id.as_str(), "{v}");

    let ai = flown6_ai::settings::AiSettings::read(Some(&client_cfg));
    // Blocking calls (own runtime) outside the test runtime.
    let cfg2 = client_cfg.clone();
    let id2 = node_id.clone();
    let not_offered = tokio::task::spawn_blocking(move || {
        let t = flown6_ai::remote::Transport::node(&cfg2, &id2).unwrap();
        flown6_ai::remote::test(&t, false)
    })
    .await
    .unwrap();
    // Not offered yet: 503.
    let e = not_offered.unwrap_err().to_string();
    assert!(e.contains("503") && e.contains("does not offer"), "{e}");

    // Offer it.
    let (s, v) = post(
        &node,
        "/api/ai/config",
        json!({ "serve": {"enabled": true, "parallel": 1} }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["serving"], true, "{v}");
    let cfg2 = client_cfg.clone();
    let id2 = node_id.clone();
    let listed = tokio::task::spawn_blocking(move || {
        let t = flown6_ai::remote::Transport::node(&cfg2, &id2).unwrap();
        flown6_ai::remote::test(&t, false)
    })
    .await
    .unwrap()
    .unwrap();
    assert!(
        listed["models"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m == "whisper-tiny"),
        "{listed}"
    );
    assert_eq!(listed["info"]["transcription"], "whisper-tiny", "{listed}");

    // A transcription through the node: with the fake model an error of the engine arrives at the
    // client; with a real one the transcript.
    let cfg2 = client_cfg.clone();
    let r = tokio::task::spawn_blocking(move || {
        let mut t = flown6_ai::enrich::transcriber(&ai, Some(&cfg2))
            .unwrap()
            .unwrap();
        let audio = wav(2.0);
        let r = t.transcribe(
            &flown6_ai::AudioInput {
                bytes: &audio,
                filename: "PTT-1.wav",
                mime: Some("audio/wav"),
            },
            None,
        );
        (r, t.provenance())
    })
    .await
    .unwrap();
    if real {
        let (raw, prov) = r;
        let raw = raw.unwrap();
        assert_eq!(raw.model, "whisper-tiny");
        assert!(raw.model_sha256.is_some());
        assert_eq!(prov.engine, "node");
        assert_eq!(prov.service.as_deref(), Some("node:GPU"));
        // Silence: no text.
        assert!(raw.text().is_empty(), "{:?}", raw.segments);
        // Real speech (`FLOWN6_AI_SPEECH`): text from the node.
        if let Some(speech) = std::env::var_os("FLOWN6_AI_SPEECH") {
            let ai = flown6_ai::settings::AiSettings::read(Some(&client_cfg));
            let cfg2 = client_cfg.clone();
            let text = tokio::task::spawn_blocking(move || {
                let mut t = flown6_ai::enrich::transcriber(&ai, Some(&cfg2))
                    .unwrap()
                    .unwrap();
                let audio = std::fs::read(speech).unwrap();
                t.transcribe(
                    &flown6_ai::AudioInput {
                        bytes: &audio,
                        filename: "speech.wav",
                        mime: None,
                    },
                    None,
                )
                .unwrap()
            })
            .await
            .unwrap();
            eprintln!("via node: {:?} {}", text.language, text.text());
            assert!(!text.text().is_empty());
        }
    } else {
        let e = r.0.unwrap_err().to_string();
        assert!(e.contains("409") || e.contains("model"), "{e}");
    }

    // Without the role "AI" the node refuses the service.
    let (s, v) = post(&node, "/api/net/config", json!({ "roles": ["processor"] })).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let cfg2 = client_cfg.clone();
    let id2 = node_id.clone();
    let e = tokio::task::spawn_blocking(move || {
        let t = flown6_ai::remote::Transport::node(&cfg2, &id2).unwrap();
        flown6_ai::remote::test(&t, false)
    })
    .await
    .unwrap()
    .unwrap_err()
    .to_string();
    assert!(e.contains("403"), "{e}");

    // The settings and models of the node are not reachable over the network, only the service.
    let identity = flown6_net::Identity::load_or_create(&client_cfg.join("net")).unwrap();
    let c = flown6_net::Client::new(Arc::new(identity));
    let fp = flown6_net::Fingerprint::parse(
        &flown6_net::NetConfig::load(&client_cfg.join("net")).nodes[0].fingerprint,
    )
    .unwrap();
    let (s, _, _) = c
        .json(
            &format!("127.0.0.1:{port}"),
            Some(fp),
            http::Method::GET,
            "/api/ai/config",
            None,
            &[],
            std::time::Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert_eq!(s, StatusCode::FORBIDDEN);
    // Stop the node server.
    let _ = post(&node, "/api/net/config", json!({ "enabled": false })).await;
    drop((node_hub, client_hub));
}
