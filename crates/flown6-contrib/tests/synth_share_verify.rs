//! Reference example through synthesize → validate, share (level 1 and 2) → verify (rule 4).

mod common;

use common::*;
use flown6_contrib::prompt::ScriptedPrompter;
use flown6_contrib::share::{CHOICE_LINE, PUBLIC_SENTENCE, share_interactive};
use flown6_engine::synth::{SynthOptions, synthesize_file};

#[test]
fn synthesized_reference_fixture_passes_its_rewritten_truth() {
    let src = flown6_image::open_image(&reference_fixture_dir()).expect("image");
    let truth = flown6_catalog::truth::load_truth(&reference_truth()).expect("truth");
    let tmp = tempfile::tempdir().expect("tmp");
    let fixture_root = tmp.path().join("fixture");
    let out = fixture_root.join(DB);
    let (rep, rewritten) = synthesize_file(
        src.as_ref(),
        DB,
        &out,
        Some(&truth),
        &SynthOptions::default(),
    )
    .expect("synth");
    // Rule 4: the hash of the fixture is never the hash of the source file.
    let source_hash = src.hash(DB).expect("hash").sha256;
    assert_ne!(rep.out_sha256, source_hash);
    assert_eq!(rep.source_sha256, source_hash);
    assert_eq!(rep.pii_hits, 0);
    let rewritten = rewritten.expect("rewritten");
    assert!(
        rep.truth.as_ref().expect("t").unmapped.is_empty(),
        "{:?}",
        rep.truth
    );
    assert_ne!(rewritten, truth, "Ground Truth wurde umgeschrieben");
    // No text cell of the source is in the fixture.
    let fixture_bytes = std::fs::read(&out).expect("read");
    for needle in blocklist(&reference_fixture_dir()) {
        assert!(
            !contains(&fixture_bytes, &needle),
            "original content in the fixture: {}",
            String::from_utf8_lossy(&needle)
        );
    }
    // The description runs against the new fixture and satisfies the rewritten ground truth.
    let loaded = flown6_catalog::load_file(&reference_yaml()).expect("yaml");
    let (_, arts) = flown6_engine::validate::run_single(
        &loaded,
        &catalog(),
        &fixture_root,
        &tmp.path().join("case.db"),
    )
    .expect("run");
    let refs: Vec<_> = arts.iter().collect();
    let (matched, issues) = flown6_engine::validate::check_truth(&loaded.desc, &rewritten, &refs);
    assert!(issues.is_empty(), "{issues:?}");
    assert_eq!(matched, truth.len());
}

