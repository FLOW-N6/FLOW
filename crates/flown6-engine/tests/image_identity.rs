//! Which image a case file came from, for the question before a replacement (PROC-05).

#![allow(clippy::unwrap_used)]

use flown6_engine::image_identity_differs;
use flown6_engine::runner::ImageIdentity;
use serde_json::json;

fn write_report(dir: &std::path::Path, image: serde_json::Value) -> std::path::PathBuf {
    let case = dir.join("case.db");
    std::fs::write(&case, b"x").unwrap();
    std::fs::write(
        dir.join("run.json"),
        json!({ "case": { "path": case.display().to_string(), "sha256": "0".repeat(64) }, "image": image })
            .to_string(),
    )
    .unwrap();
    case
}

fn id(path: &str, kind: Option<&str>, hashes: Option<serde_json::Value>) -> ImageIdentity {
    ImageIdentity {
        path: path.into(),
        kind: kind.map(str::to_string),
        stored_hashes: hashes,
    }
}

#[test]
fn same_or_different_image() {
    let d = tempfile::tempdir().unwrap();
    let case = write_report(
        d.path(),
        json!({ "path": "/ev/a.E01", "kind": "e01+ext4", "stored_hashes": { "md5": "AA" } }),
    );
    // Stored hashes decide: a copy elsewhere is the same image, other hashes are not.
    assert!(
        image_identity_differs(
            &case,
            &id("/copy/a.E01", None, Some(json!({ "md5": "aa" })))
        )
        .is_none()
    );
    let other = image_identity_differs(&case, &id("/ev/a.E01", None, Some(json!({ "md5": "bb" }))));
    assert_eq!(other.as_deref(), Some("/ev/a.E01 (e01+ext4)"));
    // Without stored hashes on one side: path and kind.
    assert!(image_identity_differs(&case, &id("/ev/a.E01", Some("e01+ext4"), None)).is_none());
    assert!(image_identity_differs(&case, &id("/ev/a.E01", Some("raw"), None)).is_some());
    assert!(image_identity_differs(&case, &id("/ev/b.E01", None, None)).is_some());
    // No case file or no report: nothing to compare.
    assert!(image_identity_differs(&d.path().join("none.db"), &id("/x", None, None)).is_none());
    std::fs::remove_file(d.path().join("run.json")).unwrap();
    assert!(image_identity_differs(&case, &id("/x", None, None)).is_none());
}
