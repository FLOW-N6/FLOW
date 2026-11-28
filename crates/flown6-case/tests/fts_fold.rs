//! Folding of German spellings in the full-text index of a case index (`fall.json` `ftsFold`,
//! tokenizer `flown6_fold`): opt-in, applied on the next rebuild, kept on appends.

use flown6_case::fall::{Fall, IndexPlan};
use flown6_case::{ArtifactRow, CaseWriter, SourceFileRow};
use std::path::Path;

const YAML: &str = r#"
schema: 1
id: android/com.example.chat/messages
version: 1
app: { package: com.example.chat, versions: [] }
platform: android
category: messaging
source: { kind: sqlite, path_glob: "a.db", query: "SELECT 1 AS id" }
fields:
  id: { from: id, type: string, key: true }
  body: { from: id, type: string }
fixtures: [fixtures/x/a.db]
ground_truth: [truth/x/t.jsonl]
"#;

fn write_case(path: &Path, texts: &[&str], seed: &str) {
    let d = flown6_catalog::parse_yaml(YAML).expect("yaml");
    let w = CaseWriter::create(path).expect("create");
    w.add_description(&d.id, 1, "abc", YAML).expect("desc");
    let sf = w
        .add_source_file(&SourceFileRow {
            path: format!("{seed}/a.db"),
            size: 1,
            sha256: "s".into(),
            md5: String::new(),
            sha1: None,
            mtime: None,
            ctime: None,
            atime: None,
            btime: None,
            inode: None,
            local_times: None,
            ..Default::default()
        })
        .expect("sf");
    for (i, t) in texts.iter().enumerate() {
        w.add_artifact(&ArtifactRow {
            description_id: d.id.clone(),
            source_file_id: sf,
            source_ref: format!("rowid:{i}"),
            ts: None,
            data: serde_json::json!({ "id": format!("{seed}-{i}"), "body": t }).to_string(),
            error: None,
            time_raw: None,
            raw_values: None,
            origin: None,
            ..Default::default()
        })
        .expect("artifact");
    }
    w.finish(&[&d]).expect("finish");
}

fn hits(f: &Fall, q: &str) -> i64 {
    let c = flown6_case::open_read_only(&f.current_index()).expect("open index");
    c.query_row(
        "SELECT count(*) FROM artifacts_fts WHERE artifacts_fts MATCH ?1",
        [q],
        |r| r.get(0),
    )
    .expect("match")
}

fn folds(f: &Fall) -> bool {
    let c = flown6_case::open_read_only(&f.current_index()).expect("open index");
    flown6_case::fold::search_folds(&c)
}

#[test]
fn fall_index_folds_after_rebuild_and_keeps_it_on_append() {
    let dir = tempfile::tempdir().expect("tmp");
    let a = dir.path().join("a/case.db");
    let b = dir.path().join("b/case.db");
    let c = dir.path().join("c/case.db");
    write_case(&a, &["Schöne Grüße vom Hafen", "Gross"], "a");
    write_case(&b, &["Liebe Grüsse aus Zürich"], "b");
    write_case(&c, &["Viele Gruesse aus Muenchen"], "c");

    let mut f = Fall::create(&dir.path().join("fall"), "fold", None).expect("fall");
    f.add_exhibit("A1", "", &a, None, "t").expect("add");
    f.add_exhibit("A2", "", &b, None, "t").expect("add");
    f.build_index(&mut |_| {}).expect("build");
    assert!(!folds(&f));
    assert_eq!(
        hits(&f, "\"Grüsse\"*"),
        1,
        "plain index: only the exact spelling"
    );

    // Switching it on: the next update rebuilds the full-text index with folding.
    f.set_fts_fold(true).expect("on");
    assert!(f.fts_fold_wanted());
    assert!(matches!(f.index_plan(), IndexPlan::Rebuild(r) if r.contains("folding")));
    let r = f.build_index(&mut |_| {}).expect("rebuild");
    assert_eq!(r.mode, "rebuild");
    assert!(folds(&f));
    assert!(matches!(f.index_plan(), IndexPlan::Fresh));
    assert_eq!(hits(&f, "\"Grüsse\"*"), 2);
    assert_eq!(hits(&f, "\"Gruesse\"*"), 2);
    assert_eq!(hits(&f, "\"Zuerich\""), 1);

    // An appended exhibit is folded like the rest.
    f.add_exhibit("A3", "", &c, None, "t").expect("add");
    let r = f.build_index(&mut |_| {}).expect("append");
    assert_ne!(r.mode, "rebuild");
    assert!(folds(&f));
    for q in ["\"Grüße\"*", "\"Grüsse\"*", "\"Gruesse\"*"] {
        assert_eq!(hits(&f, q), 3, "{q}");
    }
    assert_eq!(hits(&f, "\"München\""), 1);
    assert_eq!(hits(&f, "\"gross\""), 1);

    // Saved in fall.json; switching off rebuilds the plain index.
    let mut again = Fall::open(&f.dir).expect("open");
    assert!(again.fts_fold_wanted());
    again.set_fts_fold(false).expect("off");
    assert!(matches!(again.index_plan(), IndexPlan::Rebuild(_)));
    again.build_index(&mut |_| {}).expect("rebuild");
    assert!(!folds(&again));
    assert_eq!(hits(&again, "\"Grüsse\"*"), 1);
    let json = std::fs::read_to_string(again.dir.join(flown6_case::fall::MANIFEST)).expect("json");
    assert!(
        !json.contains("ftsFold"),
        "off is the default and not written: {json}"
    );
}
