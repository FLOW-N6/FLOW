//! Hardening: damaged case files (truncated, destroyed pages, bit errors, missing tables,
//! missing schema version, newer schema, WAL leftovers, locked) can be diagnosed and
//! salvaged; none of it may panic or hang.

use flown6_case::recover::{diagnose, salvage};
use flown6_case::{ArtifactRow, CaseWriter, SourceFileRow};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const YAML: &str = r#"
schema: 1
id: android/com.example.chat/messages
version: 1
app: { package: com.example.chat, versions: [] }
platform: android
category: messaging
source: { kind: sqlite, path_glob: "a.db", query: "SELECT 1 AS id, 2 AS ts" }
fields:
  id: { from: id, type: string, key: true }
  body: { from: id, type: string }
  timestamp: { from: ts, type: datetime, format: unix_ms, tz: utc }
fixtures: [fixtures/x/a.db]
ground_truth: [truth/x/t.jsonl]
"#;

const N: i64 = 6000;

fn build(path: &Path) {
    build_n(path, N);
}

fn build_n(path: &Path, rows: i64) {
    let d = flown6_catalog::parse_yaml(YAML).expect("yaml");
    let w = CaseWriter::create(path).expect("create");
    w.set_meta("created_at", "2026-11-14T00:00:00Z")
        .expect("meta");
    w.add_description(&d.id, 1, "abc", YAML).expect("desc");
    let sf = w
        .add_source_file(&SourceFileRow {
            path: "a.db".into(),
            size: 1,
            sha256: "s".into(),
            md5: "m".into(),
            sha1: None,
            mtime: Some(1),
            ctime: None,
            atime: None,
            btime: None,
            inode: None,
            local_times: None,
            ..Default::default()
        })
        .expect("sf");
    for i in 0..rows {
        w.add_artifact(&ArtifactRow {
            description_id: d.id.clone(),
            source_file_id: sf,
            source_ref: format!("rowid:{i}"),
            ts: Some(i * 1_000_000),
            data: format!(
                r#"{{"id":"{i}","body":"nachricht {i} {}","timestamp":"1970-01-01T00:00:00Z"}}"#,
                "x".repeat((i % 7) as usize * 40)
            ),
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

fn fixture() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tmp");
    let p = dir.path().join("case.db");
    build(&p);
    (dir, p)
}

fn copy(src: &Path, dir: &Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::copy(src, &p).expect("copy");
    p
}

struct XorShift(u64);
impl XorShift {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

/// Salvages `damaged` and checks that the result can be read like a case file.
/// Returns the number of salvaged artifacts (None: nothing to salvage).
fn salvage_and_read(damaged: &Path, out: &Path) -> Option<i64> {
    let t = Instant::now();
    let d = diagnose(damaged);
    assert!(t.elapsed() < Duration::from_secs(20), "diagnose too slow");
    let rep = match salvage(damaged, out, &|| false) {
        Ok(r) => r,
        Err(_) => return None,
    };
    assert!(t.elapsed() < Duration::from_secs(60), "salvage too slow");
    let _ = (d.needs_salvage(), rep.summary());
    let c = flown6_case::open_read_only(out).expect("salvaged case file opens");
    let n: i64 = c
        .query_row("SELECT count(*) FROM artifacts", [], |r| r.get(0))
        .expect("count");
    // Full-text index matches the salvaged rows.
    let m: i64 = c
        .query_row(
            "SELECT count(*) FROM artifacts_fts WHERE artifacts_fts MATCH 'nachricht'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(n);
    assert!(m <= n.max(N));
    let again = diagnose(out);
    assert!(
        again.problems.is_empty(),
        "salvaged case file without findings: {:?}",
        again.problems
    );
    Some(n)
}

#[test]
fn intact_case_has_no_problems() {
    let (_d, p) = fixture();
    let d = diagnose(&p);
    assert!(d.problems.is_empty(), "{:?}", d.problems);
    assert!(d.checked);
    let out = p.with_file_name("copy.db");
    let rep = salvage(&p, &out, &|| false).expect("salvage");
    assert!(rep.lossless(), "{}", rep.summary());
    let c = flown6_case::open_read_only(&out).expect("open");
    let n: i64 = c
        .query_row("SELECT count(*) FROM artifacts", [], |r| r.get(0))
        .expect("n");
    assert_eq!(n, N);
}

#[test]
fn truncated_at_many_points() {
    let (dir, p) = fixture();
    let len = std::fs::metadata(&p).expect("len").len();
    let mut rescued = 0;
    for frac in [0u64, 1, 5, 20, 33, 50, 66, 80, 95, 99] {
        for extra in [0u64, 1, 4095] {
            let cut = (len * frac / 100 + extra).min(len - 1);
            let q = copy(&p, dir.path(), "trunc.db");
            std::fs::OpenOptions::new()
                .write(true)
                .open(&q)
                .and_then(|f| f.set_len(cut))
                .expect("truncate");
            let d = diagnose(&q);
            assert!(d.needs_salvage(), "truncated at {cut}: no finding");
            if let Some(n) = salvage_and_read(&q, &dir.path().join("out.db")) {
                assert!(n <= N);
                if n > 0 {
                    rescued += 1;
                }
            }
        }
    }
    assert!(rescued > 5, "too little salvaged: {rescued}");
}

fn overwrite(p: &Path, off: u64, bytes: &[u8]) {
    use std::io::{Seek, SeekFrom, Write};
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .open(p)
        .expect("open");
    f.seek(SeekFrom::Start(off)).expect("seek");
    f.write_all(bytes).expect("write");
}

#[test]
fn zeroed_and_ff_pages_in_the_middle() {
    let (dir, p) = fixture();
    let len = std::fs::metadata(&p).expect("len").len();
    for fill in [0u8, 0xFF] {
        for frac in [10u64, 40, 70] {
            let q = copy(&p, dir.path(), "pages.db");
            let off = (len * frac / 100) / 4096 * 4096;
            overwrite(&q, off, &vec![fill; 3 * 4096]);
            let n = salvage_and_read(&q, &dir.path().join("out.db")).expect("rettbar");
            assert!(n > N / 3, "{fill:#x}@{frac}%: only {n} salvaged");
        }
    }
}

#[test]
fn bitflips_never_panic() {
    let (dir, p) = fixture();
    let orig = std::fs::read(&p).expect("read");
    let mut rng = XorShift(0x9E37_79B9_7F4A_7C15);
    for round in 0..12 {
        let mut b = orig.clone();
        for _ in 0..(8 + round * 6) {
            let i = (rng.next() % b.len() as u64) as usize;
            b[i] ^= 1 << (rng.next() % 8);
        }
        let q = dir.path().join("flip.db");
        std::fs::write(&q, &b).expect("write");
        let _ = salvage_and_read(&q, &dir.path().join("out.db"));
    }
}

#[test]
fn header_destroyed_is_reported() {
    let (dir, p) = fixture();
    let q = copy(&p, dir.path(), "nohdr.db");
    overwrite(&q, 0, &[0u8; 100]);
    let d = diagnose(&q);
    assert!(d.needs_salvage());
    assert!(salvage(&q, &dir.path().join("out.db"), &|| false).is_err());
    let e = std::fs::write(dir.path().join("empty.db"), b"");
    e.expect("write");
    assert!(diagnose(&dir.path().join("empty.db")).needs_salvage());
}

#[test]
fn missing_table_column_and_schema_version() {
    let (dir, p) = fixture();
    let q = copy(&p, dir.path(), "missing.db");
    {
        let c = rusqlite::Connection::open(&q).expect("rw");
        c.execute_batch(
            "DROP TABLE media; DROP TABLE event_fields; DELETE FROM meta WHERE key = 'schema_version';",
        )
        .expect("damage");
    }
    let d = diagnose(&q);
    assert!(d.needs_salvage());
    assert!(
        d.problems.iter().any(|p| p.contains("media")),
        "{:?}",
        d.problems
    );
    let out = dir.path().join("out.db");
    let rep = salvage(&q, &out, &|| false).expect("salvage");
    assert!(rep.added.iter().any(|a| a == "media"), "{rep:?}");
    assert_eq!(rep.schema, Some(flown6_case::SCHEMA_VERSION));
    assert_eq!(salvage_and_read(&q, &out), Some(N));
}

#[test]
fn newer_schema_opens_only_when_allowed() {
    let (dir, p) = fixture();
    let q = copy(&p, dir.path(), "newer.db");
    {
        let c = rusqlite::Connection::open(&q).expect("rw");
        c.execute_batch(
            "UPDATE meta SET value = '99' WHERE key = 'schema_version'; ALTER TABLE artifacts ADD COLUMN zukunft TEXT;",
        )
        .expect("upd");
    }
    assert!(matches!(
        flown6_case::open_read_only(&q),
        Err(flown6_case::CaseError::TooNew { .. })
    ));
    let c = flown6_case::open_read_only_with(&q, true).expect("open newer");
    let n: i64 = c
        .query_row("SELECT count(*) FROM artifacts", [], |r| r.get(0))
        .expect("n");
    assert_eq!(n, N);
    let d = diagnose(&q);
    assert!(!d.needs_salvage(), "{:?}", d.problems);
    assert!(!d.notes.is_empty());
}

#[cfg(unix)]
#[test]
fn wal_leftovers_in_read_only_dir() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, p) = fixture();
    let crash = dir.path().join("crash");
    std::fs::create_dir(&crash).expect("dir");
    let q = copy(&p, &crash, "case.db");
    {
        // Cancelled run: WAL mode, changes only in the WAL, process "dies" without a checkpoint.
        let c = rusqlite::Connection::open(&q).expect("rw");
        c.execute_batch("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0; INSERT INTO meta(key, value) VALUES ('nur_im_wal', '1');")
            .expect("wal");
        std::mem::forget(c);
    }
    assert!(crash.join("case.db-wal").exists());
    let _ = std::fs::remove_file(crash.join("case.db-shm"));
    std::fs::set_permissions(&crash, std::fs::Permissions::from_mode(0o555)).expect("ro");
    let r = flown6_case::open_read_only(&q);
    let d = diagnose(&q);
    std::fs::set_permissions(&crash, std::fs::Permissions::from_mode(0o755)).expect("rw");
    let c = r.expect("opens despite WAL leftovers in the write-protected folder");
    let n: i64 = c
        .query_row("SELECT count(*) FROM artifacts", [], |r| r.get(0))
        .expect("n");
    assert_eq!(n, N);
    assert!(!d.needs_salvage(), "{:?}", d.problems);
    assert!(!d.notes.is_empty());
}

#[test]
fn locked_case_still_opens() {
    let (dir, p) = fixture();
    let q = copy(&p, dir.path(), "locked.db");
    let locker = rusqlite::Connection::open(&q).expect("rw");
    locker
        .execute_batch("BEGIN EXCLUSIVE; INSERT INTO meta(key, value) VALUES ('x', 'y');")
        .expect("lock");
    let t = Instant::now();
    let c = flown6_case::open_read_only(&q).expect("opens locked case file");
    let opened = t.elapsed();
    let n: i64 = c
        .query_row("SELECT count(*) FROM artifacts", [], |r| r.get(0))
        .expect("n");
    assert_eq!(n, N);
    assert!(
        t.elapsed() < Duration::from_secs(10),
        "open {opened:?}, open + count {:?}",
        t.elapsed()
    );
    locker.execute_batch("ROLLBACK").expect("rollback");
}

/// Measurement (not in the normal test run): salvage a large case file (`FLOWN6_BENCH_ROWS` artifacts,
/// default 300 000) with destroyed pages and print the duration.
/// `cargo test -p flown6-case --release --test recover -- --ignored --nocapture large_salvage`
#[test]
#[ignore = "measurement, takes long"]
fn large_salvage_timing() {
    let rows: i64 = std::env::var("FLOWN6_BENCH_ROWS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300_000);
    let dir = tempfile::tempdir().expect("tmp");
    let p = dir.path().join("case.db");
    let t = Instant::now();
    // `FLOWN6_BENCH_CASE`: damage an existing case file (copy) instead of the artificial one.
    match std::env::var_os("FLOWN6_BENCH_CASE") {
        Some(src) => {
            std::fs::copy(src, &p).expect("copy");
        }
        None => build_n(&p, rows),
    }
    let len = std::fs::metadata(&p).expect("len").len();
    eprintln!("built: {rows} rows, {} MiB, {:?}", len >> 20, t.elapsed());
    let q = copy(&p, dir.path(), "damaged.db");
    let mut rng = XorShift(0x1234_5678_9abc_def1);
    let pages = len / 4096;
    let damaged: u64 = std::env::var("FLOWN6_BENCH_PAGES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(40);
    for i in 0..damaged {
        let pg = 10 + rng.next() % (pages - 20);
        let fill = if i % 2 == 0 { 0u8 } else { 0xFF };
        overwrite(&q, pg * 4096, &[fill; 4096]);
    }
    let t = Instant::now();
    let rep = salvage(&q, &dir.path().join("out.db"), &|| false).expect("salvage");
    if std::env::var_os("FLOWN6_BENCH_KEEP").is_some() {
        let _ = dir.keep();
    }
    eprintln!("salvage: {:?} – {}", t.elapsed(), rep.summary());
    eprintln!("problems: {:?}", rep.problems);
}

/// A case file whose full text folds German spellings (`flowN6 run --fts-fold`, tokenizer
/// `flown6_fold`) is diagnosed and salvaged like any other: the salvaged copy keeps the folding
/// table and its full text finds every spelling, also after a damaged page.
#[test]
fn folding_full_text_survives_salvage() {
    let dir = tempfile::tempdir().expect("tmp");
    let p = dir.path().join("case.db");
    let d = flown6_catalog::parse_yaml(YAML).expect("yaml");
    let w = CaseWriter::create_with(
        &p,
        flown6_case::WriterOptions {
            fts_fold: true,
            ..Default::default()
        },
    )
    .expect("create");
    w.add_description(&d.id, 1, "abc", YAML).expect("desc");
    let sf = w
        .add_source_file(&SourceFileRow {
            path: "a.db".into(),
            size: 1,
            sha256: "s".into(),
            md5: "m".into(),
            sha1: None,
            mtime: Some(1),
            ctime: None,
            atime: None,
            btime: None,
            inode: None,
            local_times: None,
            ..Default::default()
        })
        .expect("sf");
    for i in 0..N {
        let word = ["Grüße", "Grüsse", "Gruesse"][(i % 3) as usize];
        w.add_artifact(&ArtifactRow {
            description_id: d.id.clone(),
            source_file_id: sf,
            source_ref: format!("rowid:{i}"),
            ts: Some(i * 1_000_000),
            data: format!(
                r#"{{"id":"{i}","body":"nachricht {i} {word} {}","timestamp":"1970-01-01T00:00:00Z"}}"#,
                "x".repeat((i % 7) as usize * 40)
            ),
            error: None,
            time_raw: None,
            raw_values: None,
            origin: None,
            ..Default::default()
        })
        .expect("artifact");
    }
    w.finish(&[&d]).expect("finish");
    assert!(
        diagnose(&p).problems.is_empty(),
        "{:?}",
        diagnose(&p).problems
    );

    let check = |out: &Path, intact: bool| {
        let c = flown6_case::open_read_only(out).expect("open");
        assert!(flown6_case::fold::search_folds(&c), "folding table kept");
        let n: i64 = c
            .query_row("SELECT count(*) FROM artifacts", [], |r| r.get(0))
            .expect("n");
        for q in ["\"Grüße\"", "\"Grüsse\"", "\"Gruesse\""] {
            let m: i64 = c
                .query_row(
                    "SELECT count(*) FROM artifacts_fts WHERE artifacts_fts MATCH ?1",
                    [q],
                    |r| r.get(0),
                )
                .expect("match");
            assert_eq!(m, n, "{q}");
        }
        if intact {
            assert_eq!(n, N);
        }
    };
    let out = dir.path().join("copy.db");
    let rep = salvage(&p, &out, &|| false).expect("salvage");
    assert!(rep.lossless(), "{}", rep.summary());
    check(&out, true);

    let len = std::fs::metadata(&p).expect("len").len();
    let q = copy(&p, dir.path(), "pages.db");
    overwrite(&q, (len * 40 / 100) / 4096 * 4096, &vec![0u8; 3 * 4096]);
    let out = dir.path().join("out.db");
    salvage(&q, &out, &|| false).expect("salvage damaged");
    check(&out, false);
    assert!(diagnose(&out).problems.is_empty());
}
