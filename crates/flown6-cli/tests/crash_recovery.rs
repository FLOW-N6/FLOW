//! Hardening (ADR 0065): `flowN6 run` runs as a supervised child process. A crash, a hang
//! or a memory overrun in an artifact does not end the run: it restarts without this
//! artifact, runs to completion and reports it in `errors.jsonl`.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

const EXAMPLE_IMAGE: &str = "catalog/fixtures/com.example.chat/14.3.2";
const EXAMPLE_ID: &str = "android/com.example.chat/messages";

fn run_with_fault(fault: Option<&str>, out: &Path, extra: &[(&str, &str)]) -> Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_flowN6"));
    c.args([
        "run",
        "--image",
        EXAMPLE_IMAGE,
        "--catalog",
        "catalog",
        "--only",
        EXAMPLE_ID,
    ])
    .arg("--out")
    .arg(out)
    .current_dir(repo())
    .env_remove("FLOWN6_CATALOG")
    .env_remove("FLOWN6_NO_ISOLATION")
    .env("FLOWN6_CONFIG_DIR", env!("CARGO_TARGET_TMPDIR"))
    .stdin(Stdio::null());
    if let Some(f) = fault {
        c.env("FLOWN6_GUARD_TEST_FAULT", f);
    }
    for (k, v) in extra {
        c.env(k, v);
    }
    c.output().expect("spawn flowN6")
}

fn errors_of(out: &Path) -> Vec<serde_json::Value> {
    let p = out.with_file_name("errors.jsonl");
    std::fs::read_to_string(&p)
        .unwrap_or_else(|e| panic!("{}: {e}", p.display()))
        .lines()
        .map(|l| serde_json::from_str(l).expect("JSON line"))
        .collect()
}

fn check_recovered(fault: &str, kind: &str, extra: &[(&str, &str)]) {
    let tmp = tempfile::tempdir().expect("tmp");
    let out = tmp.path().join("fall/case.db");
    let o = run_with_fault(Some(&format!("{fault}:{EXAMPLE_ID}")), &out, extra);
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(0), "{fault}: stderr={stderr}");
    assert!(
        stderr.contains("Restarting"),
        "{fault}: no restart reported: {stderr}"
    );
    assert!(out.is_file(), "{fault}: no case file");
    let lines = errors_of(&out);
    let summary = lines.last().expect("summary");
    assert_eq!(summary["type"], "summary");
    assert!(
        lines
            .iter()
            .any(|l| l["type"] == "problem" && l["kind"] == kind && l["source"] == EXAMPLE_ID),
        "{fault}: no entry of kind {kind}: {lines:?}"
    );
    // Cleaned up: no journals, no .partial.
    let left: Vec<String> = std::fs::read_dir(out.parent().expect("dir"))
        .expect("ls")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("guard") || n.ends_with(".partial"))
        .collect();
    assert!(left.is_empty(), "{fault}: Reste {left:?}");
}

#[test]
fn clean_run_writes_empty_errors_log() {
    let tmp = tempfile::tempdir().expect("tmp");
    let out = tmp.path().join("fall/case.db");
    let o = run_with_fault(None, &out, &[]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let lines = errors_of(&out);
    assert_eq!(lines.last().expect("summary")["type"], "summary");
}

#[test]
fn abort_is_skipped_after_restart() {
    check_recovered("abort", "crash", &[]);
}

#[test]
fn stack_overflow_is_skipped_after_restart() {
    check_recovered("stack", "crash", &[]);
}

#[test]
fn huge_allocation_is_skipped_after_restart() {
    check_recovered("oom", "memory", &[]);
}

#[test]
fn hang_is_killed_and_skipped() {
    check_recovered(
        "hang",
        "timeout",
        &[
            ("FLOWN6_JOB_SECONDS", "1"),
            ("FLOWN6_GUARD_GRACE_SECONDS", "1"),
        ],
    );
}

#[test]
fn panic_is_a_file_error_without_restart() {
    let tmp = tempfile::tempdir().expect("tmp");
    let out = tmp.path().join("fall/case.db");
    let o = run_with_fault(Some(&format!("panic:{EXAMPLE_ID}")), &out, &[]);
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(0), "{stderr}");
    assert!(!stderr.contains("Restarting"), "{stderr}");
    assert!(!stderr.contains("panicked"), "panic not quiet: {stderr}");
    let lines = errors_of(&out);
    let p = lines
        .iter()
        .find(|l| l["kind"] == "panic")
        .expect("panic as file error");
    assert!(
        p["message"].as_str().unwrap_or("").contains(".rs:"),
        "source location missing: {p}"
    );
}

// ------------------------------------------------------------------ FLOW (processing in the server)

fn http(port: u16, method: &str, path: &str, body: &str) -> Option<serde_json::Value> {
    use std::io::{Read, Write};
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).ok()?;
    s.set_read_timeout(Some(std::time::Duration::from_secs(10)))
        .ok()?;
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .ok()?;
    let mut r = String::new();
    s.read_to_string(&mut r).ok()?;
    let (_, b) = r.split_once("\r\n\r\n")?;
    serde_json::from_str(b.trim()).ok()
}

/// Fixed access token of the started server (ADR 0086; `FLOWN6_LOCAL_TOKEN`).
const TOKEN: &str = "test-token-0123456789abcdef0123456789";

