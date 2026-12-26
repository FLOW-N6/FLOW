//! Case with several exhibits (ADR 0033): case index, sidecar of the case, viewer.
//!
//! Two exhibits with the same content (same paths, keys and conversations): the index
//! must keep them apart. The yardstick is `flowN6 merge` (ADR 0022): the index must yield the same
//! case file in content, whether created anew or appended exhibit by exhibit.

#![allow(clippy::unwrap_used)]

mod support;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use flown6_case::fall::{Fall, IndexPlan};
use rusqlite::Connection;
use serde_json::Value;
use std::path::{Path, PathBuf};
use tower::ServiceExt;

/// Content of a case file without row numbers of the helper tables: all rows as text per query.
const CONTENT: &[(&str, &str)] = &[
    (
        "source_files",
        "SELECT path, size, sha256, md5, sha1, mtime, ctime, atime, btime, inode FROM source_files ORDER BY path",
    ),
    (
        "artifacts",
        "SELECT a.id, a.record_key, a.description_id, s.path, a.source_ref, a.ts, a.data, a.error, a.time_raw FROM artifacts a JOIN source_files s ON s.id = a.source_file_id ORDER BY a.id",
    ),
    (
        "media",
        "SELECT m.sha256, m.md5, m.mime, m.size, s.path, m.offset, m.length, m.thumb FROM media m LEFT JOIN source_files s ON s.id = m.source_file_id ORDER BY m.sha256",
    ),
    (
        "artifact_media",
        "SELECT a.record_key, m.media_sha256, m.field, m.match_method, m.match_candidates FROM artifact_media m JOIN artifacts a ON a.id = m.artifact_id ORDER BY 1, 2, 3",
    ),
    (
        "segments",
        "SELECT g.description_id, s.path, g.n, g.min_id, g.max_id FROM segments g JOIN source_files s ON s.id = g.source_file_id ORDER BY 1, 2",
    ),
    (
        "description_stats",
        "SELECT description_id, n, timed, errors, deleted, min_ts, max_ts FROM description_stats ORDER BY 1",
    ),
    (
        "event_fields",
        "SELECT description_id, field, label, is_primary, n, min_id, max_id FROM event_fields ORDER BY 1, 2",
    ),
    (
        "events",
        "SELECT e.t, e.artifact_id, f.description_id, f.field FROM events e JOIN event_fields f ON f.id = e.f ORDER BY 1, 2, 3, 4",
    ),
    (
        "time_counts 0",
        "SELECT tc.level, tc.slot, d.description_id, tc.n FROM time_counts tc JOIN description_stats d ON d.id = tc.series WHERE tc.kind = 0 ORDER BY 1, 2, 3",
    ),
    (
        "time_counts 1",
        "SELECT tc.level, tc.slot, f.description_id, f.field, tc.n FROM time_counts tc JOIN event_fields f ON f.id = tc.series WHERE tc.kind = 1 ORDER BY 1, 2, 3, 4",
    ),
    (
        "threads",
        "SELECT description_id, thread, last_ts, n, att, first_id, path, sha256, ps, ps2, pr, pr2, participants FROM threads ORDER BY 1, 2",
    ),
    (
        "thread_messages",
        "SELECT m.artifact_id, t.description_id, t.thread FROM thread_messages m JOIN threads t ON t.id = m.thread_id ORDER BY 1",
    ),
    (
        "thread_participants",
        "SELECT t.description_id, t.thread, p.name FROM thread_participants p JOIN threads t ON t.id = p.thread_id ORDER BY 1, 2, 3",
    ),
    (
        "locations",
        "SELECT artifact_id, description_id, lat, lon, t, label FROM locations ORDER BY 1",
    ),
    (
        "descriptions",
        "SELECT id, version, sha256 FROM descriptions ORDER BY 1",
    ),
    (
        "views",
        "SELECT name FROM sqlite_master WHERE type = 'view' ORDER BY 1",
    ),
    (
        "fts",
        "SELECT rowid FROM artifacts_fts WHERE artifacts_fts MATCH 'Treffen OR Bahnhof OR Nordtor' ORDER BY 1",
    ),
];

fn content(db: &Path) -> Vec<(String, Vec<String>)> {
    let c = flown6_case::open_read_only(db).unwrap();
    CONTENT
        .iter()
        .map(|(name, q)| {
            let mut st = c.prepare(q).unwrap();
            let n = st.column_count();
            let rows: Vec<String> = st
                .query_map([], |r| {
                    Ok((0..n)
                        .map(|i| format!("{:?}", r.get_ref(i).unwrap()))
                        .collect::<Vec<_>>()
                        .join("|"))
                })
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            (name.to_string(), rows)
        })
        .collect()
}

fn assert_same(a: &Path, b: &Path) {
    let (x, y) = (content(a), content(b));
    for ((name, ra), (_, rb)) in x.iter().zip(&y) {
        assert!(
            !ra.is_empty() || *name == "fts" || *name == "locations",
            "{name}: leer"
        );
        assert_eq!(ra, rb, "{name} unterscheidet sich");
    }
}

struct Setup {
    _dir: tempfile::TempDir,
    root: PathBuf,
    a: PathBuf,
    b: PathBuf,
}

fn setup() -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let a = root.join("einzeln/a/case.db");
    let b = root.join("einzeln/b/case.db");
    support::demo::build(&a);
    support::demo::build(&b);
    Setup {
        _dir: dir,
        root,
        a,
        b,
    }
}

