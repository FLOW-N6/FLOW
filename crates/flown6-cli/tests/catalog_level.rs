//! ADR 0078: catalog level. A description for a newer FLOW is skipped (run, version), named in
//! the case, and `validate --fix-requires` keeps `requires:` exact.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

fn flown6(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_flowN6"))
        .args(args)
        .current_dir(repo())
        .env_remove("FLOWN6_CATALOG")
        .env("FLOWN6_CONFIG_DIR", env!("CARGO_TARGET_TMPDIR"))
        .stdin(Stdio::null())
        .output()
        .expect("spawn flowN6")
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("mkdir");
    for e in std::fs::read_dir(from).expect("read_dir").flatten() {
        let p = e.path();
        let t = to.join(e.file_name());
        if p.is_dir() {
            copy_dir(&p, &t);
        } else {
            std::fs::copy(&p, &t).expect("copy");
        }
    }
}

const EXAMPLE: &str = "descriptions/android/com.example.chat/messages.yaml";
const NEWER_ID: &str = "android/com.example.chat/calls";

/// A catalog with the reference example and one file for catalog level 99 that uses a source
/// kind and an option this engine does not know.
fn catalog(dir: &Path) -> PathBuf {
    let src = repo().join("catalog");
    let root = dir.join("catalog");
    for sub in [
        "schema",
        "fixtures/com.example.chat",
        "truth/com.example.chat",
    ] {
        copy_dir(&src.join(sub), &root.join(sub));
    }
    let example = std::fs::read_to_string(src.join(EXAMPLE)).expect("example");
    let target = root.join(EXAMPLE);
    std::fs::create_dir_all(target.parent().expect("parent")).expect("mkdir");
    std::fs::write(&target, &example).expect("write");
    let newer = example
        .replacen("schema: 1\n", "schema: 1\nrequires: 99\n", 1)
        .replace("android/com.example.chat/messages", NEWER_ID)
        .replace("  kind: sqlite\n", "  kind: hologram\n  beam: true\n");
    assert!(newer.contains("kind: hologram"), "example changed: {newer}");
    std::fs::write(
        root.join("descriptions/android/com.example.chat/calls.yaml"),
        newer,
    )
    .expect("write");
    root
}

#[test]
fn run_skips_and_records_newer_descriptions() {
    let tmp = tempfile::tempdir().expect("tmp");
    let root = catalog(tmp.path());
    let out = tmp.path().join("case/case.db");
    let o = flown6(&[
        "run",
        "--image",
        "catalog/fixtures/com.example.chat/14.3.2",
        "--catalog",
        root.to_str().expect("p"),
        "--out",
        out.to_str().expect("p"),
        "--json",
    ]);
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(0), "{stderr}");
    assert!(stderr.contains("Skipped (need a newer FLOW)"), "{stderr}");
    assert!(stderr.contains(NEWER_ID), "{stderr}");

    let c = rusqlite::Connection::open(&out).expect("open case");
    let meta = |k: &str| -> Option<String> {
        c.query_row("SELECT value FROM meta WHERE key = ?1", [k], |r| r.get(0))
            .ok()
    };
    assert_eq!(
        meta("catalog_level").as_deref(),
        Some(flown6_catalog::CATALOG_LEVEL.to_string().as_str())
    );
    let skipped: serde_json::Value =
        serde_json::from_str(&meta("skipped_descriptions").expect("skipped")).expect("json");
    assert_eq!(skipped[0]["id"], NEWER_ID);
    assert_eq!(skipped[0]["requires"], 99);
    assert_eq!(skipped[0]["sha256"].as_str().map(str::len), Some(64));
    // The readable description ran as usual.
    let n: i64 = c
        .query_row(
            "SELECT count(*) FROM artifacts WHERE description_id = 'android/com.example.chat/messages'",
            [],
            |r| r.get(0),
        )
        .expect("count");
    assert_eq!(n, 5);
}