struct Server(std::process::Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A stack overflow in an artifact ends neither FLOW nor the run: the run runs in a
/// child process, restarts without the artifact and ends with `done`; the server keeps responding.
#[test]
fn flow_survives_crash_in_processing() {
    let tmp = tempfile::tempdir().expect("tmp");
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .expect("port")
        .local_addr()
        .expect("addr")
        .port();
    let _server = Server(
        Command::new(env!("CARGO_BIN_EXE_flowN6"))
            .args([
                "view",
                "--app",
                "processing",
                "--no-open",
                "--catalog",
                "catalog",
            ])
            .args(["--port", &port.to_string()])
            .current_dir(repo())
            .env("FLOWN6_CONFIG_DIR", tmp.path().join("konfig"))
            .env("FLOWN6_LOCAL_TOKEN", TOKEN)
            .env("FLOWN6_GUARD_TEST_FAULT", format!("stack:{EXAMPLE_ID}"))
            .env_remove("FLOWN6_NO_ISOLATION")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("server"),
    );
    let out = tmp.path().join("out");
    let image = repo().join(EXAMPLE_IMAGE);
    let req = serde_json::json!({
        "image": image.display().to_string(),
        "outDir": out.display().to_string(),
        "platforms": ["android"],
    })
    .to_string();
    let mut started = None;
    for _ in 0..100 {
        if let Some(v) = http(port, "POST", "/api/launcher/run", &req) {
            started = Some(v);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let id = started.expect("server responds")["id"]
        .as_u64()
        .expect("id");
    let mut job = serde_json::Value::Null;
    // Up to 4 min: under full load (whole test suite in parallel) the restart takes considerably longer.
    for _ in 0..960 {
        job = http(port, "GET", &format!("/api/launcher/jobs/{id}"), "").unwrap_or_default();
        if matches!(
            job["status"].as_str(),
            Some("done" | "failed" | "cancelled")
        ) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    let log: Vec<&str> = job["log"]
        .as_array()
        .map(|a| a.iter().filter_map(|l| l.as_str()).collect())
        .unwrap_or_default();
    assert_eq!(job["status"], "done", "{job}");
    assert!(log.iter().any(|l| l.contains("crashed")), "{log:?}");
    assert!(log.iter().any(|l| l.contains("Restarting")), "{log:?}");
    assert!(out.join("case.db").is_file());
    let lines = errors_of(&out.join("case.db"));
    assert!(lines.iter().any(|l| l["kind"] == "crash"), "{lines:?}");
    assert!(
        job["summary"]["problems"]["total"].as_u64().unwrap_or(0) >= 1,
        "{job}"
    );
    // The server is still alive.
    assert!(http(port, "GET", &format!("/api/launcher/jobs/{id}"), "").is_some());
}

/// A file system that crashes the process while being read costs only this volume: the
/// run restarts, the volume is skipped (read raw) and appears as a note in the log.
#[test]
fn crashing_filesystem_skips_only_that_volume() {
    let tmp = tempfile::tempdir().expect("tmp");
    let out = tmp.path().join("fall/case.db");
    let o = Command::new(env!("CARGO_BIN_EXE_flowN6"))
        .args([
            "run",
            "--image",
            "crates/flown6-image/tests/data/e01/e01_deflate.E01",
        ])
        .args(["--catalog", "catalog", "--only", EXAMPLE_ID, "--out"])
        .arg(&out)
        .current_dir(repo())
        .env_remove("FLOWN6_CATALOG")
        .env_remove("FLOWN6_NO_ISOLATION")
        .env("FLOWN6_CONFIG_DIR", env!("CARGO_TARGET_TMPDIR"))
        .env("FLOWN6_GUARD_TEST_FAULT", "stack:volume:")
        .stdin(Stdio::null())
        .output()
        .expect("spawn");
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(0), "{stderr}");
    assert!(stderr.contains("Restarting"), "{stderr}");
    let lines = errors_of(&out);
    assert!(
        lines
            .iter()
            .any(|l| l["stage"] == "image"
                && l["message"].as_str().unwrap_or("").contains("crash")),
        "{lines:?}"
    );
}

/// `image create --then-run` (ADR 0065): the pipeline run is a supervised child process too;
/// a crash in processing leaves the finished image and the acquisition report untouched.
#[test]
fn then_run_pipeline_is_supervised() {
    use std::io::Read;
    let tmp = tempfile::tempdir().expect("tmp");
    let src = tmp.path().join("q.img");
    let mut gz = flate2::read::GzDecoder::new(
        std::fs::File::open(repo().join("crates/flown6-image/tests/data/fs/deleted-fat12.img.gz"))
            .expect("fixture"),
    );
    let mut raw = Vec::new();
    gz.read_to_end(&mut raw).expect("gunzip");
    std::fs::write(&src, raw).expect("write");
    let fall = tmp.path().join("fall");
    let o = Command::new(env!("CARGO_BIN_EXE_flowN6"))
        .args(["image", "create"])
        .arg(&src)
        .arg("-o")
        .arg(tmp.path().join("p"))
        .arg("--then-run")
        .arg(&fall)
        .args(["--catalog", "catalog", "--platform", "android"])
        .current_dir(repo())
        .env_remove("FLOWN6_CATALOG")
        .env_remove("FLOWN6_NO_ISOLATION")
        .env("FLOWN6_CONFIG_DIR", env!("CARGO_TARGET_TMPDIR"))
        .env("FLOWN6_GUARD_TEST_FAULT", "stack:volume:")
        .stdin(Stdio::null())
        .output()
        .expect("spawn");
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(0), "{stderr}");
    assert!(stderr.contains("Restarting"), "{stderr}");
    let lines = errors_of(&fall.join("case.db"));
    assert!(
        lines
            .iter()
            .any(|l| l["stage"] == "image"
                && l["message"].as_str().unwrap_or("").contains("crash")),
        "{lines:?}"
    );
    let v: serde_json::Value =
        serde_json::from_slice(&std::fs::read(tmp.path().join("p.acquire.json")).expect("report"))
            .expect("json");
    assert_eq!(v["state"], "done");
}
