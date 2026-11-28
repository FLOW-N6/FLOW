//! One run per target: a second run into the same case file fails at once (lock file next to
//! it), a run without overwrite never replaces a case file that appeared meanwhile, and a
//! cancellation while the case file is being finished leaves nothing behind.

use flown6_catalog::{Catalog, parse_yaml};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const YAML: &str = r#"
schema: 1
id: android/com.example.lock/items
version: 1
app: { package: com.example.lock, versions: [] }
platform: android
category: messaging
source: { kind: sqlite, path_glob: "data/data/com.example.lock/databases/*.db", query: "SELECT id, body FROM items ORDER BY id" }
fields:
  id: { from: id, type: string, key: true }
  body: { from: body, type: string }
fixtures: [fixtures/x/a.db]
ground_truth: [truth/x/t.jsonl]
"#;

fn setup(dir: &Path) -> (Catalog, Box<dyn flown6_image::ImageSource>) {
    let root = dir.join("img");
    let dbs = root.join("data/data/com.example.lock/databases");
    std::fs::create_dir_all(&dbs).expect("dbs");
    let conn = rusqlite::Connection::open(dbs.join("i.db")).expect("db");
    conn.execute_batch(
        "CREATE TABLE items(id TEXT, body TEXT);
         INSERT INTO items VALUES ('1', 'a'), ('2', 'b');",
    )
    .expect("schema");
    drop(conn);
    let image = flown6_image::open_image(&root).expect("image");
    let catalog = Catalog {
        root: dir.join("catalog"),
        skipped: Vec::new(),
        descriptions: vec![flown6_catalog::Loaded {
            desc: parse_yaml(YAML).expect("yaml"),
            sha256: "0".repeat(64),
            yaml: YAML.into(),
            file: dir.join("items.yaml"),
        }],
    };
    (catalog, image)
}

fn opts() -> flown6_engine::RunOptions {
    flown6_engine::RunOptions {
        created_at: Some("2026-11-26T00:00:00Z".into()),
        threads: 1,
        ..Default::default()
    }
}

fn input_error(e: &flown6_engine::EngineError) -> bool {
    matches!(
        e,
        flown6_engine::EngineError::Case(flown6_case::CaseError::Input(_))
    )
}

#[test]
fn a_second_run_into_the_same_target_fails_at_once() {
    let dir = tempfile::tempdir().expect("tmp");
    let (catalog, image) = setup(dir.path());
    let out = dir.path().join("case.db");
    // Another run holds the target.
    let other = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.path().join("case.db.lock"))
        .expect("lock file");
    other.try_lock().expect("lock");
    // Its partial file must survive the refused run.
    std::fs::write(dir.path().join("case.db.partial"), b"theirs").expect("partial");
    let e = flown6_engine::run(&catalog, image.as_ref(), &out, &opts(), &mut |_| {})
        .expect_err("second run must fail");
    assert!(input_error(&e), "{e}");
    assert!(e.to_string().contains("Another run"), "{e}");
    assert_eq!(
        std::fs::read(dir.path().join("case.db.partial")).expect("partial"),
        b"theirs"
    );
    assert!(!out.exists());
    drop(other);

    // Free again: the run goes through and removes its lock file.
    std::fs::remove_file(dir.path().join("case.db.partial")).expect("rm");
    flown6_engine::run(&catalog, image.as_ref(), &out, &opts(), &mut |_| {}).expect("run");
    assert!(out.is_file());
    assert!(!dir.path().join("case.db.lock").exists());
}

/// The lock can be taken before the image is opened (CLI, FLOW): a second run fails before it
/// reads anything, also into a folder that does not exist yet; the run itself uses the lock.
#[test]
fn lock_before_opening_the_image() {
    let dir = tempfile::tempdir().expect("tmp");
    let (catalog, image) = setup(dir.path());
    let out = dir.path().join("new/folder/case.db");
    let held = flown6_engine::lock_target(&out).expect("lock");
    assert!(dir.path().join("new/folder/case.db.lock").is_file());
    // A second process would fail; simulate it with its own open file description.
    let other = std::fs::File::open(dir.path().join("new/folder/case.db.lock")).expect("open");
    assert!(other.try_lock().is_err(), "held");
    drop(other);
    flown6_engine::run(&catalog, image.as_ref(), &out, &opts(), &mut |_| {}).expect("run");
    assert!(out.is_file());
    drop(held);
    assert!(!dir.path().join("new/folder/case.db.lock").exists());
}

#[test]
fn keep_existing_never_replaces_a_case_file() {
    let dir = tempfile::tempdir().expect("tmp");
    let (catalog, image) = setup(dir.path());
    let out = dir.path().join("case.db");
    let keep = flown6_engine::RunOptions {
        keep_existing: true,
        ..opts()
    };
    // Exists at the start.
    std::fs::write(&out, b"existing").expect("write");
    let e = flown6_engine::run(&catalog, image.as_ref(), &out, &keep, &mut |_| {})
        .expect_err("must not replace");
    assert!(input_error(&e), "{e}");
    assert_eq!(std::fs::read(&out).expect("read"), b"existing");

    // Appears while the run is going (another program wrote it meanwhile).
    std::fs::remove_file(&out).expect("rm");
    let e = flown6_engine::run(&catalog, image.as_ref(), &out, &keep, &mut |m| {
        if m.starts_with("Finishing the case file") {
            std::fs::write(&out, b"written meanwhile").expect("write");
        }
    })
    .expect_err("must not replace");
    assert!(input_error(&e), "{e}");
    assert_eq!(std::fs::read(&out).expect("read"), b"written meanwhile");
    assert!(!dir.path().join("case.db.partial").exists());
    assert!(!dir.path().join("run.json").exists());
}

#[test]
fn cancel_while_finishing_leaves_no_case_file() {
    let dir = tempfile::tempdir().expect("tmp");
    let (catalog, image) = setup(dir.path());
    let out = dir.path().join("case.db");
    let cancel = Arc::new(AtomicBool::new(false));
    let o = flown6_engine::RunOptions {
        cancel: Some(cancel.clone()),
        ..opts()
    };
    let e = flown6_engine::run(&catalog, image.as_ref(), &out, &o, &mut |m| {
        // The finishing step reports its steps; cancel at the first one.
        if m.starts_with("Indexes") {
            cancel.store(true, Ordering::Relaxed);
        }
    })
    .expect_err("cancelled");
    assert!(matches!(e, flown6_engine::EngineError::Cancelled), "{e:?}");
    assert!(!out.exists());
    assert!(!dir.path().join("case.db.partial").exists());
    assert!(!dir.path().join("case.db.lock").exists());
}
