//! `flowN6 audit verify` (ADR 0091 phase 6): an intact activity log passes, a changed entry is
//! found (exit 2), and checking changes nothing.

use std::path::Path;
use std::process::{Command, Output, Stdio};

fn audit(case: &Path, json: bool) -> Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_flowN6"));
    c.args(["audit", "verify", "--case"])
        .arg(case)
        .env("FLOWN6_CONFIG_DIR", env!("CARGO_TARGET_TMPDIR"))
        .stdin(Stdio::null());
    if json {
        c.arg("--json");
    }
    c.output().expect("spawn flowN6")
}

#[test]
fn audit_verify_finds_changed_entries() {
    let tmp = tempfile::tempdir().expect("tmp");
    let case = tmp.path().join("case.db");
    let sidecar = flown6_case::store::default_notes(&case);
    {
        let n = flown6_case::notes::Notes::open_unbound(&sidecar).expect("notes");
        n.log("examiner", "tag.set", Some("r:1"), Some("relevant"))
            .expect("log");
        n.log("examiner", "note.add", Some("r:2"), None)
            .expect("log");
    }
    let before = std::fs::read(&sidecar).expect("read");

    let o = audit(&case, true);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(o.stdout.trim_ascii()).expect("json");
    assert_eq!(v["ok"], true);
    assert_eq!(v["sealed_upto"], 2);
    assert_eq!(
        std::fs::read(&sidecar).expect("read"),
        before,
        "verify wrote"
    );

    let raw = rusqlite::Connection::open(&sidecar).expect("raw");
    raw.execute_batch(
        "DROP TRIGGER activity_no_update; UPDATE activity SET detail = 'irrelevant' WHERE id = 1;",
    )
    .expect("tamper");
    drop(raw);
    let o = audit(&case, false);
    assert_eq!(o.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("was changed"),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
}
