//! Record keys of re-processed cases (ADR 0012 addendum 2026-11-27): rows of queries with an
//! aggregate in a scalar subquery keep their rowid, a 1:N join takes the rowid of the table of
//! its `key: true` column, and a further deleted file with the same path keeps that path. A
//! case written by an engine before these changes had other keys for the same records; the run
//! that replaces it moves the annotations of its sidecar to the new keys once, logged.

use flown6_catalog::{Catalog, Loaded, parse_yaml};
use rusqlite::{Connection, params};
use std::collections::BTreeMap;
use std::path::Path;

const MESSAGES: &str = r#"
schema: 1
id: ios/com.example.sms/messages
version: 1
app: { package: com.example.sms, versions: [] }
platform: ios
category: messaging
source:
  kind: sqlite
  path_glob: "**/sms.db"
  query: "SELECT m.ROWID AS id, m.text, (SELECT group_concat(h.id) FROM handle h WHERE h.m = m.ROWID) AS participants FROM message m ORDER BY m.ROWID"
fields:
  id: { from: id, type: integer, key: true }
  text: { from: text, type: string }
  participants: { from: participants, type: string, nullable: true }
fixtures: [fixtures/x/sms.db]
ground_truth: [truth/x/t.jsonl]
"#;

const CONTACTS: &str = r#"
schema: 1
id: android/com.example.contacts/contacts
version: 1
app: { package: com.example.contacts, versions: [] }
platform: android
category: contacts
source:
  kind: sqlite
  path_glob: "**/contacts2.db"
  query: "SELECT data._id AS data_id, raw_contacts.name AS name, data.data1 AS value FROM raw_contacts JOIN data ON data.raw_contact_id = raw_contacts._id ORDER BY data._id"
fields:
  data_id: { from: data_id, type: integer, key: true }
  name: { from: name, type: string }
  value: { from: value, type: string }
fixtures: [fixtures/x/contacts2.db]
ground_truth: [truth/x/t.jsonl]
"#;

fn catalog(dir: &Path) -> Catalog {
    Catalog {
        root: dir.join("catalog"),
        skipped: Vec::new(),
        descriptions: [MESSAGES, CONTACTS]
            .iter()
            .map(|y| Loaded {
                desc: parse_yaml(y).expect("yaml"),
                sha256: "0".repeat(64),
                yaml: (*y).into(),
                file: dir.join("x.yaml"),
            })
            .collect(),
    }
}

fn build_image(root: &Path) {
    let d = root.join("private/var/mobile/Library/SMS");
    std::fs::create_dir_all(&d).expect("dir");
    let c = Connection::open(d.join("sms.db")).expect("sms");
    c.execute_batch(
        "CREATE TABLE message(ROWID INTEGER PRIMARY KEY, text TEXT);
         CREATE TABLE handle(id TEXT, m INTEGER);
         INSERT INTO message VALUES (1, 'hi'), (2, 'second'), (3, 'third');
         INSERT INTO handle VALUES ('+999100', 1), ('+999101', 2), ('+999102', 2);",
    )
    .expect("sms rows");
    let d = root.join("data/data/com.example.contacts/databases");
    std::fs::create_dir_all(&d).expect("dir");
    let c = Connection::open(d.join("contacts2.db")).expect("contacts");
    c.execute_batch(
        "CREATE TABLE raw_contacts(_id INTEGER PRIMARY KEY, name TEXT);
         CREATE TABLE data(_id INTEGER PRIMARY KEY, raw_contact_id INTEGER, data1 TEXT);
         INSERT INTO raw_contacts VALUES (1, 'Quilla'), (2, 'Rho');
         INSERT INTO data VALUES (2, 1, '+99912345601'), (3, 1, 'quilla@example.org'), (4, 2, '+99912345602');",
    )
    .expect("contact rows");
}

fn run(img: &Path, cat: &Catalog, out: &Path) {
    let image = flown6_image::open_image(img).expect("image");
    let opts = flown6_engine::RunOptions {
        created_at: Some("2026-11-27T00:00:00Z".into()),
        threads: 2,
        ..Default::default()
    };
    flown6_engine::run(cat, image.as_ref(), out, &opts, &mut |_| {}).expect("run");
}