/// Records folded away in a case file: copies of two records with a time and of one without
/// (identical content: duplicates, counters recomputed as after processing) and one record
/// shown once per file (`file_once`, in the middle of the time span).
fn add_folded(case: &Path) {
    let c = Connection::open(case).unwrap();
    let cols: Vec<String> = c
        .prepare("SELECT name FROM pragma_table_info('artifacts') WHERE name <> 'id'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let values: Vec<String> = cols
        .iter()
        .map(|c| match c.as_str() {
            "source_ref" | "record_key" => format!("{c} || ':copy'"),
            _ => c.clone(),
        })
        .collect();
    c.execute_batch(&format!(
        "INSERT INTO artifacts({}) SELECT {} FROM artifacts WHERE id IN \
           (SELECT min(id) FROM artifacts WHERE ts IS NOT NULL \
            UNION SELECT max(id) FROM artifacts WHERE ts IS NOT NULL \
            UNION SELECT min(id) FROM artifacts WHERE ts IS NULL) ORDER BY id",
        cols.join(", "),
        values.join(", ")
    ))
    .unwrap();
    flown6_case::derived::rebuild_after_salvage(&c).unwrap();
    let dups: i64 = c
        .query_row("SELECT count(*) FROM duplicates", [], |r| r.get(0))
        .unwrap();
    assert_eq!(dups, 3, "the copies are duplicates");
    c.execute(
        "INSERT OR REPLACE INTO file_once(artifact_id, mask, t) \
         SELECT id, 3, ts / 1000000 FROM artifacts WHERE ts IS NOT NULL \
           AND id NOT IN (SELECT artifact_id FROM duplicates) ORDER BY ts LIMIT 1 \
           OFFSET (SELECT count(*) / 2 FROM artifacts WHERE ts IS NOT NULL)",
        [],
    )
    .unwrap();
}

fn fall_with(s: &Setup, name: &str, cases: &[(&str, &Path)]) -> Fall {
    let mut f = Fall::create(&s.root.join(name), "Testfall", Some("AZ 1/26")).unwrap();
    for (id, case) in cases {
        f.add_exhibit(id, &format!("Gerät {id}"), case, None, "test")
            .unwrap();
    }
    f
}

#[test]
fn index_equals_merge_and_append_equals_rebuild() {
    let s = setup();
    // Yardstick: flowN6 merge with the same names.
    let merged = s.root.join("merge/case.db");
    flown6_case::merge::merge(
        &[
            flown6_case::merge::Source {
                name: "A1".into(),
                case: s.a.clone(),
            },
            flown6_case::merge::Source {
                name: "A2".into(),
                case: s.b.clone(),
            },
        ],
        &merged,
        &mut |_| {},
    )
    .unwrap();

    // Created anew (both at once).
    let f = fall_with(&s, "neu", &[("A1", &s.a), ("A2", &s.b)]);
    assert_eq!(f.index_plan(), IndexPlan::Rebuild("index missing".into()));
    let r = f.build_index(&mut |_| {}).unwrap();
    assert_eq!(r.mode, "rebuild");
    assert_eq!(f.index_plan(), IndexPlan::Fresh);
    assert_same(&merged, &f.index_path());

    // Appended (first A1, then A2).
    let mut g = fall_with(&s, "angehaengt", &[("A1", &s.a)]);
    assert_eq!(g.build_index(&mut |_| {}).unwrap().mode, "rebuild");
    g.add_exhibit("A2", "Gerät A2", &s.b, None, "test").unwrap();
    assert_eq!(g.index_plan(), IndexPlan::Append(1));
    let r = g.build_index(&mut |_| {}).unwrap();
    assert_eq!(
        (r.mode.as_str(), r.added.as_slice()),
        ("append", ["A2".to_string()].as_slice())
    );
    assert_same(&merged, &g.index_path());

    // The case files of the exhibits are unchanged (evidence).
    let fresh = s.root.join("frisch.db");
    support::demo::build(&fresh);
    assert_eq!(
        flown6_case::content_hash(&s.a).unwrap(),
        flown6_case::content_hash(&fresh).unwrap()
    );

    // Removing: created anew, without the exhibit.
    g.remove_exhibit("A1", "test").unwrap();
    assert!(matches!(g.index_plan(), IndexPlan::Rebuild(_)));
    g.build_index(&mut |_| {}).unwrap();
    let c = Connection::open(g.index_path()).unwrap();
    let prefixes: Vec<String> = c
        .prepare("SELECT DISTINCT substr(path, 1, instr(path, '/') - 1) FROM source_files")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(prefixes, ["A2"]);
}

/// Content index (ADR 0067): switched on for an up-to-date index it is added, appended with
/// the next exhibit, covers all records, and switched off it is removed again.
#[test]
fn content_index_follows_the_option() {
    let s = setup();
    let trigram = |db: &Path| {
        let c = Connection::open(db).unwrap();
        flown6_case::derived::content_index_state(&c).unwrap()
    };
    let mut f = fall_with(&s, "inhalt", &[("A1", &s.a)]);
    f.build_index(&mut |_| {}).unwrap();
    assert_eq!(
        trigram(&f.index_path()),
        None,
        "automatic: off below 1,000,000 records"
    );
    assert!(!f.content_index_wanted(999_999));
    assert!(f.content_index_wanted(1_000_000));

    f.set_content_index(Some(true)).unwrap();
    assert_eq!(
        Fall::open(&f.dir).unwrap().manifest.content_index,
        Some(true)
    );
    assert!(f.complete_index(&mut |_| {}).unwrap());
    let (upto, max) = trigram(&f.index_path()).unwrap();
    assert!(max > 0 && upto == max);
    assert!(
        !f.complete_index(&mut |_| {}).unwrap(),
        "nothing left to do"
    );

    f.add_exhibit("A2", "Gerät A2", &s.b, None, "test").unwrap();
    assert_eq!(f.build_index(&mut |_| {}).unwrap().mode, "append");
    let (upto2, max2) = trigram(&f.index_path()).unwrap();
    assert!(max2 > max && upto2 == max2);
    let c = Connection::open(f.index_path()).unwrap();
    // The content index of a case index is a file of its own (ADR 0083), without the texts:
    // it gives the candidates, the record data decide.
    flown6_case::search::attach(&c, &f.index_path());
    let n = |sql: &str| -> i64 { c.query_row(sql, [], |r| r.get(0)).unwrap() };
    // All parts of the content index are asked (one file per part).
    let candidates = flown6_case::search::content_match_sql(&c)
        .replace('?', "'nor AND ord AND rdt AND dto AND tor'");
    assert_eq!(
        n(&format!(
            "SELECT count(*) FROM artifacts WHERE id IN ({candidates}) AND data LIKE '%Nordtor%'"
        )),
        n("SELECT count(*) FROM artifacts WHERE data LIKE '%Nordtor%'"),
    );
    let parts = flown6_case::search::content_parts();
    for k in 0..flown6_case::search::MAX_PARTS {
        let file =
            flown6_case::search::path(&f.index_path(), flown6_case::search::Side::content(k));
        assert_eq!(file.is_file(), k < parts, "part {k} of {parts}");
    }
    assert!(n("SELECT count(*) FROM artifacts WHERE data LIKE '%Nordtor%'") > 0);
    drop(c);

    f.set_content_index(Some(false)).unwrap();
    assert!(
        !f.content_index_wanted(5_000_000),
        "explicitly off stays off"
    );
    assert!(f.complete_index(&mut |_| {}).unwrap());
    assert_eq!(trigram(&f.index_path()), None);
}

/// Search indexes in files of their own (ADR 0083): the full text is not in the index file, a
/// connection finds it anyway, and a file of another state (or none) makes the index stale.
#[test]
fn search_files_belong_to_one_state_of_the_index() {
    use flown6_case::search::{self, Side};
    let s = setup();
    let f = fall_with(&s, "suche", &[("A1", &s.a)]);
    f.build_index(&mut |_| {}).unwrap();
    let index = f.index_path();
    let fts = search::path(&index, Side::FTS);
    assert!(fts.is_file());
    assert!(
        !search::path(&index, Side::content(0)).exists(),
        "off below 1,000,000 records"
    );
    assert!(!f.dir.join("fall.index.db.partial.fts").exists());
    let inside: i64 = Connection::open(&index)
        .unwrap()
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE name = 'artifacts_fts'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(inside, 0, "the index file has no full-text table");
    const HITS: &str = "SELECT count(*) FROM artifacts_fts \
                        WHERE artifacts_fts MATCH 'Treffen OR Bahnhof OR Nordtor'";
    let hits = |p: &Path| -> rusqlite::Result<i64> {
        flown6_case::open_read_only(p)
            .unwrap()
            .query_row(HITS, [], |r| r.get(0))
    };
    let n = hits(&index).unwrap();
    assert!(n > 0);
    assert_eq!(f.index_plan(), IndexPlan::Fresh);

    // The full-text file of another build of the same exhibit: same content, other token.
    let other = fall_with(&s, "suche2", &[("A1", &s.a)]);
    other.build_index(&mut |_| {}).unwrap();
    std::fs::copy(search::path(&other.index_path(), Side::FTS), &fts).unwrap();
    assert!(matches!(f.index_plan(), IndexPlan::Rebuild(_)));
    assert!(hits(&index).is_err(), "a foreign file is not attached");
    std::fs::remove_file(&fts).unwrap();
    assert!(matches!(f.index_plan(), IndexPlan::Rebuild(_)));

    assert_eq!(f.build_index(&mut |_| {}).unwrap().mode, "rebuild");
    assert_eq!(f.index_plan(), IndexPlan::Fresh);
    assert_eq!(hits(&index).unwrap(), n);

    // Removing the index takes its search files along.
    f.remove_index().unwrap();
    assert!(!index.exists() && !fts.exists());
}

#[test]
fn changed_exhibit_rebuilds_and_ids_are_checked() {
    let s = setup();
    let mut f = fall_with(&s, "fall", &[("A1", &s.a)]);
    f.build_index(&mut |_| {}).unwrap();
    assert!(
        f.add_exhibit("a1", "doppelt", &s.b, None, "t").is_err(),
        "identifier unique regardless of case"
    );
    assert!(f.add_exhibit("A/2", "x", &s.b, None, "t").is_err());
    assert!(
        f.add_exhibit("A2", "gleiches Case-File", &s.a, None, "t")
            .is_err()
    );
    assert_eq!(f.next_id(), "A2");
    // A replaced case file (rerun) forces a new index.
    // The demo case file is byte-identical: only a new modification time, same SHA-256 → valid.
    std::thread::sleep(std::time::Duration::from_millis(20));
    support::demo::build(&s.a);
    assert_eq!(f.index_plan(), IndexPlan::Fresh);
    // A real rerun changes the content.
    std::thread::sleep(std::time::Duration::from_millis(20));
    support::demo::build(&s.a);
    Connection::open(&s.a)
        .unwrap()
        .execute(
            "UPDATE meta SET value = 'neu' WHERE key = 'engine_version'",
            [],
        )
        .unwrap();
    assert!(matches!(f.index_plan(), IndexPlan::Rebuild(_)));
    // A merged case file is not an exhibit.
    let merged = s.root.join("m.db");
    std::fs::copy(f.index_path(), &merged).unwrap();
    assert!(f.add_exhibit("A3", "Index", &merged, None, "t").is_err());
}

/// A removed exhibit's identifier is retired with its case file's SHA-256: automatic identifiers
/// skip it, an explicit reuse is accepted only for the same case file (casefall-01).
#[test]
fn removed_exhibit_ids_are_retired() {
    let s = setup();
    // The demo case files are byte-identical: make b another case file.
    Connection::open(&s.b)
        .unwrap()
        .execute(
            "UPDATE meta SET value = 'anders' WHERE key = 'engine_version'",
            [],
        )
        .unwrap();
    let mut f = fall_with(&s, "fall", &[("A1", &s.a), ("A2", &s.b)]);
    let sha_a = flown6_case::file_sha256(&s.a).unwrap();
    f.remove_exhibit("A1", "t").unwrap();
    let g = Fall::open(&f.dir).unwrap();
    let r = g.retired("A1").expect("retired");
    assert_eq!(r.case_sha256.as_deref(), Some(sha_a.as_str()));
    assert_eq!(r.name, "Gerät A1");
    // Automatic identifiers never give it out again.
    assert_eq!(g.next_id(), "A3");
    assert_eq!(g.next_free_id(), "A3");
    let mut g = g;
    // Explicit reuse with another case file: refused, also in a reservation for a run.
    let other = s.root.join("einzeln/c/case.db");
    support::demo::build(&other);
    Connection::open(&other)
        .unwrap()
        .execute(
            "UPDATE meta SET value = 'dritte' WHERE key = 'engine_version'",
            [],
        )
        .unwrap();
    let e = g
        .add_exhibit("a1", "x", &other, None, "t")
        .unwrap_err()
        .to_string();
    assert!(e.contains("removed exhibit"), "{e}");
    assert!(g.reserve_exhibits(&[Some("A1".into())]).is_err());
    assert_eq!(g.reserve_exhibits(&[None]).unwrap(), ["A3"]);
    let auto = g.add_exhibit_as(None, "auto", &other, None, "t").unwrap();
    assert_eq!(auto.id, "A4", "A1 retired, A3 reserved");
    // The same case file again under its old identifier: accepted, no longer retired.
    g.add_exhibit("A1", "zurück", &s.a, None, "t").unwrap();
    let g = Fall::open(&f.dir).unwrap();
    assert!(g.retired("A1").is_none() && g.exhibit("A1").is_some());
    // A case without removed exhibits writes no `retired` field.
    let h = fall_with(&s, "fall2", &[("A1", &s.a)]);
    let text = std::fs::read_to_string(h.dir.join("fall.json")).unwrap();
    assert!(!text.contains("retired"), "{text}");
}

#[test]
fn annotations_of_an_exhibit_move_into_the_fall() {
    let s = setup();
    // Tag and comment in the sidecar of the single case file (before it is added to the case).
    let key: String = Connection::open(&s.b)
        .unwrap()
        .query_row(
            "SELECT record_key FROM artifacts ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    {
        let n = flown6_case::notes::Notes::open(
            &flown6_case::store::default_notes(&s.b),
            &flown6_case::file_sha256(&s.b).unwrap(),
        )
        .unwrap();
        let tag = n.create_tag("relevant", "#ff0000", "test").unwrap();
        n.set_tag(&[format!("r:{key}")], tag.id, true, "test")
            .unwrap();
        n.add_note(&format!("r:{key}"), "wichtig", "test").unwrap();
    }
    let f = fall_with(&s, "fall", &[("A1", &s.a), ("A2", &s.b)]);
    f.build_index(&mut |_| {}).unwrap();
    // New key = key of the same record in the index (path under A2/).
    let c = Connection::open(f.index_path()).unwrap();
    let (desc, path, sref): (String, String, String) = Connection::open(&s.b)
        .unwrap()
        .query_row(
            "SELECT a.description_id, s.path, a.source_ref FROM artifacts a JOIN source_files s ON s.id = a.source_file_id WHERE a.record_key = ?1",
            [&key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    let new_key: String = c
        .query_row(
            "SELECT a.record_key FROM artifacts a JOIN source_files s ON s.id = a.source_file_id WHERE a.description_id = ?1 AND s.path = ?2 AND a.source_ref = ?3",
            [&desc, &format!("A2/{path}"), &sref],
            |r| r.get(0),
        )
        .unwrap();
    let n = f.notes().unwrap();
    assert_eq!(n.notes(&format!("r:{new_key}")).unwrap().len(), 1);
    let tagged = n.targets_with_tags(&[n.tags().unwrap()[0].id]).unwrap();
    assert_eq!(tagged, [format!("r:{new_key}")]);
    assert_eq!(n.bound_case().as_deref(), Some(f.binding().as_str()));
}

/// A re-processed exhibit whose records got other keys (ADR 0012 addendum 2026-11-27): the
/// rebuild of the case index moves the annotations of the case's sidecar to the new keys once.
#[test]
fn annotations_follow_a_reprocessed_exhibit() {
    let s = setup();
    let f = fall_with(&s, "fall", &[("A1", &s.a), ("A2", &s.b)]);
    f.build_index(&mut |_| {}).unwrap();
    let (id, old_key, desc, path): (i64, String, String, String) = Connection::open(f.index_path())
        .unwrap()
        .query_row(
            "SELECT a.id, a.record_key, a.description_id, s.path FROM artifacts a JOIN source_files s ON s.id = a.source_file_id \
             WHERE s.path LIKE 'A1/%' AND a.source_ref NOT LIKE 'recovered:%' ORDER BY a.id LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    {
        let n = f.notes().unwrap();
        let tag = n.create_tag("relevant", "#ff0000", "test").unwrap();
        n.set_tag(&[format!("r:{old_key}")], tag.id, true, "test")
            .unwrap();
        n.add_note(&format!("r:{old_key}"), "wichtig", "test")
            .unwrap();
    }
    // Re-processed exhibit A1: the same record now has another reference (as `row:<n>` became
    // `rowid:<n>`), so another key; its content stays.
    let exhibit_path = path.strip_prefix("A1/").unwrap().to_string();
    let c = Connection::open(&s.a).unwrap();
    let exhibit_id: i64 = c
        .query_row(
            "SELECT a.id FROM artifacts a JOIN source_files s ON s.id = a.source_file_id \
             WHERE a.description_id = ?1 AND s.path = ?2 ORDER BY a.id LIMIT 1",
            [&desc, &exhibit_path],
            |r| r.get(0),
        )
        .unwrap();
    c.execute(
        "UPDATE artifacts SET source_ref = 'rowid:777777', record_key = ?2 WHERE id = ?1",
        rusqlite::params![
            exhibit_id,
            flown6_case::record_key(&desc, &exhibit_path, "rowid:777777")
        ],
    )
    .unwrap();
    c.execute(
        "UPDATE meta SET value = 'neu' WHERE key = 'engine_version'",
        [],
    )
    .unwrap();
    drop(c);
    assert!(matches!(f.index_plan(), IndexPlan::Rebuild(_)));
    f.build_index(&mut |_| {}).unwrap();
    let new_key: String = Connection::open(f.index_path())
        .unwrap()
        .query_row(
            "SELECT record_key FROM artifacts WHERE source_ref = 'rowid:777777'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_ne!(new_key, old_key);
    assert_eq!(
        new_key,
        flown6_case::record_key(&desc, &path, "rowid:777777")
    );
    let n = f.notes().unwrap();
    let tagged = n.targets_with_tags(&[n.tags().unwrap()[0].id]).unwrap();
    assert_eq!(tagged, [format!("r:{new_key}")], "record {id}");
    assert_eq!(n.notes(&format!("r:{new_key}")).unwrap()[0].text, "wichtig");
    let moved: i64 = Connection::open(f.notes_path())
        .unwrap()
        .query_row(
            "SELECT count(*) FROM activity WHERE action = 'key.migrate' AND target = ?1",
            [format!("r:{old_key}")],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(moved, 1);
    // A forced rebuild without a changed exhibit moves nothing further.
    f.build_index_opts(
        &mut |_| {},
        &flown6_case::fall::BuildOptions {
            force: true,
            ..Default::default()
        },
    )
    .unwrap();
    let n = f.notes().unwrap();
    assert_eq!(
        n.targets_with_tags(&[n.tags().unwrap()[0].id]).unwrap(),
        [format!("r:{new_key}")]
    );
}

/// A file listing once it is complete: preliminary ones (`pending`, image still being read) are
/// asked for again.
async fn settled(r: &axum::Router, uri: &str) -> Value {
    for _ in 0..200 {
        let v = get(r, uri).await;
        if v["pending"] != true {
            return v;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("{uri} stays pending");
}

async fn get(r: &axum::Router, uri: &str) -> Value {
    let resp = r
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(
        status,
        StatusCode::OK,
        "{uri}: {}",
        String::from_utf8_lossy(&body)
    );
    serde_json::from_slice(&body).unwrap()
}

async fn status(r: &axum::Router, uri: &str) -> StatusCode {
    r.clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap()
        .status()
}

#[tokio::test(flavor = "multi_thread")]
async fn viewer_opens_a_fall_and_filters_by_exhibit() {
    let s = setup();
    // One conversation without thread value: in the case index its key ends in a space.
    for case in [&s.a, &s.b] {
        // Duplicates and files shown once: the folding of the viewer's defaults.
        add_folded(case);
        Connection::open(case)
            .unwrap()
            .execute(
                "UPDATE threads SET thread = '' WHERE id = (SELECT min(id) FROM threads)",
                [],
            )
            .unwrap();
    }
    let f = fall_with(&s, "fall", &[("A1", &s.a), ("A2", &s.b)]);
    // Without an index: the viewer creates it on open.
    assert!(!f.index_path().exists());
    let st = flown6_view::prepare(&flown6_view::ViewOptions::new(f.dir.clone())).unwrap();
    assert!(f.index_path().is_file());
    let r = flown6_view::router(st.clone());
    let meta = get(&r, "/api/meta").await;
    assert_eq!(meta["name"], "Testfall");
    assert_eq!(meta["fall"]["exhibits"].as_array().unwrap().len(), 2);
    assert_eq!(
        meta["notes"]["boundCase"].as_str(),
        Some(f.binding().as_str())
    );
    let sources: Vec<&str> = meta["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["prefix"].as_str().unwrap())
        .collect();
    assert_eq!(sources, ["A1", "A2"]);
    let all = get(&r, "/api/artifacts?limit=500").await;
    let total = all["total"].as_i64().unwrap();
    assert!(total > 0 && total % 2 == 0);
    // Half per exhibit, all rows from its path; count, pages and sort orders
    // match the way via the path (without ID ranges).
    for p in ["A1", "A2"] {
        for sort in [
            "",
            "&sort=ts.asc",
            "&sort=description.asc",
            "&sort=path.desc",
        ] {
            let page = get(&r, &format!("/api/artifacts?limit=500&sources={p}{sort}")).await;
            assert_eq!(page["total"].as_i64().unwrap(), total / 2, "{p}{sort}");
            let rows = page["rows"].as_array().unwrap();
            assert!(!rows.is_empty());
            for row in rows {
                assert!(
                    row["path"].as_str().unwrap().starts_with(&format!("{p}/")),
                    "{p}{sort}: {row}"
                );
            }
        }
        let threads = get(&r, &format!("/api/threads?sources={p}")).await;
        assert_eq!(
            threads["total"].as_i64().unwrap(),
            3,
            "{p}: three conversations per exhibit"
        );
        let per_exhibit: i64 = Connection::open(f.index_path())
            .unwrap()
            .query_row(
                "SELECT count(*) FROM exhibit_stats WHERE prefix = ?1",
                [p],
                |r| r.get(0),
            )
            .unwrap();
        assert!(per_exhibit > 0, "{p}: counters per exhibit");
        // The same navigation counted live (no counters): equal, file kinds included.
        let mut live_opts = flown6_view::ViewOptions::new(f.dir.clone());
        live_opts.live = true;
        let live = flown6_view::router(flown6_view::prepare(&live_opts).unwrap());
        for dd in ["", "&dedupe=1"] {
            let mut a = get(&r, &format!("/api/tree?sources={p}{dd}")).await;
            let b = get(&live, &format!("/api/tree?sources={p}{dd}")).await;
            // The number of hidden duplicates per description is a tooltip of the counters
            // (ADR 0072); the live way does not count it.
            for it in a["items"].as_array_mut().unwrap() {
                it.as_object_mut().unwrap().remove("duplicates");
            }
            assert_eq!(a, b, "{p}{dd}: counters vs live");
        }
        // Histogram and timeline total of one exhibit from the counters per exhibit
        // (`exhibit_stats` times, `exhibit_time_counts`, `event_field_parts`): equal to live.
        let series: i64 = Connection::open(f.index_path())
            .unwrap()
            .query_row(
                "SELECT count(*) FROM exhibit_time_counts WHERE prefix = ?1",
                [p],
                |r| r.get(0),
            )
            .unwrap();
        assert!(series > 0, "{p}: time series per exhibit");
        for dd in ["", "&dedupe=1", "&dedupe=1&fileOnce=1"] {
            for q in [
                format!("/api/artifacts/histogram?sources={p}{dd}"),
                format!("/api/artifacts/histogram?sources={p}{dd}&buckets=7"),
                format!("/api/artifacts/histogram?sources={p}{dd}&group=communication"),
                format!("/api/artifacts/histogram?sources={p}{dd}&trim=1&buckets=40"),
                format!("/api/timeline/events?sources={p}{dd}&limit=5"),
                format!(
                    "/api/timeline/events?sources={p}{dd}&limit=3&offset=4&group=communication"
                ),
                format!("/api/timeline/events?sources={p}{dd}&f.field=e&limit=2"),
                format!("/api/timeline/events?sources={p}{dd}&sort=field.desc&limit=4"),
            ] {
                assert_eq!(
                    get(&r, &q).await,
                    get(&live, &q).await,
                    "{q}: counters vs live"
                );
            }
        }
        // The navigation filtered to one exhibit (from `exhibit_stats`) counts what the list
        // shows, with and without "merge duplicates", and the deleted ones.
        for dd in ["", "&dedupe=1"] {
            let tree = get(&r, &format!("/api/tree?sources={p}{dd}")).await;
            let items = tree["items"].as_array().unwrap();
            assert!(!items.is_empty(), "{p}{dd}: {tree}");
            for it in items {
                let d = it["descriptionId"].as_str().unwrap();
                let list = get(
                    &r,
                    &format!("/api/artifacts?limit=1&sources={p}{dd}&description={d}"),
                )
                .await;
                assert_eq!(it["count"], list["total"], "{p}{dd} {d}");
                let del = get(
                    &r,
                    &format!("/api/artifacts?limit=1&sources={p}{dd}&description={d}&deleted=only"),
                )
                .await;
                assert_eq!(it["deleted"], del["total"], "{p}{dd} {d} deleted");
            }
        }
        // Every conversation opens with as many messages as the list announces, also the
        // one without thread value (`<exhibit> · `, trailing space).
        for t in threads["rows"].as_array().unwrap() {
            let key = t["key"].as_str().unwrap();
            let enc: String = key
                .bytes()
                .map(|b| match b {
                    b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'/' => {
                        (b as char).to_string()
                    }
                    _ => format!("%{b:02X}"),
                })
                .collect();
            let q = format!("/api/thread/messages?key={enc}");
            let m = get(&r, &q).await;
            assert_eq!(m["total"], t["messageCount"], "{key}");
        }
    }
    // Deep pages of the default list via the day counters of the case index: equal to live.
    {
        let mut live_opts = flown6_view::ViewOptions::new(f.dir.clone());
        live_opts.live = true;
        let live = flown6_view::router(flown6_view::prepare(&live_opts).unwrap());
        flown6_view::api::set_day_seek_min_offset(0);
        for l in [
            "",
            "dedupe=1",
            "dedupe=1&fileOnce=1",
            "group=communication&dedupe=1",
        ] {
            for off in [0, 3, total / 2, total - 2, total + 5] {
                let q = format!("/api/artifacts?{l}&limit=7&offset={off}");
                assert_eq!(
                    get(&r, &q).await,
                    get(&live, &q).await,
                    "{q}: day seek vs live"
                );
            }
        }
        flown6_view::api::set_day_seek_min_offset(8192);
    }
    // Both selected = no filter.
    let both = get(&r, "/api/artifacts?limit=1&sources=A1,A2").await;
    assert_eq!(both["total"].as_i64().unwrap(), total);
    // Media from both media stores.
    let media: Vec<String> = Connection::open(f.index_path())
        .unwrap()
        .prepare("SELECT sha256 FROM media WHERE mime LIKE 'image/%'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(!media.is_empty());
    let mut served = 0;
    for sha in &media {
        if status(&r, &format!("/media/{sha}")).await == StatusCode::OK {
            served += 1;
        }
    }
    assert!(served > 0, "media from the stores of the exhibits");
}

/// Number of records in a case file.
fn artifacts_in(db: &Path) -> i64 {
    Connection::open(db)
        .unwrap()
        .query_row("SELECT count(*) FROM artifacts", [], |r| r.get(0))
        .unwrap()
}

/// A damaged exhibit does not block the case index (ADR 0065): beyond rescue → it is
/// missing from the index, noted in `meta.sources`, `fall.errors.jsonl` and the viewer's run
/// problems; partly destroyed → read from a rescue. The other exhibits go in.
#[tokio::test(flavor = "multi_thread")]
async fn damaged_exhibit_is_salvaged_or_skipped() {
    let s = setup();
    let alone = artifacts_in(&s.a);
    let c = s.root.join("einzeln/c/case.db");
    support::demo::build(&c);
    let f = fall_with(&s, "fall", &[("A1", &s.a), ("A2", &s.b), ("A3", &c)]);
    // A2: header destroyed – no SQLite any more, nothing to rescue.
    {
        use std::io::{Seek, SeekFrom, Write};
        let mut h = std::fs::OpenOptions::new().write(true).open(&s.b).unwrap();
        h.seek(SeekFrom::Start(0)).unwrap();
        h.write_all(&[0u8; 100]).unwrap();
    }
    // A3: destroyed pages in the middle of the file (tables, indexes; they only show while
    // copying). The middle of the file without the optional path order, which the writer
    // appends last (`path_ranks`, from its root page on).
    {
        use std::io::{Seek, SeekFrom, Write};
        let (root, page): (i64, i64) = {
            let k = rusqlite::Connection::open(&c).unwrap();
            (
                k.query_row(
                    "SELECT rootpage FROM sqlite_master WHERE name = 'path_ranks'",
                    [],
                    |r| r.get(0),
                )
                .unwrap(),
                k.query_row("PRAGMA page_size", [], |r| r.get(0)).unwrap(),
            )
        };
        let len = ((root - 1) * page) as u64;
        let mut h = std::fs::OpenOptions::new().write(true).open(&c).unwrap();
        h.seek(SeekFrom::Start(len / 2 / 4096 * 4096)).unwrap();
        h.write_all(&vec![0xFFu8; 2 * 4096]).unwrap();
    }
    let mut log = vec![];
    let r = f.build_index(&mut |m| log.push(m.to_string())).unwrap();
    assert_eq!(r.mode, "rebuild");
    assert_eq!(r.skipped, ["A2"], "{r:?}");
    assert!(r.added.contains(&"A1".to_string()), "{r:?}");
    assert!(!r.added.contains(&"A2".to_string()));
    // A3 only shows up while copying: rebuild, then read from the rescue.
    assert_eq!(r.salvaged, ["A3"], "{r:?}");
    assert!(r.added.contains(&"A3".to_string()), "{r:?}");
    assert!(
        log.iter().any(|m| m.contains("rebuilding the case index")),
        "{log:?}"
    );
    assert!(r.warnings.iter().any(|w| w.contains("A2")), "{r:?}");
    let total = artifacts_in(&f.index_path());
    assert!(total >= alone, "{total} < {alone}");
    assert!(total < 3 * alone);
    // No leftovers of the rescue in the case folder.
    assert!(!f.dir.join(".fall-rettung").exists());

    // Note in `meta.sources`: without a range, with a reason.
    let idx = Connection::open(f.index_path()).unwrap();
    let sources: Value = serde_json::from_str(
        &idx.query_row("SELECT value FROM meta WHERE key = 'sources'", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap(),
    )
    .unwrap();
    assert_eq!(sources.as_array().unwrap().len(), 3);
    assert_eq!(sources[1]["prefix"], "A2");
    assert_eq!(sources[1]["artifacts"], 0);
    assert!(sources[1]["artifactIds"].is_null());
    assert!(sources[1]["problem"].as_str().unwrap().contains("damaged"));
    let errors = std::fs::read_to_string(f.dir.join(flown6_case::fall::INDEX_ERRORS)).unwrap();
    assert!(errors.contains("Exhibit A2"), "{errors}");
    drop(idx);

    // A second call does not rebuild (the fingerprint of the broken case file applies).
    assert_eq!(f.index_plan(), IndexPlan::Fresh);

    // The viewer opens the case and reports the missing exhibit (canonical-data-layer Q5).
    let st = flown6_view::prepare(&flown6_view::ViewOptions::new(f.dir.clone())).unwrap();
    let rt = flown6_view::router(st);
    let meta = get(&rt, "/api/meta").await;
    assert!(
        meta["problems"]["import_skipped_count"].as_u64().unwrap() >= 1,
        "{}",
        meta["problems"]
    );
    assert!(meta["problems"]["import_error"].is_string());
    // Filter "Sources" on the missing exhibit: empty, no error.
    let a = get(&rt, "/api/artifacts?sources=A2").await;
    assert_eq!(a["total"], 0, "{a}");
}

/// Fall with images (opened as a folder): `/api/files` must not enumerate all images. The root
/// comes from the case index, an exhibit from its own image when it is opened, a missing image
/// falls back to the case index for its exhibit.
#[tokio::test(flavor = "multi_thread")]
async fn file_view_of_a_fall_enumerates_one_exhibit_at_a_time() {
    let s = setup();
    let img_a = s.root.join("img/a");
    let img_b = s.root.join("img/b.zip");
    std::fs::create_dir_all(img_a.join("data/data/org.example.chat/databases")).unwrap();
    std::fs::write(
        img_a.join("data/data/org.example.chat/databases/chat.db"),
        b"chat",
    )
    .unwrap();
    std::fs::create_dir_all(img_a.join("extra")).unwrap();
    std::fs::write(img_a.join("extra/only-in-image.txt"), b"hallo").unwrap();
    // A container of FLOW: only there `[deleted]/<state>/` is a version, in a folder on disk it is
    // a real name.
    let mut z = zip::ZipWriter::new(std::fs::File::create(&img_b).unwrap());
    for (name, data) in [
        ("readme.txt", "neu"),
        ("[deleted]/vss-1/readme.txt", "alt"),
        (
            "$FLOW/files.csv",
            "path,deleted\nreadme.txt,\n[deleted]/vss-1/readme.txt,vss-1\n",
        ),
    ] {
        z.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        std::io::Write::write_all(&mut z, data.as_bytes()).unwrap();
    }
    z.finish().unwrap();
    let mut f = Fall::create(&s.root.join("fall"), "Testfall", None).unwrap();
    for (id, case, img) in [
        ("A1", &s.a, img_a.clone()),
        ("A2", &s.b, img_b.clone()),
        ("A3", &s.a, s.root.join("img/missing")),
    ] {
        let case = if id == "A3" {
            let c = s.root.join("einzeln/c/case.db");
            support::demo::build(&c);
            c
        } else {
            case.clone()
        };
        f.add_exhibit(id, id, &case, Some(&img), "test").unwrap();
    }
    let st = flown6_view::prepare(&flown6_view::ViewOptions::new(f.dir.clone())).unwrap();
    let r = flown6_view::router(st.clone());
    let warnings = || st.image.as_ref().unwrap().warnings();

    // Root: the exhibits at once (case index still being built), then from the case index; no
    // image opened.
    let first = get(&r, "/api/files").await;
    let root = settled(&r, "/api/files").await;
    assert_eq!(first["dirs"].as_array().unwrap().len(), 3);
    assert_eq!(root["source"], "image");
    assert_eq!(root["imageFiles"], Value::Null);
    let names: Vec<&str> = root["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["A1", "A2", "A3"]);
    // Search outside an exhibit: over the case index.
    assert_eq!(get(&r, "/api/files?q=only-in-image").await["totalFiles"], 0);
    assert!(warnings().is_empty(), "no image opened yet");

    // An exhibit: at once from the case index (`pending`, the image is read in the background),
    // then from its image, paths with the prefix, matched against the case.
    let first = get(&r, "/api/files?dir=A1").await;
    if first["pending"] == true {
        assert_eq!(first["imageFiles"], Value::Null);
        assert_eq!(first["dirs"][0]["name"], "data", "known from the case");
    }
    let a1 = settled(&r, "/api/files?dir=A1").await;
    assert_eq!(
        (&a1["source"], &a1["imageFiles"]),
        (&"image".into(), &2.into())
    );
    let names: Vec<&str> = a1["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["data", "extra"]);
    let db = get(&r, "/api/files?dir=A1/data/data/org.example.chat/databases").await;
    let chat = &db["files"][0];
    assert_eq!(
        chat["path"],
        "A1/data/data/org.example.chat/databases/chat.db"
    );
    assert_eq!(chat["inCase"], true);
    assert!(chat["sha256"].is_string());
    let q = get(&r, "/api/files?dir=A1&q=only-in-image").await;
    assert_eq!(q["totalFiles"], 1);
    assert_eq!(q["files"][0]["path"], "A1/extra/only-in-image.txt");
    assert_eq!(q["files"][0]["inCase"], false);
    let resp = r
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/files/content?path=A1/extra/only-in-image.txt")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(&body[..], b"hallo");
    assert!(
        warnings().is_empty(),
        "the missing image of A3 is not touched"
    );

    // Versions inside an exhibit image.
    let a2 = settled(&r, "/api/files?dir=A2").await;
    let readme = &a2["files"][0];
    assert_eq!(
        (readme["path"].as_str(), readme["versions"].as_u64()),
        (Some("A2/readme.txt"), Some(1))
    );
    let v = get(&r, "/api/files/versions?path=A2/readme.txt").await;
    assert_eq!(v["versions"].as_array().unwrap().len(), 2);

    // Missing image: the exhibit from the case index, the image in the warnings.
    let a3 = settled(&r, "/api/files?dir=A3").await;
    assert_eq!(a3["source"], "case");
    assert!(!a3["dirs"].as_array().unwrap().is_empty());
    assert_eq!(warnings().len(), 1);
}

/// An existing index that no longer matches is never rebuilt silently on opening: for large
/// cases that takes hours (and a viewer of another version would replace a good index).
#[test]
fn viewer_rebuilds_an_existing_index_only_when_asked() {
    let s = setup();
    let f = fall_with(&s, "fall", &[("A1", &s.a), ("A2", &s.b)]);
    f.build_index(&mut |_| {}).unwrap();
    let mut g = Fall::open(&f.dir).unwrap();
    g.remove_exhibit("A2", "test").unwrap();
    let g = Fall::open(&f.dir).unwrap();
    assert!(matches!(g.index_plan(), IndexPlan::Rebuild(_)));
    let before = std::fs::metadata(g.current_index())
        .unwrap()
        .modified()
        .unwrap();

    let mut opts = flown6_view::ViewOptions::new(g.dir.clone());
    let err = match flown6_view::prepare(&opts) {
        Ok(_) => panic!("opened without confirmation"),
        Err(e) => e.to_string(),
    };
    assert!(err.contains("must be rebuilt"), "{err}");
    assert!(!g.dir.join("fall.index.db.partial").exists());
    assert_eq!(
        std::fs::metadata(g.current_index())
            .unwrap()
            .modified()
            .unwrap(),
        before
    );

    opts.rebuild_index = true;
    flown6_view::prepare(&opts).unwrap();
    assert_eq!(Fall::open(&g.dir).unwrap().index_plan(), IndexPlan::Fresh);
}

async fn hub_get(hub: &flown6_view::launcher::HubRef, uri: &str) -> Value {
    let r = flown6_view::hub_router(hub.clone())
        .oneshot(Request::get(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK, "{uri}");
    let b = axum::body::to_bytes(r.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&b).unwrap()
}

/// Waits for the background build of the case index to end; its final state.
async fn build_finished(hub: &flown6_view::launcher::HubRef) -> Value {
    for _ in 0..600 {
        let b = hub_get(hub, "/api/launcher/index-build").await;
        if b["state"] != "running" {
            return b;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("index build did not finish");
}

/// A confirmed rebuild no longer blocks opening: the previous index is shown at once, the new
/// one is built next to it and applies on "Load now" (reopening).
#[tokio::test(flavor = "multi_thread")]
async fn confirmed_rebuild_opens_the_previous_index_and_builds_in_background() {
    let s = setup();
    let f = fall_with(&s, "fall", &[("A1", &s.a), ("A2", &s.b)]);
    f.build_index(&mut |_| {}).unwrap();
    let mut g = Fall::open(&f.dir).unwrap();
    g.remove_exhibit("A2", "test").unwrap();
    let mut opts = flown6_view::ViewOptions::new(f.dir.clone());
    opts.rebuild_index = true;
    opts.config_dir = Some(s.root.join("config"));
    let hub = flown6_view::launcher::Hub::new(opts).unwrap();
    let old = hub.current_state().expect("previous index open at once");
    let b = build_finished(&hub).await;
    assert_eq!(b["state"], "ready", "{b}");
    assert_eq!(b["mode"], "rebuild");
    assert_eq!(b["stale"], true);
    // The open index was not replaced underneath the viewer; the new state waits beside it.
    assert!(f.dir.join(flown6_case::fall::INDEX_NEXT).is_file());
    assert!(std::ptr::eq(
        &*old,
        &*hub.current_state().expect("still the previous state")
    ));
    drop(old);
    assert_eq!(Fall::open(&f.dir).unwrap().index_plan(), IndexPlan::Fresh);
}

/// Without any index the viewer starts at once and opens the case when the index is ready.
#[tokio::test(flavor = "multi_thread")]
async fn missing_index_is_built_in_background_and_then_opened() {
    let s = setup();
    let f = fall_with(&s, "fall", &[("A1", &s.a)]);
    let mut opts = flown6_view::ViewOptions::new(f.dir.clone());
    opts.config_dir = Some(s.root.join("config"));
    let hub = flown6_view::launcher::Hub::new(opts).unwrap();
    let st = hub_get(&hub, "/api/launcher/status").await;
    assert!(
        st["open"].is_null() || st["indexBuild"]["state"] == "ready",
        "{st}"
    );
    let b = build_finished(&hub).await;
    assert_eq!(b["state"], "ready", "{b}");
    assert_eq!(b["mode"], "create");
    assert_eq!(b["stale"], false);
    assert!(hub.current_state().is_some(), "opened after the build");
}

// ------------------------------------------------------------------ Several writers at once

/// Number of distinct exhibit prefixes and of records in an index.
fn prefixes_and_records(db: &Path) -> (Vec<String>, i64) {
    let c = Connection::open(db).unwrap();
    let p: Vec<String> = c
        .prepare(
            "SELECT DISTINCT substr(path, 1, instr(path, '/') - 1) FROM source_files ORDER BY 1",
        )
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    (p, artifacts_in(db))
}

/// Two processes that opened the case before either added something: both exhibits stay in
/// `fall.json` (read, change and write under the lock of `fall.json`).
#[test]
fn concurrent_adds_keep_every_exhibit() {
    let s = setup();
    let dir = s.root.join("parallel");
    Fall::create(&dir, "Testfall", None).unwrap();
    let mut one = Fall::open(&dir).unwrap();
    let mut two = Fall::open(&dir).unwrap();
    one.add_exhibit("A1", "eins", &s.a, None, "test").unwrap();
    two.add_exhibit("A2", "zwei", &s.b, None, "test").unwrap();
    let ids: Vec<String> = Fall::open(&dir)
        .unwrap()
        .manifest
        .exhibits
        .iter()
        .map(|e| e.id.clone())
        .collect();
    assert_eq!(ids, ["A1", "A2"]);
    // The identifier is checked against the state on disk, not against the stale one.
    let mut three = Fall::open(&dir).unwrap();
    three.manifest.exhibits.clear();
    assert!(
        three
            .add_exhibit("A1", "doppelt", &s.b, None, "test")
            .is_err()
    );
}

/// Several runs that each add an exhibit and update the index at the same time: every exhibit
/// ends up in the index exactly once, the index is up to date and complete.
#[test]
fn concurrent_builds_do_not_destroy_each_other() {
    let s = setup();
    let dir = s.root.join("gleichzeitig");
    Fall::create(&dir, "Testfall", None).unwrap();
    let per_case = artifacts_in(&s.a);
    let cases: Vec<PathBuf> = (1..=4)
        .map(|n| {
            let p = s.root.join(format!("einzeln/p{n}/case.db"));
            support::demo::build(&p);
            p
        })
        .collect();
    std::thread::scope(|sc| {
        for (n, case) in cases.iter().enumerate() {
            let dir = dir.clone();
            sc.spawn(move || {
                let mut f = Fall::open(&dir).unwrap();
                f.add_exhibit(&format!("A{}", n + 1), "x", case, None, "test")
                    .unwrap();
                f.build_index(&mut |_| {}).unwrap();
            });
        }
    });
    let f = Fall::open(&dir).unwrap();
    assert_eq!(f.index_plan(), IndexPlan::Fresh);
    let (p, n) = prefixes_and_records(&f.index_path());
    assert_eq!(p, ["A1", "A2", "A3", "A4"]);
    assert_eq!(n, 4 * per_case);
    assert!(!dir.join(flown6_case::fall::APPENDING).exists());
    assert!(!dir.join("fall.index.db.partial").exists());
}

/// A case opened before another process added and indexed an exhibit: its build does not
/// rebuild the index without that exhibit (it builds on `fall.json` as it is on disk).
#[test]
fn stale_case_does_not_drop_a_newer_exhibit() {
    let s = setup();
    let old = fall_with(&s, "veraltet", &[("A1", &s.a)]);
    old.build_index(&mut |_| {}).unwrap();
    let mut newer = Fall::open(&old.dir).unwrap();
    newer.add_exhibit("A2", "zwei", &s.b, None, "test").unwrap();
    newer.build_index(&mut |_| {}).unwrap();
    // `old` still knows only A1.
    assert_eq!(old.manifest.exhibits.len(), 1);
    let r = old.build_index(&mut |_| {}).unwrap();
    assert_eq!(r.mode, "fresh");
    assert_eq!(prefixes_and_records(&old.index_path()).0, ["A1", "A2"]);
}

/// Appending in place and appending to a copy (a reader has the index open) give the same
/// index as `flowN6 merge`; an interrupted in-place append leads to a rebuild.
#[test]
fn append_in_place_or_beside_a_reader() {
    let s = setup();
    let merged = s.root.join("merge/case.db");
    flown6_case::merge::merge(
        &[
            flown6_case::merge::Source {
                name: "A1".into(),
                case: s.a.clone(),
            },
            flown6_case::merge::Source {
                name: "A2".into(),
                case: s.b.clone(),
            },
        ],
        &merged,
        &mut |_| {},
    )
    .unwrap();

    // A reader holds the index: the build appends to a copy, the reader's file stays as it was.
    let mut f = fall_with(&s, "leser", &[("A1", &s.a)]);
    f.build_index(&mut |_| {}).unwrap();
    let reader = f.index_reader(false).unwrap();
    let before = std::fs::read(f.index_path()).unwrap();
    f.add_exhibit("A2", "Gerät A2", &s.b, None, "test").unwrap();
    let mut steps = vec![];
    let r = f.build_index(&mut |m| steps.push(m.to_string())).unwrap();
    assert_eq!(r.mode, "append");
    assert!(
        steps.iter().any(|m| m == "Taking over the case index …"),
        "{steps:?}"
    );
    drop(reader);
    assert_ne!(std::fs::read(f.current_index()).unwrap(), before);
    assert_same(&merged, &f.current_index());

    // Nobody reads: appended in place, without copying the index.
    let mut g = fall_with(&s, "direkt", &[("A1", &s.a)]);
    g.build_index(&mut |_| {}).unwrap();
    g.add_exhibit("A2", "Gerät A2", &s.b, None, "test").unwrap();
    let mut steps = vec![];
    let r = g.build_index(&mut |m| steps.push(m.to_string())).unwrap();
    assert_eq!(r.mode, "append");
    assert!(
        !steps.iter().any(|m| m == "Taking over the case index …"),
        "{steps:?}"
    );
    assert_same(&merged, &g.index_path());
    assert!(!g.dir.join(flown6_case::fall::APPENDING).exists());

    // Interrupted append (marker left behind, no build running): rebuilt.
    std::fs::write(g.dir.join(flown6_case::fall::APPENDING), "1").unwrap();
    assert!(matches!(g.index_plan(), IndexPlan::Rebuild(_)));
    assert_eq!(g.build_index(&mut |_| {}).unwrap().mode, "rebuild");
    assert!(!g.dir.join(flown6_case::fall::APPENDING).exists());
    assert_eq!(g.index_plan(), IndexPlan::Fresh);
    assert_same(&merged, &g.index_path());
}

/// Exhibit folders for a batch: reserved all at once, given identifiers checked, the others
/// numbered on; nothing reserved if one is taken.
#[test]
fn reserve_exhibits_for_a_batch() {
    let s = setup();
    let mut f = fall_with(&s, "stapel", &[("A1", &s.a)]);
    let ids = f
        .reserve_exhibits(&[None, Some("Handy".into()), None])
        .unwrap();
    assert_eq!(ids, ["A2", "Handy", "A3"]);
    for id in &ids {
        assert!(f.exhibit_dir(id).is_dir());
    }
    // Taken (folder reserved) or given twice: nothing is reserved.
    assert!(
        f.reserve_exhibits(&[Some("A9".into()), Some("A2".into())])
            .is_err()
    );
    assert!(!f.exhibit_dir("A9").exists());
    assert!(
        f.reserve_exhibits(&[Some("X".into()), Some("x".into())])
            .is_err()
    );
    assert!(!f.exhibit_dir("X").exists());
    // A given identifier that a later free one would take is skipped there.
    assert_eq!(
        f.reserve_exhibits(&[None, Some("A4".into())]).unwrap(),
        ["A5", "A4"]
    );
}

async fn post_status(r: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let resp = r
        .clone()
        .oneshot(Request::post(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

/// "Verify exhibits" in FLOW Explore: every exhibit's case file against `case.sha256` of its run
/// report; a difference becomes a case problem and the check is in the activity log.
#[tokio::test(flavor = "multi_thread")]
async fn verify_exhibits_against_their_run_reports() {
    let s = setup();
    let f = fall_with(&s, "fall", &[("A1", &s.a), ("A2", &s.b)]);
    f.build_index(&mut |_| {}).unwrap();
    for (e, right) in [("A1", true), ("A2", false)] {
        let case = f.case_path(f.exhibit(e).unwrap());
        let sha = if right {
            flown6_case::file_sha256(&case).unwrap()
        } else {
            "0".repeat(64)
        };
        std::fs::write(
            flown6_case::store::default_run_report(&case),
            serde_json::json!({ "case": { "path": case.display().to_string(), "sha256": sha } })
                .to_string(),
        )
        .unwrap();
    }
    let r = flown6_view::router(
        flown6_view::prepare(&flown6_view::ViewOptions::new(f.dir.clone())).unwrap(),
    );
    let v = get(&r, "/api/verify").await;
    assert_eq!(v["available"]["exhibits"], true, "{v}");
    let (st, job) = post_status(&r, "/api/verify/exhibits").await;
    assert_eq!(st, StatusCode::OK, "{job}");
    let job = loop {
        let v = get(&r, "/api/verify").await;
        if v["jobs"]["exhibits"]["state"] != "running" {
            break v["jobs"]["exhibits"].clone();
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    };
    assert_eq!(job["state"], "done", "{job}");
    let items = job["result"]["items"].as_array().unwrap();
    assert_eq!(items[0]["status"], "ok", "{job}");
    assert_eq!(items[1]["status"], "mismatch", "{job}");
    assert_eq!(
        job["result"]["differing"],
        serde_json::json!(["A2"]),
        "{job}"
    );
    // A case problem now names the exhibit.
    let meta = get(&r, "/api/meta").await;
    let problems = meta["caseHealth"]["problems"].as_array().unwrap();
    assert!(
        problems.iter().any(|p| p
            .as_str()
            .unwrap()
            .starts_with("Exhibit A2: the case file does not match")),
        "{meta}"
    );
    let log = get(&r, "/api/activity?limit=10").await;
    let result = log["activity"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["action"] == "verify.result")
        .cloned()
        .unwrap();
    assert!(
        result["detail"]
            .as_str()
            .unwrap()
            .contains("2 exhibits, 1 match their run report; 1 differ or are missing (A2)"),
        "{result}"
    );
}

/// A case folder on read-only media whose index would have to be updated opens with the index it
/// has and a notice, instead of failing.
#[cfg(unix)]
#[test]
fn read_only_case_folder_opens_its_existing_index() {
    use std::os::unix::fs::PermissionsExt;
    let s = setup();
    let f = fall_with(&s, "fall", &[("A1", &s.a)]);
    f.build_index(&mut |_| {}).unwrap();
    let mut g = Fall::open(&f.dir).unwrap();
    g.add_exhibit("A2", "Gerät A2", &s.b, None, "test").unwrap();
    let g = Fall::open(&f.dir).unwrap();
    assert!(!matches!(g.index_plan(), IndexPlan::Fresh));
    let before = std::fs::read(g.current_index()).unwrap();
    let set = |mode: u32| {
        std::fs::set_permissions(&g.dir, std::fs::Permissions::from_mode(mode)).unwrap()
    };
    set(0o555);
    if g.writable() {
        // Running as root: permissions do not stop writing; nothing to test here.
        set(0o755);
        return;
    }
    let opened = flown6_view::prepare(&flown6_view::ViewOptions::new(g.dir.clone()));
    set(0o755);
    let st = opened.unwrap();
    let h = st.health();
    assert!(
        h.notes
            .iter()
            .any(|n| n.starts_with("The case folder is read-only")),
        "{h:?}"
    );
    // The index was not touched.
    assert_eq!(std::fs::read(g.current_index()).unwrap(), before);
}

async fn hub_post(
    hub: &flown6_view::launcher::HubRef,
    uri: &str,
    body: Value,
) -> (StatusCode, Value) {
    let r = flown6_view::hub_router(hub.clone())
        .oneshot(
            Request::post(uri)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let s = r.status();
    let b = axum::body::to_bytes(r.into_body(), usize::MAX)
        .await
        .unwrap();
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

/// Waits for an index update of the case list to end; its final state.
async fn fall_job_finished(hub: &flown6_view::launcher::HubRef, id: u64) -> Value {
    for _ in 0..600 {
        let j = hub_get(hub, &format!("/api/launcher/fall/jobs/{id}")).await;
        if j["state"] != "running" {
            return j;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("index update {id} did not finish");
}

/// FLOW's case list (ADR 0075): adding and removing change `fall.json` in the request, errors of
/// the change come back at once, the index is updated in the background and reported as a job
/// (also in the case list as `indexJob`).
#[tokio::test(flavor = "multi_thread")]
async fn case_list_updates_the_index_in_the_background() {
    let s = setup();
    let f = fall_with(&s, "fall", &[("A1", &s.a)]);
    f.build_index(&mut |_| {}).unwrap();
    let hub = flown6_view::launcher::Hub::new(flown6_view::ViewOptions {
        app: flown6_view::App::Flow,
        config_dir: Some(s.root.join("config")),
        defaults_file: Some(s.root.join("app/flown6-defaults.json")),
        ..Default::default()
    })
    .unwrap();
    let dir = f.dir.display().to_string();

    // Not a case file: refused in the request, nothing started.
    let junk = s.root.join("junk.db");
    std::fs::write(&junk, b"not a case").unwrap();
    let (st, v) = hub_post(
        &hub,
        "/api/launcher/fall/add",
        serde_json::json!({ "fall": dir, "case": junk.display().to_string() }),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");

    let (st, v) = hub_post(
        &hub,
        "/api/launcher/fall/add",
        serde_json::json!({ "fall": dir, "case": s.b.display().to_string(), "id": "A2" }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["exhibit"]["id"], "A2");
    assert_eq!(
        (v["job"]["op"].as_str(), v["job"]["mode"].as_str()),
        (Some("add"), Some("append")),
        "{v}"
    );
    // The exhibit belongs to the case at once, whatever the index does.
    assert_eq!(Fall::open(&f.dir).unwrap().manifest.exhibits.len(), 2);
    let j = fall_job_finished(&hub, v["job"]["id"].as_u64().unwrap()).await;
    assert_eq!(j["state"], "ready", "{j}");
    assert_eq!(j["report"]["mode"], "append", "{j}");
    assert_eq!(j["report"]["added"], serde_json::json!(["A2"]));
    assert_eq!(Fall::open(&f.dir).unwrap().index_plan(), IndexPlan::Fresh);

    let (st, v) = hub_post(
        &hub,
        "/api/launcher/fall/remove",
        serde_json::json!({ "fall": dir, "id": "A1" }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let id = v["job"]["id"].as_u64().unwrap();
    let j = fall_job_finished(&hub, id).await;
    assert_eq!(
        (j["op"].as_str(), j["state"].as_str()),
        (Some("remove"), Some("ready")),
        "{j}"
    );
    assert_eq!(j["report"]["mode"], "rebuild", "{j}");
    assert_eq!(Fall::open(&f.dir).unwrap().index_plan(), IndexPlan::Fresh);

    // "Update the index" with nothing to do; the list of jobs keeps the finished ones.
    let (st, v) = hub_post(
        &hub,
        "/api/launcher/fall/index",
        serde_json::json!({ "fall": dir }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let j = fall_job_finished(&hub, v["job"]["id"].as_u64().unwrap()).await;
    assert_eq!(
        (j["mode"].as_str(), j["state"].as_str()),
        (Some("fresh"), Some("ready")),
        "{j}"
    );
    let jobs = hub_get(&hub, "/api/launcher/fall/jobs").await;
    assert!(
        jobs["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == id),
        "{jobs}"
    );
}

// ------------------------------------------------------------------ Fall index details

/// Writes a run report next to `case` that records `sha` as the case file's SHA-256.
fn run_report(case: &Path, sha: &str) {
    std::fs::write(
        flown6_case::store::default_run_report(case),
        serde_json::json!({ "case": { "path": case.display().to_string(), "sha256": sha } })
            .to_string(),
    )
    .unwrap();
}

/// An exhibit whose case file no longer matches its run report is taken into the case index with
/// a warning, recorded in `meta.sources` and `fall.errors.jsonl`, and shown as a case problem on
/// every opening (not only after "Verify exhibits").
#[test]
fn changed_exhibit_is_reported_when_taken_into_the_index() {
    let s = setup();
    run_report(&s.a, &flown6_case::file_sha256(&s.a).unwrap());
    run_report(&s.b, &"0".repeat(64));
    let f = fall_with(&s, "fall", &[("A1", &s.a), ("A2", &s.b)]);
    let r = f.build_index(&mut |_| {}).unwrap();
    assert!(
        r.warnings
            .iter()
            .any(|w| w.starts_with("Exhibit A2: the case file does not match its run report")),
        "{:?}",
        r.warnings
    );
    assert!(
        !r.warnings.iter().any(|w| w.starts_with("Exhibit A1")),
        "{:?}",
        r.warnings
    );
    let errors = std::fs::read_to_string(f.dir.join(flown6_case::fall::INDEX_ERRORS)).unwrap();
    assert!(errors.contains("\"integrity\""), "{errors}");
    for _ in 0..2 {
        let st = flown6_view::prepare(&flown6_view::ViewOptions::new(f.dir.clone())).unwrap();
        let h = st.health();
        assert_eq!(
            h.problems
                .iter()
                .filter(|p| p.starts_with("Exhibit A2: the case file does not match"))
                .count(),
            1,
            "{h:?}"
        );
    }
}

/// The result of "Verify exhibits" stays after reopening (kept in the sidecar), as long as the
/// case file is unchanged since the check.
#[tokio::test(flavor = "multi_thread")]
async fn verify_exhibits_result_survives_reopening() {
    let s = setup();
    let f = fall_with(&s, "fall", &[("A1", &s.a)]);
    f.build_index(&mut |_| {}).unwrap();
    // The run report changes after the index was built; the index recorded no expected hash,
    // so only the check of the viewer finds the difference.
    let open = || flown6_view::prepare(&flown6_view::ViewOptions::new(f.dir.clone())).unwrap();
    let st = open();
    run_report(&s.a, &"0".repeat(64));
    let verified = |st: &flown6_view::AppRef| {
        st.verify
            .problems()
            .iter()
            .any(|p| p.starts_with("Exhibit A1: the case file does not match"))
    };
    let r = flown6_view::router(st.clone());
    let (code, _) = post_status(&r, "/api/verify/exhibits").await;
    assert_eq!(code, StatusCode::OK);
    loop {
        let v = get(&r, "/api/verify").await;
        if v["jobs"]["exhibits"]["state"] != "running" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(verified(&st));
    drop(r);
    drop(st);
    let st = open();
    assert!(verified(&st), "kept after reopening");
    drop(st);
    // The case file changed since the check: the old finding no longer applies.
    let t = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
    std::fs::File::options()
        .write(true)
        .open(&s.a)
        .unwrap()
        .set_modified(t)
        .unwrap();
    let st = open();
    assert!(!verified(&st));
}

/// `--rebuild` (forced rebuild) writes beside the index; cancelled, the previous index stays
/// complete and usable. Without cancelling it rebuilds.
#[test]
fn forced_rebuild_keeps_the_index_until_it_is_done() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    let s = setup();
    let f = fall_with(&s, "fall", &[("A1", &s.a), ("A2", &s.b)]);
    f.build_index(&mut |_| {}).unwrap();
    let before = std::fs::read(f.index_path()).unwrap();
    let opts = flown6_case::fall::BuildOptions {
        force: true,
        cancel: Some(Arc::new(AtomicBool::new(true))),
        ..Default::default()
    };
    let r = f.build_index_opts(&mut |_| {}, &opts);
    assert!(
        matches!(r, Err(flown6_case::CaseError::Cancelled)),
        "{:?}",
        r.map(|r| r.mode)
    );
    assert_eq!(std::fs::read(f.index_path()).unwrap(), before);
    assert!(!f.dir.join("fall.index.db.partial").exists());
    assert_eq!(f.index_plan(), IndexPlan::Fresh);
    let opts = flown6_case::fall::BuildOptions {
        force: true,
        ..Default::default()
    };
    let r = f.build_index_opts(&mut |_| {}, &opts).unwrap();
    assert_eq!(r.mode, "rebuild");
    assert_eq!(f.index_plan(), IndexPlan::Fresh);
}

/// A cancelled in-place append leaves the marker: the index counts as interrupted, opening does not
/// show it as a previous state, does not ask and rebuilds it.
#[test]
fn cancelled_append_leaves_the_index_to_be_rebuilt() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let s = setup();
    let mut f = fall_with(&s, "fall", &[("A1", &s.a)]);
    f.build_index(&mut |_| {}).unwrap();
    f.add_exhibit("A2", "Gerät A2", &s.b, None, "test").unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let opts = flown6_case::fall::BuildOptions {
        cancel: Some(cancel.clone()),
        ..Default::default()
    };
    let r = f.build_index_opts(
        &mut |m| {
            if m.starts_with("Exhibit A2") {
                cancel.store(true, Ordering::Relaxed);
            }
        },
        &opts,
    );
    assert!(matches!(r, Err(flown6_case::CaseError::Cancelled)));
    assert!(f.dir.join(flown6_case::fall::APPENDING).exists());
    assert!(f.append_interrupted());
    assert_eq!(f.rebuild_needs_confirmation(), None);
    let mut opts = flown6_view::ViewOptions::new(f.dir.clone());
    opts.config_dir = Some(s.root.join("config"));
    match flown6_view::index_build::prepare(&opts).unwrap() {
        flown6_view::index_build::Opening::Background { stale, mode, .. } => {
            assert!(stale.is_none());
            assert_eq!(mode, "create");
        }
        flown6_view::index_build::Opening::Now => panic!("must be rebuilt in the background"),
    }
    assert_eq!(f.build_index(&mut |_| {}).unwrap().mode, "rebuild");
    assert_eq!(f.index_plan(), IndexPlan::Fresh);
}

/// Inspecting a case does not swap a ready next state over the index a viewer has open; opening
/// (or a build) does.
#[test]
fn inspection_does_not_swap_the_index() {
    let s = setup();
    let f = fall_with(&s, "fall", &[("A1", &s.a)]);
    f.build_index(&mut |_| {}).unwrap();
    let next = f.dir.join(flown6_case::fall::INDEX_NEXT);
    std::fs::copy(f.index_path(), &next).unwrap();
    for side in flown6_case::search::all() {
        let p = flown6_case::search::path(&f.index_path(), side);
        if p.is_file() {
            std::fs::copy(&p, flown6_case::search::path(&next, side)).unwrap();
        }
    }
    assert_eq!(f.current_index(), next);
    let _ = f.index_plan();
    assert!(next.is_file(), "inspecting changed nothing");
    assert_eq!(f.take_next_index(), f.index_path());
    assert!(!next.exists());
}

/// FLOW Explore notices when another program removes an exhibit while the case is open, and
/// refuses new annotations until it is reloaded.
#[tokio::test(flavor = "multi_thread")]
async fn viewer_notices_a_case_changed_by_another_program() {
    let s = setup();
    let f = fall_with(&s, "fall", &[("A1", &s.a), ("A2", &s.b)]);
    f.build_index(&mut |_| {}).unwrap();
    let r = flown6_view::router(
        flown6_view::prepare(&flown6_view::ViewOptions::new(f.dir.clone())).unwrap(),
    );
    let v = get(&r, "/api/case-changed").await;
    assert!(v["changed"].is_null(), "{v}");
    let mut other = Fall::open(&f.dir).unwrap();
    other.remove_exhibit("A2", "test").unwrap();
    other.build_index(&mut |_| {}).unwrap();
    // The check is cached for two seconds.
    tokio::time::sleep(std::time::Duration::from_millis(2100)).await;
    let v = get(&r, "/api/case-changed").await;
    assert_eq!(v["changed"], "exhibits were added or removed", "{v}");
    let resp = r
        .clone()
        .oneshot(
            Request::post("/api/tags")
                .header("content-type", "application/json")
                .body(Body::from(r##"{"name":"x","color":"#ff0000"}"##))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CONFLICT);
}

/// A case folder whose sidecar cannot be written shows the annotations already in it.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn read_only_sidecar_still_shows_existing_annotations() {
    use std::os::unix::fs::PermissionsExt;
    let s = setup();
    let f = fall_with(&s, "fall", &[("A1", &s.a)]);
    f.build_index(&mut |_| {}).unwrap();
    f.notes()
        .unwrap()
        .create_tag("Beweis", "#ff0000", "test")
        .unwrap();
    let set = |p: &Path, mode: u32| {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap()
    };
    set(&f.notes_path(), 0o444);
    set(&f.dir, 0o555);
    if f.writable() {
        // Running as root: permissions do not stop writing; nothing to test here.
        set(&f.dir, 0o755);
        set(&f.notes_path(), 0o644);
        return;
    }
    let opened = flown6_view::prepare(&flown6_view::ViewOptions::new(f.dir.clone()));
    let st = match opened {
        Ok(st) => st,
        Err(e) => {
            set(&f.dir, 0o755);
            set(&f.notes_path(), 0o644);
            panic!("{e}");
        }
    };
    let r = flown6_view::router(st);
    let tags = get(&r, "/api/tags").await;
    let activity = get(&r, "/api/activity?limit=10").await;
    set(&f.dir, 0o755);
    set(&f.notes_path(), 0o644);
    assert!(
        tags["tags"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "Beweis"),
        "{tags}"
    );
    assert!(
        !activity["activity"].as_array().unwrap().is_empty(),
        "{activity}"
    );
}

/// Several processes adding an exhibit without an identifier at the same time: each gets its own.
#[test]
fn concurrent_adds_without_id_get_their_own_identifiers() {
    let s = setup();
    let dir = s.root.join("ohne-id");
    Fall::create(&dir, "Testfall", None).unwrap();
    let cases: Vec<PathBuf> = (1..=4)
        .map(|n| {
            let p = s.root.join(format!("einzeln/q{n}/case.db"));
            support::demo::build(&p);
            p
        })
        .collect();
    std::thread::scope(|sc| {
        for case in &cases {
            let dir = dir.clone();
            sc.spawn(move || {
                let mut f = Fall::open(&dir).unwrap();
                f.add_exhibit_as(None, "x", case, None, "test").unwrap();
            });
        }
    });
    let mut ids: Vec<String> = Fall::open(&dir)
        .unwrap()
        .manifest
        .exhibits
        .iter()
        .map(|e| e.id.clone())
        .collect();
    ids.sort();
    assert_eq!(ids, ["A1", "A2", "A3", "A4"]);
}

/// A copy of an exhibit's case file added again is reported (its records are in the case twice);
/// a new case is not created in a folder that holds something else.
#[test]
fn duplicate_exhibit_content_is_reported() {
    let s = setup();
    let copy = s.root.join("kopie/case.db");
    std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
    std::fs::copy(&s.a, &copy).unwrap();
    let f = fall_with(&s, "fall", &[("A1", &s.a), ("A2", &copy)]);
    let r = f.build_index(&mut |_| {}).unwrap();
    assert!(
        r.warnings
            .iter()
            .any(|w| w.starts_with("Exhibit A2: its case file is identical to that of exhibit A1")),
        "{:?}",
        r.warnings
    );
    let st = flown6_view::prepare(&flown6_view::ViewOptions::new(f.dir.clone())).unwrap();
    assert!(
        st.health()
            .notes
            .iter()
            .any(|n| n.starts_with("Exhibit A2: its case file is identical")),
        "{:?}",
        st.health()
    );
    assert!(flown6_case::fall::check_new_case_dir(copy.parent().unwrap()).is_err());
    assert!(flown6_case::fall::check_new_case_dir(&s.root.join("neu")).is_ok());
    assert!(flown6_case::fall::check_new_case_dir(&f.dir).is_ok());
}

/// Appending past the point where the content index is wanted writes it from all exhibits' case
/// files in parallel, without a pass over the finished index afterwards; it is complete and finds
/// what the record data has.
#[test]
fn append_that_switches_the_content_index_on_needs_no_completion_pass() {
    let s = setup();
    let mut f = fall_with(&s, "inhalt", &[("A1", &s.a)]);
    f.build_index(&mut |_| {}).unwrap();
    f.set_content_index(Some(true)).unwrap();
    f.add_exhibit("A2", "Gerät A2", &s.b, None, "test").unwrap();
    let mut steps = vec![];
    let r = f.build_index(&mut |m| steps.push(m.to_string())).unwrap();
    assert_eq!(r.mode, "append");
    assert!(
        steps
            .iter()
            .any(|m| m == "Full-text index, content index …"),
        "{steps:?}"
    );
    assert!(!steps.iter().any(|m| m == "Content index …"), "{steps:?}");
    let c = Connection::open(f.index_path()).unwrap();
    let (upto, max) = flown6_case::derived::content_index_state(&c)
        .unwrap()
        .unwrap();
    assert!(max > 0 && upto == max);
    flown6_case::search::attach(&c, &f.index_path());
    let n = |sql: &str| -> i64 { c.query_row(sql, [], |r| r.get(0)).unwrap() };
    let candidates = flown6_case::search::content_match_sql(&c)
        .replace('?', "'nor AND ord AND rdt AND dto AND tor'");
    let all = n("SELECT count(*) FROM artifacts WHERE data LIKE '%Nordtor%'");
    assert!(all > 0);
    assert_eq!(
        n(&format!(
            "SELECT count(*) FROM artifacts WHERE id IN ({candidates}) AND data LIKE '%Nordtor%'"
        )),
        all,
    );
}

/// A read-only case folder is opened as it is: neither FLOW nor FLOW Explore asks for a rebuild
/// that would fail.
#[cfg(unix)]
#[test]
fn read_only_case_folder_needs_no_confirmation() {
    use std::os::unix::fs::PermissionsExt;
    let s = setup();
    let f = fall_with(&s, "fall", &[("A1", &s.a), ("A2", &s.b)]);
    f.build_index(&mut |_| {}).unwrap();
    let mut g = Fall::open(&f.dir).unwrap();
    g.remove_exhibit("A2", "test").unwrap();
    assert!(g.rebuild_needs_confirmation().is_some());
    let set = |mode: u32| {
        std::fs::set_permissions(&f.dir, std::fs::Permissions::from_mode(mode)).unwrap()
    };
    set(0o555);
    if g.writable() {
        set(0o755);
        return;
    }
    let none = g.rebuild_needs_confirmation();
    let opened = flown6_view::index_build::prepare(&flown6_view::ViewOptions::new(f.dir.clone()));
    set(0o755);
    assert_eq!(none, None);
    assert!(matches!(
        opened.unwrap(),
        flown6_view::index_build::Opening::Now
    ));
}

/// "Verify media" stays opt-in, but a damaged copy it found is kept in the sidecar
/// (`verify.media`) and still counts after reopening, as long as the file is unchanged
/// (casefall-15).
#[tokio::test(flavor = "multi_thread")]
async fn verify_media_result_survives_reopening() {
    let dir = tempfile::tempdir().unwrap();
    let case = dir.path().join("c/case.db");
    let demo = support::demo::build(&case);
    let bad = demo.stored_media[0].clone();
    let file = flown6_case::store::media_path(&demo.store, &bad).unwrap();
    std::fs::write(&file, b"overwritten").unwrap();
    let open = || flown6_view::prepare(&flown6_view::ViewOptions::new(case.clone())).unwrap();
    let st = open();
    assert!(!st.verify.media_damaged(&bad), "not checked on delivery");
    let r = flown6_view::router(st.clone());
    let (code, _) = post_status(&r, "/api/verify/media").await;
    assert_eq!(code, StatusCode::OK);
    loop {
        let v = get(&r, "/api/verify").await;
        if v["jobs"]["media"]["state"] != "running" {
            assert_eq!(v["jobs"]["media"]["result"]["damagedCount"], 1, "{v}");
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(st.verify.media_damaged(&bad));
    let problem = |st: &flown6_view::AppRef| {
        st.verify
            .problems()
            .iter()
            .any(|p| p.starts_with("Verify media: damaged copies in the media store: 1 "))
    };
    assert!(problem(&st));
    drop(r);
    drop(st);
    let st = open();
    assert!(st.verify.media_damaged(&bad), "kept after reopening");
    assert!(!st.verify.media_damaged(&demo.stored_media[1]));
    assert!(problem(&st));
    drop(st);
    // The copy was replaced since the check: the finding no longer applies.
    let t = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(t)
        .unwrap();
    let st = open();
    assert!(!st.verify.media_damaged(&bad));
    assert!(!problem(&st));
}

/// Folding of German spellings (`fall.json` `ftsFold`, tokenizer `flown6_fold`): switched on in
/// FLOW's case settings, the index update rebuilds the full text with it; FLOW Explore then
/// finds "Mühle" with "Muehle", reports `ftsFold` for the highlighting, and the case list
/// shows the setting.
#[tokio::test(flavor = "multi_thread")]
async fn case_settings_switch_full_text_folding() {
    let s = setup();
    let f = fall_with(&s, "fall", &[("A1", &s.a), ("A2", &s.b)]);
    f.build_index(&mut |_| {}).unwrap();
    let total = |v: &Value| v["total"].as_i64().unwrap();

    // Before: the transliteration finds nothing, the highlighting does not fold.
    let st = flown6_view::prepare(&flown6_view::ViewOptions::new(f.dir.clone())).unwrap();
    let r = flown6_view::router(st);
    assert_eq!(get(&r, "/api/meta").await["ftsFold"], false);
    let umlaut = total(&get(&r, "/api/artifacts?limit=1&q=M%C3%BChle").await);
    assert!(umlaut > 0);
    assert_eq!(total(&get(&r, "/api/artifacts?limit=1&q=Muehle").await), 0);
    drop(r);

    let hub = flown6_view::launcher::Hub::new(flown6_view::ViewOptions {
        app: flown6_view::App::Flow,
        config_dir: Some(s.root.join("config")),
        defaults_file: Some(s.root.join("app/flown6-defaults.json")),
        ..Default::default()
    })
    .unwrap();
    let dir = f.dir.display().to_string();
    let (st, v) = hub_post(
        &hub,
        "/api/launcher/fall/fts-fold",
        serde_json::json!({ "fall": dir, "on": true }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["ftsFold"], true);
    let j = fall_job_finished(&hub, v["job"]["id"].as_u64().unwrap()).await;
    assert_eq!(j["state"], "ready", "{j}");
    assert_eq!(j["report"]["mode"], "rebuild", "{j}");
    let g = Fall::open(&f.dir).unwrap();
    assert!(g.fts_fold_wanted());
    assert_eq!(g.index_plan(), IndexPlan::Fresh);
    let info =
        flown6_view::fall_api::fall_json(&flown6_view::flow::CaseCache::default(), &f.dir).unwrap();
    assert_eq!(info["ftsFold"], true, "{info}");

    // After: every spelling finds the same records, the meta tells the UI.
    let st = flown6_view::prepare(&flown6_view::ViewOptions::new(f.dir.clone())).unwrap();
    let r = flown6_view::router(st);
    assert_eq!(get(&r, "/api/meta").await["ftsFold"], true);
    for q in ["M%C3%BChle", "Muehle", "muehle", "M%C3%BCh"] {
        assert_eq!(
            total(&get(&r, &format!("/api/artifacts?limit=1&q={q}")).await),
            umlaut,
            "{q}"
        );
    }
    assert!(total(&get(&r, "/api/artifacts?limit=1&q=F%C3%A4hre").await) > 0);
    assert_eq!(
        total(&get(&r, "/api/artifacts?limit=1&q=Faehre").await),
        total(&get(&r, "/api/artifacts?limit=1&q=F%C3%A4hre").await)
    );
}

/// Content filter on a case index whose content index is in several files: the candidates of
/// each file are looked up at the same time and checked in sections; the hits equal the live
/// filter (`LIKE` over every record).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn content_filter_over_parts_matches_live() {
    let s = setup();
    let mut f = fall_with(&s, "inhalt-teile", &[("A1", &s.a), ("A2", &s.b)]);
    f.set_content_index(Some(true)).unwrap();
    f.build_index(&mut |_| {}).unwrap();
    assert!(f.complete_index(&mut |_| {}).is_ok());
    {
        let c = Connection::open(f.index_path()).unwrap();
        assert!(
            flown6_case::derived::content_index_state(&c)
                .unwrap()
                .is_some()
        );
        flown6_case::search::attach(&c, &f.index_path());
        let parts = flown6_case::search::content_parts();
        let each = flown6_case::search::content_match_parts(&c);
        assert_eq!(
            each.len(),
            if parts > 1 { parts } else { 0 },
            "one lookup per file"
        );
    }
    let r = flown6_view::router(
        flown6_view::prepare(&flown6_view::ViewOptions::new(f.dir.clone())).unwrap(),
    );
    let mut live_opts = flown6_view::ViewOptions::new(f.dir.clone());
    live_opts.live = true;
    let live = flown6_view::router(flown6_view::prepare(&live_opts).unwrap());
    let mut hits = 0;
    for split in [4096, 1] {
        flown6_query::content_hits::set_split_min_candidates(split);
        for v in ["Nordtor", "nordtor", "Bahnhof", "Treffen", "zzzqqq", "e"] {
            for extra in ["", "&dedupe=1", "&sources=A2"] {
                let q = format!("/api/artifacts?f.summary={v}{extra}&limit=500");
                let a = get(&r, &q).await;
                assert_eq!(a, get(&live, &q).await, "{q}: content index vs live");
                hits += a["total"].as_i64().unwrap_or(0);
            }
        }
    }
    flown6_query::content_hits::set_split_min_candidates(4096);
    assert!(hits > 0, "the values must find something");
}

/// A case index written before the time counters per exhibit: appending an exhibit adds them
/// for the new one; the older exhibit has none and is counted live. Both answer like live.
#[tokio::test]
async fn exhibit_time_counters_added_to_an_older_index() {
    let s = setup();
    let mut f = fall_with(&s, "alt", &[("A1", &s.a)]);
    f.build_index(&mut |_| {}).unwrap();
    {
        let c = Connection::open(f.index_path()).unwrap();
        c.execute_batch(
            "DROP TABLE exhibit_time_counts; \
             ALTER TABLE exhibit_stats DROP COLUMN timed; \
             ALTER TABLE exhibit_stats DROP COLUMN min_ts; \
             ALTER TABLE exhibit_stats DROP COLUMN max_ts;",
        )
        .unwrap();
    }
    f.add_exhibit("A2", "Gerät A2", &s.b, None, "test").unwrap();
    assert_eq!(f.build_index(&mut |_| {}).unwrap().mode, "append");
    {
        let c = Connection::open(f.index_path()).unwrap();
        let timed = |p: &str| -> (i64, i64) {
            c.query_row(
                "SELECT count(*), count(timed) FROM exhibit_stats WHERE prefix = ?1",
                [p],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
        };
        let (n1, t1) = timed("A1");
        let (n2, t2) = timed("A2");
        assert!(n1 > 0 && t1 == 0, "the older exhibit has no times");
        assert!(n2 > 0 && t2 == n2, "the appended one has them");
    }
    let r = flown6_view::router(
        flown6_view::prepare(&flown6_view::ViewOptions::new(f.dir.clone())).unwrap(),
    );
    let mut live_opts = flown6_view::ViewOptions::new(f.dir.clone());
    live_opts.live = true;
    let live = flown6_view::router(flown6_view::prepare(&live_opts).unwrap());
    for p in ["A1", "A2", "A1,A2"] {
        for dd in ["", "&dedupe=1", "&dedupe=1&fileOnce=1"] {
            for q in [
                format!("/api/artifacts/histogram?sources={p}{dd}"),
                format!("/api/artifacts/histogram?sources={p}{dd}&buckets=9"),
                format!("/api/timeline/events?sources={p}{dd}&limit=3"),
            ] {
                assert_eq!(
                    get(&r, &q).await,
                    get(&live, &q).await,
                    "{q}: counters vs live"
                );
            }
        }
    }
}
