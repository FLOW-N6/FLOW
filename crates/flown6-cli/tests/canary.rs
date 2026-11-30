//! Canary test (ADR 0090 §6.4, ADR 0091 phase 1): marker strings in paths, file names and
//! contents of an image must never reach the diagnostic log, whatever happens in the run:
//! normal end, broken files, a panic, a crash with restart, a failing command.
//!
//! A leak found later is a gap in this test: add the position where the marker got through.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// The marker. Also its fragments are searched for (`7f3a`), so a truncated or re-encoded path
/// is found as well.
const CANARY: &str = "CANARY-7f3a";
const FRAGMENTS: &[&str] = &["CANARY", "7f3a"];

const EXAMPLE_ID: &str = "android/com.example.chat/messages";

fn repo() -> PathBuf {
    flown6_case::store::canonical_path(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("mkdir");
    for e in std::fs::read_dir(from).expect("ls") {
        let e = e.expect("entry");
        let t = to.join(e.file_name());
        if e.file_type().expect("type").is_dir() {
            copy_dir(&e.path(), &t);
        } else {
            std::fs::copy(e.path(), &t).expect("copy");
        }
    }
}

/// The example image with the marker in the folder name, in a file name (a broken database the
/// description's glob matches), and in contents (sender, body, chat subject).
fn canary_image(root: &Path) -> PathBuf {
    let img = root.join(format!("{CANARY}-image"));
    copy_dir(
        &repo().join("catalog/fixtures/com.example.chat/14.3.2"),
        &img,
    );
    let db_dir = img.join("data/data/com.example.chat/databases");
    let c = rusqlite::Connection::open(db_dir.join("msgstore.db")).expect("open");
    c.execute_batch(&format!(
        "INSERT INTO chats(id, subject) VALUES (990, '{CANARY}-subject');
         INSERT INTO messages(id, chat_id, ts, sender_jid, body)
         VALUES (990, 990, 1792505052000, '{CANARY}@chat.example.org', '{CANARY}-body');"
    ))
    .expect("insert");
    drop(c);
    std::fs::write(
        db_dir.join(format!("msgstore-{CANARY}.db")),
        format!("not a database {CANARY}"),
    )
    .expect("broken db");
    img
}

struct Env {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    config: PathBuf,
    image: PathBuf,
}

fn env() -> Env {
    let tmp = tempfile::tempdir().expect("tmp");
    let root = tmp.path().to_path_buf();
    let config = root.join("config");
    let image = canary_image(&root);
    Env {
        _tmp: tmp,
        root,
        config,
        image,
    }
}

fn flown6(e: &Env, args: &[&str], extra: &[(&str, &str)]) -> Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_flowN6"));
    c.args(args)
        .current_dir(repo())
        .env_remove("FLOWN6_CATALOG")
        .env_remove("FLOWN6_NO_ISOLATION")
        .env("FLOWN6_CONFIG_DIR", &e.config)
        .stdin(Stdio::null());
    for (k, v) in extra {
        c.env(k, v);
    }
    c.output().expect("spawn flowN6")
}

fn run(e: &Env, case: &str, extra: &[(&str, &str)]) -> Output {
    let out = e.root.join(format!("{CANARY}-{case}")).join("case.db");
    let img = e.image.to_string_lossy().into_owned();
    let out = out.to_string_lossy().into_owned();
    flown6(
        e,
        &[
            "run",
            "--image",
            &img,
            "--catalog",
            "catalog",
            "--only",
            EXAMPLE_ID,
            "--out",
            &out,
        ],
        extra,
    )
}

/// Every file below the log folder (diagnostic log, crash journals).
fn log_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(log_files(&p));
        } else {
            out.push(p);
        }
    }
    out
}

fn assert_no_canary(e: &Env) -> String {
    let files = log_files(&e.config.join("logs"));
    assert!(!files.is_empty(), "no diagnostic log written");
    let mut all = String::new();
    for f in &files {
        let text = String::from_utf8_lossy(&std::fs::read(f).expect("read log")).into_owned();
        for frag in FRAGMENTS {
            if let Some(i) = text.find(frag) {
                let line = text[..i].rsplit('\n').next().unwrap_or("").len();
                let start = i - line;
                let end = text[i..].find('\n').map_or(text.len(), |n| i + n);
                panic!(
                    "marker {frag:?} leaked into {}:\n{}",
                    f.display(),
                    &text[start..end]
                );
            }
        }
        all.push_str(&text);
    }
    all
}

#[test]
fn canary_never_reaches_the_diagnostic_log() {
    let e = env();

    // Normal run over the image with a broken file.
    let o = run(&e, "plain", &[]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );

    // A panic in the artifact.
    let fault = format!("panic:{EXAMPLE_ID}");
    let _ = run(&e, "panic", &[("FLOWN6_GUARD_TEST_FAULT", &fault)]);

    // A crash of the worker: restart without the artifact.
    let fault = format!("abort:{EXAMPLE_ID}");
    let _ = run(&e, "abort", &[("FLOWN6_GUARD_TEST_FAULT", &fault)]);

    // A failing command: the image does not exist (I/O error with the marker in the path).
    let missing = e.root.join(format!("{CANARY}-missing")).join("x.E01");
    let missing = missing.to_string_lossy().into_owned();
    let o = flown6(&e, &["inspect", "--image", &missing], &[]);
    assert_ne!(o.status.code(), Some(0));

    let log = assert_no_canary(&e);

    // The diagnostic report built from these logs (what a user would post) has no marker either,
    // and it has the events.
    let o = flown6(&e, &["--json", "diagnose"], &[]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let report = String::from_utf8_lossy(&o.stdout).into_owned();
    for frag in FRAGMENTS {
        assert!(
            !report.contains(frag),
            "marker {frag:?} in the diagnostic report: {report}"
        );
    }
    assert!(report.contains("guard.crash"), "{report}");
    // Not vacuous: the log has the events of these runs.
    assert!(log.contains("\"cli.command_start\""), "{log}");
    assert!(log.contains("\"cli.command_failed\""), "{log}");
    // The panic and the crash are recorded, with location and description id only.
    assert!(log.contains("\"log.panic\""), "{log}");
    assert!(log.contains("\"guard.crash\""), "{log}");
    assert!(log.contains("\"guard.skipped\""), "{log}");
}
