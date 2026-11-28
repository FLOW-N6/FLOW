//! Damage per file (ADR 0065 addendum 2026-11-27): a run on an E01 cut short names every
//! hashed file whose content came from unreadable image ranges, in `run.json`
//! (`damaged_files`) and as a line per file in `errors.jsonl` (stage `image`, kind
//! `damaged`). The intact image reports none.

use flown6_catalog::{Catalog, parse_yaml};
use std::path::{Path, PathBuf};

const FILES: &str = r#"
schema: 1
id: linux/filesystem/everything
version: 1
app: { package: filesystem, versions: [] }
platform: linux
category: filesystem
source: { kind: file, path_glob: "**/*" }
fields:
  path: { from: path, type: string, key: true }
  size: { from: size, type: integer }
fixtures: [fixtures/x/a.txt]
ground_truth: [truth/x/t.jsonl]
"#;

fn e01() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../flown6-image/tests/data/e01/e01_deflate.E01")
}

fn run(image: &Path, dir: &Path) -> (flown6_engine::RunReport, String) {
    let desc = parse_yaml(FILES).expect("yaml");
    let catalog = Catalog {
        root: dir.join("catalog"),
        descriptions: vec![flown6_catalog::Loaded {
            file: dir.join("d.yaml"),
            desc,
            sha256: "0".repeat(64),
            yaml: FILES.into(),
        }],
        skipped: Vec::new(),
    };
    let src = flown6_image::open_image(image).expect("open");
    let out = dir.join("case.db");
    let opts = flown6_engine::RunOptions {
        created_at: Some("2026-11-27T00:00:00Z".into()),
        threads: 4,
        write_report: true,
        ..Default::default()
    };
    let report = flown6_engine::run(&catalog, src.as_ref(), &out, &opts, &mut |_| {}).expect("run");
    let log = std::fs::read_to_string(flown6_engine::errors_log_path(&out)).unwrap_or_default();
    (report, log)
}

#[test]
fn files_read_from_damaged_image_ranges_are_named() {
    let dir = tempfile::tempdir().expect("tmp");
    let good_dir = dir.path().join("good");
    std::fs::create_dir_all(&good_dir).expect("dir");
    let (good, _) = run(&e01(), &good_dir);
    if good.totals.files_matched == 0 {
        eprintln!("no file system readable in the test image – skipped");
        return;
    }
    assert!(good.damaged_files.is_empty(), "{:?}", good.damaged_files);
    assert_eq!(good.totals.damaged_files, 0);

    let bad_dir = dir.path().join("bad");
    std::fs::create_dir_all(&bad_dir).expect("dir");
    let bytes = std::fs::read(e01()).expect("read");
    let cut = bad_dir.join("cut.E01");
    std::fs::write(&cut, &bytes[..bytes.len() * 97 / 100]).expect("write");
    let (bad, log) = run(&cut, &bad_dir);
    assert!(!bad.damaged_files.is_empty(), "no damaged file reported");
    assert_eq!(bad.totals.damaged_files, bad.damaged_files.len() as u64);
    // Every file whose hash changed is named.
    let sha = |db: &Path| -> std::collections::BTreeMap<String, String> {
        let c = rusqlite::Connection::open(db).expect("db");
        let mut st = c
            .prepare("SELECT path, sha256 FROM source_files")
            .expect("q");
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .expect("rows")
            .map(|r| r.expect("row"))
            .collect()
    };
    let (a, b) = (
        sha(&good_dir.join("case.db")),
        sha(&bad_dir.join("case.db")),
    );
    let changed: Vec<&String> = b
        .iter()
        .filter(|(p, h)| a.get(*p).is_some_and(|x| x != *h))
        .map(|(p, _)| p)
        .collect();
    assert!(!changed.is_empty());
    for p in changed {
        let d = bad
            .damaged_files
            .iter()
            .find(|d| &d.path == p)
            .unwrap_or_else(|| panic!("{p}: changed but not reported"));
        assert!(d.damage.zeroed_bytes > 0);
        // One `errors.jsonl` line names the file.
        assert!(
            log.lines().any(|l| {
                let v: serde_json::Value = serde_json::from_str(l).expect("json");
                v["type"] == "problem"
                    && v["stage"] == "image"
                    && v["kind"] == "damaged"
                    && v["path"] == p.as_str()
                    && v["message"]
                        .as_str()
                        .is_some_and(|m| m.contains("read as zeros"))
            }),
            "{p}: no line in errors.jsonl:\n{log}"
        );
    }
    // The report carries the ranges for the viewer/report readers.
    let json = serde_json::to_value(&bad).expect("json");
    let first = &json["damaged_files"][0];
    assert!(first["path"].is_string() && first["ranges"][0]["device"] == "e01");
    assert_eq!(first["ranges"][0]["kind"], "zeroed");
}
