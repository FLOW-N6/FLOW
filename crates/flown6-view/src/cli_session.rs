//! CLI as a child process with JSON dialog (`--ui json`): sessions with events, questions, answers
//! and cancellation. Shared by FLOW Identify ([`crate::analyse`]) and the viewer ("Share on GitHub"
//! after verification, ADR 0060). The programs themselves stay free of network code (ADR 0006):
//! whatever goes onto the network is done by the CLI.

use crate::api::{ApiError, ApiResult};
use crate::launcher::no_console_window;
use axum::Json;
use axum::extract::{Path, Query};
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::{Value as J, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path as FsPath, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// At most this many events per session in memory; older ones are dropped.
const MAX_EVENTS: usize = 20_000;
/// At most this many ended sessions stay in memory (with their events); the oldest go first.
const MAX_ENDED_SESSIONS: usize = 50;

fn lock_error<T>(_: T) -> ApiError {
    crate::launcher::internal("Internal lock error")
}

pub(crate) fn exe_name(stem: &str) -> String {
    if cfg!(windows) {
        format!("{stem}.exe")
    } else {
        stem.to_string()
    }
}

/// The CLI: `FLOWN6_CLI`, otherwise this program if it is `flowN6`, otherwise `flowN6` next to it
/// (portable app: `FLOW-Identify.exe` and `flowN6.exe` in the same folder).
pub(crate) fn cli_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("FLOWN6_CLI").map(PathBuf::from) {
        return p.is_file().then_some(p);
    }
    let exe = std::env::current_exe().ok()?;
    if exe
        .file_stem()
        .is_some_and(|s| s.eq_ignore_ascii_case("flowN6"))
    {
        return Some(exe);
    }
    let sibling = exe.parent()?.join(exe_name("flowN6"));
    sibling.is_file().then_some(sibling)
}

// ------------------------------------------------------------------ Sessions

struct Session {
    /// Status file for FLOW (ADR 0014).
    tracker: crate::runs::Tracker,
    child: Mutex<Option<Child>>,
    stdin: Mutex<Option<ChildStdin>>,
    cancel: AtomicBool,
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    status: &'static str,
    events: Vec<J>,
    dropped: usize,
    ask: Option<String>,
    /// Options to tick for the open question (`{options: [{label, detail}], multi}`), if it has any.
    ask_options: Option<J>,
    net: J,
    result: Option<J>,
    error: Option<String>,
    /// Last line on stderr: the CLI's error message, if it fails.
    last_err: Option<String>,
}

impl Session {
    fn push(&self, t: &str, text: &str) {
        if let Ok(mut i) = self.inner.lock() {
            i.events.push(json!({ "t": t, "text": text }));
            if i.events.len() > MAX_EVENTS {
                let n = i.events.len() - MAX_EVENTS;
                i.events.drain(..n);
                i.dropped += n;
            }
        }
    }
}

/// Running searches with a status file (also: waiting for an answer): cancellation from the
/// dashboard (ADR 0034).
#[cfg(feature = "flow")]
pub(crate) fn run_controls() -> Vec<J> {
    sessions()
        .lock()
        .map(|m| {
            m.iter()
                .filter(|(_, s)| {
                    s.inner
                        .lock()
                        .is_ok_and(|i| matches!(i.status, "running" | "asking"))
                })
                .map(|(id, s)| json!({ "runId": s.tracker.id(), "kind": "analyse", "id": id }))
                .collect()
        })
        .unwrap_or_default()
}

/// Is a session running (also: waiting for an answer)? (confirmation on close,
/// [`crate::launcher::Hub::busy`])
pub(crate) fn any_running() -> bool {
    sessions().lock().is_ok_and(|m| {
        m.values().any(|s| {
            s.inner
                .lock()
                .is_ok_and(|i| matches!(i.status, "running" | "asking"))
        })
    })
}

fn sessions() -> &'static Mutex<BTreeMap<u64, Arc<Session>>> {
    static S: OnceLock<Mutex<BTreeMap<u64, Arc<Session>>>> = OnceLock::new();
    S.get_or_init(Default::default)
}
static NEXT: AtomicU64 = AtomicU64::new(1);

fn session(id: u64) -> ApiResult<Arc<Session>> {
    sessions()
        .lock()
        .map_err(lock_error)?
        .get(&id)
        .cloned()
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Unknown search".into()))
}

