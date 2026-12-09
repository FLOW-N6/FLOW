//! FLOW (ADR 0014): programs, cases from `recent.json` with key figures (schema 3/4/5, missing,
//! broken, too new), sidecar counters, status files of the runs (processing writes, FLOW reads,
//! orphaned runs), separate routes. Case file and sidecar stay unchanged throughout.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use flown6_view::launcher::Hub;
use flown6_view::runs::{self, RunStatus};
use flown6_view::{App, ViewOptions};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tower::ServiceExt;

fn repo() -> PathBuf {
    flown6_case::store::canonical_path(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
}

fn hub_in(dir: &Path, app: App) -> Arc<Hub> {
    Hub::new(ViewOptions {
        app,
        catalog: Some(repo().join("catalog")),
        config_dir: Some(dir.join("config")),
        no_open: true,
        ..Default::default()
    })
    .unwrap()
}

fn router(dir: &Path, app: App) -> axum::Router {
    flown6_view::hub_router(hub_in(dir, app))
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

async fn delete(r: &axum::Router, uri: &str) -> (StatusCode, Value) {
    send(r, Request::delete(uri).body(Body::empty()).unwrap()).await
}

/// Content of a folder with size and modification time (to check that nothing was written).
fn snapshot(dir: &Path) -> BTreeMap<String, (u64, std::time::SystemTime)> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            let md = e.metadata().unwrap();
            // Folders by their number of entries: NTFS updates a folder's time stamp late.
            let v = if md.is_dir() {
                (
                    std::fs::read_dir(e.path()).unwrap().count() as u64,
                    std::time::UNIX_EPOCH,
                )
            } else {
                (md.len(), md.modified().unwrap())
            };
            (e.file_name().to_string_lossy().into_owned(), v)
        })
        .collect()
}

/// Minimal case file of an older schema version: `meta` and `artifacts` with `n` rows.
fn old_case(path: &Path, schema: u32, n: i64) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let c = rusqlite::Connection::open(path).unwrap();
    c.execute_batch(&format!(
        "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
         INSERT INTO meta VALUES ('schema_version', '{schema}'), ('engine_version', '0.0.9'),
           ('catalog_commit', 'abc123'), ('image_kind', 'e01'), ('created_at', '2026-01-02T03:04:05Z');
         CREATE TABLE artifacts (id INTEGER PRIMARY KEY, description_id TEXT);
         WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM c WHERE i < {n})
         INSERT INTO artifacts SELECT i, 'x/y' FROM c;"
    ))
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn programs_and_versions() {
    let dir = tempfile::tempdir().unwrap();
    let r = router(dir.path(), App::Flow);
    let (s, v) = get(&r, "/api/launcher/status").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["app"], "flow");
    let (s, v) = get(&r, "/api/launcher/programs").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let ids: Vec<&str> = v["programs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["viewer", "processing", "analyse"]);
    assert_eq!(v["versions"]["caseSchema"], flown6_case::SCHEMA_VERSION);
    assert_eq!(v["versions"]["engine"], flown6_engine::ENGINE_VERSION);
    assert!(v["catalog"]["descriptions"].as_u64().unwrap() > 100);
    assert!(v["configDir"].as_str().unwrap().ends_with("config"));
    assert!(v["runsDir"].as_str().unwrap().ends_with("runs"));
    // An unknown program is not started.
    let (s, v) = post(&r, "/api/launcher/start", json!({ "program": "viewer" })).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert_eq!(v["code"], "validation_error");
}