/// `(description, source_ref)` → key, and the value of the field `value`/`text` → key.
fn keys(case: &Path) -> (BTreeMap<(String, String), String>, BTreeMap<String, String>) {
    let c = Connection::open(case).expect("case");
    let mut by_ref = BTreeMap::new();
    let mut by_value = BTreeMap::new();
    let mut st = c
        .prepare(
            "SELECT description_id, source_ref, record_key, coalesce(json_extract(data, '$.value'), json_extract(data, '$.text')) FROM artifacts",
        )
        .expect("q");
    let rows = st
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })
        .expect("rows");
    for row in rows {
        let (d, r, k, v) = row.expect("row");
        by_ref.insert((d, r), k.clone());
        by_value.insert(v, k);
    }
    (by_ref, by_value)
}

/// Rewrites the case file as an engine before 2026-11-27 wrote it: messages by position
/// (`row:<n>`), contact data rows by the rowid of the contact (first table of the join, `.2`
/// for the second data row of a contact).
fn make_old(case: &Path) {
    let c = Connection::open(case).expect("case");
    let rows: Vec<(i64, String, String, String, i64)> = c
        .prepare(
            "SELECT a.id, a.description_id, s.path, a.source_ref, \
             coalesce((SELECT raw_contact_id FROM (SELECT 2 AS d, 1 AS raw_contact_id UNION ALL SELECT 3, 1 UNION ALL SELECT 4, 2) WHERE d = json_extract(a.data, '$.data_id')), 0) \
             FROM artifacts a JOIN source_files s ON s.id = a.source_file_id ORDER BY a.id",
        )
        .expect("q")
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
        .expect("rows")
        .collect::<Result<_, _>>()
        .expect("all");
    c.execute("UPDATE artifacts SET record_key = 'x' || id", [])
        .expect("free keys");
    let mut pos = 0;
    let mut seen: BTreeMap<String, u32> = BTreeMap::new();
    for (id, desc, path, _, raw_contact) in rows {
        let r = if desc.ends_with("/messages") {
            pos += 1;
            format!("row:{}", pos - 1)
        } else {
            format!("rowid:{raw_contact}")
        };
        let base = flown6_case::record_key(&desc, &path, &r);
        let n = seen.entry(base.clone()).or_insert(0);
        *n += 1;
        c.execute(
            "UPDATE artifacts SET source_ref = ?2, record_key = ?3 WHERE id = ?1",
            params![id, r, flown6_case::record_key_nth(&base, *n)],
        )
        .expect("old key");
    }
}

