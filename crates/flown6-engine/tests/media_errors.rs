//! An unreadable media file does not abort the other artifacts of the source file: it counts
//! as an unresolved reference and appears as an error example.
//! Unix only: the test makes the file unreadable via permissions.
#![cfg(unix)]

use flown6_catalog::{Catalog, parse_yaml};

const YAML: &str = r#"
schema: 1
id: android/com.example.media/photos
version: 1
app: { package: com.example.media, versions: [] }
platform: android
category: messaging
source: { kind: sqlite, path_glob: "data/data/com.example.media/databases/*.db", query: "SELECT id, path FROM photos ORDER BY id" }
fields:
  id: { from: id, type: string, key: true }
  file: { from: path, type: media_ref, nullable: true }
fixtures: [fixtures/x/a.db]
ground_truth: [truth/x/t.jsonl]
"#;

#[cfg(unix)]
#[test]
fn unreadable_media_does_not_abort_the_file() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("tmp");
    let root = dir.path().join("img");
    let dcim = root.join("sdcard/DCIM");
    std::fs::create_dir_all(&dcim).expect("dcim");
    let bad = dcim.join("bad.png");
    std::fs::write(&bad, b"\x89PNG\r\n\x1a\nxx").expect("write");
    std::fs::write(dcim.join("ok.png"), b"\x89PNG\r\n\x1a\nyy").expect("write");
    let dbs = root.join("data/data/com.example.media/databases");
    std::fs::create_dir_all(&dbs).expect("dbs");
    let conn = rusqlite::Connection::open(dbs.join("p.db")).expect("db");
    conn.execute_batch(
        "CREATE TABLE photos(id TEXT, path TEXT);
         INSERT INTO photos VALUES ('1', '/sdcard/DCIM/bad.png'), ('2', '/sdcard/DCIM/ok.png'), ('3', '/sdcard/DCIM/bad.png');",
    )
    .expect("schema");
    drop(conn);
    let image = flown6_image::open_image(&root).expect("image");
    std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    if std::fs::read(&bad).is_ok() {
        // Readable as root: the case cannot be set up here.
        return;
    }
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
    let opts = flown6_engine::RunOptions {
        created_at: Some("2026-10-29T00:00:00Z".into()),
        threads: 1,
        ..Default::default()
    };
    let out = dir.path().join("case.db");
    let r = flown6_engine::run(&catalog, image.as_ref(), &out, &opts, &mut |_| {}).expect("run");
    assert_eq!(r.totals.artifacts, 3);
    assert_eq!(r.totals.media_resolved, 1);
    assert!(r.totals.media_unresolved >= 1);
    let f = &r.results[0].files[0];
    assert!(f.error.is_none(), "{:?}", f.error);
    assert!(
        f.error_samples
            .iter()
            .any(|m| m.contains("Media item not readable")),
        "{:?}",
        f.error_samples
    );
}