/// Starts the CLI as a child process with JSON dialog and registers the session.
pub(crate) fn spawn(
    config_dir: Option<&FsPath>,
    mut cmd: Command,
    cli: &FsPath,
    label: &str,
    staging: Option<&str>,
    phase: &str,
) -> ApiResult<Json<J>> {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    no_console_window(&mut cmd);
    crate::tools::child_env(&mut cmd);
    // Own process group: cancelling also ends agent runners (node) and `flowN6 mcp`.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| ApiError::bad(&format!("{} could not be started: {e}", cli.display())))?;

    let tracker = crate::runs::Tracker::start(config_dir, "analyse", label, staging);
    tracker.phase(phase);
    let s = Arc::new(Session {
        tracker,
        stdin: Mutex::new(child.stdin.take()),
        cancel: AtomicBool::new(false),
        inner: Mutex::new(Inner {
            status: "running",
            ..Default::default()
        }),
        child: Mutex::new(None),
    });
    let (out, err) = (child.stdout.take(), child.stderr.take());
    if let Ok(mut c) = s.child.lock() {
        *c = Some(child);
    }
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    {
        let mut all = sessions().lock().map_err(lock_error)?;
        // A long-running program would otherwise keep every session with its events forever.
        let ended: Vec<u64> = all
            .iter()
            .filter(|(_, x)| {
                x.inner
                    .lock()
                    .is_ok_and(|i| matches!(i.status, "done" | "failed" | "cancelled"))
            })
            .map(|(k, _)| *k)
            .collect();
        for k in ended
            .iter()
            .take(ended.len().saturating_sub(MAX_ENDED_SESSIONS))
        {
            all.remove(k);
        }
        all.insert(id, s.clone());
    }

    let mut readers = vec![];
    if let Some(out) = out {
        let s = s.clone();
        readers.push(std::thread::spawn(move || read_events(&s, out)));
    }
    if let Some(err) = err {
        let s = s.clone();
        readers.push(std::thread::spawn(move || {
            // The agent reports its network level at every step; once is enough in the UI.
            let mut seen = std::collections::HashSet::new();
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                if line.trim().is_empty() {
                    continue;
                }
                // Older agent runners print "Netzwerk", newer ones "Network".
                let net = line.starts_with("flown6-agent: Netzwerk")
                    || line.starts_with("flown6-agent: Network");
                if net && !seen.insert(line.clone()) {
                    continue;
                }
                s.push("say", &line);
                if let Ok(mut i) = s.inner.lock() {
                    i.last_err = Some(line);
                }
            }
        }));
    }
    std::thread::spawn(move || wait(&s, &readers));
    Ok(Json(json!({ "id": id })))
}

/// stdout of the CLI: JSON lines (`say`, `ask`, `net`, `result`); anything else as text.
fn read_events(s: &Session, out: impl std::io::Read) {
    for line in BufReader::new(out).lines().map_while(Result::ok) {
        let Ok(ev) = serde_json::from_str::<J>(&line) else {
            s.push("say", &line);
            continue;
        };
        let text = ev["text"].as_str().unwrap_or_default();
        match ev["t"].as_str() {
            Some("ask") => {
                s.tracker.phase("asking");
                s.push("ask", text);
                if let Ok(mut i) = s.inner.lock() {
                    i.ask = Some(text.to_string());
                    i.ask_options = ev["options"].as_array().filter(|o| !o.is_empty()).map(
                        |o| json!({ "options": o, "multi": ev["multi"].as_bool().unwrap_or(false) }),
                    );
                    i.status = "asking";
                }
            }
            Some("net") => {
                if let Ok(mut i) = s.inner.lock() {
                    i.net = json!({ "level": ev["level"], "hosts": ev["hosts"] });
                }
            }
            Some("result") => {
                if let Ok(mut i) = s.inner.lock() {
                    i.result = Some(ev["result"].clone());
                }
            }
            _ => s.push("say", text),
        }
    }
}

