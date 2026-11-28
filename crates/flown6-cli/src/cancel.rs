//! Cancellation with Ctrl+C (CLI contract: exit code 3).
//!
//! Commands with orderly cancellation (`run`, `image create`, `image verify`, `live volatile`,
//! `live memory`, `portable`) obtain the process's cancel signal with [`begin`]. Only then is the
//! handler installed: the first Ctrl+C (Unix: SIGINT or SIGTERM; Windows: Ctrl+C, Ctrl+Break,
//! console closed) sets the signal, the command cleans up and ends with exit 3. The second one ends
//! the process immediately.
//!
//! Commands that write output but have no cancellation points of their own (`export`, `merge`,
//! `fall add/remove/index`) register their targets with [`cleanup_on_cancel`]: the first Ctrl+C
//! removes what they had half written and ends with exit 3.
//!
//! All other commands (`view`, `node`, `mcp` …) keep the operating system's behaviour.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::SystemTime;

fn shared() -> &'static Arc<AtomicBool> {
    static FLAG: OnceLock<Arc<AtomicBool>> = OnceLock::new();
    FLAG.get_or_init(|| Arc::new(AtomicBool::new(false)))
}

/// Running work with orderly cancellation; ends on `drop`. Only while one is running does the
/// first Ctrl+C wait for the cleanup – otherwise (e.g. in the interactive pipeline step afterwards) it
/// ends the process immediately.
pub struct Active(Arc<AtomicBool>);

impl Active {
    /// The signal for interfaces that expect it shared (engine).
    pub fn arc(&self) -> Arc<AtomicBool> {
        self.0.clone()
    }
}

impl std::ops::Deref for Active {
    type Target = AtomicBool;
    fn deref(&self) -> &AtomicBool {
        &self.0
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::Relaxed);
    }
}

static ACTIVE: AtomicUsize = AtomicUsize::new(0);

/// Starts work with orderly cancellation and returns the process's cancel signal;
/// installs the handler on the first call.
pub fn begin() -> Active {
    ACTIVE.fetch_add(1, Ordering::Relaxed);
    install();
    Active(shared().clone())
}

/// Has cancellation been requested?
pub fn requested() -> bool {
    shared().load(Ordering::Relaxed)
}

fn install() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            return;
        };
        // The thread lives until the process ends; until it has registered the signals, the
        // operating system's behaviour (immediate exit) still applies.
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();
        let spawned = std::thread::Builder::new()
            .name("flown6-signal".into())
            .spawn(move || rt.block_on(listen(ready_tx)));
        if spawned.is_ok() {
            // Wait briefly until the signals are registered (or registration has failed).
            let _ = ready_rx.recv_timeout(std::time::Duration::from_secs(2));
        }
    });
}

/// An output a command writes, for [`cleanup_on_cancel`].
pub enum Target {
    /// A file or folder target (export, merge). If it did not exist before, it is removed with
    /// `<path>.tmp` and SQLite journals; an existing file keeps its content (the commands write
    /// `<path>.tmp` and rename at the end), an existing folder loses what was written into it
    /// since the start.
    Path(PathBuf),
    /// Files in `dir` whose name starts with `prefix` and that were written since the start
    /// (e.g. `fall.index.db.partial*`).
    Prefix(PathBuf, String),
}

struct Registered {
    start: SystemTime,
    targets: Vec<(Target, bool)>,
}

fn cleanups() -> &'static Mutex<Option<Registered>> {
    static C: OnceLock<Mutex<Option<Registered>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(None))
}

/// While the returned guard lives, the first Ctrl+C removes the half-written `targets` and ends
/// the process with exit 3 (instead of 130 with partial files under their final names).
pub fn cleanup_on_cancel(targets: Vec<Target>) -> CleanupGuard {
    let targets = targets
        .into_iter()
        .map(|t| {
            let existed = match &t {
                Target::Path(p) => std::fs::symlink_metadata(p).is_ok(),
                Target::Prefix(..) => true,
            };
            (t, existed)
        })
        .collect();
    if let Ok(mut c) = cleanups().lock() {
        *c = Some(Registered {
            // A little slack for file systems with coarse time stamps.
            start: SystemTime::now() - std::time::Duration::from_secs(2),
            targets,
        });
    }
    install();
    CleanupGuard(())
}

/// See [`cleanup_on_cancel`]; dropping it ends the cleanup mode (the output is complete).
pub struct CleanupGuard(());

impl Drop for CleanupGuard {
    fn drop(&mut self) {
        if let Ok(mut c) = cleanups().lock() {
            *c = None;
        }
    }
}

fn remove_any(p: &Path) {
    let _ = match std::fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(p),
        Ok(_) => std::fs::remove_file(p),
        Err(_) => Ok(()),
    };
}

fn with_suffix(p: &Path, suffix: &str) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

fn modified_since(p: &Path, start: SystemTime) -> bool {
    std::fs::symlink_metadata(p)
        .and_then(|m| m.modified())
        .is_ok_and(|t| t >= start)
}

/// In an existing folder: removes files written since `start` and folders that are empty then.
fn remove_written_since(dir: &Path, start: SystemTime) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            remove_written_since(&p, start);
            if modified_since(&p, start) {
                let _ = std::fs::remove_dir(&p);
            }
        } else if modified_since(&p, start) {
            let _ = std::fs::remove_file(&p);
        }
    }
}

