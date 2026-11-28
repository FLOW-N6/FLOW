//! Folder filter (ADR 0069) against the demo case: records by the folder of their source file,
//! with and without subfolders, include and exclude, combined with other filters; counts per
//! subfolder. Own test binary: it switches the SQL variant via `FLOWN6_FOLDER_SQL`.

#![allow(clippy::unwrap_used)]

mod support;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use flown6_view::ViewOptions;
use serde_json::{Value, json};
use std::path::Path;
use support::demo;
use tower::ServiceExt;

const CHAT: &str = "data/data/org.example.chat/databases";
const MAPS: &str = "data/data/org.example.maps/files";

async fn get(r: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let resp = r
        .clone()
        .oneshot(Request::get(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let s = resp.status();
    let b = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

async fn get_ok(r: &axum::Router, uri: &str) -> Value {
    let (s, v) = get(r, uri).await;
    assert_eq!(s, StatusCode::OK, "{uri}: {v}");
    v
}

fn enc(s: &str) -> String {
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

fn folders(dirs: &[&str]) -> String {
    format!("folders={}", enc(&json!(dirs).to_string()))
}

/// Records whose source file lies in `dir` (direct) or below it.
fn expected(case: &Path, dir: &str, recursive: bool) -> i64 {
    let c = flown6_case::open_read_only(case).unwrap();
    let mut st = c
        .prepare("SELECT s.path FROM artifacts a JOIN source_files s ON s.id = a.source_file_id")
        .unwrap();
    let paths: Vec<String> = st
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    paths
        .iter()
        .filter(|p| {
            let Some(rest) = p.strip_prefix(&format!("{dir}/")) else {
                return false;
            };
            recursive || !rest.contains('/')
        })
        .count() as i64
}

/// IDs of all matching records, ascending.
async fn ids(r: &axum::Router, query: &str) -> Vec<i64> {
    let page = get_ok(r, &format!("/api/artifacts?limit=5000&{query}")).await;
    let mut v: Vec<i64> = page["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["id"].as_i64().unwrap())
        .collect();
    v.sort_unstable();
    v
}

async fn total(r: &axum::Router, query: &str) -> i64 {
    get_ok(r, &format!("/api/artifacts?limit=1&{query}")).await["total"]
        .as_i64()
        .unwrap()
}

#[tokio::test]
async fn folder_filter_matches_source_file_paths() {
    let dir = tempfile::tempdir().unwrap();
    let d = demo::build(&dir.path().join("case.db"));
    let opts = ViewOptions::new(&d.case);
    let r = flown6_view::router(flown6_view::prepare(&opts).unwrap());
    let all = total(&r, "").await;
    assert!(all > 0);
    // The demo has records directly in a folder and below it.
    let chat = expected(&d.case, CHAT, false);
    assert!(chat > 0 && chat < all);
    assert!(expected(&d.case, "data/data", false) < expected(&d.case, "data/data", true));
    // Files without records only (gallery pictures).
    assert_eq!(expected(&d.case, "media", true), 0);

    // Each SQL variant gives the same result.
    for variant in ["", "ids", "between", "function", "files"] {
        // SAFETY of the test: single test in this binary, nothing else reads the variable.
        unsafe { std::env::set_var("FLOWN6_FOLDER_SQL", variant) };
        for folder in [
            CHAT,
            "data/data",
            "data",
            "media",
            "data/data/org.example.maps/files",
        ] {
            for recursive in [true, false] {
                let want = expected(&d.case, folder, recursive);
                let rec = if recursive { "1" } else { "0" };
                let q = format!("{}&foldersRecursive={rec}", folders(&[folder]));
                let inc = total(&r, &q).await;
                assert_eq!(inc, want, "{variant} {folder} recursive={recursive}");
                let exc = total(&r, &format!("{q}&foldersMode=exclude")).await;
                assert_eq!(inc + exc, all, "{variant} {folder} exclude");
            }
        }
        // Several folders: union.
        let both = total(&r, &folders(&[CHAT, MAPS])).await;
        assert_eq!(
            both,
            expected(&d.case, CHAT, true) + expected(&d.case, MAPS, true),
            "{variant}"
        );
        // Root folder: no restriction; unknown folder: nothing.
        assert_eq!(total(&r, &folders(&[""])).await, all);
        assert_eq!(total(&r, &folders(&["does/not/exist"])).await, 0);
        // Conversations: by the folder of their messages.
        let th = get_ok(&r, &format!("/api/threads?{}", folders(&[CHAT]))).await;
        let th_all = get_ok(&r, "/api/threads").await;
        assert!(th_all["total"].as_i64().unwrap() > 0, "{th_all}");
        assert_eq!(th["total"], th_all["total"], "{variant} {th}");
        let th_none = get_ok(&r, &format!("/api/threads?{}", folders(&[MAPS]))).await;
        assert_eq!(th_none["total"], 0, "{variant} {th_none}");
        assert_eq!(
            total(
                &r,
                &format!("{}&foldersMode=exclude", folders(&["does/not/exist"]))
            )
            .await,
            all
        );
        // "Merge duplicates" (and "Each file once", see `file_once.rs`): the folder applied to the
        // unfiltered result; same with the split queries restricted to the folder's ID ranges.
        for split in [false, true] {
            flown6_view::api::set_scan_min_rows(if split { 0 } else { i64::MAX });
            let once = "fileOnce=1&dedupe=1";
            let all_once = ids(&r, once).await;
            for folder in [CHAT, "data/data", "data", "media"] {
                for mode in ["include", "exclude"] {
                    let f = format!("{}&foldersMode={mode}", folders(&[folder]));
                    let plain = ids(&r, &format!("{f}&dedupe=1")).await;
                    let want: Vec<i64> = all_once
                        .iter()
                        .copied()
                        .filter(|i| plain.contains(i))
                        .collect();
                    let q = format!("{f}&{once}");
                    assert_eq!(
                        ids(&r, &q).await,
                        want,
                        "{variant} split={split} {folder} {mode}"
                    );
                    assert_eq!(
                        total(&r, &q).await,
                        want.len() as i64,
                        "{variant} split={split} {folder} {mode}"
                    );
                    let q = format!("{f}&{once}&f.summary=e");
                    let all_e = ids(&r, &format!("{once}&f.summary=e")).await;
                    let want: Vec<i64> = all_e
                        .iter()
                        .copied()
                        .filter(|i| plain.contains(i))
                        .collect();
                    assert_eq!(
                        total(&r, &q).await,
                        want.len() as i64,
                        "{variant} split={split} {folder} {mode} summary"
                    );
                }
            }
        }
        flown6_view::api::set_scan_min_rows(150_000);
    }
    unsafe { std::env::remove_var("FLOWN6_FOLDER_SQL") };

    // Combined with another filter (AND) and in other views.
    let media = folders(&["data/data/org.example.browser"]);
    let del_all = total(&r, "deleted=only").await;
    let del_media = total(&r, &format!("deleted=only&{media}")).await;
    assert!(del_media > 0 && del_media <= del_all);
    assert_eq!(
        total(&r, &format!("deleted=only&{}", folders(&[CHAT]))).await,
        0
    );
    for uri in [
        format!("/api/tree?{media}"),
        format!("/api/threads?{media}"),
        format!("/api/timeline?{media}"),
        format!("/api/timeline/events?{media}"),
    ] {
        get_ok(&r, &uri).await;
    }

    // Counts per subfolder: they add up to the folder's total.
    let c = get_ok(&r, "/api/folders/counts?parent=data/data").await;
    assert_eq!(c["complete"], true, "{c}");
    let sum: i64 = c["folders"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["n"].as_i64().unwrap())
        .sum::<i64>()
        + c["here"].as_i64().unwrap();
    assert_eq!(sum, expected(&d.case, "data/data", true), "{c}");
    // With another filter: only the deleted browser records.
    let c = get_ok(&r, "/api/folders/counts?parent=data/data&deleted=only").await;
    let browser = c["folders"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == "org.example.browser")
        .unwrap();
    assert_eq!(browser["n"].as_i64().unwrap(), del_all, "{c}");
    let root = get_ok(&r, "/api/folders/counts").await;
    let names: Vec<&str> = root["folders"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&"media") && names.contains(&"data"),
        "{root}"
    );
    // With a filter that matches nothing.
    let none = get_ok(&r, "/api/folders/counts?parent=data/data&q=zzzznotthere").await;
    assert!(
        none["folders"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f["n"] == 0),
        "{none}"
    );
    let (s, _) = get(&r, "/api/folders/counts?parent=does/not/exist").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}
