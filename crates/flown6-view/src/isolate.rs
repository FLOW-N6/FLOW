//! Processing in a supervised child process (ADR 0065).
//!
//! A run reads arbitrarily broken data. A stack overflow, a failed huge
//! allocation or an access violation in a parser cannot be caught in Rust and
//! used to end the whole program including the UI. Therefore FLOW runs a run in a
//! child process of the same program (`FLOWN6_WORKER=processing`): the job comes as the first
//! line on stdin, log, phases and result go back as JSON lines on stdout, a
//! line `cancel` on stdin cancels. If the child dies, [`flown6_guard::supervise`] evaluates the
//! crash journal and restarts the run without the culprit job.

use crate::processing::{Job, RunContext, RunRequest};
use serde_json::{Value as J, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path as FsPath, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::{Mutex, OnceLock};

/// Environment variable with which a program starts as a Processing child.
pub const ENV_WORKER: &str = "FLOWN6_WORKER";
/// Switch off (debugging, tests): run in the own process as before.
pub const ENV_NO_ISOLATION: &str = "FLOWN6_NO_ISOLATION";
/// How often a crashed run restarts.
const MAX_RESTARTS: u32 = 12;
/// Deadline after a cancellation in seconds (default 60): if the child does not end on its own by
/// then (hanging parser, long finalization), it is terminated.
pub const ENV_CANCEL_GRACE: &str = "FLOWN6_CANCEL_GRACE_SECONDS";
const CANCEL_GRACE_SECONDS: u64 = 60;
/// How long a child whose parent process has ended may still stop in an orderly way before it
/// ends hard (like the lifeline of `flowN6 run`).
const ORPHAN_GRACE: std::time::Duration = std::time::Duration::from_secs(20);
/// Exit code of a child that ended because its parent process was gone (CLI contract: cancelled).
const EXIT_ORPHANED: i32 = 3;

fn cancel_grace() -> std::time::Duration {
    let s = std::env::var(ENV_CANCEL_GRACE)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(CANCEL_GRACE_SECONDS);
    std::time::Duration::from_secs(s)
}

/// Remains of a terminated child: `<case>.partial` including SQLite journals. The engine writes
/// there and cleans up itself only on an orderly end; there is never a half case file under the
/// final name.
fn remove_partial(case: &FsPath) {
    let mut name = case.file_name().unwrap_or_default().to_os_string();
    name.push(".partial");
    for suffix in ["", "-wal", "-shm", "-journal"] {
        // Built on the `OsString`: `Path::display` would mangle a non-UTF-8 name.
        let mut file = name.clone();
        file.push(suffix);
        let _ = std::fs::remove_file(case.with_file_name(file));
    }
    flown6_engine::remove_stale_lock(case);
}

static RELAY: OnceLock<Mutex<std::io::Stdout>> = OnceLock::new();
/// The program has called [`maybe_run_worker`], so it can start as a child (test programs
/// cannot).
static CAPABLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// In the child process: event to the parent process.
pub(crate) fn emit(ev: J) {
    if let Some(out) = RELAY.get()
        && let Ok(mut o) = out.lock()
    {
        let _ = writeln!(o, "{ev}");
        let _ = o.flush();
    }
}

pub(crate) fn relaying() -> bool {
    RELAY.get().is_some()
}

/// If this program was started as a Processing child, it runs the job and returns the
/// exit code; otherwise `None`. Every program that starts runs calls this first in `main`.
pub fn maybe_run_worker() -> Option<i32> {
    if std::env::var(ENV_WORKER).ok().as_deref() != Some("processing") {
        CAPABLE.store(true, Ordering::Relaxed);
        return None;
    }
    let _ = RELAY.set(Mutex::new(std::io::stdout()));
    // Own diagnostic log of the worker (ADR 0090), next to the parent's in the same folder.
    flown6_log::init(flown6_log::Options {
        program: "flow-worker",
        version: env!("CARGO_PKG_VERSION"),
        config_dir: flown6_log::dirs::config_dir(),
        panic_hook: true,
    });
    let mut first = String::new();
    let mut stdin = BufReader::new(std::io::stdin());
    if stdin.read_line(&mut first).is_err() {
        return Some(1);
    }
    let msg: J = match serde_json::from_str(&first) {
        Ok(v) => v,
        Err(e) => {
            emit(
                json!({"t": "finish", "status": "failed", "error": format!("Job not readable: {e}")}),
            );
            flown6_guard::clean_exit();
            return Some(1);
        }
    };
    let case = PathBuf::from(msg["case"].as_str().unwrap_or_default());
    let into_case = msg["request"]["fall"].is_object();
    let code = crate::processing::run_worker(msg, move |cancel| {
        // Cancellation from the parent process: a line `cancel` (or stdin closed).
        std::thread::spawn(move || {
            let mut line = String::new();
            loop {
                line.clear();
                match stdin.read_line(&mut line) {
                    Ok(0) | Err(_) => {
                        // stdin closed: the parent process is gone (FLOW closed, killed). Stop
                        // in an orderly way; nobody waits for the result, so after a grace
                        // period end hard instead of computing on as an orphan.
                        cancel.store(true, Ordering::Relaxed);
                        std::thread::sleep(ORPHAN_GRACE);
                        remove_partial(&case);
                        if into_case {
                            crate::processing::discard_unregistered_exhibit(&case);
                        }
                        // Intended, not a crash: a supervisor that is still alive does not restart.
                        flown6_guard::clean_exit();
                        std::process::exit(EXIT_ORPHANED);
                    }
                    Ok(_) if line.trim() == "cancel" => {
                        cancel.store(true, Ordering::Relaxed);
                    }
                    Ok(_) => {}
                }
            }
        });
    });
    flown6_guard::clean_exit();
    Some(code)
}

/// Job for the child.
pub(crate) struct Order<'a> {
    pub request: &'a J,
    pub root: &'a FsPath,
    pub image: &'a FsPath,
    pub case: &'a FsPath,
    pub author: &'a str,
    pub ctx: &'a RunContext,
}

