//! Measurement (not in the normal test run): writing case files and building, appending to and
//! completing a case index with many records, with time and peak memory per step.
//!
//! `cargo test -p flown6-case --release --test fall_scale -- --ignored --nocapture`
//!
//! `FLOWN6_BENCH_ROWS` records per exhibit (default 300 000), `FLOWN6_BENCH_EXHIBITS` exhibits
//! in the first build (default 4; one more is appended afterwards). Two records per source file,
//! as in the large real case (26.7 M records, 12.5 M source files). Peak memory is the
//! process's `VmHWM` (Linux), reset before every step.

use flown6_case::fall::Fall;
use flown6_case::{ArtifactRow, CaseWriter, SourceFileRow};
use std::path::Path;
use std::time::Instant;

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
  read: { from: ts, type: datetime, format: unix_ms, tz: utc }
fixtures: [fixtures/x/a.db]
ground_truth: [truth/x/t.jsonl]
"#;

fn env(name: &str, default: i64) -> i64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// Peak resident memory since the last reset, MiB (0 where `/proc` is missing).
fn peak_mib() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmHWM:"))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|v| v.parse::<u64>().ok())
        })
        .map_or(0, |kib| kib >> 10)
}

fn reset_peak() {
    let _ = std::fs::write("/proc/self/clear_refs", "5");
}

fn step<T>(name: &str, f: impl FnOnce() -> T) -> T {
    reset_peak();
    let t = Instant::now();
    let r = f();
    eprintln!(
        "{name}: {:.1} s, peak {} MiB",
        t.elapsed().as_secs_f64(),
        peak_mib()
    );
    r
}

fn write_case(path: &Path, rows: i64, seed: i64) {
    let d = flown6_catalog::parse_yaml(YAML).expect("yaml");
    let w = CaseWriter::create(path).expect("create");
    w.set_meta("created_at", "2026-11-25T00:00:00Z")
        .expect("meta");
    w.add_description(&d.id, 1, "abc", YAML).expect("desc");
    let mut sf = 0;
    for i in 0..rows {
        if i % 2 == 0 {
            sf = w
                .add_source_file(&SourceFileRow {
                    path: format!(
                        "data/user/{}/dir{:05}/f{seed}_{i:09}.db",
                        i % 13,
                        (i * 7919) % 50_000
                    ),
                    size: 1,
                    sha256: format!("{:064x}", i ^ seed),
                    md5: String::new(),
                    sha1: None,
                    mtime: Some(i),
                    ctime: None,
                    atime: None,
                    btime: None,
                    inode: None,
                    local_times: None,
                    ..Default::default()
                })
                .expect("sf");
        }
        // Times spread over years, not in ID order (like several apps in one image).
        let ms = 1_500_000_000_000 + ((i * 2_654_435_761 + seed) % 300_000_000_000);
        w.add_artifact(&ArtifactRow {
            description_id: d.id.clone(),
            source_file_id: sf,
            source_ref: format!("rowid:{i}"),
            ts: Some(ms * 1_000_000),
            data: format!(
                r#"{{"id":"{seed}-{i}","body":"message {i} from {seed} {}","timestamp":"{ms}","read":"2020-01-01T00:00:{:02}Z"}}"#,
                "lorem ipsum ".repeat((i % 9) as usize),
                i % 60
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

#[test]
#[ignore = "measurement, takes long and writes gigabytes"]
fn fall_index_scale() {
    let rows = env("FLOWN6_BENCH_ROWS", 300_000);
    let exhibits = env("FLOWN6_BENCH_EXHIBITS", 4);
    let dir = match std::env::var_os("FLOWN6_BENCH_DIR") {
        Some(d) => tempfile::tempdir_in(d).expect("tmp"),
        None => tempfile::tempdir().expect("tmp"),
    };
    let cases: Vec<_> = (0..=exhibits)
        .map(|k| dir.path().join(format!("c{k}/case.db")))
        .collect();
    for (k, c) in cases.iter().enumerate() {
        let seed = i64::try_from(k).unwrap_or(0) + 1;
        step(&format!("case file {k} ({rows} records)"), || {
            write_case(c, rows, seed)
        });
    }
    let fdir = dir.path().join("fall");
    let mut f = Fall::create(&fdir, "scale", None).expect("fall");
    for (k, c) in cases.iter().take(cases.len() - 1).enumerate() {
        f.add_exhibit(&format!("A{}", k + 1), "", c, None, "t")
            .expect("add");
    }
    let r = step(&format!("case index, {exhibits} exhibits"), || {
        f.build_index(&mut |m| eprintln!("  {m}")).expect("build")
    });
    eprintln!("  {} records, mode {}", r.artifacts, r.mode);
    f.add_exhibit(
        &format!("A{}", exhibits + 1),
        "",
        cases.last().expect("case"),
        None,
        "t",
    )
    .expect("add");
    let r = step("append one exhibit in place", || {
        f.build_index(&mut |m| eprintln!("  {m}")).expect("append")
    });
    eprintln!("  {} records, mode {}", r.artifacts, r.mode);
    let len = std::fs::metadata(f.index_path()).map_or(0, |m| m.len());
    eprintln!("index {} MiB", len >> 20);
    if std::env::var_os("FLOWN6_BENCH_KEEP").is_some() {
        let _ = dir.keep();
    }
}