#[test]
fn rerun_moves_annotations_to_the_new_record_keys() {
    let dir = tempfile::tempdir().expect("tmp");
    let img = dir.path().join("img");
    build_image(&img);
    let cat = catalog(dir.path());
    let out = dir.path().join("case/case.db");
    run(&img, &cat, &out);
    // The new engine: rowids of the messages (despite the aggregate in the scalar subquery) and
    // of the data rows (the table of the key column).
    let (by_ref, new_keys) = keys(&out);
    let refs: Vec<&str> = by_ref.keys().map(|(_, r)| r.as_str()).collect();
    assert_eq!(
        refs,
        [
            "rowid:2", "rowid:3", "rowid:4", "rowid:1", "rowid:2", "rowid:3"
        ]
    );

    // Simulate a case of an older engine with annotations on its keys.
    make_old(&out);
    let (_, old_keys) = keys(&out);
    assert_eq!(
        old_keys["quilla@example.org"],
        format!("{}.2", old_keys["+99912345601"])
    );
    let sidecar = flown6_case::store::default_notes(&out);
    let sha = flown6_case::file_sha256(&out).expect("sha");
    {
        let n = flown6_case::notes::Notes::open(&sidecar, &sha).expect("notes");
        let tag = n.create_tag("relevant", "#e11", "ann").expect("tag");
        let t = |v: &str| flown6_case::notes::record_target(&old_keys[v]);
        n.set_tag(
            &[t("second"), t("+99912345601"), t("quilla@example.org")],
            tag.id,
            true,
            "ann",
        )
        .expect("tags");
        n.add_note_tagged(&t("third"), "check", "ann", Some(tag.id))
            .expect("note");
    }

    run(&img, &cat, &out);
    let (_, rerun) = keys(&out);
    assert_eq!(rerun, new_keys, "the keys of the new engine are stable");
    let n = flown6_case::notes::Notes::open_unbound(&sidecar).expect("notes");
    let tag = n.tags().expect("tags")[0].id;
    let mut tagged = n.targets_with_tags(&[tag]).expect("tagged");
    tagged.sort();
    let mut want: Vec<String> = ["second", "+99912345601", "quilla@example.org", "third"]
        .iter()
        .map(|v| flown6_case::notes::record_target(&new_keys[*v]))
        .collect();
    want.sort();
    assert_eq!(tagged, want);
    let third = flown6_case::notes::record_target(&new_keys["third"]);
    assert_eq!(n.notes(&third).expect("notes")[0].text, "check");
    let log: Vec<String> = Connection::open(&sidecar)
        .expect("sidecar")
        .prepare("SELECT action FROM activity WHERE action LIKE 'key.migrate%' ORDER BY id")
        .expect("q")
        .query_map([], |r| r.get(0))
        .expect("rows")
        .collect::<Result<_, _>>()
        .expect("log");
    assert_eq!(
        log,
        [
            "key.migrate",
            "key.migrate",
            "key.migrate",
            "key.migrate",
            "key.migrate.summary"
        ]
    );

    // A further run with the same engine moves nothing.
    run(&img, &cat, &out);
    let n = flown6_case::notes::Notes::open_unbound(&sidecar).expect("notes");
    let mut again = n.targets_with_tags(&[tag]).expect("tagged");
    again.sort();
    assert_eq!(again, want);
}

/// The case crate re-encodes old duplicate deleted names for the key move without depending on
/// the image crate; both must follow the same rule.
#[test]
fn reencoding_of_old_duplicate_names_agrees() {
    for p in [
        "[deleted]/mft/docs/twice.txt.81",
        "E1/[deleted]/mft/docs/twice.txt.81:ads",
        "[deleted]/usn/report.txt.83-41",
        "[deleted]/dirent/a.txt.4711.2",
        "[deleted]/node/x.bin.12-4096",
        "[deleted]/mft/v.2024",
        "[deleted]/mft/.81",
        "[deleted]/mft#81/a.txt.5",
        "docs/a.txt.81",
        "[deleted]/mft/data.2023.10",
    ] {
        assert_eq!(
            flown6_case::notes::reencode_legacy_dup(p),
            flown6_image::versions::reencode_legacy_dup(p),
            "{p}"
        );
        if let Some(n) = flown6_image::versions::reencode_legacy_dup(p) {
            assert_eq!(
                flown6_image::versions::legacy_dup_path(&n).as_deref(),
                Some(p),
                "round trip {p}"
            );
        }
    }
}

/// The same for real files and folders called `[deleted]`.
#[test]
fn writing_of_real_deleted_names_agrees() {
    use flown6_image::versions::{real_path, source_path};
    for (p, state) in [
        ("[deleted]/mft/a.txt", None),
        ("E1/d/[deleted]/x.txt", None),
        ("a/[[deleted]]/b", None),
        ("[deleted]/vss-1/d/[deleted]/a.txt", Some("vss-1")),
        ("[deleted]/mft/a.txt", Some("mft")),
        ("a/x[deleted]/b", None),
    ] {
        let all = flown6_case::notes::real_deleted_names(p);
        let new = real_path(p, state);
        assert!(
            new.is_none() || all.contains(new.as_ref().expect("new")),
            "{p}: {all:?}"
        );
        if let Some(n) = new {
            assert_eq!(source_path(&n).as_deref(), Some(p), "round trip {p}");
        }
    }
    assert!(flown6_case::notes::real_deleted_names("a/x[deleted]/b").is_empty());
}
