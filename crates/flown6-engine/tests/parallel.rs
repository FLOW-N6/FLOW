//! Parallelism must not change the result: a run with one thread and one with many
//! yield the same case file, also with media (blobs and paths, multiply referenced, partly missing).

use flown6_catalog::{Catalog, parse_yaml};
use std::path::Path;

const YAML: &str = r#"
schema: 1
id: android/com.example.media/photos
version: 1
app: { package: com.example.media, versions: [] }
platform: android
category: messaging
source: { kind: sqlite, path_glob: "data/data/com.example.media/databases/*.db", query: "SELECT id, ts, thumb, path FROM photos" }
fields:
  id: { from: id, type: string, key: true }
  timestamp: { from: ts, type: datetime, format: unix_ms, tz: utc }
  thumb: { from: thumb, type: media_ref, nullable: true }
  file: { from: path, type: media_ref, nullable: true }
fixtures: [fixtures/x/a.db]
ground_truth: [truth/x/t.jsonl]
"#;

fn png(seed: u32) -> Vec<u8> {
    let img = image::RgbImage::from_fn(40 + seed % 7, 30, |x, y| {
        image::Rgb([(x + seed) as u8, (y * seed) as u8, (x ^ y) as u8])
    });
    let mut out = Vec::new();
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .expect("png");
    out
}

fn build_image(root: &Path) {
    let dcim = root.join("sdcard/DCIM");
    std::fs::create_dir_all(&dcim).expect("dcim");
    for k in 0..12 {
        std::fs::write(dcim.join(format!("img{k}.png")), png(k)).expect("write");
    }
    let dbs = root.join("data/data/com.example.media/databases");
    std::fs::create_dir_all(&dbs).expect("dbs");
    for f in 0..16u32 {
        let conn = rusqlite::Connection::open(dbs.join(format!("p{f:02}.db"))).expect("db");
        conn.execute_batch("CREATE TABLE photos(id TEXT, ts INTEGER, thumb BLOB, path TEXT)")
            .expect("schema");
        for r in 0..20u32 {
            // Blobs repeat across files; paths partly duplicated, partly not present.
            let blob = png(100 + (f * 20 + r) % 9);
            let path = if r % 5 == 4 {
                format!("DCIM/missing{r}.png")
            } else {
                format!("/sdcard/DCIM/img{}.png", (f + r) % 12)
            };
            conn.execute(
                "INSERT INTO photos VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![
                    format!("{f}-{r}"),
                    1_700_000_000_000i64 + i64::from(r),
                    blob,
                    path
                ],
            )
            .expect("insert");
        }
    }
}

#[test]
fn thread_count_does_not_change_the_case_file() {
    let dir = tempfile::tempdir().expect("tmp");
    let img_root = dir.path().join("img");
    build_image(&img_root);
    let image = flown6_image::open_image(&img_root).expect("image");
    let d = parse_yaml(YAML).expect("yaml");
    let catalog = Catalog {
        root: dir.path().join("catalog"),
        skipped: Vec::new(),
        descriptions: vec![flown6_catalog::Loaded {
            desc: d,
            sha256: "0".repeat(64),
            yaml: YAML.into(),
            file: dir.path().join("photos.yaml"),
        }],
    };
    let mut reports = Vec::new();
    // 1 thread; 8 threads; 8 threads with a tiny result buffer (back pressure on every job).
    for (threads, limit) in [(1, None), (8, None), (8, Some(1))] {
        let out = dir.path().join(format!("t{threads}-{limit:?}/case.db"));
        let opts = flown6_engine::RunOptions {
            created_at: Some("2026-10-29T00:00:00Z".into()),
            hash_algos: flown6_image::HashAlgos::parse("sha256,md5,sha1").expect("algos"),
            threads,
            pending_limit: limit,
            ..Default::default()
        };
        let r =
            flown6_engine::run(&catalog, image.as_ref(), &out, &opts, &mut |_| {}).expect("run");
        reports.push(r);
    }
    let a = &reports[0];
    assert_eq!(a.totals.artifacts, 16 * 20);
    assert!(a.totals.media_resolved > 0 && a.totals.media_unresolved > 0);
    for b in &reports[1..] {
        assert_eq!(a.totals, b.totals);
        assert_eq!(
            a.case.sha256, b.case.sha256,
            "case file depends on thread count or buffer size"
        );
    }
    let conn = flown6_case::open_read_only(Path::new(&a.case.path)).expect("open");
    let (md5, sha1): (String, String) = conn
        .query_row(
            "SELECT md5, sha1 FROM source_files ORDER BY id LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("hashes");
    assert_eq!((md5.len(), sha1.len()), (32, 40));
    let thumbs: i64 = conn
        .query_row(
            "SELECT count(*) FROM media WHERE thumb IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .expect("count");
    assert!(thumbs >= 12, "thumbnails for blob and path media");
}