fn wait(s: &Session, readers: &[std::thread::JoinHandle<()>]) {
    // `None` once the exit status can no longer be learned (lock poisoned, child gone,
    // `try_wait` failing): the session then ends as failed instead of waiting forever.
    let code = loop {
        let polled = match s.child.lock() {
            Ok(mut c) => match c.as_mut() {
                Some(c) => c.try_wait().map_err(|_| ()),
                None => Err(()),
            },
            Err(_) => Err(()),
        };
        match polled {
            Ok(Some(st)) => break Some(st),
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(200)),
            Err(()) => break None,
        }
    };
    // Let the output threads read the last lines (the result is in the last one): until
    // the pipes are closed. A fixed pause is not always enough on a busy machine; the
    // run would then count as failed despite success. The deadline covers the case that a
    // grandchild process keeps the pipe open.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while readers.iter().any(|r| !r.is_finished()) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    if let Ok(mut i) = s.inner.lock() {
        i.ask = None;
        i.ask_options = None;
        if s.cancel.load(Ordering::Relaxed) {
            i.status = "cancelled";
        } else if code.is_some_and(|c| c.success()) && i.result.is_some() {
            i.status = "done";
        } else {
            i.status = "failed";
            i.error = Some(i.last_err.clone().unwrap_or_else(|| match code {
                Some(c) => format!("exited with {c}"),
                None => "exit status unknown".to_string(),
            }));
        }
        s.tracker
            .finish(i.status, None, code.and_then(|c| c.code()), i.error.clone());
    }
}

#[derive(Deserialize)]
pub(crate) struct Since {
    #[serde(default)]
    since: usize,
}

pub(crate) async fn session_status(
    Path(id): Path<u64>,
    Query(q): Query<Since>,
) -> ApiResult<Json<J>> {
    let s = session(id)?;
    let i = s.inner.lock().map_err(lock_error)?;
    let total = i.dropped + i.events.len();
    let from = q.since.max(i.dropped).min(total) - i.dropped;
    Ok(Json(json!({
        "id": id,
        "status": i.status,
        "events": &i.events[from..],
        "next": total,
        "ask": i.ask,
        "askOptions": i.ask_options,
        "net": if i.net.is_null() { json!({ "level": null, "hosts": [] }) } else { i.net.clone() },
        "result": i.result,
        "error": i.error,
    })))
}

#[derive(Deserialize)]
pub(crate) struct Answer {
    text: String,
}

pub(crate) async fn answer(Path(id): Path<u64>, Json(a): Json<Answer>) -> ApiResult<StatusCode> {
    let s = session(id)?;
    if a.text.contains(['\n', '\r']) {
        return Err(ApiError::bad("The answer must not contain a line break"));
    }
    {
        let mut i = s.inner.lock().map_err(lock_error)?;
        if i.status != "asking" {
            return Err(ApiError::bad(
                "FLOW Identify is not waiting for an answer right now",
            ));
        }
        i.ask = None;
        i.ask_options = None;
        i.status = "running";
    }
    s.push("answer", &a.text);
    s.tracker.phase("agent");
    let mut stdin = s.stdin.lock().map_err(lock_error)?;
    let w = stdin
        .as_mut()
        .ok_or_else(|| ApiError::bad("The search has ended"))?;
    writeln!(w, "{}", a.text)
        .and_then(|()| w.flush())
        .map_err(|e| ApiError::bad(&format!("The answer could not be delivered: {e}")))?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn cancel(Path(id): Path<u64>) -> ApiResult<StatusCode> {
    let s = session(id)?;
    s.cancel.store(true, Ordering::Relaxed);
    s.push("say", "Cancellation requested …");
    // Close stdin (EOF = cancel for the CLI) and end the process; staging/ stays.
    if let Ok(mut i) = s.stdin.lock() {
        i.take();
    }
    if let Ok(mut c) = s.child.lock()
        && let Some(c) = c.as_mut()
    {
        kill_tree(c);
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Ends `flowN6 contribute` including child processes (agent runner, MCP server). Unix: the whole
/// process group (created at start with `process_group(0)`); Windows: the process tree via
/// `taskkill /T`, as long as the parent process is still alive. Afterwards `kill()` as fallback in any case.
fn kill_tree(c: &mut Child) {
    if matches!(c.try_wait(), Ok(Some(_))) {
        return;
    }
    let pid = c.id().to_string();
    #[cfg(unix)]
    let mut k = {
        let mut k = Command::new("kill");
        k.args(["-KILL", "--", &format!("-{pid}")]);
        k
    };
    #[cfg(windows)]
    let mut k = {
        let mut k = Command::new("taskkill");
        k.args(["/T", "/F", "/PID", &pid]);
        no_console_window(&mut k);
        k
    };
    #[cfg(any(unix, windows))]
    if !k
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
    {
        flown6_log::warn!(
            crate::diag::codes::CHILD_FAILED,
            tool = flown6_log::tech("process_tree_kill")
        );
    }
    let _ = c.kill();
}
