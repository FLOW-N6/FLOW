//! Filmstrip (schema 9): the run stores ten stills with time per video; the API names the
//! times at the media item and serves the stills. Needs ffmpeg (otherwise skipped).

#![allow(clippy::unwrap_used)]

use axum::body::Body;
use axum::http::{Request, StatusCode};
use flown6_catalog::{Catalog, Loaded, parse_yaml};
use flown6_view::ViewOptions;
use serde_json::Value;
use tower::ServiceExt;

const MEDIA: &str = include_str!("../../../catalog/descriptions/windows/filesystem/media.yaml");

async fn get(r: &axum::Router, uri: &str) -> (StatusCode, Vec<u8>) {
    let resp = r
        .clone()
        .oneshot(Request::get(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, body.to_vec())
}

#[tokio::test]
async fn run_stores_filmstrip_and_api_serves_it() {
    if std::process::Command::new("ffmpeg")
        .arg("-version")
        .output()
        .is_err()
    {
        eprintln!("ffmpeg missing – test skipped");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let img = dir.path().join("img");
    let videos = img.join("Users/u/Videos");
    std::fs::create_dir_all(&videos).unwrap();
    let ok = std::process::Command::new("ffmpeg")
        .args(["-nostdin", "-loglevel", "error", "-f", "lavfi", "-i"])
        .arg("testsrc=size=320x240:rate=10:duration=20")
        .args(["-pix_fmt", "yuv420p"])
        .arg(videos.join("clip.mp4"))
        .status()
        .unwrap()
        .success();
    assert!(ok);
    let cat = Catalog {
        root: dir.path().join("catalog"),
        skipped: Vec::new(),
        descriptions: vec![Loaded {
            desc: parse_yaml(MEDIA).unwrap(),
            sha256: "0".repeat(64),
            yaml: MEDIA.into(),
            file: dir.path().join("x.yaml"),
        }],
    };
    let out = dir.path().join("fall/case.db");
    let image = flown6_image::open_image(&img).unwrap();
    let opts = flown6_engine::RunOptions {
        created_at: Some("2026-11-12T00:00:00Z".into()),
        threads: 1,
        ..Default::default()
    };
    flown6_engine::run(&cat, image.as_ref(), &out, &opts, &mut |_| {}).unwrap();
    let r = flown6_view::router(flown6_view::prepare(&ViewOptions::new(&out)).unwrap());

    let (s, body) = get(&r, "/api/artifacts?category=media&limit=5").await;
    assert_eq!(s, StatusCode::OK);
    let v: Value = serde_json::from_slice(&body).unwrap();
    let m = &v["rows"][0]["media"][0];
    assert_eq!(m["mime"], "video/mp4", "{v}");
    let frames: Vec<i64> = m["frames"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_i64().unwrap())
        .collect();
    // 20 s: margin 1.6 s, then evenly up to 18.4 s.
    assert_eq!(frames.len(), 10, "{m}");
    assert_eq!((frames[0], frames[9]), (1600, 18_400));
    let sha = m["sha256"].as_str().unwrap();
    let (s, jpeg) = get(&r, &format!("/media/{sha}/frame/4")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(jpeg.starts_with(&[0xFF, 0xD8]));
    let (s, _) = get(&r, &format!("/media/{sha}/frame/10")).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}
