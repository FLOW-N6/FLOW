//! Integrity of what leaves the case: HTML export (re-hashed media, checksum file), media served
//! from the store (size must match the case file), report (tool, annotations, deleted records).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use flown6_view::ViewOptions;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;
use support::demo;
use tower::ServiceExt;

async fn call(r: &axum::Router, req: Request<Body>) -> (StatusCode, Vec<u8>) {
    let resp = r.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    (status, body)
}

async fn post(r: &axum::Router, uri: &str, body: Value) -> (StatusCode, Value) {
    let req = Request::post(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let (s, b) = call(r, req).await;
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

/// Every line of `SHA256SUMS.txt` matches its file, and every file of the export is listed.
fn check_sums(out: &Path) {
    let text = std::fs::read_to_string(out.join("SHA256SUMS.txt")).unwrap();
    let mut listed = BTreeSet::new();
    for line in text.lines() {
        let (h, rel) = line.split_once("  ").unwrap();
        assert_eq!(
            flown6_case::file_sha256(&out.join(rel)).unwrap(),
            h,
            "{rel}"
        );
        listed.insert(rel.to_string());
    }
    let mut on_disk = BTreeSet::new();
    for name in ["index.html", "case.db", "notes.json"] {
        if out.join(name).is_file() {
            on_disk.insert(name.to_string());
        }
    }
    if let Ok(rd) = std::fs::read_dir(out.join("media")) {
        for e in rd {
            on_disk.insert(format!(
                "media/{}",
                e.unwrap().file_name().to_string_lossy()
            ));
        }
    }
    assert_eq!(listed, on_disk);
}

#[test]
fn html_export_rehashes_media_and_lists_checksums() {
    let dir = tempfile::tempdir().unwrap();
    let d = demo::build(&dir.path().join("case.db"));
    // One medium in the store is damaged (same size, other bytes).
    let bad = d.stored_media[0].clone();
    let p = flown6_case::store::media_path(&d.store, &bad).unwrap();
    let mut bytes = std::fs::read(&p).unwrap();
    bytes[0] ^= 0xff;
    std::fs::write(&p, &bytes).unwrap();

    let out = dir.path().join("html");
    let r =
        flown6_view::export_html(&d.case, &out, flown6_view::HtmlExportOptions::default()).unwrap();
    assert_eq!(r.media_damaged, vec![bad.clone()]);
    assert_eq!(r.media_copied, d.stored_media.len() - 1);
    assert!(
        !out.join("media").join(&bad).exists(),
        "damaged copy not exported"
    );
    assert_eq!(r.manifest, out.join("SHA256SUMS.txt"));
    check_sums(&out);
    // The viewer of the export learns that the medium was left out.
    let html = std::fs::read_to_string(out.join("index.html")).unwrap();
    assert!(html.contains(&format!("\"{bad}\":\"damaged\"")));
}

#[tokio::test]
async fn store_copy_with_wrong_size_is_not_served() {
    let dir = tempfile::tempdir().unwrap();
    let d = demo::build(&dir.path().join("case.db"));
    let ok = d.stored_media[1].clone();
    let bad = d.stored_media[0].clone();
    let p = flown6_case::store::media_path(&d.store, &bad).unwrap();
    let mut bytes = std::fs::read(&p).unwrap();
    bytes.extend_from_slice(b"appended");
    std::fs::write(&p, &bytes).unwrap();
    let router = flown6_view::router(flown6_view::prepare(&ViewOptions::new(&d.case)).unwrap());
    let get = |sha: &str| {
        Request::get(format!("/media/{sha}"))
            .body(Body::empty())
            .unwrap()
    };
    let (s, _) = call(&router, get(&ok)).await;
    assert_eq!(s, StatusCode::OK);
    let (s, body) = call(&router, get(&bad)).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert!(
        v["error"]
            .as_str()
            .unwrap()
            .contains("does not match the case file"),
        "{v}"
    );
}

#[tokio::test]
async fn report_names_tool_annotations_and_deleted_records() {
    let dir = tempfile::tempdir().unwrap();
    let d = demo::build(&dir.path().join("case.db"));
    let key: String = flown6_case::open_read_only(&d.case)
        .unwrap()
        .query_row(
            "SELECT record_key FROM artifacts WHERE source_ref LIKE 'recovered:%' ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let router = flown6_view::router(flown6_view::prepare(&ViewOptions::new(&d.case)).unwrap());
    let (s, tag) = post(&router, "/api/tags", json!({ "name": "deleted one" })).await;
    assert_eq!(s, StatusCode::OK, "{tag}");
    let (s, _) = post(
        &router,
        "/api/tags",
        json!({ "targets": [format!("r:{key}")], "tagId": tag["id"], "on": true }),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    for provenance in [true, false] {
        let (s, rep) = post(
            &router,
            "/api/reports",
            json!({ "tagIds": [tag["id"]], "formats": ["pdf"], "provenance": provenance }),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{rep}");
        let (s, pdf) = call(
            &router,
            Request::get(format!("/api/reports/{}/file?format=pdf", rep["id"]))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let text = support::pdf_text::pdf_text(&pdf);
        assert!(text.contains("Generated with FLOW"), "{text}");
        assert!(text.contains("not part of the evidence"), "{text}");
        assert!(text.contains("Deleted (recovered"), "{text}");
        // Times in ISO 8601 with milliseconds and explicit zone (`2026-10-20T14:03:12.123Z`).
        let at = text.find("Created ").expect("created line") + "Created ".len();
        let when: Vec<u8> = text.as_bytes()[at..at + 24].to_vec();
        let shape = when
            .iter()
            .map(|b| if b.is_ascii_digit() { b'9' } else { *b })
            .collect::<Vec<_>>();
        assert_eq!(
            String::from_utf8(shape).unwrap(),
            "9999-99-99T99:99:99.999Z",
            "{text}"
        );
        assert!(!text.contains(" UTC ·"), "{text}");
        assert_eq!(
            text.contains("Source details per entry not included"),
            !provenance,
            "{text}"
        );
    }
}

async fn get_json(r: &axum::Router, uri: &str) -> Value {
    let (s, b) = call(r, Request::get(uri).body(Body::empty()).unwrap()).await;
    assert_eq!(s, StatusCode::OK, "{uri}: {}", String::from_utf8_lossy(&b));
    serde_json::from_slice(&b).unwrap()
}

/// Starts a verification job and waits until it has ended; returns the job.
async fn run_check(r: &axum::Router, kind: &str) -> Value {
    let (s, job) = post(r, &format!("/api/verify/{kind}"), json!({})).await;
    assert_eq!(s, StatusCode::OK, "{job}");
    for _ in 0..600 {
        let v = get_json(r, "/api/verify").await;
        let job = &v["jobs"][kind];
        if job["state"] != "running" {
            return job.clone();
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("verification {kind} did not end");
}

#[tokio::test(flavor = "multi_thread")]
async fn verify_media_store_marks_damaged_media() {
    let dir = tempfile::tempdir().unwrap();
    let d = demo::build(&dir.path().join("case.db"));
    // Same size, other bytes: only re-hashing finds it.
    let bad = d.stored_media[0].clone();
    let p = flown6_case::store::media_path(&d.store, &bad).unwrap();
    let mut bytes = std::fs::read(&p).unwrap();
    bytes[0] ^= 0xff;
    std::fs::write(&p, &bytes).unwrap();
    let router = flown6_view::router(flown6_view::prepare(&ViewOptions::new(&d.case)).unwrap());
    let get = |sha: &str| {
        Request::get(format!("/media/{sha}"))
            .body(Body::empty())
            .unwrap()
    };
    // Before the check the size matches: the copy is served.
    assert_eq!(call(&router, get(&bad)).await.0, StatusCode::OK);
    let v = get_json(&router, "/api/verify").await;
    assert_eq!(v["available"]["media"], true, "{v}");
    assert_eq!(v["available"]["exhibits"], false, "{v}");
    assert!(v["available"]["package"].is_null(), "{v}");

    let job = run_check(&router, "media").await;
    assert_eq!(job["state"], "done", "{job}");
    let r = &job["result"];
    assert_eq!(r["ok"], false, "{job}");
    assert_eq!(r["checked"], d.stored_media.len(), "{job}");
    assert_eq!(r["damagedCount"], 1, "{job}");
    assert_eq!(r["damaged"][0]["sha256"], bad.as_str(), "{job}");
    // The demo has one medium that is not in the store.
    assert_eq!(r["notInStore"], 1, "{job}");

    // The damaged copy is no longer served as the medium; the others are.
    let (s, body) = call(&router, get(&bad)).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert!(
        v["error"]
            .as_str()
            .unwrap()
            .contains("does not match its SHA-256"),
        "{v}"
    );
    assert_eq!(
        call(&router, get(&d.stored_media[1])).await.0,
        StatusCode::OK
    );

    // Start and result are in the activity log, with the examiner.
    let log = get_json(&router, "/api/activity?limit=20").await;
    let entries = log["activity"].as_array().unwrap();
    let start = entries
        .iter()
        .find(|e| e["action"] == "verify.start")
        .unwrap();
    assert_eq!(start["detail"], "Verify media store");
    let result = entries
        .iter()
        .find(|e| e["action"] == "verify.result")
        .unwrap();
    assert!(
        result["detail"].as_str().unwrap().starts_with(&format!(
            "Verify media store: {} media checked, 1 damaged",
            d.stored_media.len()
        )),
        "{result}"
    );
    assert_eq!(result["author"], start["author"]);

    // A check that does not apply is refused.
    let (s, _) = post(&router, "/api/verify/package", json!({})).await;
    assert_eq!(s, StatusCode::CONFLICT);
}

#[tokio::test(flavor = "multi_thread")]
async fn verify_package_from_explore() {
    use flown6_view::portable::{PortableOptions, ViewerSource, export_portable};
    let dir = tempfile::tempdir().unwrap();
    let d = demo::build(&dir.path().join("work/case.db"));
    let out = dir.path().join("package");
    let rep = export_portable(
        &d.case,
        &out,
        None,
        &PortableOptions {
            viewer: ViewerSource::None,
            ..Default::default()
        },
        None,
        &mut |_| {},
    )
    .unwrap();
    let router =
        flown6_view::router(flown6_view::prepare(&ViewOptions::new(&rep.case_db)).unwrap());
    let v = get_json(&router, "/api/verify").await;
    assert_eq!(
        v["available"]["package"].as_str(),
        Some(out.display().to_string().as_str()),
        "{v}"
    );
    let job = run_check(&router, "package").await;
    assert_eq!(job["state"], "done", "{job}");
    assert_eq!(job["result"]["ok"], true, "{job}");
    // The package keeps its media in a ZIP (ADR 0036): the media check reads the entries.
    assert!(rep.media_zip);
    let job = run_check(&router, "media").await;
    assert_eq!(job["result"]["ok"], true, "{job}");
    assert_eq!(job["result"]["checked"], d.stored_media.len(), "{job}");

    // The recipient tags: only the sidecar changes, listed as their own annotations.
    let (s, tag) = post(&router, "/api/tags", json!({ "name": "seen" })).await;
    assert_eq!(s, StatusCode::OK, "{tag}");
    // A changed file of the package is found.
    let readme = out.join("README.txt");
    let mut text = std::fs::read(&readme).unwrap();
    text.extend_from_slice(b"changed");
    std::fs::write(&readme, text).unwrap();
    let job = run_check(&router, "package").await;
    assert_eq!(job["result"]["ok"], false, "{job}");
    assert_eq!(job["result"]["mismatched"], json!(["README.txt"]), "{job}");
    let notes = job["result"]["notesChanged"].as_array().unwrap();
    assert!(
        notes
            .iter()
            .all(|n| n.as_str().unwrap().ends_with(".notes.db")),
        "{job}"
    );
}

/// Exporting again into the same folder leaves nothing of the earlier export behind that this one
/// left out, and does not touch foreign files.
#[test]
fn html_export_into_the_same_folder_removes_what_it_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let d = demo::build(&dir.path().join("case.db"));
    let side = dir.path().join("side.notes.db");
    drop(flown6_case::notes::Notes::open_unbound(&side).unwrap());
    let out = dir.path().join("html");
    let first = flown6_view::HtmlExportOptions {
        notes: Some(side),
        ..Default::default()
    };
    flown6_view::export_html(&d.case, &out, first).unwrap();
    assert!(out.join("notes.json").is_file());
    assert!(out.join("media").read_dir().unwrap().count() > 0);
    let named = out.join("media").join(format!("{}.bin", "a".repeat(64)));
    std::fs::write(out.join("media/foreign.txt"), b"mine").unwrap();
    std::fs::write(&named, b"not the bytes of its name").unwrap();

    let second = flown6_view::HtmlExportOptions {
        notes: Some(dir.path().join("none.notes.db")),
        max_media_bytes: 0,
        ..Default::default()
    };
    flown6_view::export_html(&d.case, &out, second).unwrap();
    assert!(!out.join("notes.json").exists());
    let mut left: Vec<String> = out
        .join("media")
        .read_dir()
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(
        left,
        [format!("{}.bin", "a".repeat(64)), "foreign.txt".into()]
    );

    // A `notes.json` changed since is no longer the exporter's file.
    std::fs::write(out.join("notes.json"), b"{}").unwrap();
    let third = flown6_view::HtmlExportOptions {
        notes: Some(dir.path().join("none.notes.db")),
        ..Default::default()
    };
    flown6_view::export_html(&d.case, &out, third).unwrap();
    assert!(out.join("notes.json").is_file());
}

/// A folder of the media store that cannot be read is no "No differences".
#[tokio::test(flavor = "multi_thread")]
async fn verify_media_names_unreadable_folders() {
    let dir = tempfile::tempdir().unwrap();
    let d = demo::build(&dir.path().join("case.db"));
    // A link into nothing: reading the folder fails on every system.
    let gone = dir.path().join("gone");
    std::fs::create_dir(&gone).unwrap();
    let link = d.store.join("zz");
    #[cfg(windows)]
    assert!(
        std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&link, &gone])
            .output()
            .unwrap()
            .status
            .success()
    );
    #[cfg(unix)]
    std::os::unix::fs::symlink(&gone, &link).unwrap();
    std::fs::remove_dir(&gone).unwrap();
    let router = flown6_view::router(flown6_view::prepare(&ViewOptions::new(&d.case)).unwrap());
    let job = run_check(&router, "media").await;
    assert_eq!(job["state"], "done", "{job}");
    let r = &job["result"];
    assert_eq!(r["damagedCount"], 0, "{job}");
    assert_eq!(r["unreadableCount"], 1, "{job}");
    assert_eq!(r["ok"], false, "{job}");
}