#[test]
fn version_names_level_and_skipped() {
    let tmp = tempfile::tempdir().expect("tmp");
    let root = catalog(tmp.path());
    let o = flown6(&["version", "--catalog", root.to_str().expect("p"), "--json"]);
    assert_eq!(o.status.code(), Some(0));
    let v: serde_json::Value = serde_json::from_str(
        String::from_utf8_lossy(&o.stdout)
            .lines()
            .next()
            .expect("line"),
    )
    .expect("json");
    assert_eq!(v["catalog_level"], flown6_catalog::CATALOG_LEVEL);
    assert_eq!(v["catalog"]["descriptions"], 1);
    assert_eq!(v["catalog"]["skipped"][0], NEWER_ID);
    let o = flown6(&["version", "--catalog", root.to_str().expect("p")]);
    let text = String::from_utf8_lossy(&o.stdout);
    assert!(
        text.contains(&format!("catalog level {}", flown6_catalog::CATALOG_LEVEL)),
        "{text}"
    );
    assert!(text.contains("Skipped (need a newer FLOW)"), "{text}");
}

#[test]
fn validate_checks_and_fixes_requires() {
    let tmp = tempfile::tempdir().expect("tmp");
    let root = catalog(tmp.path());
    let file = root.join(EXAMPLE);
    let original = std::fs::read_to_string(&file).expect("read");

    // `requires: 1` is the default: an error, which --fix-requires removes byte-exactly.
    std::fs::write(
        &file,
        original.replacen("schema: 1\n", "schema: 1\nrequires: 1\n", 1),
    )
    .expect("write");
    let o = flown6(&["validate", file.to_str().expect("p")]);
    let text = String::from_utf8_lossy(&o.stdout);
    assert_eq!(o.status.code(), Some(2), "{text}");
    assert!(text.contains("`requires: 1` is the default"), "{text}");

    let o = flown6(&["validate", "--fix-requires", file.to_str().expect("p")]);
    let text = String::from_utf8_lossy(&o.stdout);
    assert_eq!(o.status.code(), Some(0), "{text}");
    assert!(text.contains("FIXED"), "{text}");
    assert_eq!(std::fs::read_to_string(&file).expect("read"), original);

    // Already right: nothing to fix, file untouched.
    let o = flown6(&["validate", "--fix-requires", file.to_str().expect("p")]);
    assert_eq!(o.status.code(), Some(0));
    assert!(!String::from_utf8_lossy(&o.stdout).contains("FIXED"));

    // `--json`: the changed file carries `requires_fixed` (1 = line removed), others do not.
    std::fs::write(
        &file,
        original.replacen("schema: 1\n", "schema: 1\nrequires: 1\n", 1),
    )
    .expect("write");
    for (expect_fixed, label) in [(true, "first"), (false, "second")] {
        let o = flown6(&[
            "--json",
            "validate",
            "--fix-requires",
            file.to_str().expect("p"),
        ]);
        let text = String::from_utf8_lossy(&o.stdout);
        assert_eq!(o.status.code(), Some(0), "{label}: {text}");
        let v: serde_json::Value =
            serde_json::from_str(text.lines().next().expect("line")).expect("json");
        assert_eq!(v["passed"], true, "{v}");
        if expect_fixed {
            assert_eq!(v["requires_fixed"], 1, "{label}: {v}");
        } else {
            assert!(v.get("requires_fixed").is_none(), "{label}: {v}");
        }
    }
    assert_eq!(std::fs::read_to_string(&file).expect("read"), original);

    // A file for a newer FLOW: validate says so instead of listing unknown fields.
    let newer = root.join("descriptions/android/com.example.chat/calls.yaml");
    let o = flown6(&["validate", newer.to_str().expect("p")]);
    let text = String::from_utf8_lossy(&o.stdout);
    assert_eq!(o.status.code(), Some(2), "{text}");
    assert!(text.contains("needs catalog level 99"), "{text}");
    assert!(!text.contains("hologram"), "{text}");
}