#[test]
fn share_level1_then_verify_passes_and_level2_needs_declaration() {
    let tmp = image_with_pii();
    let image_dir = tmp.path().join("image");
    let image = flown6_image::open_image(&image_dir).expect("image");
    let st = staging_with_reference(tmp.path(), &image_dir);

    // Enter without a choice = do not share.
    let mut p = ScriptedPrompter::new(&[""]);
    let r = share_interactive(&st, image.as_ref(), 1, 100 << 20, &mut p).expect("share");
    assert!(!r.shared);
    assert!(p.shown.iter().any(|s| s == PUBLIC_SENTENCE));
    assert!(p.shown.iter().any(|s| s == CHOICE_LINE));
    assert!(!st.root.join("verification").exists());

    // EOF = Abbruch.
    let mut p = ScriptedPrompter::new(&[]);
    let e = share_interactive(&st, image.as_ref(), 1, 100 << 20, &mut p).expect_err("eof");
    assert_eq!(e.exit_code(), 3);

    // Level 1.
    let mut p = ScriptedPrompter::new(&["1"]);
    let r = share_interactive(&st, image.as_ref(), 1, 100 << 20, &mut p).expect("share");
    assert!(r.shared);
    let pkg = st.root.join("verification/com.example.chat/14.3.2");
    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(pkg.join("manifest.json")).expect("m"))
            .expect("json");
    assert_eq!(manifest["level"], 1);
    assert_eq!(manifest["raw"], false);
    assert_eq!(
        manifest["redactor_version"],
        flown6_engine::redact::REDACTOR_VERSION
    );
    // Only the touched file, not the image.
    assert!(pkg.join(DB).is_file());
    assert!(!pkg.join("data/data/org.secret.app").exists());
    let shared_db = std::fs::read(pkg.join(DB)).expect("db");
    for needle in blocklist(&reference_fixture_dir()) {
        assert!(
            !contains(&shared_db, &needle),
            "unredigiert: {}",
            String::from_utf8_lossy(&needle)
        );
    }
    // Structure kept: same row count, NULLs in the same place.
    let a = rusqlite::Connection::open(reference_fixture_dir().join(DB)).expect("a");
    let b = rusqlite::Connection::open(pkg.join(DB)).expect("b");
    let q = "SELECT count(*), sum(body IS NULL), sum(length(body)) FROM messages";
    let ra: (i64, i64, i64) = a
        .query_row(q, [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .expect("qa");
    let rb: (i64, i64, i64) = b
        .query_row(q, [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .expect("qb");
    assert_eq!(ra, rb);
    // Closed before the next share replaces the package (Windows refuses to delete open files).
    drop((a, b));
    let rep =
        flown6_contrib::verify::verify(&reference_yaml(), &pkg, Some("tester")).expect("verify");
    assert!(rep.passed, "{:?}", rep.issues);
    assert_eq!(
        rep.meta.verified_by.as_ref().expect("vb").package,
        "verification/com.example.chat/14.3.2"
    );

    // Level 2 without declaration → not shared; with declaration but without second confirmation → not shared.
    let mut p = ScriptedPrompter::new(&["no"]);
    assert!(share_interactive(&st, image.as_ref(), 2, 100 << 20, &mut p).is_err());
    let mut p = ScriptedPrompter::new(&["yes", "2", "no"]);
    let r = share_interactive(&st, image.as_ref(), 2, 100 << 20, &mut p).expect("share");
    assert!(!r.shared);
    let mut p = ScriptedPrompter::new(&["yes", "2", "yes"]);
    let r = share_interactive(&st, image.as_ref(), 2, 100 << 20, &mut p).expect("share");
    assert!(r.shared);
    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(pkg.join("manifest.json")).expect("m"))
            .expect("json");
    assert_eq!(manifest["raw"], true);
    assert!(
        manifest["declaration"]
            .as_str()
            .is_some_and(|d| d.contains("test device"))
    );
    assert_eq!(
        std::fs::read(pkg.join(DB)).expect("raw"),
        std::fs::read(reference_fixture_dir().join(DB)).expect("orig")
    );
    assert!(
        flown6_contrib::verify::verify(&reference_yaml(), &pkg, None)
            .expect("verify")
            .passed
    );
}

#[test]
fn verify_fails_on_wrong_truth() {
    let tmp = tempfile::tempdir().expect("tmp");
    let pkg = tmp.path().join("pkg");
    let db = pkg.join(DB);
    std::fs::create_dir_all(db.parent().expect("p")).expect("mkdir");
    std::fs::copy(reference_fixture_dir().join(DB), &db).expect("copy");
    std::fs::write(pkg.join("truth.jsonl"), r#"{"artifact":"android/com.example.chat/messages","match":{"body":"hallo"},"expect":{"sender":"jemand@example.org"}}"#).expect("w");
    let rep = flown6_contrib::verify::verify(&reference_yaml(), &pkg, None).expect("verify");
    assert!(!rep.passed);
    assert!(rep.meta.verified_by.is_none());
}

#[test]
fn size_limit_is_enforced() {
    let tmp = image_with_pii();
    let image_dir = tmp.path().join("image");
    let image = flown6_image::open_image(&image_dir).expect("image");
    let st = staging_with_reference(tmp.path(), &image_dir);
    let mut p = ScriptedPrompter::new(&["1"]);
    let e = share_interactive(&st, image.as_ref(), 1, 100, &mut p).expect_err("too big");
    assert_eq!(e.exit_code(), 1);
    assert!(e.to_string().contains("left out"));
}