fn run_cleanup(r: &Registered) {
    for (t, existed) in &r.targets {
        match t {
            Target::Path(p) => {
                for suffix in [".tmp", "-journal", "-wal", "-shm"] {
                    remove_any(&with_suffix(p, suffix));
                }
                if !existed {
                    remove_any(p);
                } else if p.is_dir() {
                    remove_written_since(p, r.start);
                }
            }
            Target::Prefix(dir, prefix) => {
                for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                    if e.file_name().to_string_lossy().starts_with(prefix.as_str())
                        && modified_since(&e.path(), r.start)
                    {
                        remove_any(&e.path());
                    }
                }
            }
        }
    }
}

/// Cleanup mode ([`cleanup_on_cancel`]): remove the partial output and end with exit 3. Twice,
/// because the command keeps writing until the process ends.
fn cancel_with_cleanup() -> bool {
    let Ok(c) = cleanups().lock() else {
        return false;
    };
    let Some(r) = c.as_ref() else {
        return false;
    };
    eprintln!("flowN6: cancelled, removing the partial output …");
    run_cleanup(r);
    run_cleanup(r);
    eprintln!("flowN6: cancelled");
    flown6_guard::clean_exit();
    std::process::exit(crate::out::EXIT_ABORT);
}

/// First signal: cancel in an orderly way. Second: end immediately.
fn on_signal() {
    if !shared().load(Ordering::Relaxed) && cancel_with_cleanup() {
        return;
    }
    if shared().swap(true, Ordering::Relaxed) || ACTIVE.load(Ordering::Relaxed) == 0 {
        // Regular end for a supervisor (no crash, no restart).
        flown6_guard::clean_exit();
        std::process::exit(crate::out::EXIT_ABORT);
    }
    // A supervised child gets Ctrl+C together with its parent (same process group / console);
    // the parent reports it once and passes it on via the lifeline.
    if flown6_guard::supervised() && std::env::var_os(crate::cmd::run::ENV_LIFELINE).is_some() {
        return;
    }
    eprintln!(
        "flowN6: cancellation requested, cleaning up … (press Ctrl+C again to exit immediately)"
    );
}

#[cfg(unix)]
async fn listen(ready: std::sync::mpsc::Sender<()>) {
    use tokio::signal::unix::{SignalKind, signal};
    let (Ok(mut int), Ok(mut term)) = (
        signal(SignalKind::interrupt()),
        signal(SignalKind::terminate()),
    ) else {
        return;
    };
    let _ = ready.send(());
    loop {
        tokio::select! {
            _ = int.recv() => {}
            _ = term.recv() => {}
        }
        on_signal();
    }
}

#[cfg(windows)]
async fn listen(ready: std::sync::mpsc::Sender<()>) {
    use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close};
    let (Ok(mut c), Ok(mut brk), Ok(mut close)) = (ctrl_c(), ctrl_break(), ctrl_close()) else {
        return;
    };
    let _ = ready.send(());
    loop {
        tokio::select! {
            _ = c.recv() => {}
            _ = brk.recv() => {}
            _ = close.recv() => {}
        }
        on_signal();
    }
}

#[cfg(not(any(unix, windows)))]
async fn listen(_ready: std::sync::mpsc::Sender<()>) {}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_removes_only_new_output() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path();
        let old_file = p.join("old.jsonl");
        std::fs::write(&old_file, b"old").unwrap();
        let old_dir = p.join("html");
        std::fs::create_dir_all(old_dir.join("media")).unwrap();
        std::fs::write(old_dir.join("keep.txt"), b"x").unwrap();
        let past = SystemTime::now() - std::time::Duration::from_secs(3600);
        for f in [old_dir.join("keep.txt"), old_file.clone()] {
            std::fs::File::options()
                .write(true)
                .open(&f)
                .unwrap()
                .set_modified(past)
                .unwrap();
        }
        let reg = Registered {
            start: SystemTime::now() - std::time::Duration::from_secs(2),
            targets: vec![
                (Target::Path(old_file.clone()), true),
                (Target::Path(p.join("new.jsonl")), false),
                (Target::Path(old_dir.clone()), true),
                (
                    Target::Prefix(p.to_path_buf(), "fall.index.db.partial".into()),
                    true,
                ),
            ],
        };
        std::fs::write(p.join("old.jsonl.tmp"), b"half").unwrap();
        std::fs::write(p.join("new.jsonl"), b"half").unwrap();
        std::fs::write(old_dir.join("case.db"), b"half").unwrap();
        std::fs::write(old_dir.join("media/m1"), b"half").unwrap();
        std::fs::write(p.join("fall.index.db.partial.fts"), b"half").unwrap();
        run_cleanup(&reg);
        assert_eq!(std::fs::read(&old_file).unwrap(), b"old");
        assert!(!p.join("old.jsonl.tmp").exists());
        assert!(!p.join("new.jsonl").exists());
        assert!(old_dir.join("keep.txt").exists());
        assert!(!old_dir.join("case.db").exists());
        assert!(!old_dir.join("media/m1").exists());
        assert!(!p.join("fall.index.db.partial.fts").exists());
    }
}
