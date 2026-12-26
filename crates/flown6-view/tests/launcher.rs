//! The three programs: run from the UI, open/close, protection against overwriting,
//! file selection, host/origin check, cancellation and separate routes (router in-process).

#![allow(clippy::unwrap_used)]

mod support;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use flown6_view::launcher::Hub;
use flown6_view::{App, ViewOptions};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use tower::ServiceExt;

fn repo() -> PathBuf {
    flown6_case::store::canonical_path(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
}

fn image() -> PathBuf {
    repo().join("catalog/fixtures/com.example.chat/14.3.2")
}

struct Fx {
    dir: tempfile::TempDir,
    hub: Arc<Hub>,
    router: axum::Router,
}

fn fx(app: App) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub_in(dir.path(), app);
    Fx {
        router: flown6_view::hub_router(hub.clone()),
        hub,
        dir,
    }
}

fn hub_in(dir: &Path, app: App) -> Arc<Hub> {
    Hub::new(ViewOptions {
        app,
        catalog: Some(repo().join("catalog")),
        config_dir: Some(dir.join("config")),
        defaults_file: Some(dir.join("app").join("flown6-defaults.json")),
        author: Some("Prüferin".into()),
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

async fn wait_job(r: &axum::Router, id: u64) -> Value {
    for _ in 0..600 {
        let (s, v) = get(r, &format!("/api/launcher/jobs/{id}")).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        // `queued`: waiting for a free slot (limit of concurrent runs).
        if v["status"] != "running" && v["status"] != "queued" {
            return v;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("run {id} does not end");
}

/// Limit of concurrent runs (ADR 0075): set to 1, two runs go one after another; the setting is
/// stored, validated and goes along into the organisation's defaults without dropping other keys.
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_runs_follow_the_local_limit() {
    let f = fx(App::Processing);
    let (s, v) = get(&f.router, "/api/launcher/processing-settings").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["parallelRuns"], Value::Null);
    assert_eq!(v["network"], 0);
    let auto = v["auto"].as_u64().unwrap();
    assert!((1..=8).contains(&auto), "{v}");
    assert_eq!(v["effective"], auto);
    let (s, _) = post(
        &f.router,
        "/api/launcher/processing-settings",
        json!({ "parallelRuns": 0 }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "0 means automatic");
    let (s, _) = post(
        &f.router,
        "/api/launcher/processing-settings",
        json!({ "parallelRuns": 65 }),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, v) = post(
        &f.router,
        "/api/launcher/processing-settings",
        json!({ "parallelRuns": 1 }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(
        (v["parallelRuns"].clone(), v["effective"].clone()),
        (json!(1), json!(1))
    );
    let stored: Value = serde_json::from_slice(
        &std::fs::read(f.dir.path().join("config/processing.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(stored["parallelRuns"], 1);

    let ids: Vec<u64> = {
        let mut ids = vec![];
        for n in 1..=2 {
            let (s, v) = post(
                &f.router,
                "/api/launcher/run",
                json!({
                    "image": image().display().to_string(),
                    "outDir": f.dir.path().join(format!("Fälle/Limit{n}")).display().to_string(),
                    "extractMedia": false,
                }),
            )
            .await;
            assert_eq!(s, StatusCode::OK, "{v}");
            ids.push(v["id"].as_u64().unwrap());
        }
        ids
    };
    let a = wait_job(&f.router, ids[0]).await;
    let b = wait_job(&f.router, ids[1]).await;
    assert_eq!(
        (a["status"].as_str(), b["status"].as_str()),
        (Some("done"), Some("done"))
    );
    assert!(
        b["startedMs"].as_i64().unwrap() >= a["finishedMs"].as_i64().unwrap(),
        "one after another: {a} {b}"
    );
    // The queue's share of the machine went along to the run.
    assert!(
        a["log"].as_array().unwrap().iter().any(|l| l
            .as_str()
            .is_some_and(|l| l.starts_with("Share of the machine for this run: "))),
        "{a}"
    );

    // "Overwrite default settings" takes the limit along and keeps keys it does not know.
    let defaults = f.dir.path().join("app/flown6-defaults.json");
    std::fs::create_dir_all(defaults.parent().unwrap()).unwrap();
    std::fs::write(&defaults, r#"{"lang":"de","custom":"kept"}"#).unwrap();
    let (s, v) = post(
        &f.router,
        "/api/launcher/settings/defaults",
        json!({ "theme": "dark" }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let d: Value = serde_json::from_slice(&std::fs::read(&defaults).unwrap()).unwrap();
    assert_eq!(
        (
            d["lang"].as_str(),
            d["theme"].as_str(),
            d["custom"].as_str(),
            d["parallelRuns"].as_u64()
        ),
        (Some("de"), Some("dark"), Some("kept"), Some(1)),
        "{d}"
    );
    // Back to the default: the organisation's value applies.
    let (s, v) = post(
        &f.router,
        "/api/launcher/processing-settings",
        json!({ "parallelRuns": null }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(
        (v["parallelRuns"].clone(), v["default"].clone()),
        (Value::Null, json!(1))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn start_page_without_case() {
    let f = fx(App::Viewer);
    let (s, v) = get(&f.router, "/api/meta").await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(v["code"], "no_case");
    let (s, v) = get(&f.router, "/api/launcher/status").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["app"], "viewer");
    assert!(v["open"].is_null());
    assert!(v["catalog"]["descriptions"].as_u64().unwrap() > 100);
    let platforms: Vec<&str> = v["catalog"]["platforms"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    assert!(platforms.contains(&"android") && platforms.contains(&"ios"));
    assert_eq!(v["recent"], json!([]));
    // The UI itself is also served without a case.
    let resp = f
        .router
        .clone()
        .oneshot(Request::get("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

/// Run with carving (ADR 0028) from the UI: the carving messages are in the log,
/// the run reports phase and step, and the summary carries the numbers from `run.json`.
#[tokio::test(flavor = "multi_thread")]
async fn run_with_carving_reports_progress_and_numbers() {
    let f = fx(App::Processing);
    // Image without a file system: five PNGs at sector boundaries, one truncated.
    let img = f.dir.path().join("raw.dd");
    let mut data = vec![0u8; 1 << 20];
    let mut at = 8192usize;
    for i in 0..5u8 {
        let mut png = support::demo::png(i, 96, 80);
        if i == 2 {
            png.truncate(png.len() / 2);
        }
        data[at..at + png.len()].copy_from_slice(&png);
        at = (at + png.len() + 8192).div_ceil(512) * 512;
    }
    std::fs::write(&img, &data).unwrap();
    let out = f.dir.path().join("Fälle/Carving");
    let req = json!({
        "image": img.display().to_string(),
        "outDir": out.display().to_string(),
        "extractMedia": false,
        "carve": true,
        "carveFragments": true,
    });
    let (s, v) = post(&f.router, "/api/launcher/run", req).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let job = wait_job(&f.router, v["id"].as_u64().unwrap()).await;
    assert_eq!(job["status"], "done", "{job}");
    assert_eq!(job["phase"], "end");
    let log: Vec<&str> = job["log"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|l| l.as_str())
        .collect();
    assert!(
        log.iter()
            .any(|l| l.starts_with("Carving ") && l.ends_with("4 complete file(s), 1 fragment(s)")),
        "{log:?}"
    );
    let carving = &job["summary"]["carving"];
    assert_eq!(carving["files"], 4, "{carving}");
    assert_eq!(carving["fragmentFiles"], 1);
    assert_eq!(carving["fragments"], true);
    assert_eq!(carving["scannedBytes"], 1 << 20);
    assert_eq!(carving["byType"], json!([{ "type": "png", "count": 5 }]));
    assert_eq!(carving["skipped"], json!([]));
    // The status file for FLOW (ADR 0014) is finished.
    let runs = flown6_view::runs::list(&f.dir.path().join("config/runs"));
    let run = runs
        .iter()
        .find(|r| r.image == img.display().to_string())
        .expect("Statusdatei");
    assert_eq!((run.state.as_str(), run.phase.as_str()), ("done", "end"));
    // Without carving, `carving` stays empty.
    let plain = json!({
        "image": image().display().to_string(),
        "outDir": f.dir.path().join("Fälle/Ohne").display().to_string(),
        "platforms": ["android"],
        "extractMedia": false,
    });
    let (s, v) = post(&f.router, "/api/launcher/run", plain).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let job = wait_job(&f.router, v["id"].as_u64().unwrap()).await;
    assert_eq!(job["status"], "done", "{job}");
    assert!(job["summary"]["carving"].is_null(), "{job}");
}

#[tokio::test(flavor = "multi_thread")]
async fn run_open_close_and_overwrite_protection() {
    let f = fx(App::Processing);
    let out = f.dir.path().join("Fälle/Beispiel");
    let req = json!({
        "image": image().display().to_string(),
        "outDir": out.display().to_string(),
        "platforms": ["android"],
        "imageHash": false,
        "extractMedia": true,
    });
    let (s, v) = post(&f.router, "/api/launcher/run", req.clone()).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let job = wait_job(&f.router, v["id"].as_u64().unwrap()).await;
    assert_eq!(job["status"], "done", "{job}");
    let sum = &job["summary"];
    assert!(sum["totals"]["artifacts"].as_u64().unwrap() >= 5, "{sum}");
    assert!(
        sum["hits"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["id"] == "android/com.example.chat/messages")
    );
    assert_eq!(sum["media"]["copied"], 2, "{sum}");
    assert!(job["log"].as_array().unwrap().len() > 2);
    assert!(out.join("case.db").is_file() && out.join("run.json").is_file());

    // The same destination folder only with explicit overwriting.
    let (s, v) = post(&f.router, "/api/launcher/run", req.clone()).await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(v["code"], "exists");

    // Replace only explicitly.
    let mut over = req.clone();
    over["overwrite"] = json!(true);
    let (s, v) = post(&f.router, "/api/launcher/run", over.clone()).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let job = wait_job(&f.router, v["id"].as_u64().unwrap()).await;
    assert_eq!(job["status"], "done", "{job}");
    assert!(
        job["summary"]["storedHashesCheck"].is_null(),
        "off by default"
    );
    assert!(job["summary"]["engineBuild"].is_string(), "{job}");

    // Replacing with a run on another image (a copy elsewhere, no stored hashes): asked first
    // (PROC-05), then replaced with its stored-hash check (PROC-11).
    let other = f.dir.path().join("andere-quelle");
    copy_tree(&image(), &other);
    let mut different = over.clone();
    different["image"] = json!(other.display().to_string());
    let (s, v) = post(&f.router, "/api/launcher/run", different.clone()).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["code"], "different_image", "{v}");
    assert!(
        v["previous"].as_str().is_some_and(|p| p.contains("14.3.2")),
        "{v}"
    );
    different["replaceDifferentImage"] = json!(true);
    different["verifyStoredHashes"] = json!(true);
    let (s, v) = post(&f.router, "/api/launcher/run", different).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let job = wait_job(&f.router, v["id"].as_u64().unwrap()).await;
    assert_eq!(job["status"], "done", "{job}");
    assert_eq!(
        job["summary"]["storedHashesCheck"]["result"], "not_applicable",
        "{job}"
    );
    let run: Value = serde_json::from_slice(&std::fs::read(out.join("run.json")).unwrap()).unwrap();
    assert_eq!(
        run["image"]["path"],
        flown6_case::store::canonical_path(&other)
            .display()
            .to_string()
    );
    // Back to the first image for the rest of the test.
    let mut back = over.clone();
    back["replaceDifferentImage"] = json!(true);
    let (s, v) = post(&f.router, "/api/launcher/run", back).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let job = wait_job(&f.router, v["id"].as_u64().unwrap()).await;
    assert_eq!(job["status"], "done", "{job}");

    // The viewer is a program of its own with the same "recently opened" list.
    let viewer = flown6_view::hub_router(hub_in(f.dir.path(), App::Viewer));
    let (s, v) = post(
        &viewer,
        "/api/launcher/open",
        json!({ "case": out.join("case.db").display().to_string(), "image": image().display().to_string() }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["name"], "Beispiel");
    let (s, meta) = get(&viewer, "/api/meta").await;
    assert_eq!(s, StatusCode::OK, "{meta}");
    let (_, st) = get(&viewer, "/api/launcher/status").await;
    assert_eq!(st["open"]["name"], "Beispiel");
    assert_eq!(st["recent"][0]["name"], "Beispiel");
    assert_eq!(st["recent"][0]["exists"], true);
    // 5 chat artifacts + 2 images of the fixture in the gallery `android/filesystem/media` + 3 file
    // timestamps (`android/filesystem/timestamps`, one row per file of the test image).
    assert_eq!(st["recent"][0]["summary"]["artifacts"], 10);
    let (_, st) = get(&f.router, "/api/launcher/status").await;
    assert_eq!(st["recent"][0]["name"], "Beispiel");

    let (s, _) = post(&viewer, "/api/launcher/close", json!({})).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = get(&viewer, "/api/meta").await;
    assert_eq!(s, StatusCode::CONFLICT);
}

/// Whatever does not belong to a program answers with "no case" (409), never with an execution.
#[tokio::test(flavor = "multi_thread")]
async fn each_app_serves_only_its_own_routes() {
    let foreign: [(App, &[&str]); 3] = [
        (
            App::Viewer,
            &[
                "/api/launcher/run",
                "/api/launcher/open-viewer",
                "/api/launcher/analyse",
            ],
        ),
        (
            App::Processing,
            &[
                "/api/launcher/open",
                "/api/launcher/close",
                "/api/launcher/analyse",
            ],
        ),
        (
            App::Analyse,
            &[
                "/api/launcher/open",
                "/api/launcher/close",
                "/api/launcher/run",
                "/api/launcher/open-viewer",
            ],
        ),
    ];
    for (app, routes) in foreign {
        let f = fx(app);
        let (s, v) = get(&f.router, "/api/launcher/status").await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["app"], app.as_str());
        for route in routes {
            let (s, _) = post(&f.router, route, json!({})).await;
            assert_eq!(s, StatusCode::CONFLICT, "{app:?} {route}");
        }
        for route in ["/api/launcher/detect", "/api/launcher/analyse/check"] {
            let own = (app, route.contains("detect")) == (App::Processing, true)
                || (app, route.contains("check")) == (App::Analyse, true);
            let (s, _) = if route.contains("detect") {
                post(&f.router, route, json!({ "image": "x" })).await
            } else {
                get(&f.router, route).await
            };
            assert_eq!(s != StatusCode::CONFLICT, own, "{app:?} {route}");
        }
    }
}

/// FLOW Identify remembers the model configuration; a saved key never comes back to the page
/// (ADR 0007, addendum 2026-11-19).
#[tokio::test(flavor = "multi_thread")]
async fn analyse_check_shows_saved_configuration_without_keys() {
    let f = fx(App::Analyse);
    let (s, v) = get(&f.router, "/api/launcher/analyse/check").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["saved"]["provider"], "");
    // A configuration folder set explicitly keeps its keys with it (ADR 0077).
    assert_eq!(v["keyStore"], "file");

    let config = f.dir.path().join("config");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("identify.json"),
        r#"{"provider":"local","baseUrl":"http://10.0.0.5:11434/v1","models":{"local":"qwen"},"keys":{"local":"sk-GEHEIM","openai":"sk-OFFEN"}}"#,
    )
    .unwrap();
    let (_, v) = get(&f.router, "/api/launcher/analyse/check").await;
    assert_eq!(v["saved"]["provider"], "local");
    assert_eq!(v["saved"]["baseUrl"], "http://10.0.0.5:11434/v1");
    assert_eq!(v["saved"]["models"]["local"], "qwen");
    assert_eq!(v["saved"]["keys"], json!({"local": true, "openai": true}));
    assert_eq!(v["saved"]["keyUrls"]["local"], "http://10.0.0.5:11434/v1");
    assert!(!v.to_string().contains("sk-"), "{v}");
    // Keys of older versions have moved from identify.json into the key store.
    let left = std::fs::read_to_string(config.join("identify.json")).unwrap();
    assert!(!left.contains("sk-"), "{left}");

    let (s, _) = post(
        &f.router,
        "/api/launcher/analyse/forget-key",
        json!({"provider": "local"}),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let left = std::fs::read_to_string(config.join("keys.json")).unwrap();
    assert!(
        !left.contains("sk-GEHEIM") && left.contains("sk-OFFEN"),
        "{left}"
    );
    let (_, v) = get(&f.router, "/api/launcher/analyse/check").await;
    assert_eq!(v["saved"]["keys"], json!({"openai": true}));
    // The key of an AI service in the same store is not Identify's to forget.
    let (s, _) = post(
        &f.router,
        "/api/launcher/analyse/forget-key",
        json!({"provider": "ai-transcription"}),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // An unknown provider is refused before anything is started.
    let (s, _) = post(
        &f.router,
        "/api/launcher/analyse/test",
        json!({"provider": "sonstwer"}),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

/// Image creation (ADR 0021) only exists in the Imager and in FLOW: FLOW Explore, Processing and
/// FLOW Identify start neither an acquisition nor the restart as administrator.
/// ADR 0061: quick preview – process the fixture directly, without an acquisition; the case is
/// marked as a preview and has no image hash.
#[tokio::test(flavor = "multi_thread")]
async fn preview_processes_without_acquisition() {
    let f = fx(App::Imager);
    let out = f.dir.path().join("vorschau");
    let req = json!({
        "image": "Vorschau Fixture",
        "preview": [{ "source": image().display().to_string(), "paths": [""] }],
        "outDir": out.display().to_string(),
        "platforms": ["android"],
        "extractMedia": false,
    });
    let (s, v) = post(&f.router, "/api/launcher/run", req).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let job = wait_job(&f.router, v["id"].as_u64().unwrap()).await;
    assert_eq!(job["status"], "done", "{job}");
    let db = rusqlite::Connection::open(out.join("case.db")).unwrap();
    let kind: String = db
        .query_row("SELECT value FROM meta WHERE key = 'image_kind'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(kind.starts_with("vorschau+"), "{kind}");
    // Without a selection it is rejected.
    let (s, _) = post(
        &f.router,
        "/api/launcher/run",
        json!({ "image": "x", "preview": [{ "source": "/", "paths": [] }], "outDir": f.dir.path().join("y").display().to_string() }),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

/// ADR 0064: versions at the original location, retrievable one by one; a folder takes all
/// versions by default, with `versions: false` only the current state.
#[tokio::test(flavor = "multi_thread")]
async fn file_versions_over_the_api() {
    use std::io::Read;
    let f = fx(App::Imager);
    let gz = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../flown6-image/tests/data/fs/ntfs-vss2.img.gz");
    let mut img = Vec::new();
    flate2::read::GzDecoder::new(std::fs::File::open(gz).unwrap())
        .read_to_end(&mut img)
        .unwrap();
    let src = f.dir.path().join("vss2.img");
    std::fs::write(&src, img).unwrap();
    let source = src.display().to_string();
    let (s, v) = post(
        &f.router,
        "/api/launcher/image/browse",
        json!({ "source": source }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let nodes = v["nodes"].as_array().unwrap();
    assert!(nodes.iter().all(|n| n["name"] != "[deleted]"), "{v}");
    let ch = nodes.iter().find(|n| n["name"] == "changing.txt").unwrap();
    assert_eq!(
        (ch["versions"].as_u64(), ch["differs"].as_u64()),
        (Some(1), Some(1))
    );
    let old = nodes.iter().find(|n| n["name"] == "old").unwrap();
    assert_eq!(old["deleted"], true);
    let (s, v) = post(
        &f.router,
        "/api/launcher/image/versions",
        json!({ "source": source, "dir": "changing.txt" }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let vs = v["versions"].as_array().unwrap();
    assert_eq!(vs[0]["state"], "current");
    assert_eq!(vs[1]["path"], "[deleted]/vss-2/changing.txt");
    assert_eq!(vs[1]["compare"], "differs");

    for (versions, name, want) in [(true, "V1", 2u64), (false, "V2", 1)] {
        let target = f.dir.path().join(name);
        let (s, v) = post(
            &f.router,
            "/api/launcher/image",
            json!({
                "source": "Fassungen",
                "target": target.display().to_string(),
                "format": "aff4",
                "select": [{ "source": source, "paths": ["changing.txt"] }],
                "versions": versions,
            }),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let id = v["id"].as_u64().unwrap();
        let mut job = Value::Null;
        for _ in 0..600 {
            let (_, v) = get(&f.router, &format!("/api/launcher/image/{id}")).await;
            if v["status"] != "running" {
                job = v;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(job["status"], "done", "{job}");
        assert_eq!(job["report"]["logical"]["files"], want, "{job}");
        let csv = std::fs::read_to_string(f.dir.path().join(format!("{name}.files.csv"))).unwrap();
        if versions {
            assert!(
                csv.contains("[deleted]/vss-2/changing.txt")
                    && csv.contains(",snapshot,changing.txt"),
                "{csv}"
            );
        }
    }
}

/// IMG-5: "Verify image" re-verifies an existing logical container and a raw image as a job
/// (progress, log, result); a changed hash list is reported with the files concerned.
#[tokio::test(flavor = "multi_thread")]
async fn verify_existing_images_over_the_api() {
    let f = fx(App::Imager);
    let src = f.dir.path().join("q");
    std::fs::create_dir_all(src.join("o")).unwrap();
    std::fs::write(src.join("o/a.txt"), b"alpha").unwrap();
    std::fs::write(src.join("o/b.txt"), b"beta").unwrap();
    let wait = |id: u64| {
        let r = f.router.clone();
        async move {
            for _ in 0..600 {
                let (_, v) = get(&r, &format!("/api/launcher/image/{id}")).await;
                if v["status"] != "running" {
                    return v;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            panic!("job does not end");
        }
    };
    let target = f.dir.path().join("L");
    let (s, v) = post(
        &f.router,
        "/api/launcher/image",
        json!({ "source": "Q", "target": target.display().to_string(), "format": "aff4",
                "select": [{ "source": src.display().to_string(), "paths": ["o"] }] }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let job = wait(v["id"].as_u64().unwrap()).await;
    assert_eq!(job["status"], "done", "{job}");
    let image = job["report"]["target"]["files"][0]
        .as_str()
        .unwrap()
        .to_string();
    let verify = |image: String| {
        let r = f.router.clone();
        async move {
            let (s, v) = post(&r, "/api/launcher/image/verify", json!({ "image": image })).await;
            assert_eq!(s, StatusCode::OK, "{v}");
            v["id"].as_u64().unwrap()
        }
    };
    let v = wait(verify(image.clone()).await).await;
    assert_eq!(
        (v["status"].as_str(), v["kind"].as_str()),
        (Some("done"), Some("verify")),
        "{v}"
    );
    assert_eq!(v["verify"]["ok"], true, "{v}");
    assert_eq!(v["verify"]["kind"], "logical");
    assert_eq!(v["verify"]["logical"]["matched"], 2, "{v}");
    // The hash list names a file the container lacks: not verified, the file in the log.
    let csv = f.dir.path().join("L.files.csv");
    let text = std::fs::read_to_string(&csv).unwrap();
    std::fs::write(
        &csv,
        format!("{text}o/gone.txt,1,,,,{},,,,,\n", "1".repeat(64)),
    )
    .unwrap();
    let v = wait(verify(image).await).await;
    assert_eq!(v["verify"]["ok"], false, "{v}");
    assert_eq!(v["verify"]["logical"]["missing"], json!(["o/gone.txt"]));
    assert!(
        v["log"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l == "Missing in the container: o/gone.txt"),
        "{v}"
    );
    // Bad input: no image, a relative path.
    for body in [
        json!({ "image": "" }),
        json!({ "image": "rel/x.E01" }),
        json!({ "image": f.dir.path().join("none.E01").display().to_string() }),
    ] {
        let (s, _) = post(&f.router, "/api/launcher/image/verify", body).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }
}

/// ADR 0061: browse folders, choose files, acquire logically into AFF4-L (via the API).
#[tokio::test(flavor = "multi_thread")]
async fn logical_acquisition_over_the_api() {
    let f = fx(App::Imager);
    let src = f.dir.path().join("quelle");
    std::fs::create_dir_all(src.join("a/b")).unwrap();
    std::fs::write(src.join("a/b/eins.txt"), b"eins").unwrap();
    std::fs::write(src.join("a/zwei.txt"), b"zwei").unwrap();
    std::fs::write(src.join("drei.txt"), b"drei").unwrap();
    let (s, v) = post(
        &f.router,
        "/api/launcher/image/browse",
        json!({ "source": src.display().to_string(), "dir": "a" }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["mode"], "host");
    let names: Vec<&str> = v["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["b", "zwei.txt"]);
    let (s, v) = post(
        &f.router,
        "/api/launcher/image/browse",
        json!({ "source": src.display().to_string(), "dir": "../x" }),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");

    let target = f.dir.path().join("ziel/L1");
    let (s, v) = post(
        &f.router,
        "/api/launcher/image",
        json!({
            "source": src.display().to_string(),
            "target": target.display().to_string(),
            "format": "aff4",
            "select": [{ "source": src.display().to_string(), "paths": ["a/b", "drei.txt"] }],
        }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let id = v["id"].as_u64().unwrap();
    let mut job = Value::Null;
    for _ in 0..600 {
        let (s, v) = get(&f.router, &format!("/api/launcher/image/{id}")).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        if v["status"] != "running" {
            job = v;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(job["status"], "done", "{job}");
    assert_eq!(job["report"]["logical"]["files"], 2, "{job}");
    assert_eq!(job["report"]["verification"]["ok"], true);
    let img = flown6_image::open_image(&f.dir.path().join("ziel/L1.aff4")).unwrap();
    let paths: Vec<&str> = img.entries().iter().map(|e| e.path.as_str()).collect();
    assert_eq!(paths, ["a/b/eins.txt", "drei.txt"]);
}

/// A target name that is taken (image or only its report, also of another format) is reported
/// while typing (`check-target`, with the first free name) and refused before a job starts;
/// relative paths are refused too.
#[tokio::test(flavor = "multi_thread")]
async fn taken_target_names_are_refused_before_the_start() {
    let f = fx(App::Imager);
    let src = f.dir.path().join("q.bin");
    std::fs::write(&src, vec![7u8; 1 << 20]).unwrap();
    let target = f.dir.path().join("A1");
    std::fs::write(f.dir.path().join("A1.acquire.json"), b"{}").unwrap();
    let (s, v) = post(
        &f.router,
        "/api/launcher/image/check-target",
        json!({ "target": target.display().to_string(), "format": "aff4" }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["conflicts"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["suggestion"], format!("{}-2", target.display()), "{v}");
    let (s, v) = post(
        &f.router,
        "/api/launcher/image",
        json!({
            "source": src.display().to_string(),
            "target": target.display().to_string(),
            "format": "aff4",
        }),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    assert!(
        v["error"].as_str().unwrap().contains("A1.acquire.json"),
        "{v}"
    );
    let (_, jobs) = get(&f.router, "/api/launcher/image").await;
    assert_eq!(jobs["rows"].as_array().unwrap().len(), 0, "{jobs}");
    let (s, v) = post(
        &f.router,
        "/api/launcher/image",
        json!({ "source": src.display().to_string(), "target": "rel/A2", "format": "e01" }),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
}

#[tokio::test(flavor = "multi_thread")]
async fn imaging_routes_only_in_imager_and_flow() {
    for app in [App::Viewer, App::Processing, App::Analyse] {
        let f = fx(app);
        for route in [
            "/api/launcher/image",
            "/api/launcher/image/elevate",
            "/api/launcher/image/scan",
            "/api/launcher/image/browse",
            "/api/launcher/image/versions",
            "/api/launcher/image/1/cancel",
        ] {
            let (s, _) = post(&f.router, route, json!({})).await;
            assert_eq!(s, StatusCode::CONFLICT, "{app:?} {route}");
        }
        for route in ["/api/launcher/image", "/api/launcher/image/devices"] {
            let (s, _) = get(&f.router, route).await;
            assert_eq!(s, StatusCode::CONFLICT, "{app:?} {route}");
        }
    }
    for app in [App::Imager, App::Flow] {
        let f = fx(app);
        let (s, v) = get(&f.router, "/api/launcher/image").await;
        assert_eq!(s, StatusCode::OK, "{app:?} {v}");
        // The Imager neither opens a case nor starts the agent.
        if app == App::Imager {
            for route in ["/api/launcher/open", "/api/launcher/analyse"] {
                let (s, _) = post(&f.router, route, json!({})).await;
                assert_eq!(s, StatusCode::CONFLICT, "{app:?} {route}");
            }
        }
    }
}

/// G14: FLOW Explore offers the AI settings ("By meaning" without an embedding service links to
/// them), first setup known, but not the AI service for other machines.
#[cfg(feature = "ai")]
#[tokio::test(flavor = "multi_thread")]
async fn viewer_offers_ai_settings_but_not_the_service() {
    let f = fx(App::Viewer);
    let (s, v) = get(&f.router, "/api/ai/config").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["firstSetup"], true, "{v}");
    assert_eq!(v["settings"]["translation"]["target"], "en", "{v}");
    let (s, v) = post(
        &f.router,
        "/api/ai/config",
        json!({ "translation": { "target": "fr" } }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["firstSetup"], false, "{v}");
    let (s, _) = get(&f.router, "/api/ai/service/v1/models").await;
    assert_ne!(s, StatusCode::OK, "no AI service in Explore");
}

#[tokio::test(flavor = "multi_thread")]
async fn settings_are_shared_between_apps() {
    let f = fx(App::Analyse);
    let (_, v) = get(&f.router, "/api/launcher/status").await;
    assert!(v["settings"]["lang"].is_null());
    let (s, _) = post(&f.router, "/api/launcher/settings", json!({ "lang": "it" })).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = post(
        &f.router,
        "/api/launcher/settings",
        json!({ "theme": "dark" }),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let viewer = flown6_view::hub_router(hub_in(f.dir.path(), App::Viewer));
    let (_, v) = get(&viewer, "/api/launcher/status").await;
    assert_eq!(v["settings"], json!({ "lang": "it", "theme": "dark" }));
    let (s, _) = post(&viewer, "/api/launcher/settings", json!({ "lang": "xx" })).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = post(
        &viewer,
        "/api/launcher/settings",
        json!({ "theme": "pink" }),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    // The display zone is shared too (any IANA name, ADR 0062 addendum); a name of the wrong
    // form is refused.
    let (s, _) = post(
        &viewer,
        "/api/launcher/settings",
        json!({ "zone": "America/Argentina/Buenos_Aires" }),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, v) = get(&f.router, "/api/launcher/status").await;
    assert_eq!(v["settings"]["zone"], "America/Argentina/Buenos_Aires");
    for bad in ["../etc", "Europe/<b>", "", "/UTC"] {
        let (s, _) = post(&viewer, "/api/launcher/settings", json!({ "zone": bad })).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{bad:?}");
    }
}

/// Defaults next to the program apply until the user chooses; "Override default
/// settings" only writes the defaults file (ADR 0062).
#[tokio::test(flavor = "multi_thread")]
async fn defaults_file_applies_until_user_overrides() {
    let f = fx(App::Viewer);
    let defaults = f.dir.path().join("app").join("flown6-defaults.json");
    std::fs::create_dir_all(defaults.parent().unwrap()).unwrap();
    // Unknown values (typos) are dropped, the rest applies.
    std::fs::write(
        &defaults,
        r#"{ "lang": "de", "design": "carbon", "theme": "pink" }"#,
    )
    .unwrap();
    let (_, v) = get(&f.router, "/api/launcher/status").await;
    assert_eq!(v["settings"], json!({ "lang": "de", "design": "carbon" }));

    let (s, _) = post(&f.router, "/api/launcher/settings", json!({ "lang": "fr" })).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, v) = get(&f.router, "/api/launcher/status").await;
    assert_eq!(v["settings"], json!({ "lang": "fr", "design": "carbon" }));
    // The defaults file stays unchanged.
    assert!(
        std::fs::read_to_string(&defaults)
            .unwrap()
            .contains("\"de\"")
    );

    let (s, v) = post(
        &f.router,
        "/api/launcher/settings/defaults",
        json!({ "lang": "it", "theme": "dark" }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let written: Value = serde_json::from_slice(&std::fs::read(&defaults).unwrap()).unwrap();
    assert_eq!(
        written,
        json!({ "lang": "it", "theme": "dark", "design": "carbon" })
    );
    let (s, _) = post(
        &f.router,
        "/api/launcher/settings/defaults",
        json!({ "lang": "xx" }),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

#[tokio::test(flavor = "multi_thread")]
async fn open_viewer_needs_an_existing_case() {
    let f = fx(App::Processing);
    let (s, v) = post(
        &f.router,
        "/api/launcher/open-viewer",
        json!({ "case": "/gibt/es/nicht/case.db" }),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert!(v["error"].as_str().unwrap().contains("not found"));
}

#[tokio::test(flavor = "multi_thread")]
async fn run_rejects_bad_input() {
    let f = fx(App::Processing);
    let (s, v) = post(
        &f.router,
        "/api/launcher/run",
        json!({ "image": "/gibt/es/nicht", "outDir": f.dir.path().display().to_string() }),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert!(v["error"].as_str().unwrap().contains("Image not found"));
    let (s, _) = post(
        &f.router,
        "/api/launcher/run",
        json!({ "image": image().display().to_string(), "outDir": f.dir.path().join("x").display().to_string(), "catalog": f.dir.path().display().to_string() }),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, v) = post(
        &f.router,
        "/api/launcher/run",
        json!({ "image": image().display().to_string(), "outDir": f.dir.path().join("y").display().to_string(), "platforms": ["keine"] }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let job = wait_job(&f.router, v["id"].as_u64().unwrap()).await;
    assert_eq!(job["status"], "failed");
    assert!(!f.dir.path().join("y/case.db").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn file_browser_marks_images_and_cases() {
    let f = fx(App::Viewer);
    std::fs::write(f.dir.path().join("geraet.E01"), b"x").unwrap();
    std::fs::create_dir_all(f.dir.path().join("fall")).unwrap();
    std::fs::write(f.dir.path().join("fall/case.db"), b"x").unwrap();
    std::fs::write(f.dir.path().join(".versteckt"), b"x").unwrap();
    let uri = format!(
        "/api/launcher/fs?path={}",
        url_escape(&f.dir.path().display().to_string())
    );
    let (s, v) = get(&f.router, &uri).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let entries = v["entries"].as_array().unwrap();
    let kind = |n: &str| {
        entries
            .iter()
            .find(|e| e["name"] == n)
            .map(|e| e["kind"].clone())
    };
    assert_eq!(kind("geraet.E01"), Some(json!("image")));
    assert_eq!(kind("fall"), Some(json!("casedir")));
    assert_eq!(kind(".versteckt"), None);
    // Folders first.
    assert_eq!(entries[0]["dir"], true);
    let (s, _) = get(&f.router, "/api/launcher/fs?path=%2Fgibt%2Fes%2Fnicht").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

#[tokio::test(flavor = "multi_thread")]
async fn file_browser_creates_folders() {
    let f = fx(App::Processing);
    let parent = f.dir.path().display().to_string();
    let (s, v) = post(
        &f.router,
        "/api/launcher/mkdir",
        json!({ "parent": parent, "name": "Neu 1" }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert!(f.dir.path().join("Neu 1").is_dir());
    assert!(v["path"].as_str().unwrap().ends_with("Neu 1"));
    // The same name again, path parts and empty names: rejected.
    for name in ["Neu 1", "a/b", "..", " ", "x\\y"] {
        let (s, v) = post(
            &f.router,
            "/api/launcher/mkdir",
            json!({ "parent": parent, "name": name }),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{name}: {v}");
    }
    assert!(!f.dir.path().join("a").exists());
    let (s, _) = post(
        &f.router,
        "/api/launcher/mkdir",
        json!({ "parent": "/gibt/es/nicht", "name": "x" }),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

#[tokio::test(flavor = "multi_thread")]
async fn detect_finds_android_and_keystore_next_to_image() {
    let f = fx(App::Processing);
    let ffs = f.dir.path().join("Pixel_FFS");
    std::fs::create_dir_all(ffs.join("data/system")).unwrap();
    std::fs::write(ffs.join("data/system/packages.xml"), b"<packages/>").unwrap();
    std::fs::write(f.dir.path().join("Pixel_FFS_keystore.json"), b"{}").unwrap();
    std::fs::write(f.dir.path().join("iphone_keychain.plist"), b"x").unwrap();
    let (s, v) = post(
        &f.router,
        "/api/launcher/detect",
        json!({ "image": ffs.display().to_string() }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["systems"].as_array().unwrap().len(), 1);
    assert_eq!(v["systems"][0]["platform"], "android");
    // Only the keystore matches the detected platform; the keychain is dropped.
    let keys = v["keyFiles"].as_array().unwrap();
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0]["kind"], "keystore");

    // Run with keystore: ends up in the report with SHA-256.
    let key = keys[0]["path"].as_str().unwrap().to_string();
    let (s, v) = post(
        &f.router,
        "/api/launcher/run",
        json!({ "image": image(), "outDir": f.dir.path().join("k"), "platforms": ["android"], "imageHash": false, "extractMedia": false, "keyFiles": [{ "kind": "keystore", "path": key }] }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let job = wait_job(&f.router, v["id"].as_u64().unwrap()).await;
    assert_eq!(job["status"], "done", "{job}");
    let report: Value =
        serde_json::from_slice(&std::fs::read(f.dir.path().join("k/run.json")).unwrap()).unwrap();
    assert_eq!(report["image"]["key_files"][0]["kind"], "keystore");
    assert_eq!(report["image"]["systems"][0]["platform"], "android");

    let (s, _) = post(
        &f.router,
        "/api/launcher/run",
        json!({ "image": image(), "outDir": f.dir.path().join("k2"), "keyFiles": [{ "kind": "keychain", "path": "/gibt/es/nicht" }] }),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = post(
        &f.router,
        "/api/launcher/detect",
        json!({ "image": "/gibt/es/nicht" }),
    )
    .await;
    // `not_found`: the UI never offers to start on a missing image.
    assert_eq!(s, StatusCode::NOT_FOUND);
    // Detection opens the image: never on a GET (a link or `<img>` of a foreign page).
    let uri = format!(
        "/api/launcher/detect?image={}",
        url_escape(&ffs.display().to_string())
    );
    let (s, _) = get(&f.router, &uri).await;
    assert_eq!(s, StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test(flavor = "multi_thread")]
async fn host_and_origin_are_checked() {
    let f = fx(App::Viewer);
    let bearer = format!("Bearer {}", f.hub.restrict_hosts(4711));
    let req = |host: &str| {
        Request::get("/api/launcher/status")
            .header(header::HOST, host)
            .header(header::AUTHORIZATION, &bearer)
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(
        send(&f.router, req("127.0.0.1:4711")).await.0,
        StatusCode::OK
    );
    assert_eq!(
        send(&f.router, req("localhost:4711")).await.0,
        StatusCode::OK
    );
    assert_eq!(send(&f.router, req("127.0.0.1")).await.0, StatusCode::OK);
    // DNS rebinding: foreign host name on 127.0.0.1.
    assert_eq!(
        send(&f.router, req("boese.example:4711")).await.0,
        StatusCode::FORBIDDEN
    );
    let post_from = |origin: &str| {
        Request::post("/api/launcher/close")
            .header(header::HOST, "127.0.0.1:4711")
            .header(header::AUTHORIZATION, &bearer)
            .header(header::ORIGIN, origin)
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(
        send(&f.router, post_from("http://boese.example")).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send(&f.router, post_from("http://127.0.0.1")).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send(&f.router, post_from("http://localhost")).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send(&f.router, post_from("http://127.0.0.1:4711")).await.0,
        StatusCode::NO_CONTENT
    );
    // Even a GET triggered by a foreign web page (`<img>`, `fetch` without CORS) does not get
    // to the API; the own UI and the address bar do.
    let get_from = |path: &str, site: &str| {
        Request::get(path)
            .header(header::HOST, "127.0.0.1:4711")
            .header(header::AUTHORIZATION, &bearer)
            .header("sec-fetch-site", site)
            .body(Body::empty())
            .unwrap()
    };
    for site in ["cross-site", "same-site"] {
        for path in ["/api/launcher/status", "/media/abc"] {
            assert_eq!(
                send(&f.router, get_from(path, site)).await.0,
                StatusCode::FORBIDDEN,
                "{site} {path}"
            );
        }
    }
    for site in ["same-origin", "none"] {
        assert_eq!(
            send(&f.router, get_from("/api/launcher/status", site))
                .await
                .0,
            StatusCode::OK,
            "{site}"
        );
    }
    // The UI itself can be reached from anywhere (link to the viewer).
    assert_eq!(
        send(&f.router, get_from("/", "cross-site")).await.0,
        StatusCode::OK
    );
}

/// Other users of the machine reach 127.0.0.1 too (ADR 0086): the local listener answers only
/// with the access token, given once as `?t=` (swapped for a cookie) or as `Bearer`.
#[tokio::test(flavor = "multi_thread")]
async fn local_listener_requires_token() {
    let f = fx(App::Viewer);
    let token = f.hub.restrict_hosts(4711);
    assert_eq!(f.hub.local_token(), Some(token.as_str()));
    assert!(token.len() >= 32, "{token}");
    let req = |uri: &str, extra: Option<(header::HeaderName, String)>| {
        let mut b = Request::get(uri).header(header::HOST, "127.0.0.1:4711");
        if let Some((k, v)) = extra {
            b = b.header(k, v);
        }
        f.router.clone().oneshot(b.body(Body::empty()).unwrap())
    };
    // Without a token: refused, the API as JSON, the page with a short notice.
    for uri in ["/api/launcher/status", "/media/abc", "/", "/c/x/api/meta"] {
        let r = req(uri, None).await.unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "{uri}");
        assert_eq!(r.headers()["cross-origin-resource-policy"], "same-origin");
    }
    let wrong = "0".repeat(token.len());
    let bearer = |t: &str| Some((header::AUTHORIZATION, format!("Bearer {t}")));
    let r = req("/api/launcher/status", bearer(&wrong)).await.unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    let r = req("/api/launcher/status", bearer(&token)).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    // A wrong token in the URL is refused, the right one becomes a cookie and a redirect to the
    // same address without it.
    let r = req(&format!("/?t={wrong}"), None).await.unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    assert!(r.headers().get(header::SET_COOKIE).is_none());
    let r = req(&format!("/c/h/?view=x&t={token}"), None).await.unwrap();
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
    assert_eq!(r.headers()[header::LOCATION], "/c/h/?view=x");
    let cookie = r.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .to_string();
    assert_eq!(
        cookie,
        format!("flow_t_4711={token}; HttpOnly; SameSite=Strict; Path=/")
    );
    let r = req(&format!("/?t={token}"), None).await.unwrap();
    assert_eq!(r.headers()[header::LOCATION], "/");
    // A code for one use (the browser's command line is readable for others) works once.
    let code = f.hub.one_time_code().unwrap();
    assert_ne!(code, token);
    let once = format!("/?view=x&once={code}");
    let r = req(&once, None).await.unwrap();
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
    assert_eq!(r.headers()[header::LOCATION], "/?view=x");
    assert!(r.headers().get(header::SET_COOKIE).is_some());
    let r = req(&once, None).await.unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    // `//host` would leave this server.
    let r = req(&format!("//evil.example/?t={token}"), None)
        .await
        .unwrap();
    assert_eq!(r.headers()[header::LOCATION], "/");
    // The cookie opens everything; one for another port or with a wrong value does not.
    let jar = |c: String| Some((header::COOKIE, c));
    for uri in ["/", "/api/launcher/status"] {
        let r = req(uri, jar(format!("x=1; flow_t_4711={token}")))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK, "{uri}");
    }
    let r = req("/", jar(format!("flow_t_4712={token}"))).await.unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    let r = req("/", jar(format!("flow_t_4711={wrong}"))).await.unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    // The token only in the URL of a changing request is no way in.
    let r = f
        .router
        .clone()
        .oneshot(
            Request::post(format!("/api/launcher/close?t={token}"))
                .header(header::HOST, "127.0.0.1:4711")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    // In-process (desktop program): no host list, no token.
    let g = fx(App::Viewer);
    assert_eq!(g.hub.local_token(), None);
    assert_eq!(
        get(&g.router, "/api/launcher/status").await.0,
        StatusCode::OK
    );
}

/// API answers can neither run anything when opened directly (evidence answered with an
/// executable type) nor be embedded by a foreign page in browsers without `Sec-Fetch-Site`;
/// the UI page keeps its own policy.
#[tokio::test(flavor = "multi_thread")]
async fn responses_carry_security_headers() {
    let f = fx(App::Viewer);
    let token = std::sync::OnceLock::<String>::new();
    let resp = |uri: &str| {
        let mut b = Request::get(uri).header(header::HOST, "127.0.0.1:4711");
        if let Some(t) = token.get() {
            b = b.header(header::AUTHORIZATION, format!("Bearer {t}"));
        }
        f.router.clone().oneshot(b.body(Body::empty()).unwrap())
    };
    // In-process (desktop): no host list, but the content headers.
    let r = resp("/api/launcher/status").await.unwrap();
    assert_eq!(
        r.headers()[header::CONTENT_SECURITY_POLICY],
        flown6_view::DEFAULT_CSP
    );
    assert_eq!(r.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    let _ = token.set(f.hub.restrict_hosts(4711));
    for uri in ["/api/launcher/status", "/api/unknown", "/media/abc"] {
        let r = resp(uri).await.unwrap();
        assert_eq!(
            r.headers()["cross-origin-resource-policy"],
            "same-origin",
            "{uri}"
        );
        assert!(
            r.headers()[header::CONTENT_SECURITY_POLICY]
                .to_str()
                .unwrap()
                .contains("sandbox"),
            "{uri}"
        );
    }
    let page = resp("/").await.unwrap();
    assert_eq!(
        page.headers()[header::CONTENT_SECURITY_POLICY],
        flown6_view::assets::CSP
    );
}

#[test]
fn cancelled_run_leaves_no_case_file() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("case.db");
    let catalog = flown6_catalog::Catalog::load(&repo().join("catalog")).unwrap();
    let img = flown6_image::open_image(&image()).unwrap();
    let opts = flown6_engine::RunOptions {
        cancel: Some(Arc::new(AtomicBool::new(true))),
        ..Default::default()
    };
    let r = flown6_engine::run(&catalog, img.as_ref(), &out, &opts, &mut |_| {});
    assert!(matches!(r, Err(flown6_engine::EngineError::Cancelled)));
    assert!(!out.exists());
    assert!(!dir.path().join("case.db.partial").exists());
}

#[test]
fn cancelled_overwrite_keeps_existing_case_file() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("case.db");
    std::fs::write(&out, b"alter Fall").unwrap();
    let catalog = flown6_catalog::Catalog::load(&repo().join("catalog")).unwrap();
    let img = flown6_image::open_image(&image()).unwrap();
    let opts = flown6_engine::RunOptions {
        cancel: Some(Arc::new(AtomicBool::new(true))),
        ..Default::default()
    };
    let r = flown6_engine::run(&catalog, img.as_ref(), &out, &opts, &mut |_| {});
    assert!(matches!(r, Err(flown6_engine::EngineError::Cancelled)));
    assert_eq!(std::fs::read(&out).unwrap(), b"alter Fall");
    assert!(!dir.path().join("case.db.partial").exists());
}

fn url_escape(s: &str) -> String {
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

#[tokio::test(flavor = "multi_thread")]
async fn in_process_call_ignores_scheme_and_host() {
    let f = fx(App::Processing);
    for uri in [
        "flown6://localhost/api/launcher/status",
        "http://flown6.localhost/api/launcher/status",
    ] {
        let req = axum::http::Request::get(uri).body(Vec::new()).unwrap();
        let resp = flown6_view::inproc::call(f.router.clone(), req).await;
        assert_eq!(resp.status(), StatusCode::OK, "{uri}");
        let v: Value = serde_json::from_slice(resp.body()).unwrap();
        assert!(v["catalog"]["descriptions"].as_u64().unwrap() > 100);
    }
    // POST with body and query, UI without a case.
    let body = json!({ "image": "/gibt/es/nicht", "outDir": "/tmp/x" }).to_string();
    let req = axum::http::Request::post("flown6://localhost/api/launcher/run?x=1")
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.into_bytes())
        .unwrap();
    let resp = flown6_view::inproc::call(f.router.clone(), req).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let req = axum::http::Request::get("flown6://localhost/")
        .body(Vec::new())
        .unwrap();
    let resp = flown6_view::inproc::call(f.router.clone(), req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(String::from_utf8_lossy(resp.body()).contains("<div id=\"root\">"));
}

/// Encrypted image (LUKS2 test image from flown6-image): detection reports it as blocked,
/// unlocked with a key via POST; the run opens it with the key; the key appears
/// neither in the case folder nor in the status files.
#[tokio::test(flavor = "multi_thread")]
async fn encrypted_image_detect_unlock_and_run() {
    use std::io::Read;
    let f = fx(App::Processing);
    let mut raw = Vec::new();
    flate2::read::GzDecoder::new(
        std::fs::File::open(repo().join("crates/flown6-image/tests/data/crypt/luks2.img.gz"))
            .unwrap(),
    )
    .read_to_end(&mut raw)
    .unwrap();
    let img = f.dir.path().join("luks2.img");
    std::fs::write(&img, raw).unwrap();
    let (s, v) = post(
        &f.router,
        "/api/launcher/detect",
        json!({ "image": img.display().to_string() }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["locked"], true, "{v}");
    assert_eq!(v["encrypted"][0]["scheme"], "luks2");
    let (s, v) = post(
        &f.router,
        "/api/launcher/detect",
        json!({ "image": img.display().to_string(), "unlock": ["password:falsch"] }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["locked"], true);
    let (s, v) = post(
        &f.router,
        "/api/launcher/detect",
        json!({ "image": img.display().to_string(), "unlock": ["password:buddler-test"] }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["locked"], false, "{v}");
    assert_eq!(v["encrypted"][0]["unlocked"], true);
    let out = f.dir.path().join("fall");
    let req = json!({
        "image": img.display().to_string(),
        "outDir": out.display().to_string(),
        "platforms": ["linux"],
        "unlock": ["whole=password:buddler-test"],
    });
    let (s, v) = post(&f.router, "/api/launcher/run", req).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let job = wait_job(&f.router, v["id"].as_u64().unwrap()).await;
    assert_eq!(job["status"], "done", "{job}");
    let run = std::fs::read_to_string(out.join("run.json")).unwrap();
    assert!(run.contains("\"luks2\""), "{run}");
    // The key nowhere.
    for entry in walk(f.dir.path()) {
        if entry.extension().is_some_and(|e| e == "img") {
            continue;
        }
        let b = std::fs::read(&entry).unwrap_or_default();
        assert!(
            !b.windows(12).any(|w| w == b"buddler-test"),
            "key in {}",
            entry.display()
        );
    }
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}

/// Encrypted iTunes backup without a password (ADR 0065): no key helps, so not
/// "blocked" but readable with a note – the run evaluates the unencrypted parts.
#[tokio::test(flavor = "multi_thread")]
async fn encrypted_itunes_backup_is_not_locked() {
    let f = fx(App::Processing);
    let img = repo().join("crates/flown6-image/tests/data/backup/itunes_encrypted");
    let (s, v) = post(
        &f.router,
        "/api/launcher/detect",
        json!({ "image": img.display().to_string() }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["locked"], false, "{v}");
    assert!(
        v["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap_or("").contains("encrypted iTunes")),
        "{v}"
    );
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let t = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_tree(&e.path(), &t);
        } else {
            std::fs::copy(e.path(), &t).unwrap();
        }
    }
}

async fn wait_batch(r: &axum::Router, id: &str) -> Value {
    for _ in 0..1200 {
        let (s, v) = get(r, &format!("/api/launcher/batch/{id}")).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        if v["done"] == true {
            return v;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("batch {id} does not end");
}

/// Several exhibits into a new case at once: the case exists before the first run, the
/// identifiers are reserved up front, the runs go one after another and the case index is built
/// once at the end.
#[tokio::test(flavor = "multi_thread")]
async fn batch_processes_several_exhibits_and_builds_the_index_once() {
    let f = fx(App::Processing);
    let images: Vec<PathBuf> = (1..=3)
        .map(|n| {
            let p = f.dir.path().join(format!("bilder/geraet{n}"));
            copy_tree(&image(), &p);
            p
        })
        .collect();
    let dir = f.dir.path().join("Fälle/Stapel");
    let exhibits: Vec<Value> = images
        .iter()
        .enumerate()
        .map(|(n, p)| {
            json!({
                "image": p.display().to_string(),
                "exhibitId": if n == 1 { json!("Handy") } else { Value::Null },
                "exhibitName": format!("Gerät {}", n + 1),
            })
        })
        .collect();

    // Checked before anything is created: a missing image refuses the whole batch.
    let mut broken = exhibits.clone();
    broken.push(json!({ "image": f.dir.path().join("fehlt.E01").display().to_string() }));
    let req = |ex: Vec<Value>| {
        json!({
            "fall": { "dir": dir.display().to_string(), "create": true, "name": "Stapelfall", "reference": "AZ 7" },
            "exhibits": ex,
            "extractMedia": false,
        })
    };
    let (s, v) = post(&f.router, "/api/launcher/run-batch", req(broken)).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    assert!(v["error"].as_str().unwrap().contains("Exhibit 4"), "{v}");
    assert!(!dir.exists());
    // The same image twice is refused as well.
    let twice = vec![exhibits[0].clone(), exhibits[0].clone()];
    let (s, _) = post(&f.router, "/api/launcher/run-batch", req(twice)).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    let (s, v) = post(&f.router, "/api/launcher/run-batch", req(exhibits)).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let ids: Vec<&str> = v["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|j| j["exhibitId"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["A1", "Handy", "A2"]);
    // The case exists right away.
    assert!(flown6_case::fall::is_fall(&dir));
    let batch = v["batch"].as_str().unwrap().to_string();
    let b = wait_batch(&f.router, &batch).await;
    let jobs = b["jobs"].as_array().unwrap();
    for j in jobs {
        assert_eq!(j["status"], "done", "{b}");
        assert!(j["artifacts"].as_i64().unwrap() > 0, "{b}");
    }
    // One after another.
    for w in jobs.windows(2) {
        assert!(w[1]["startedMs"].as_i64().unwrap() >= w[0]["finishedMs"].as_i64().unwrap());
    }
    assert_eq!(b["index"]["state"], "done", "{b}");
    assert_eq!(b["index"]["report"]["mode"], "rebuild", "{b}");
    assert_eq!(b["index"]["report"]["added"], json!(["A1", "Handy", "A2"]));
    // No run built the index itself.
    for j in jobs {
        let (_, full) = get(&f.router, &format!("/api/launcher/jobs/{}", j["id"])).await;
        let log: Vec<&str> = full["log"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l.as_str().unwrap())
            .collect();
        assert!(
            log.iter()
                .any(|l| l.contains("built once after the last exhibit"))
        );
        assert!(!log.iter().any(|l| l.starts_with("Case index:")), "{log:?}");
    }
    let fall = flown6_case::fall::Fall::open(&dir).unwrap();
    assert_eq!(fall.manifest.reference.as_deref(), Some("AZ 7"));
    let names: Vec<(&str, &str)> = fall
        .manifest
        .exhibits
        .iter()
        .map(|e| (e.id.as_str(), e.name.as_str()))
        .collect();
    assert_eq!(
        names,
        [("A1", "Gerät 1"), ("Handy", "Gerät 2"), ("A2", "Gerät 3")]
    );
    assert_eq!(fall.index_plan(), flown6_case::fall::IndexPlan::Fresh);

    // A second batch into the existing case: numbered on, appended to the index.
    let more = f.dir.path().join("bilder/geraet4");
    copy_tree(&image(), &more);
    let (s, v) = post(
        &f.router,
        "/api/launcher/run-batch",
        json!({
            "fall": { "dir": dir.display().to_string() },
            "exhibits": [{ "image": more.display().to_string() }],
            "extractMedia": false,
        }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["jobs"][0]["exhibitId"], "A3");
    let b = wait_batch(&f.router, v["batch"].as_str().unwrap()).await;
    assert_eq!(b["index"]["report"]["mode"], "append", "{b}");
    assert_eq!(
        flown6_case::fall::Fall::open(&dir).unwrap().index_plan(),
        flown6_case::fall::IndexPlan::Fresh
    );
}

/// Cancelling a batch: waiting runs drop out, their reserved folders go; the index covers the
/// exhibits that were processed.
#[tokio::test(flavor = "multi_thread")]
async fn cancelled_batch_releases_waiting_exhibits() {
    let f = fx(App::Processing);
    let images: Vec<PathBuf> = (1..=3)
        .map(|n| {
            let p = f.dir.path().join(format!("bilder/g{n}"));
            copy_tree(&image(), &p);
            p
        })
        .collect();
    let dir = f.dir.path().join("Fälle/Abbruch");
    let (s, v) = post(
        &f.router,
        "/api/launcher/run-batch",
        json!({
            "fall": { "dir": dir.display().to_string(), "create": true, "name": "Abbruch" },
            "exhibits": images.iter().map(|p| json!({ "image": p.display().to_string() })).collect::<Vec<_>>(),
            "extractMedia": false,
        }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let batch = v["batch"].as_str().unwrap().to_string();
    let (s, _) = post(
        &f.router,
        &format!("/api/launcher/batch/{batch}/cancel"),
        json!({}),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let b = wait_batch(&f.router, &batch).await;
    let statuses: Vec<&str> = b["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|j| j["status"].as_str().unwrap())
        .collect();
    // The second and third never started.
    assert_eq!(&statuses[1..], ["cancelled", "cancelled"], "{b}");
    assert!(!dir.join("asservate/A2").exists());
    assert!(!dir.join("asservate/A3").exists());
    assert!(matches!(b["index"]["state"].as_str(), Some("done")), "{b}");
    let fall = flown6_case::fall::Fall::open(&dir).unwrap();
    assert_eq!(fall.index_plan(), flown6_case::fall::IndexPlan::Fresh);
    assert!(fall.manifest.exhibits.len() <= 1);
}

/// Several cases at the same time under `/c/<handle>/…`: each address reaches its own case,
/// the program's own routes work under the prefix, and the window's case stays untouched.
#[tokio::test(flavor = "multi_thread")]
async fn case_scoped_addresses_serve_several_cases_at_once() {
    let f = fx(App::Viewer);
    let a = support::demo::build(&f.dir.path().join("a").join("case.db"));
    let b = support::demo::build(&f.dir.path().join("b").join("case.db"));
    let r = &f.router;

    let mut handles = vec![];
    for case in [&a.case, &b.case] {
        let (s, v) = post(r, "/api/cases/open", json!({ "case": case })).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let h = v["handle"].as_str().unwrap().to_string();
        assert_eq!(v["url"], format!("/c/{h}/"));
        handles.push(h);
    }
    assert_ne!(handles[0], handles[1]);
    let (s, v) = get(r, "/api/cases").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["cases"].as_array().unwrap().len(), 2);

    // No case is open in the window itself: only the scoped addresses answer.
    let (s, v) = get(r, "/api/meta").await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["code"], "no_case");
    for h in &handles {
        let (s, v) = get(r, &format!("/c/{h}/api/meta")).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        // The program's own routes under the prefix name the case of the address.
        let (s, v) = get(r, &format!("/c/{h}/api/launcher/status")).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["open"]["handle"], h.as_str());
        // The page itself.
        let resp = r
            .clone()
            .oneshot(
                Request::get(format!("/c/{h}/"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    // A comment in one case does not appear in the other.
    let (s, v) = post(
        r,
        &format!("/c/{}/api/notes", handles[0]),
        json!({ "target": "a:1", "text": "nur in Fall A" }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let count = |v: &Value| v["notes"].as_array().map(|n| n.len()).unwrap_or(0);
    let (_, in_a) = get(r, &format!("/c/{}/api/notes?target=a:1", handles[0])).await;
    let (_, in_b) = get(r, &format!("/c/{}/api/notes?target=a:1", handles[1])).await;
    assert_eq!((count(&in_a), count(&in_b)), (1, 0), "{in_a} {in_b}");

    // Unknown handle and nested prefixes: nothing.
    let (s, _) = get(r, "/c/0000000000000000/api/meta").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = get(r, &format!("/c/{0}/c/{0}/api/meta", handles[0])).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // Closed: the address is gone, the other case still answers.
    let (s, _) = post(r, &format!("/api/cases/{}/close", handles[0]), json!({})).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = get(r, &format!("/c/{}/api/meta", handles[0])).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = get(r, &format!("/c/{}/api/meta", handles[1])).await;
    assert_eq!(s, StatusCode::OK);
}

/// The same image twice into one case would duplicate all its records: the run asks first
/// (`409 same_image`, nothing reserved) and adds it only on request.
#[tokio::test(flavor = "multi_thread")]
async fn same_image_twice_into_a_case_asks_first() {
    let f = fx(App::Processing);
    let fall = f.dir.path().join("Fall S");
    let img = image().display().to_string();
    let run = |fall_target: Value| json!({ "image": img, "outDir": "", "platforms": ["android"], "extractMedia": false, "fall": fall_target });
    let (s, v) = post(
        &f.router,
        "/api/launcher/run",
        run(json!({ "dir": fall.display().to_string(), "create": true, "name": "S" })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let job = wait_job(&f.router, v["id"].as_u64().unwrap()).await;
    assert_eq!(job["status"], "done", "{job}");

    let add = json!({ "dir": fall.display().to_string(), "create": false });
    let (s, v) = post(&f.router, "/api/launcher/run", run(add.clone())).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["code"], "same_image", "{v}");
    assert_eq!(v["exhibit"], "A1", "{v}");
    assert!(!fall.join("asservate/A2").exists(), "nothing reserved");

    let mut add = add;
    add["allowSameImage"] = json!(true);
    let (s, v) = post(&f.router, "/api/launcher/run", run(add)).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let job = wait_job(&f.router, v["id"].as_u64().unwrap()).await;
    assert_eq!(job["status"], "done", "{job}");
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(fall.join("fall.json")).unwrap()).unwrap();
    assert_eq!(manifest["exhibits"].as_array().unwrap().len(), 2);
}

/// An image no file can be read from (unsupported format) is not reported as a clean
/// success: the summary carries the notice and the number of files read.
#[tokio::test(flavor = "multi_thread")]
async fn unsupported_image_reports_its_notice() {
    let f = fx(App::Processing);
    let img = f.dir.path().join("notes.txt");
    std::fs::write(&img, "plain text, not an image\n".repeat(64)).unwrap();
    let out = f.dir.path().join("out");
    let (s, v) = post(
        &f.router,
        "/api/launcher/run",
        json!({ "image": img.display().to_string(), "outDir": out.display().to_string(), "platforms": ["android"], "extractMedia": false }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let job = wait_job(&f.router, v["id"].as_u64().unwrap()).await;
    assert_eq!(job["status"], "done", "{job}");
    let image = &job["summary"]["image"];
    assert_eq!(image["files"], 0, "{job}");
    assert!(
        image["warnings"].as_array().is_some_and(|w| w
            .iter()
            .any(|w| w.as_str().unwrap_or("").contains("run without files"))),
        "{job}"
    );
}