#[tokio::test(flavor = "multi_thread")]
async fn cases_are_enriched_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let r = router(dir.path(), App::Flow);
    // Schema 5 (demo with derived structures), without a sidecar.
    let five = dir.path().join("Fall Fünf");
    std::fs::create_dir_all(&five).unwrap();
    let demo = support::demo::build(&five.join("case.db"));
    let notes = flown6_case::store::default_notes(&demo.case);
    let _ = std::fs::remove_file(&notes);
    let before = snapshot(&five);
    // Schema 4 and 3, broken, too new, missing.
    let four = dir.path().join("vier/case.db");
    old_case(&four, 4, 1234);
    let three = dir.path().join("drei/case.db");
    old_case(&three, 3, 7);
    let broken = dir.path().join("kaputt/case.db");
    std::fs::create_dir_all(broken.parent().unwrap()).unwrap();
    std::fs::write(&broken, b"kein sqlite").unwrap();
    let new = dir.path().join("neu/case.db");
    old_case(&new, 99, 1);

    // Adding: the case folder is enough; broken files are rejected.
    let (s, v) = post(
        &r,
        "/api/launcher/cases",
        json!({ "path": five.display().to_string() }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["state"], "ok");
    assert_eq!(v["facts"]["schema"], flown6_case::SCHEMA_VERSION);
    let total = {
        let c = flown6_case::open_read_only(&demo.case).unwrap();
        c.query_row("SELECT count(*) FROM artifacts", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    assert_eq!(v["facts"]["artifacts"], total);
    assert!(v["facts"]["descriptions"].as_u64().unwrap() >= 3);
    assert!(v["facts"]["createdAt"].is_string());
    assert!(v["sidecar"].is_null());
    assert_eq!(v["mediaStore"], true);
    for p in [&four, &three, &new] {
        let (s, v) = post(
            &r,
            "/api/launcher/cases",
            json!({ "path": p.display().to_string() }),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
    }
    let (s, v) = post(
        &r,
        "/api/launcher/cases",
        json!({ "path": broken.display().to_string() }),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    assert_eq!(v["code"], "validation_error");
    let (s, _) = post(
        &r,
        "/api/launcher/cases",
        json!({ "path": dir.path().join("nichts").display().to_string() }),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    // Broken and missing cases can get into the list via FLOW Explore.
    let config = dir.path().join("config");
    let mut recent: Vec<Value> =
        serde_json::from_slice(&std::fs::read(config.join("recent.json")).unwrap()).unwrap();
    recent.push(json!({ "path": broken.display().to_string(), "opened_ms": 1 }));
    recent.push(
        json!({ "path": dir.path().join("weg/case.db").display().to_string(), "opened_ms": 2 }),
    );
    std::fs::write(
        config.join("recent.json"),
        serde_json::to_vec(&recent).unwrap(),
    )
    .unwrap();

    let (s, v) = get(&r, "/api/launcher/cases?sort=name&order=asc").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["total"], 6);
    assert_eq!(v["hasMore"], false);
    let by_name: BTreeMap<String, Value> = v["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["name"].as_str().unwrap().to_string(), c.clone()))
        .collect();
    let names: Vec<&str> = v["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["drei", "Fall Fünf", "kaputt", "neu", "vier", "weg"]);
    assert_eq!(by_name["vier"]["facts"]["schema"], 4);
    assert_eq!(by_name["vier"]["facts"]["artifacts"], 1234);
    assert_eq!(by_name["vier"]["facts"]["catalogVersion"], "abc123");
    assert_eq!(by_name["vier"]["facts"]["imageKind"], "e01");
    assert_eq!(by_name["drei"]["facts"]["artifacts"], 7);
    assert_eq!(by_name["kaputt"]["state"], "invalid");
    assert!(by_name["kaputt"]["facts"]["error"].is_string());
    assert_eq!(by_name["neu"]["state"], "too_new");
    assert_eq!(by_name["weg"]["state"], "missing");
    assert!(by_name["weg"]["size"].is_null());
    // Reading created nothing (no sidecar, no -journal/-shm) and changed nothing.
    assert!(!notes.exists());
    assert_eq!(snapshot(&five), before);

    // Search, filter, sorting, pages.
    let (_, v) = get(&r, "/api/launcher/cases?q=f%C3%BCnf").await;
    assert_eq!(v["total"], 1);
    let (_, v) = get(&r, "/api/launcher/cases?state=missing").await;
    assert_eq!(v["rows"][0]["name"], "weg");
    let (_, v) = get(&r, "/api/launcher/cases?sort=artifacts&order=desc&limit=2").await;
    assert_eq!(v["rows"][0]["name"], "vier");
    assert_eq!(v["hasMore"], true);
    let (s, v) = get(&r, "/api/launcher/cases?sort=evil").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert_eq!(v["code"], "validation_error");
    // A nonsensical offset is an empty page, not an overflow.
    for list in ["cases", "runs"] {
        let (s, v) = get(
            &r,
            &format!("/api/launcher/{list}?offset=18446744073709551615"),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{list}: {v}");
        assert_eq!(v["rows"], json!([]), "{list}");
        assert_eq!(v["hasMore"], false, "{list}");
    }

    // Sidecar: counters, read only.
    {
        let n = flown6_case::notes::Notes::open(&notes, "abc").unwrap();
        let tag = n.create_tag("wichtig", "#ff0000", "a").unwrap();
        n.set_tag(
            &[
                format!("r:{}", "a".repeat(32)),
                format!("r:{}", "b".repeat(32)),
            ],
            tag.id,
            true,
            "a",
        )
        .unwrap();
        n.add_note("r:1", "Notiz", "a").unwrap();
        n.set_bookmark(&format!("r:{}", "c".repeat(32)), true, "a")
            .unwrap();
    }
    let before_notes = snapshot(&five);
    let (_, v) = get(&r, "/api/launcher/cases?q=f%C3%BCnf").await;
    let sc = &v["rows"][0]["sidecar"];
    assert_eq!(
        (
            sc["tags"].as_u64(),
            sc["tagged"].as_u64(),
            sc["notes"].as_u64(),
            sc["bookmarks"].as_u64()
        ),
        // "wichtig", "Lesezeichen" and "Kommentar" (ADR 0046: the comment hangs on a
        // tag assignment); bookmark and comment are the third and fourth tag reference.
        (Some(3), Some(4), Some(1), Some(1)),
        "{sc}"
    );
    assert_eq!(
        snapshot(&five),
        before_notes,
        "FLOW hat im Fallordner geschrieben"
    );

    // Remove from the list: only recent.json.
    let (s, v) = post(
        &r,
        "/api/launcher/cases/remove",
        // As listed: absolute, the drive as given (no `\\?\` prefix on Windows).
        json!({ "path": std::path::absolute(&four).unwrap().display().to_string() }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["removed"], true);
    assert!(four.is_file());
    let (_, v) = get(&r, "/api/launcher/cases").await;
    assert_eq!(v["total"], 5);
}

#[tokio::test(flavor = "multi_thread")]
async fn processing_status_is_visible_in_flow() {
    let dir = tempfile::tempdir().unwrap();
    let processing = router(dir.path(), App::Processing);
    let hex = router(dir.path(), App::Flow);
    let out = dir.path().join("Fall");
    let (s, v) = post(
        &processing,
        "/api/launcher/run",
        json!({
            "image": repo().join("catalog/fixtures/com.example.chat/14.3.2").display().to_string(),
            "outDir": out.display().to_string(),
            "platforms": ["android"],
            "extractMedia": false,
        }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let id = v["id"].as_u64().unwrap();
    let mut seen_running = false;
    let run = loop {
        let (_, runs) = get(&hex, "/api/launcher/runs").await;
        if let Some(r) = runs["rows"].as_array().and_then(|a| a.first()).cloned() {
            if r["state"] == "running" {
                seen_running = true;
            } else {
                break r;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    let (_, job) = get(&processing, &format!("/api/launcher/jobs/{id}")).await;
    assert_eq!(job["status"], "done", "{job}");
    assert_eq!(run["state"], "done", "{run}");
    assert_eq!(run["program"], "processing");
    assert_eq!(run["pid"], std::process::id());
    assert_eq!(run["artifacts"], job["summary"]["totals"]["artifacts"]);
    assert_eq!(run["output"], out.join("case.db").display().to_string());
    assert_eq!(run["progress"]["percent"], 100.0);
    assert!(run["progress"]["total"].as_u64().unwrap() > 10);
    assert!(run["finishedMs"].as_i64().unwrap() >= run["startedMs"].as_i64().unwrap());
    let _ = seen_running;
    assert_eq!(run["outputExists"], true);
    // Result deleted: no "Open in FLOW Explore" any more.
    std::fs::rename(out.join("case.db"), out.join("case.db.weg")).unwrap();
    // Exact at once on a fast local disk; a slow check (busy CI runner) is reused up to 20 s.
    let t = std::time::Instant::now();
    let runs = loop {
        let (_, runs) = get(&hex, "/api/launcher/runs").await;
        if runs["rows"][0]["outputExists"] == false || t.elapsed().as_secs() > 25 {
            break runs;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    };
    assert_eq!(runs["rows"][0]["outputExists"], false);
    std::fs::rename(out.join("case.db.weg"), out.join("case.db")).unwrap();

    // Orphaned run: state running, process no longer alive, no sign of life for 20 s.
    let runs_dir = dir.path().join("config/runs");
    let now = flown6_view::time::now_ms();
    let orphan = RunStatus {
        version: runs::FORMAT_VERSION,
        id: "1-999999-0".into(),
        pid: 999_999_999,
        host: runs::host_name(),
        program: "cli".into(),
        image: "x.E01".into(),
        output: None,
        started_ms: now - 60_000,
        updated_ms: now - 20_000,
        finished_ms: None,
        state: "running".into(),
        phase: "extract".into(),
        step: None,
        progress: Default::default(),
        artifacts: None,
        exit_code: None,
        error: None,
        cancelled_by: None,
    };
    runs::write_atomic(
        &runs_dir.join("1-999999-0.json"),
        &serde_json::to_vec(&orphan).unwrap(),
    )
    .unwrap();
    let (_, v) = get(&hex, "/api/launcher/runs?state=interrupted").await;
    assert_eq!(v["total"], 1, "{v}");
    assert_eq!(v["rows"][0]["id"], "1-999999-0");
    let (_, v) = get(&hex, "/api/launcher/runs").await;
    assert_eq!(v["total"], 2);
    assert_eq!(v["running"], 0);

    // Removing and cleaning up; invalid identifiers are rejected.
    let (s, _) = delete(&hex, "/api/launcher/runs/1-999999-0").await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = delete(&hex, "/api/launcher/runs/1-999999-0").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = delete(&hex, "/api/launcher/runs/..%2Fx").await;
    assert_ne!(s, StatusCode::NO_CONTENT);
    let (s, v) = post(&hex, "/api/launcher/runs/cleanup", json!({ "keep": 0 })).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["removed"], 1);
    let (_, v) = get(&hex, "/api/launcher/runs").await;
    assert_eq!(v["total"], 0);
}

/// FLOW contains Processing and FLOW Identify as sections, but no viewer (it starts as a window of
/// its own, ADR 0020); the other programs have no FLOW routes.
/// Waits until a job ends and returns it.
async fn wait_job(r: &axum::Router, id: u64) -> Value {
    loop {
        let (_, job) = get(r, &format!("/api/launcher/jobs/{id}")).await;
        if job["status"] != "running" && job["status"] != "queued" {
            return job;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// Portable case straight from processing (ADR 0032): additionally (new case with exhibit) and
/// exclusively (single case file directly in the package folder).
#[tokio::test(flavor = "multi_thread")]
async fn processing_makes_a_portable_case() {
    let dir = tempfile::tempdir().unwrap();
    let processing = router(dir.path(), App::Processing);
    let image = repo()
        .join("catalog/fixtures/com.example.chat/14.3.2")
        .display()
        .to_string();
    let sums = |p: &Path| std::fs::read_to_string(p.join("SHA256SUMS.txt")).unwrap();

    // a) New case, additionally portable
    let fall = dir.path().join("Fall A");
    let pkg = dir.path().join("Fall A-portabel");
    let (s, v) = post(
        &processing,
        "/api/launcher/run",
        json!({
            "image": image,
            "outDir": fall.display().to_string(),
            "platforms": ["android"],
            "fall": { "dir": fall.display().to_string(), "create": true, "name": "Fall A" },
            "portable": { "mode": "also", "dir": pkg.display().to_string(), "viewer": false },
        }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let job = wait_job(&processing, v["id"].as_u64().unwrap()).await;
    assert_eq!(job["status"], "done", "{job}");
    let p = &job["summary"]["portable"];
    assert!(p["files"].as_u64().unwrap() > 3, "{p}");
    assert_eq!(p["fall"]["indexCopied"], true, "{p}");
    assert!(pkg.join("Fall A/fall.json").is_file());
    assert!(pkg.join("Fall A/asservate/A1/case.db").is_file());
    assert!(sums(&pkg).contains("Fall A/fall.index.db"));
    assert!(fall.join("fall.json").is_file(), "Arbeitsfall bleibt");

    // The same package folder once more: not empty → rejected before anything runs.
    let (s, v) = post(
        &processing,
        "/api/launcher/run",
        json!({
            "image": image,
            "outDir": dir.path().join("B").display().to_string(),
            "platforms": ["android"],
            "portable": { "mode": "also", "dir": pkg.display().to_string() },
        }),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");

    // b) Only portable: destination folder directly in the package folder
    let pkg2 = dir.path().join("Paket");
    let out = pkg2.join("Fall B");
    let (s, v) = post(
        &processing,
        "/api/launcher/run",
        json!({
            "image": image,
            "outDir": out.display().to_string(),
            "platforms": ["android"],
            "extractMedia": false,
            "portable": { "mode": "only", "dir": pkg2.display().to_string(), "viewer": false },
        }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let job = wait_job(&processing, v["id"].as_u64().unwrap()).await;
    assert_eq!(job["status"], "done", "{job}");
    let text = sums(&pkg2);
    for f in ["Fall B/case.db", "Fall B/run.json", "README.txt"] {
        assert!(text.contains(f), "{f}: {text}");
    }
    // Every listed file matches.
    for line in text.lines() {
        let (h, rel) = line.split_once("  ").unwrap();
        assert_eq!(
            flown6_case::file_sha256(&pkg2.join(rel)).unwrap(),
            h,
            "{rel}"
        );
    }

    // b) with an existing case or outside the package folder: rejected.
    for body in [
        json!({ "fall": { "dir": fall.display().to_string() },
                "portable": { "mode": "only", "dir": dir.path().join("P3").display().to_string() } }),
        json!({ "outDir": dir.path().join("woanders").display().to_string(),
                "portable": { "mode": "only", "dir": dir.path().join("P4").display().to_string() } }),
    ] {
        let mut body = body;
        body["image"] = json!(image);
        body["platforms"] = json!(["android"]);
        let (s, v) = post(&processing, "/api/launcher/run", body).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn flow_routes_are_separate() {
    let dir = tempfile::tempdir().unwrap();
    let hex = router(dir.path(), App::Flow);
    for route in ["/api/launcher/open", "/api/launcher/close"] {
        let (s, _) = post(&hex, route, json!({})).await;
        assert_eq!(s, StatusCode::CONFLICT, "FLOW {route}");
    }
    for route in ["/api/meta", "/api/artifacts"] {
        let (s, _) = get(&hex, route).await;
        assert_eq!(s, StatusCode::CONFLICT, "FLOW {route}");
    }
    for route in [
        "/api/launcher/run",
        "/api/launcher/jobs/1/cancel",
        "/api/launcher/analyse",
        "/api/launcher/analyse/1/answer",
        "/api/launcher/open-viewer",
        "/api/launcher/detect",
    ] {
        let (s, _) = post(&hex, route, json!({})).await;
        assert_ne!(s, StatusCode::CONFLICT, "FLOW {route}");
    }
    for route in ["/api/launcher/jobs/1", "/api/launcher/analyse/check"] {
        let (s, _) = get(&hex, route).await;
        assert_ne!(s, StatusCode::CONFLICT, "FLOW {route}");
    }
    for app in [App::Viewer, App::Processing, App::Analyse] {
        let r = router(dir.path(), app);
        for route in [
            "/api/launcher/programs",
            "/api/launcher/cases",
            "/api/launcher/runs",
        ] {
            let (s, _) = get(&r, route).await;
            assert!(
                s == StatusCode::CONFLICT || (app == App::Viewer && s != StatusCode::OK),
                "{app:?} {route} → {s}"
            );
        }
        for route in [
            "/api/launcher/start",
            "/api/launcher/cases",
            "/api/launcher/cases/remove",
            "/api/launcher/reveal",
            "/api/launcher/runs/cleanup",
        ] {
            let (s, _) = post(&r, route, json!({ "program": "processing", "path": "/" })).await;
            assert_eq!(s, StatusCode::CONFLICT, "{app:?} {route}");
        }
    }
}

/// A relative path (e.g. from `flowN6 view fall/case.db` in `recent.json`) opens the file
/// relative to the working directory, not from the root (`/fall/case.db`).
#[test]
fn relative_case_paths_open_relative_to_the_working_directory() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let abs = dir.path().canonicalize().unwrap().join("case.db");
    old_case(&abs, 4, 3);
    let cwd = std::env::current_dir().unwrap().canonicalize().unwrap();
    let common = cwd
        .components()
        .zip(abs.components())
        .take_while(|(a, b)| a == b)
        .count();
    let mut rel = PathBuf::new();
    for _ in cwd.components().skip(common) {
        rel.push("..");
    }
    rel.extend(abs.components().skip(common));
    assert!(rel.is_relative() && rel.is_file(), "{}", rel.display());
    let f = flown6_view::flow::case_facts(&rel);
    assert_eq!(f.error, None, "{}", rel.display());
    assert_eq!(f.artifacts, Some(3));
}

/// ADR 0034: the waiting jobs of `queue.json` are queued again after a restart, and jobs that
/// needed keys come back as `interrupted`. The first scheduling pass at start (network mode)
/// used to write the still empty queue over the file before it was read.
#[tokio::test(flavor = "multi_thread")]
async fn waiting_jobs_survive_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config");
    std::fs::create_dir_all(&cfg).unwrap();
    let missing = dir.path().join("no-such-image");
    std::fs::write(
        cfg.join("queue.json"),
        json!({
            "format": "flown6-queue/1",
            "jobs": [
                {
                    "request": { "image": "/evidence/locked.E01", "outDir": "/out/a" },
                    "priority": "high",
                    "submittedBy": { "user": "anna" },
                    "queuedMs": 1_700_000_000_000_i64,
                    "needsKeys": true,
                },
                {
                    "request": { "image": missing, "outDir": dir.path().join("out-b") },
                    "priority": "normal",
                    "queuedMs": 1_700_000_000_001_i64,
                    "needsKeys": false,
                },
            ],
        })
        .to_string(),
    )
    .unwrap();
    let r = router(dir.path(), App::Flow);
    let (s, v) = get(&r, "/api/launcher/queue").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let rows = v["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{v}");
    let keyed = rows
        .iter()
        .find(|j| j["image"] == "/evidence/locked.E01")
        .unwrap();
    assert_eq!(keyed["status"], "interrupted", "{keyed}");
    assert_eq!(keyed["priority"], "high");
    assert_eq!(keyed["submittedBy"]["user"], "anna");
    assert!(keyed["error"].as_str().unwrap().contains("keys"), "{keyed}");
    // Not silently dropped either: reported as not queued again, with the reason.
    let other = rows
        .iter()
        .find(|j| j["image"] != "/evidence/locked.E01")
        .unwrap();
    assert_eq!(other["status"], "interrupted", "{other}");
    assert!(
        other["error"].as_str().unwrap().contains("Image not found"),
        "{other}"
    );
}
