//! Media embedded in a container file (a blob in a SQLite row, no carved region): the viewer
//! must serve it from the row, not try the whole container file. Formerly a plain GET announced
//! the container's size, streamed it and aborted on the hash mismatch – the browser saw a broken
//! transfer and the item showed as "original not available".

#![allow(clippy::unwrap_used)]

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use flown6_catalog::{Catalog, Loaded, parse_yaml};
use flown6_view::ViewOptions;
use tower::ServiceExt;

const DESC: &str = r#"
schema: 1
id: android/org.example.pictures/pictures
version: 1
title: "Test: pictures in a database"
app:
  package: org.example.pictures
  name: Pictures
  versions: []
platform: android
category: contacts
fixtures: []
ground_truth: []
source:
  kind: sqlite
  path_glob: "data/pictures.db"
  query: "SELECT id, data FROM pictures ORDER BY id"
fields:
  id:    { from: id, type: string, key: true }
  image: { from: data, type: blob, nullable: true }
"#;

async fn call(
    r: &axum::Router,
    req: Request<Body>,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let resp = r.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    (status, headers, body)
}

/// A small PNG-like blob (signature + IHDR start + padding): enough for the media sniffing.
fn picture(seed: u8) -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x02\0\0\0".to_vec();
    b.extend((0..40u8).map(|i| i.wrapping_mul(seed)));
    b
}

#[tokio::test]
async fn blob_in_a_row_is_served_from_the_row() {
    let dir = tempfile::tempdir().unwrap();
    let img = dir.path().join("img");
    std::fs::create_dir_all(img.join("data")).unwrap();
    let blobs = [picture(3), picture(7)];
    {
        let c = rusqlite::Connection::open(img.join("data/pictures.db")).unwrap();
        c.execute_batch("CREATE TABLE pictures (id INTEGER PRIMARY KEY, data BLOB, pad BLOB)")
            .unwrap();
        for (i, b) in blobs.iter().enumerate() {
            // Padding makes the database file much larger than any picture in it.
            c.execute(
                "INSERT INTO pictures (id, data, pad) VALUES (?1, ?2, zeroblob(3000))",
                rusqlite::params![i as i64 + 1, b],
            )
            .unwrap();
        }
    }
    let cat = Catalog {
        root: dir.path().join("catalog"),
        skipped: Vec::new(),
        descriptions: vec![Loaded {
            desc: parse_yaml(DESC).unwrap(),
            sha256: "0".repeat(64),
            yaml: DESC.into(),
            file: dir.path().join("x.yaml"),
        }],
    };
    let out = dir.path().join("fall/case.db");
    let image = flown6_image::open_image(&img).unwrap();
    let opts = flown6_engine::RunOptions {
        created_at: Some("2026-11-26T00:00:00Z".into()),
        threads: 1,
        ..Default::default()
    };
    flown6_engine::run(&cat, image.as_ref(), &out, &opts, &mut |_| {}).unwrap();
    // Without a media store: the image is the only source of the pictures.
    let store = flown6_case::store::default_store(&out);
    if store.exists() {
        std::fs::remove_dir_all(&store).unwrap();
    }
    for f in [
        flown6_case::media_zip::zip_path(&store),
        flown6_case::media_zip::index_path(&store),
    ] {
        if f.exists() {
            std::fs::remove_file(&f).unwrap();
        }
    }
    let mut vopts = ViewOptions::new(&out);
    vopts.image = Some(img.clone());
    let r = flown6_view::router(flown6_view::prepare(&vopts).unwrap());

    let container = std::fs::metadata(img.join("data/pictures.db"))
        .unwrap()
        .len();
    for b in &blobs {
        let sha = flown6_catalog::sha256_hex(b);
        // Recorded as embedded: no carved region, smaller than its source file.
        let (offset, size): (Option<i64>, i64) = rusqlite::Connection::open(&out)
            .unwrap()
            .query_row(
                "SELECT offset, size FROM media WHERE sha256 = ?1",
                [&sha],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((offset, size as usize), (None, b.len()));
        assert!(container > b.len() as u64);

        let (s, h, body) = call(
            &r,
            Request::get(format!("/media/{sha}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        assert_eq!(&body, b);
        assert_eq!(h[header::CONTENT_LENGTH], b.len().to_string());

        // The way a browser asks for audio/video: `Range: bytes=0-`.
        let (s, _, body) = call(
            &r,
            Request::get(format!("/media/{sha}"))
                .header(header::RANGE, "bytes=0-")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert!(s.is_success(), "{s}");
        assert_eq!(&body, b);
    }
}