/// The value of a switch in the environment, read like the command line does: `0`, `false`,
/// `no`, `off` … and empty mean "off".
fn is_truthy(v: &str) -> bool {
    !matches!(
        v.to_ascii_lowercase().as_str(),
        "" | "n" | "no" | "f" | "false" | "off" | "0"
    )
}

/// Is an isolated run possible? (program path known, not switched off.)
pub(crate) fn available() -> Option<PathBuf> {
    if std::env::var(ENV_NO_ISOLATION).is_ok_and(|v| is_truthy(&v)) {
        return None;
    }
    // Test programs have no worker entry point.
    if !CAPABLE.load(Ordering::Relaxed) {
        return None;
    }
    std::env::current_exe().ok()
}

/// Runs the job in the child process and transfers its events to `job`/`tracker`.
pub(crate) fn run(
    exe: &FsPath,
    order: &Order<'_>,
    job: &Job,
    tracker: &crate::runs::Tracker,
    req: &RunRequest,
) {
    let label = order
        .case
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let files = match flown6_guard::Supervised::temp(&label) {
        Ok(f) => f,
        Err(e) => {
            job.log(&format!(
                "Note: supervision not possible ({e}); the run executes in this process."
            ));
            return crate::processing::run_in_process(order, job, tracker, req);
        }
    };
    let job_info = job.worker_info();
    let line = json!({
        "request": order.request,
        "root": order.root,
        "image": order.image,
        "case": order.case,
        "author": order.author,
        "ctx": order.ctx,
        "job": job_info,
    })
    .to_string();
    let finished: std::cell::RefCell<Option<Finished>> = std::cell::RefCell::new(None);
    // The child did not react to the cancellation and was terminated.
    let killed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    // The run ended because of the cancellation without a message from the child (terminated or not restarted).
    let stopped = std::cell::Cell::new(false);
    let grace = cancel_grace();
    let result = flown6_guard::supervise(
        &files,
        MAX_RESTARTS,
        &mut |attempt| {
            // After a cancellation nothing restarts (the child crashed while doing so).
            if attempt > 1 && job.cancel.load(Ordering::Relaxed) {
                stopped.set(true);
                return Err(std::io::Error::other("cancelled"));
            }
            if attempt > 1 {
                job.log(&format!("Restarting processing (attempt {attempt}) …"));
            }
            let mut cmd = Command::new(exe);
            cmd.env(ENV_WORKER, "processing")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            files.apply(&mut cmd);
            crate::tools::child_env(&mut cmd);
            crate::launcher::no_console_window(&mut cmd);
            let mut child = cmd.spawn()?;
            let stdin = child.stdin.take();
            let stderr = child.stderr.take();
            let stdout = child.stdout.take();
            // Shared with the cancel thread, which terminates a hanging child.
            let child = std::sync::Arc::new(Mutex::new(child));
            let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            if let Some(mut i) = stdin {
                writeln!(i, "{line}")?;
                i.flush()?;
                // Pass on the cancellation; stdin stays open for that.
                let cancel = job.cancel.clone();
                let (child, done, killed) = (child.clone(), done.clone(), killed.clone());
                std::thread::spawn(move || {
                    while !cancel.load(Ordering::Relaxed) {
                        std::thread::sleep(std::time::Duration::from_millis(200));
                        if writeln!(i, "ping").is_err() {
                            return;
                        }
                    }
                    let _ = writeln!(i, "cancel");
                    // Cancellation is cooperative. A child stuck in a parser or in finalization
                    // never ends: terminate after the deadline.
                    let deadline = std::time::Instant::now() + grace;
                    while !done.load(Ordering::Relaxed) {
                        if std::time::Instant::now() >= deadline {
                            let mut c = child.lock().unwrap_or_else(|e| e.into_inner());
                            if !done.load(Ordering::Relaxed) {
                                killed.store(true, Ordering::Relaxed);
                                let _ = c.kill();
                            }
                            return;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                });
            }
            // stderr: messages outside of jobs (panics), limited, into the log.
            let err = stderr.map(|e| {
                std::thread::spawn(move || {
                    let mut lines = Vec::new();
                    for l in BufReader::new(e).lines().map_while(Result::ok) {
                        if lines.len() < 50 {
                            lines.push(l);
                        }
                    }
                    lines
                })
            });
            if let Some(out) = stdout {
                for l in BufReader::new(out).lines().map_while(Result::ok) {
                    let Ok(ev) = serde_json::from_str::<J>(&l) else {
                        continue;
                    };
                    apply(&ev, job, tracker, &mut finished.borrow_mut());
                }
            }
            // Wait without blocking: the lock stays free for the cancel thread. `done`
            // is set under the lock so it no longer terminates an already reaped child.
            let mut pause = std::time::Duration::from_millis(1);
            let status = loop {
                {
                    let mut c = child.lock().unwrap_or_else(|e| e.into_inner());
                    match c.try_wait() {
                        Ok(None) => {}
                        r => {
                            done.store(true, Ordering::Relaxed);
                            if let Some(s) = r? {
                                break s;
                            }
                        }
                    }
                }
                std::thread::sleep(pause);
                pause = (pause * 2).min(std::time::Duration::from_millis(50));
            };
            if let Some(h) = err
                && let Ok(lines) = h.join()
            {
                for l in lines {
                    job.log(&format!("stderr: {l}"));
                }
            }
            if killed.load(Ordering::Relaxed) {
                // Not a crash on broken data: do not evaluate, do not restart.
                stopped.set(true);
                return Err(std::io::Error::other("terminated after cancellation"));
            }
            if !status.success() && finished.borrow().is_some() {
                // The child already reported its result and only died while exiting: keep that
                // result instead of letting the supervisor discard it and run everything again.
                job.log(&format!(
                    "Processing child ended abnormally ({status}) after reporting its result; result kept."
                ));
                return Err(std::io::Error::other("ended after reporting its result"));
            }
            Ok(status)
        },
        &mut |crash| {
            job.log(&crash.summary());
            *finished.borrow_mut() = None;
        },
    );
    files.remove();
    match (result, finished.into_inner()) {
        (_, Some((status, summary, error))) => {
            let artifacts = summary
                .as_ref()
                .and_then(|s| s["totals"]["artifacts"].as_u64());
            let state: &'static str = match status.as_str() {
                "done" => "done",
                "cancelled" => "cancelled",
                _ => "failed",
            };
            tracker.finish(state, artifacts, None, error.clone());
            job.finish(state, summary, error);
        }
        (_, None) if stopped.get() => {
            let e = if killed.load(Ordering::Relaxed) {
                format!(
                    "Cancelled; processing did not respond for {} s and was terminated",
                    grace.as_secs()
                )
            } else {
                "Cancelled".to_string()
            };
            remove_partial(order.case);
            crate::processing::release_after_crash(req, order.case);
            job.log(&e);
            tracker.finish("cancelled", None, None, Some(e.clone()));
            job.finish("cancelled", None, Some(e));
        }
        (Ok(flown6_guard::Outcome { aborted: true, .. }), None) => {
            // Terminated from outside (signal, console closed): no crash, no restart.
            let e = "Processing was terminated from outside".to_string();
            remove_partial(order.case);
            crate::processing::release_after_crash(req, order.case);
            job.log(&e);
            tracker.finish("cancelled", None, None, Some(e.clone()));
            job.finish("cancelled", None, Some(e));
        }
        (Ok(flown6_guard::Outcome { crashes, .. }), None) => {
            let e = format!(
                "Processing abandoned after {} crashes; last cause: {}",
                crashes.len(),
                crashes.last().map(|c| c.status.as_str()).unwrap_or("?")
            );
            remove_partial(order.case);
            crate::processing::release_after_crash(req, order.case);
            job.log(&format!("Error: {e}"));
            tracker.finish("failed", None, None, Some(e.clone()));
            job.finish("failed", None, Some(e));
        }
        (Err(e), None) => {
            let e = format!("Processing could not be started: {e}");
            crate::processing::release_after_crash(req, order.case);
            job.log(&format!("Error: {e}"));
            tracker.finish("failed", None, None, Some(e.clone()));
            job.finish("failed", None, Some(e));
        }
    }
}

/// Final state of the child: status, summary, error.
type Finished = (String, Option<J>, Option<String>);

fn apply(ev: &J, job: &Job, tracker: &crate::runs::Tracker, finished: &mut Option<Finished>) {
    let s = |k: &str| ev[k].as_str().unwrap_or("");
    match s("t") {
        "log" => job.log(s("m")),
        "phase" => {
            tracker.phase(s("m"));
            job.phase(s("m"));
        }
        "progress" => {
            tracker.observe(s("m"));
            job.progress(s("m"));
        }
        "descriptions" => {
            let ids: Vec<&str> = ev["ids"]
                .as_array()
                .map(|a| a.iter().filter_map(J::as_str).collect())
                .unwrap_or_default();
            tracker.set_descriptions(ids.iter().copied());
            job.set_descriptions(ids.iter().copied());
        }
        "finish" => {
            *finished = Some((
                s("status").to_string(),
                (!ev["summary"].is_null()).then(|| ev["summary"].clone()),
                ev["error"].as_str().map(str::to_string),
            ));
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::is_truthy;

    #[test]
    fn isolation_switch_reads_like_the_command_line() {
        for off in ["", "0", "false", "No", "OFF"] {
            assert!(!is_truthy(off), "{off:?}");
        }
        for on in ["1", "true", "yes"] {
            assert!(is_truthy(on), "{on:?}");
        }
    }
}
