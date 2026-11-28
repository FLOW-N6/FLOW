//! Cancellation: Ctrl+C (SIGINT/SIGTERM) ends `flowN6 run` in an orderly way with exit 3 and without half-written
//! files; a run in FLOW that does not react to the cancellation is terminated after a grace period.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

const EXAMPLE_IMAGE: &str = "catalog/fixtures/com.example.chat/14.3.2";
const EXAMPLE_ID: &str = "android/com.example.chat/messages";

fn names(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .map(|d| {
            d.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(unix)]
mod sigint {
    use super::*;
    use std::os::unix::process::CommandExt;

    /// Starts a slow run (test hook: pause per progress message) in its own
    /// process group, waits until `<out>.partial` exists, sends `signal` to `target` and
    /// returns exit code and stderr.
    fn interrupted_run(
        extra: &[&str],
        signal: &str,
        group: bool,
    ) -> (Option<i32>, String, PathBuf) {
        let tmp = tempfile::tempdir().expect("tmp").keep();
        let out = tmp.join("fall/case.db");
        let child = Command::new(env!("CARGO_BIN_EXE_flowN6"))
            .args(["run", "--image", EXAMPLE_IMAGE, "--catalog", "catalog"])
            .args(["--only", EXAMPLE_ID, "--out"])
            .arg(&out)
            .args(extra)
            .current_dir(repo())
            .env_remove("FLOWN6_CATALOG")
            .env_remove("FLOWN6_NO_ISOLATION")
            .env("FLOWN6_CONFIG_DIR", env!("CARGO_TARGET_TMPDIR"))
            .env("FLOWN6_TEST_SLOW_PROGRESS_MS", "400")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            // Like a foreground job in the terminal: parent and child process in one group.
            .process_group(0)
            .spawn()
            .expect("spawn flowN6");
        let partial = out.with_file_name("case.db.partial");
        let t = Instant::now();
        while !partial.exists() {
            assert!(
                t.elapsed() < Duration::from_secs(120),
                "run has not started"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let target = if group {
            format!("-{}", child.id())
        } else {
            child.id().to_string()
        };
        let ok = Command::new("kill")
            .args([signal, "--", &target])
            .status()
            .expect("kill");
        assert!(ok.success(), "kill {signal} {target}");
        let o = child.wait_with_output().expect("wait");
        (
            o.status.code(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
            out,
        )
    }

    fn check_clean_abort(code: Option<i32>, stderr: &str, out: &Path) {
        assert_eq!(code, Some(3), "stderr={stderr}");
        assert!(!stderr.contains("Restarting"), "no restart: {stderr}");
        assert!(!stderr.contains("crashed"), "no crash: {stderr}");
        let dir = out.parent().expect("dir");
        let left: Vec<String> = names(dir)
            .into_iter()
            .filter(|n| n.starts_with("case.db"))
            .collect();
        assert!(left.is_empty(), "Reste: {left:?}");
        // The folder the run created for `--out` is removed again; the cancellation is reported
        // once and its end is said.
        assert!(!dir.exists(), "{} left behind", dir.display());
        assert_eq!(
            stderr.matches("cancellation requested").count(),
            1,
            "stderr={stderr}"
        );
        assert!(stderr.contains("Run cancelled"), "stderr={stderr}");
        let _ = std::fs::remove_dir_all(dir.parent().expect("tmp"));
    }

    /// Ctrl+C in the terminal reaches the whole foreground group: an orderly cancellation, exit 3.
    #[test]
    fn ctrl_c_cancels_supervised_run() {
        let (code, stderr, out) = interrupted_run(&[], "-INT", true);
        check_clean_abort(code, &stderr, &out);
    }

    /// Only the parent process gets the signal (`kill <pid>`, service manager): it passes the
    /// cancellation on to the child via the lifeline.
    #[test]
    fn sigterm_to_parent_cancels_child() {
        let (code, stderr, out) = interrupted_run(&[], "-TERM", false);
        check_clean_abort(code, &stderr, &out);
    }

    #[test]
    fn ctrl_c_cancels_unsupervised_run() {
        let (code, stderr, out) = interrupted_run(&["--no-supervise"], "-INT", true);
        check_clean_abort(code, &stderr, &out);
    }
}

// ------------------------------------------------------------------ FLOW (processing in the server)

fn http(port: u16, method: &str, path: &str, body: &str) -> Option<serde_json::Value> {
    use std::io::{Read, Write};
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(10))).ok()?;
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .ok()?;
    let mut r = String::new();
    s.read_to_string(&mut r).ok()?;
    let (_, b) = r.split_once("\r\n\r\n")?;
    Some(serde_json::from_str(b.trim()).unwrap_or_default())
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

/// A run that hangs in a parser does not react to the cooperative cancellation: after the
/// grace period the child is terminated, the job ends as `cancelled` (no restart), and no
/// half-written case file is left behind.
#[test]
fn flow_kills_hung_run_after_cancel() {
    let tmp = tempfile::tempdir().expect("tmp");
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .expect("port")
        .local_addr()
        .expect("addr")
        .port();
    let _server = Server(
        Command::new(env!("CARGO_BIN_EXE_flowN6"))
            .args(["view", "--app", "processing", "--no-open"])
            .args(["--catalog", "catalog", "--port", &port.to_string()])
            .current_dir(repo())
            .env("FLOWN6_CONFIG_DIR", tmp.path().join("konfig"))
            .env("FLOWN6_LOCAL_TOKEN", TOKEN)
            .env("FLOWN6_GUARD_TEST_FAULT", format!("hang:{EXAMPLE_ID}"))
            .env("FLOWN6_CANCEL_GRACE_SECONDS", "2")
            .env_remove("FLOWN6_NO_ISOLATION")
            .env_remove("FLOWN6_JOB_SECONDS")
            .env_remove("FLOWN6_GUARD_GRACE_SECONDS")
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
    for _ in 0..300 {
        if let Some(v) = http(port, "POST", "/api/launcher/run", &req) {
            started = Some(v);
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let id = started.expect("server responds")["id"]
        .as_u64()
        .expect("id");
    // Wait until the run writes (and right after that hangs in the artifact).
    let partial = out.join("case.db.partial");
    let t = Instant::now();
    while !partial.exists() {
        assert!(
            t.elapsed() < Duration::from_secs(240),
            "run has not started"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    // Cancel only once the run is inside the hanging description: before that, the cooperative
    // cancellation would win and nothing would have to be terminated (racy with many threads).
    let t = Instant::now();
    loop {
        let job = http(port, "GET", &format!("/api/launcher/jobs/{id}"), "").unwrap_or_default();
        let step = job["step"].as_str().unwrap_or_default().to_string();
        if step.contains("com.example.chat") || t.elapsed() > Duration::from_secs(60) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(500));
    http(port, "POST", &format!("/api/launcher/jobs/{id}/cancel"), "").expect("cancel");
    let mut job = serde_json::Value::Null;
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(60) {
        job = http(port, "GET", &format!("/api/launcher/jobs/{id}"), "").unwrap_or_default();
        if matches!(
            job["status"].as_str(),
            Some("done" | "failed" | "cancelled")
        ) {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    assert_eq!(job["status"], "cancelled", "{job}");
    let log: Vec<&str> = job["log"]
        .as_array()
        .map(|a| a.iter().filter_map(|l| l.as_str()).collect())
        .unwrap_or_default();
    assert!(!log.iter().any(|l| l.contains("Restarting")), "{log:?}");
    assert!(log.iter().any(|l| l.contains("was terminated")), "{log:?}");
    let left: Vec<String> = names(&out)
        .into_iter()
        .filter(|n| n.starts_with("case.db"))
        .collect();
    assert!(left.is_empty(), "Reste: {left:?}");
    // The server is still alive.
    assert!(http(port, "GET", &format!("/api/launcher/jobs/{id}"), "").is_some());
}

/// Ctrl+C during `image verify`: an orderly cancellation with exit 3 and no result on stdout.
#[cfg(unix)]
#[test]
fn ctrl_c_cancels_image_verify() {
    use std::io::BufRead;
    let tmp = tempfile::tempdir().expect("tmp");
    let img = tmp.path().join("big.raw");
    // Sparse: large enough that re-hashing takes far longer than the test waits.
    std::fs::File::create(&img)
        .and_then(|f| f.set_len(64 << 30))
        .expect("sparse image");
    let mut child = Command::new(env!("CARGO_BIN_EXE_flowN6"))
        .args(["--json", "image", "verify"])
        .arg(&img)
        .env("FLOWN6_CONFIG_DIR", env!("CARGO_TARGET_TMPDIR"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn flowN6");
    // The first progress event: the handler is installed and hashing is under way.
    let stderr = child.stderr.take().expect("stderr");
    let mut lines = std::io::BufReader::new(stderr).lines();
    let t = Instant::now();
    loop {
        let l = lines.next().expect("stderr open").expect("line");
        if l.contains("\"progress\"") {
            break;
        }
        assert!(t.elapsed() < Duration::from_secs(120), "no progress");
    }
    let ok = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .expect("kill");
    assert!(ok.success());
    let rest: Vec<String> = lines.map_while(Result::ok).collect();
    let o = child.wait_with_output().expect("wait");
    assert_eq!(o.status.code(), Some(3), "{rest:?}");
    assert!(
        o.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&o.stdout)
    );
}
