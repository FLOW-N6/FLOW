//! Status files of runs (ADR 0014): `<config>/runs/<id>.json`, one per run.
//!
//! Whoever executes a run (Processing, `flowN6 run`, FLOW Identify) writes state, phase and progress
//! with [`Tracker`], plus a heartbeat every 5 s (`updatedMs`). Writes are atomic (temporary
//! file + rename), so a reader never sees half a file. FLOW only reads the files ([`list`]) and
//! detects orphaned runs: state `running`, but the process is no longer alive or the heartbeat
//! stops (modelled on `import_heartbeat_at` of the canonical data layer, §3.0: 3 minutes without
//! a heartbeat = crashed).
//!
//! The files are a convenience: errors while writing never abort a run.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

/// Version of the file format.
pub const FORMAT_VERSION: u32 = 1;
/// Heartbeat after at most this many milliseconds.
pub const HEARTBEAT_MS: i64 = 5_000;
/// No heartbeat for this long: check the process (same computer).
const CHECK_PID_AFTER_MS: i64 = 15_000;
/// No heartbeat for this long: interrupted, even if the process cannot be checked.
pub const STALE_MS: i64 = 180_000;
/// Write at most this often during a run (except on a phase change).
const WRITE_EVERY: Duration = Duration::from_millis(500);
/// Finished entries that are removed automatically when a run starts.
pub const PRUNE_AGE_MS: i64 = 30 * 24 * 3600 * 1000;
pub const PRUNE_KEEP: usize = 200;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    /// Description files the run has already started (in catalog order).
    #[serde(default)]
    pub current: u64,
    /// Description files in total; 0 = unknown.
    #[serde(default)]
    pub total: u64,
    /// `current / total` in percent, in the phase `extract` and after. In the phase `carve`
    /// (ADR 0028) the share of the unallocated space of the area in `step` already searched.
    #[serde(default)]
    pub percent: Option<f64>,
    /// Jobs (description file × source file) of the description files started so far.
    #[serde(default)]
    pub files: u64,
    /// Files in the image.
    #[serde(default)]
    pub image_files: Option<u64>,
}

/// Content of a status file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RunStatus {
    pub version: u32,
    pub id: String,
    pub pid: u32,
    /// Host name; the process check only applies on the same computer (portable folder on USB).
    #[serde(default)]
    pub host: String,
    /// `processing`, `cli` (`flowN6 run`), `analyse` (FLOW Identify) or `image` (image creation).
    pub program: String,
    pub image: String,
    /// Case file (Processing, CLI) or staging folder (FLOW Identify).
    #[serde(default)]
    pub output: Option<String>,
    pub started_ms: i64,
    /// Heartbeat.
    pub updated_ms: i64,
    #[serde(default)]
    pub finished_ms: Option<i64>,
    /// `running`, `done`, `failed`, `cancelled`; when reading also `interrupted`.
    pub state: String,
    /// `start`, `catalog`, `image`, `carve`, `extract`, `untouched`, `finish`, `media`, `agent`,
    /// `asking`, `end`.
    pub phase: String,
    /// Current step, e.g. the description file; during carving the area being searched.
    #[serde(default)]
    pub step: Option<String>,
    #[serde(default)]
    pub progress: Progress,
    /// Artifacts in the result (after completion).
    #[serde(default)]
    pub artifacts: Option<u64>,
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub error: Option<String>,
    /// State `cancelled`: who asked for it (`user`, with a paired orchestrator `orchestrator`,
    /// ADR 0034); missing for runs stopped by the program itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancelled_by: Option<serde_json::Value>,
}

/// Folder of the status files in the configuration folder.
pub fn runs_dir(config_dir: &Path) -> PathBuf {
    config_dir.join("runs")
}

/// Only identifiers made of letters, digits and `-` (no path).
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

pub fn host_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|s| s.trim().to_string())
        })
        .unwrap_or_default()
}

pub use crate::launcher::write_atomic;

fn now_ms() -> i64 {
    crate::time::now_ms()
}

// ------------------------------------------------------------------ Writing

struct Inner {
    path: PathBuf,
    status: Mutex<RunStatus>,
    last_write: Mutex<Option<Instant>>,
    /// Description file → position in the catalog (for the progress).
    descriptions: Mutex<HashMap<String, u64>>,
    done: AtomicBool,
}

impl Inner {
    fn write(&self, st: &RunStatus) {
        // One writer after the other. An intermediate state (heartbeat, progress) whose turn only
        // comes after completion must not overwrite the final file: otherwise a finished run
        // would still show as `running` and later count as interrupted.
        let mut w = self.last_write.lock().unwrap_or_else(|e| e.into_inner());
        if st.state == "running" && self.done.load(Ordering::SeqCst) {
            return;
        }
        if let Ok(b) = serde_json::to_vec_pretty(st) {
            let _ = write_atomic(&self.path, &b);
        }
        *w = Some(Instant::now());
    }

    /// Changes the status; written on a phase change or at most every 500 ms.
    fn update(&self, f: impl FnOnce(&mut RunStatus)) {
        let Ok(mut st) = self.status.lock() else {
            return;
        };
        if st.state != "running" {
            return;
        }
        let phase = st.phase.clone();
        f(&mut st);
        st.updated_ms = now_ms();
        let due = self
            .last_write
            .lock()
            .map(|w| w.is_none_or(|t| t.elapsed() >= WRITE_EVERY))
            .unwrap_or(true);
        if due || st.phase != phase || st.state != "running" {
            let snapshot = st.clone();
            drop(st);
            self.write(&snapshot);
        }
    }
}

/// Reports a run in a status file. Without a configuration folder it does nothing.
/// If the run ends without [`Tracker::finish`] (panic, early return), it counts as failed.
pub struct Tracker {
    inner: Option<Arc<Inner>>,
}

impl Tracker {
    /// Creates the status file (state `running`, phase `start`) and starts the heartbeat.
    /// Also cleans up old finished entries ([`prune`]).
    pub fn start(
        config_dir: Option<&Path>,
        program: &str,
        image: &str,
        output: Option<&str>,
    ) -> Tracker {
        if std::env::var_os("FLOWN6_NO_RUN_STATUS").is_some_and(|v| !v.is_empty()) {
            return Tracker { inner: None };
        }
        let Some(dir) = config_dir.map(runs_dir) else {
            return Tracker { inner: None };
        };
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let started = now_ms();
        let id = format!(
            "{started}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        );
        let status = RunStatus {
            version: FORMAT_VERSION,
            id: id.clone(),
            pid: std::process::id(),
            host: host_name(),
            program: program.to_string(),
            image: image.to_string(),
            output: output.map(str::to_string),
            started_ms: started,
            updated_ms: started,
            finished_ms: None,
            state: "running".into(),
            phase: "start".into(),
            step: None,
            progress: Progress::default(),
            artifacts: None,
            exit_code: None,
            error: None,
            cancelled_by: None,
        };
        let _ = prune(&dir, started, PRUNE_AGE_MS, PRUNE_KEEP);
        let inner = Arc::new(Inner {
            path: dir.join(format!("{id}.json")),
            status: Mutex::new(status.clone()),
            last_write: Mutex::new(None),
            descriptions: Mutex::new(HashMap::new()),
            done: AtomicBool::new(false),
        });
        inner.write(&status);
        let weak: Weak<Inner> = Arc::downgrade(&inner);
        let _ = std::thread::Builder::new()
            .name("flown6-run-status".into())
            .spawn(move || heartbeat(&weak));
        Tracker { inner: Some(inner) }
    }

    pub fn id(&self) -> Option<String> {
        self.inner
            .as_ref()
            .and_then(|i| i.status.lock().ok().map(|s| s.id.clone()))
    }

    /// Description files of the run in catalog order (total and position for the progress).
    pub fn set_descriptions<'a>(&self, ids: impl IntoIterator<Item = &'a str>) {
        let Some(i) = &self.inner else { return };
        let map: HashMap<String, u64> = ids
            .into_iter()
            .enumerate()
            .map(|(n, id)| (id.to_string(), n as u64))
            .collect();
        let total = map.len() as u64;
        if let Ok(mut d) = i.descriptions.lock() {
            *d = map;
        }
        i.update(|s| s.progress.total = total);
    }

    pub fn phase(&self, phase: &str) {
        if let Some(i) = &self.inner {
            i.update(|s| {
                s.phase = phase.to_string();
                if phase != "extract" {
                    s.step = None;
                }
            });
        }
    }

    /// General progress (e.g. image creation): phase, percent and a short step.
    pub fn progress(&self, phase: &str, percent: Option<f64>, step: Option<String>) {
        if let Some(i) = &self.inner {
            i.update(|s| {
                s.phase = phase.to_string();
                s.progress.percent = percent.map(|p| p.clamp(0.0, 100.0));
                s.step = step;
            });
        }
    }

    /// Evaluates a progress message of the engine or of carving (the same lines as in the
    /// log).
    pub fn observe(&self, msg: &str) {
        let Some(i) = &self.inner else { return };
        let ev = parse_message(msg, |id| {
            i.descriptions.lock().ok().and_then(|d| d.get(id).copied())
        });
        if let Some(ev) = ev {
            i.update(|s| ev.apply(&mut s.phase, &mut s.step, &mut s.progress));
        }
    }

    /// Who asked for the cancellation (written with [`Tracker::finish`]).
    pub fn cancelled_by(&self, by: Option<serde_json::Value>) {
        if let Some(i) = &self.inner
            && let Ok(mut st) = i.status.lock()
        {
            st.cancelled_by = by;
        }
    }

    /// Completes the run: `done`, `failed` or `cancelled`.
    pub fn finish(
        &self,
        state: &str,
        artifacts: Option<u64>,
        exit_code: Option<i32>,
        error: Option<String>,
    ) {
        let Some(i) = &self.inner else { return };
        if i.done.swap(true, Ordering::SeqCst) {
            return;
        }
        let Ok(mut st) = i.status.lock() else { return };
        let now = now_ms();
        st.state = state.to_string();
        st.phase = "end".into();
        st.step = None;
        st.updated_ms = now;
        st.finished_ms = Some(now);
        st.artifacts = artifacts;
        st.exit_code = exit_code;
        st.error = error;
        if state == "done" && st.progress.total > 0 {
            st.progress.current = st.progress.total;
            st.progress.percent = Some(100.0);
        }
        let snapshot = st.clone();
        drop(st);
        i.write(&snapshot);
    }
}

impl Drop for Tracker {
    fn drop(&mut self) {
        if self
            .inner
            .as_ref()
            .is_some_and(|i| !i.done.load(Ordering::SeqCst))
        {
            self.finish(
                "failed",
                None,
                None,
                Some("The run ended without finishing".into()),
            );
        }
    }
}

fn heartbeat(weak: &Weak<Inner>) {
    loop {
        std::thread::sleep(Duration::from_millis(500));
        let Some(i) = weak.upgrade() else { return };
        if i.done.load(Ordering::SeqCst) {
            return;
        }
        let due = i
            .last_write
            .lock()
            .map(|w| w.is_none_or(|t| t.elapsed() >= Duration::from_millis(HEARTBEAT_MS as u64)))
            .unwrap_or(false);
        if due {
            let snapshot = i.status.lock().ok().map(|mut s| {
                s.updated_ms = now_ms();
                s.clone()
            });
            if let Some(s) = snapshot.filter(|s| s.state == "running") {
                i.write(&s);
            }
        }
    }
}

fn percent(current: u64, total: u64) -> f64 {
    if total == 0 {
        return 0.0;
    }
    ((current as f64 / total as f64) * 1000.0).round() / 10.0
}

#[derive(Debug, PartialEq)]
enum Event {
    ImageFiles(u64),
    Description {
        id: String,
        index: u64,
        files: u64,
    },
    Phase(&'static str),
    /// Carving (ADR 0028): area being searched and share in percent (100 = area done).
    Carve {
        what: String,
        percent: f64,
    },
    /// Copying media into the media store: share of the media checked.
    Media(f64),
}

impl Event {
    /// Applies the event to phase, step and progress.
    fn apply(self, phase: &mut String, step: &mut Option<String>, progress: &mut Progress) {
        match self {
            Event::ImageFiles(n) => {
                *phase = "extract".into();
                // Step and percent of carving no longer apply.
                *step = None;
                progress.image_files = Some(n);
                progress.percent = (progress.total > 0).then_some(0.0);
            }
            Event::Description { id, index, files } => {
                *phase = "extract".into();
                *step = Some(id);
                progress.current = index;
                progress.files += files;
                if progress.total > 0 {
                    progress.percent = Some(percent(index, progress.total));
                }
            }
            Event::Phase(p) => {
                *phase = p.to_string();
                *step = None;
                if progress.total > 0 {
                    progress.current = progress.total;
                    progress.percent = Some(100.0);
                }
            }
            Event::Carve { what, percent } => {
                *phase = "carve".into();
                *step = Some(what);
                progress.percent = Some(percent.clamp(0.0, 100.0));
            }
            Event::Media(percent) => {
                *phase = "media".into();
                *step = None;
                progress.percent = Some(percent.clamp(0.0, 100.0));
            }
        }
    }
}

/// Phase, step and progress of a run in memory: the same evaluation of messages as
/// [`Tracker::observe`], for front ends that execute the run themselves (Processing) and should
/// not depend on the status file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Live {
    pub phase: String,
    pub step: Option<String>,
    pub progress: Progress,
    descriptions: HashMap<String, u64>,
}

impl Live {
    /// Like [`Tracker::set_descriptions`].
    pub fn set_descriptions<'a>(&mut self, ids: impl IntoIterator<Item = &'a str>) {
        self.descriptions = ids
            .into_iter()
            .enumerate()
            .map(|(n, id)| (id.to_string(), n as u64))
            .collect();
        self.progress.total = self.descriptions.len() as u64;
    }

    /// Like [`Tracker::phase`].
    pub fn phase(&mut self, phase: &str) {
        self.phase = phase.to_string();
        if phase != "extract" {
            self.step = None;
        }
    }

    /// Like [`Tracker::observe`].
    pub fn observe(&mut self, msg: &str) {
        if let Some(ev) = parse_message(msg, |id| self.descriptions.get(id).copied()) {
            ev.apply(&mut self.phase, &mut self.step, &mut self.progress);
        }
    }
}

/// Carving messages written while opening the image (`flown6_image`, ADR 0028):
/// `Carving <what>: searching <size> of unallocated space …`, `Carving <what>: 37 %`,
/// `Carving <what>: 12 files` or `… 12 complete files, 3 fragments`. The German wording of
/// older engine versions (`… unbelegt werden durchsucht …`, `12 Dateien`,
/// `12 vollständige Dateien, 3 Fragmente`) is still recognised.
fn parse_carving(msg: &str) -> Option<Event> {
    let (what, rest) = msg.strip_prefix("Carving ")?.rsplit_once(": ")?;
    if what.is_empty() {
        return None;
    }
    let percent = if let Some(p) = rest.strip_suffix(" %") {
        p.trim().replace(',', ".").parse::<f64>().ok()?
    } else if (rest.starts_with("searching ") && rest.ends_with("of unallocated space …"))
        || rest.ends_with("werden durchsucht …")
    {
        0.0
    } else {
        // End of the area: `<n> file(s)` or `<n> complete file(s), <m> fragment(s)` (before
        // 2026-11-26 without "(s)").
        let (n, tail) = rest.split_once(' ')?;
        n.parse::<u64>().ok()?;
        if !(tail == "files"
            || tail == "file(s)"
            || tail.starts_with("complete files")
            || tail.starts_with("complete file(s)")
            || tail == "Dateien"
            || tail.starts_with("vollständige Dateien"))
        {
            return None;
        }
        100.0
    };
    if !percent.is_finite() {
        return None;
    }
    Some(Event::Carve {
        what: what.to_string(),
        percent,
    })
}

/// Recognises the messages of the engine (`flown6_engine::run`) and of carving while opening the
/// image from which the progress follows. German messages of older engine versions are still
/// recognised.
fn parse_message(msg: &str, index_of: impl Fn(&str) -> Option<u64>) -> Option<Event> {
    if msg.starts_with("Carving ") {
        return parse_carving(msg);
    }
    // `flown6_engine::media_store`: `Media: <i> of <total> checked, <n> copied`.
    if let Some(rest) = msg.strip_prefix("Media: ") {
        let (i, rest) = rest.split_once(" of ")?;
        let (total, _) = rest.split_once(' ')?;
        let (i, total) = (i.parse::<u64>().ok()?, total.parse::<u64>().ok()?);
        return (total > 0).then(|| Event::Media(percent(i, total)));
    }
    if msg.starts_with("Grouping untouched files")
        || msg.starts_with("Unberührte Dateien werden gruppiert")
    {
        return Some(Event::Phase("untouched"));
    }
    if msg.starts_with("Finishing the case file") || msg.starts_with("Case-File wird abgeschlossen")
    {
        return Some(Event::Phase("finish"));
    }
    if let Some((n, rest)) = msg.split_once(' ')
        && (rest.starts_with("files in the image") || rest.starts_with("Dateien im Image"))
        && let Ok(n) = n.parse()
    {
        return Some(Event::ImageFiles(n));
    }
    let (id, rest) = msg.rsplit_once(": ")?;
    let files = rest
        .strip_suffix(" file(s)")
        .or_else(|| rest.strip_suffix(" Datei(en)"))?
        .parse()
        .ok()?;
    let index = index_of(id)?;
    Some(Event::Description {
        id: id.to_string(),
        index,
        files,
    })
}

// ------------------------------------------------------------------ Reading

/// Is the process alive? `None`: cannot be checked here. A system call, no helper program
/// (`tasklist` took up to a second on Windows and opened a process per orphan check).
pub fn pid_alive(pid: u32) -> Option<bool> {
    if cfg!(target_os = "linux") {
        return Some(Path::new(&format!("/proc/{pid}")).exists());
    }
    pid_alive_os(pid)
}

#[cfg(unix)]
fn pid_alive_os(pid: u32) -> Option<bool> {
    let pid = libc::pid_t::try_from(pid).ok()?;
    // Signal 0: only the checks. EPERM = exists, but belongs to someone else.
    // SAFETY: kill with signal 0 sends nothing; it has no memory effects.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return Some(true);
    }
    match std::io::Error::last_os_error().raw_os_error() {
        Some(libc::EPERM) => Some(true),
        Some(libc::ESRCH) => Some(false),
        _ => None,
    }
}

#[cfg(windows)]
fn pid_alive_os(pid: u32) -> Option<bool> {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, GetLastError, STILL_ACTIVE,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: plain Win32 calls with a handle that is checked and closed here.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            // No such process (ERROR_INVALID_PARAMETER) – or one we may not open, which exists.
            return Some(GetLastError() == ERROR_ACCESS_DENIED);
        }
        let mut code = 0u32;
        let ok = GetExitCodeProcess(h, &mut code) != 0;
        CloseHandle(h);
        // The process object outlives the process while handles are open: exited = not alive.
        ok.then_some(code == STILL_ACTIVE as u32)
    }
}

#[cfg(not(any(unix, windows)))]
fn pid_alive_os(_pid: u32) -> Option<bool> {
    None
}

/// State when reading: `running` becomes `interrupted` if the run is orphaned.
pub fn effective_state(
    s: &RunStatus,
    now: i64,
    host: &str,
    alive: impl Fn(u32) -> Option<bool>,
) -> String {
    if s.state != "running" {
        return s.state.clone();
    }
    // Values from the file: do not overflow if it contains nonsense.
    let silent = now.saturating_sub(s.updated_ms);
    if silent > STALE_MS {
        return "interrupted".into();
    }
    if silent > CHECK_PID_AFTER_MS
        && (s.host.is_empty() || s.host == host)
        && alive(s.pid) == Some(false)
    {
        return "interrupted".into();
    }
    "running".into()
}

/// All readable status files, newest first; `state` is already [`effective_state`].
pub fn list(dir: &Path) -> Vec<RunStatus> {
    let now = now_ms();
    let host = host_name();
    let mut out: Vec<RunStatus> = read_all(dir)
        .into_iter()
        .map(|(_, mut s)| {
            s.state = effective_state(&s, now, &host, pid_alive);
            s
        })
        .collect();
    out.sort_by(|a, b| b.started_ms.cmp(&a.started_ms).then(b.id.cmp(&a.id)));
    out
}

/// Finished status files as last read, by path with size and modification time: FLOW lists the
/// runs every second while one is running, and finished ones (most of them) no longer change.
type ReadCache = Mutex<HashMap<PathBuf, (u64, std::time::SystemTime, RunStatus)>>;

fn read_all(dir: &Path) -> Vec<(PathBuf, RunStatus)> {
    static CACHE: std::sync::OnceLock<ReadCache> = std::sync::OnceLock::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return vec![];
    };
    let cache = CACHE.get_or_init(Default::default);
    let mut out = Vec::new();
    for e in rd.filter_map(|e| e.ok()) {
        let p = e.path();
        if !(p.extension().is_some_and(|x| x == "json")
            && p.file_stem()
                .is_some_and(|s| valid_id(&s.to_string_lossy())))
        {
            continue;
        }
        let stamp = e
            .metadata()
            .ok()
            .and_then(|m| Some((m.len(), m.modified().ok()?)));
        if let Some((len, mtime)) = stamp
            && let Some(s) = cache.lock().ok().and_then(|c| {
                c.get(&p)
                    .filter(|x| x.0 == len && x.1 == mtime)
                    .map(|x| x.2.clone())
            })
        {
            out.push((p, s));
            continue;
        }
        let Some(s) = std::fs::read(&p)
            .ok()
            .and_then(|b| serde_json::from_slice::<RunStatus>(&b).ok())
        else {
            continue;
        };
        // Running ones are rewritten all the time: always read them fresh.
        if let Some((len, mtime)) = stamp
            && s.state != "running"
            && let Ok(mut c) = cache.lock()
        {
            if c.len() > 4096 {
                c.clear();
            }
            c.insert(p.clone(), (len, mtime, s.clone()));
        }
        out.push((p, s));
    }
    out
}

/// Removes an entry; a running (not orphaned) one stays.
pub fn remove(dir: &Path, id: &str) -> Result<bool, String> {
    if !valid_id(id) {
        return Err("Invalid identifier".into());
    }
    let p = dir.join(format!("{id}.json"));
    let Ok(b) = std::fs::read(&p) else {
        return Ok(false);
    };
    if let Ok(s) = serde_json::from_slice::<RunStatus>(&b)
        && effective_state(&s, now_ms(), &host_name(), pid_alive) == "running"
    {
        return Err("The run is still active.".into());
    }
    std::fs::remove_file(&p).map_err(|e| e.to_string())?;
    Ok(true)
}

/// Removes finished entries older than `max_age_ms` and all beyond the `keep` newest.
/// Running ones stay. Returns the number of removed entries.
pub fn prune(dir: &Path, now: i64, max_age_ms: i64, keep: usize) -> usize {
    let host = host_name();
    let mut finished: Vec<(PathBuf, RunStatus)> = read_all(dir)
        .into_iter()
        .filter(|(_, s)| effective_state(s, now, &host, pid_alive) != "running")
        .collect();
    finished.sort_by_key(|f| std::cmp::Reverse(f.1.started_ms));
    let mut removed = 0;
    for (n, (p, s)) in finished.iter().enumerate() {
        let end = s.finished_ms.unwrap_or(s.updated_ms);
        if (n >= keep || now.saturating_sub(end) > max_age_ms) && std::fs::remove_file(p).is_ok() {
            removed += 1;
        }
    }
    // Leftover temporary files (crash between writing and renaming).
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.filter_map(|e| e.ok()) {
            let name = e.file_name().to_string_lossy().into_owned();
            let old = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|d| d > Duration::from_secs(3600));
            if name.starts_with('.') && name.ends_with(".tmp") && old {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn status(id: &str, state: &str, started: i64, updated: i64) -> RunStatus {
        RunStatus {
            version: FORMAT_VERSION,
            id: id.into(),
            pid: 1,
            host: "h".into(),
            program: "processing".into(),
            image: "img".into(),
            output: None,
            started_ms: started,
            updated_ms: updated,
            finished_ms: (state != "running").then_some(updated),
            state: state.into(),
            phase: "extract".into(),
            step: None,
            progress: Progress::default(),
            artifacts: None,
            exit_code: None,
            error: None,
            cancelled_by: None,
        }
    }

    #[test]
    fn messages_give_progress() {
        let idx = |id: &str| match id {
            "android/com.whatsapp/messages" => Some(3),
            _ => None,
        };
        assert_eq!(
            parse_message(
                "3004 files in the image (directory), 318 description files, 8 threads (ssd), hashes sha256",
                idx
            ),
            Some(Event::ImageFiles(3004))
        );
        assert_eq!(
            parse_message("android/com.whatsapp/messages: 2 file(s)", idx),
            Some(Event::Description {
                id: "android/com.whatsapp/messages".into(),
                index: 3,
                files: 2
            })
        );
        assert_eq!(parse_message("unknown/x: 2 file(s)", idx), None);
        assert_eq!(
            parse_message("Finishing the case file (indexes, full-text search) …", idx),
            Some(Event::Phase("finish"))
        );
        assert_eq!(parse_message("Warning: broken: 3 file(s)", idx), None);
        // Messages of older (German) engine versions.
        assert_eq!(
            parse_message(
                "3004 Dateien im Image (directory), 318 Beschreibungsfiles, 8 Threads (ssd), Hashes sha256",
                idx
            ),
            Some(Event::ImageFiles(3004))
        );
        assert_eq!(
            parse_message("android/com.whatsapp/messages: 2 Datei(en)", idx),
            Some(Event::Description {
                id: "android/com.whatsapp/messages".into(),
                index: 3,
                files: 2
            })
        );
        assert_eq!(
            parse_message(
                "Case-File wird abgeschlossen (Indizes, Volltextsuche) …",
                idx
            ),
            Some(Event::Phase("finish"))
        );
    }

    /// Carving messages (ADR 0028) as `flown6_image` writes them while opening the image.
    #[test]
    fn carving_messages_give_phase_step_and_percent() {
        let idx = |_: &str| None;
        let carve = |what: &str, percent: f64| {
            Some(Event::Carve {
                what: what.into(),
                percent,
            })
        };
        assert_eq!(
            parse_message(
                "Carving p2 (NTFS): searching 1.5 GiB of unallocated space …",
                idx
            ),
            carve("p2 (NTFS)", 0.0)
        );
        assert_eq!(
            parse_message("Carving p2 (NTFS): 37 %", idx),
            carve("p2 (NTFS)", 37.0)
        );
        assert_eq!(
            parse_message("Carving p2 (NTFS): 12 file(s)", idx),
            carve("p2 (NTFS)", 100.0)
        );
        assert_eq!(
            parse_message(
                "Carving image (no file system): 4 complete file(s), 2 fragment(s)",
                idx
            ),
            carve("image (no file system)", 100.0)
        );
        assert_eq!(
            parse_message("Media: 250 of 1000 checked, 12 copied", idx),
            Some(Event::Media(25.0))
        );
        // Wording before 2026-11-26.
        assert_eq!(
            parse_message("Carving p2 (NTFS): 12 files", idx),
            carve("p2 (NTFS)", 100.0)
        );
        assert_eq!(
            parse_message(
                "Carving image (no file system): 4 complete files, 2 fragments",
                idx
            ),
            carve("image (no file system)", 100.0)
        );
        // German wording of older engine versions.
        assert_eq!(
            parse_message(
                "Carving p2 (NTFS): 1.5 GiB unbelegt werden durchsucht …",
                idx
            ),
            carve("p2 (NTFS)", 0.0)
        );
        assert_eq!(
            parse_message(
                "Carving Image (ohne Dateisystem): 4 vollständige Dateien, 2 Fragmente",
                idx
            ),
            carve("Image (ohne Dateisystem)", 100.0)
        );
        // A colon in the label does not split.
        assert_eq!(
            parse_message("Carving p1: Data (FAT32): 5 %", idx),
            carve("p1: Data (FAT32)", 5.0)
        );
        for other in [
            "Carving",
            "Carving : 5 %",
            "Carving p2: many %",
            "Carving p2: NaN %",
            "Carving p2: anything",
            "Carving p2: 3 files skipped",
            "Carving cancelled",
        ] {
            assert_eq!(parse_message(other, idx), None, "{other}");
        }
    }

    #[test]
    fn carving_progress_reaches_the_status_file_and_ends_with_the_engine() {
        let dir = tempfile::tempdir().unwrap();
        let t = Tracker::start(Some(dir.path()), "cli", "/img/a.dd", Some("/c/case.db"));
        t.set_descriptions(["a/x/one", "a/x/two"]);
        t.phase("carve");
        let read = || list(&runs_dir(dir.path())).remove(0);
        assert_eq!(read().phase, "carve");
        assert_eq!(read().progress.percent, None);
        t.observe("Carving p2 (NTFS): searching 2.0 GiB of unallocated space …");
        std::thread::sleep(WRITE_EVERY + Duration::from_millis(50));
        t.observe("Carving p2 (NTFS): 37 %");
        let s = read();
        assert_eq!(
            (s.phase.as_str(), s.step.as_deref(), s.progress.percent),
            ("carve", Some("p2 (NTFS)"), Some(37.0))
        );
        // The engine starts: step and percent of carving no longer apply.
        t.observe(
            "12 files in the image (raw), 2 description files, 8 threads (ssd), hashes sha256",
        );
        let s = read();
        assert_eq!(
            (s.phase.as_str(), s.step.as_deref(), s.progress.percent),
            ("extract", None, Some(0.0))
        );
        t.finish("done", Some(1), Some(0), None);
    }

    #[test]
    fn live_progress_follows_the_same_messages() {
        let mut l = Live::default();
        l.set_descriptions(["a/x/one", "a/x/two"]);
        l.phase("image");
        assert_eq!((l.phase.as_str(), l.progress.percent), ("image", None));
        l.phase("carve");
        l.observe("Carving p1 (FAT16): 80 %");
        assert_eq!(
            (l.phase.as_str(), l.step.as_deref(), l.progress.percent),
            ("carve", Some("p1 (FAT16)"), Some(80.0))
        );
        l.observe("Carving p1 (FAT16): 3 files");
        assert_eq!(l.progress.percent, Some(100.0));
        l.observe("5 files in the image (raw), 2 description files");
        assert_eq!((l.phase.as_str(), l.step.as_deref()), ("extract", None));
        l.observe("a/x/two: 4 file(s)");
        assert_eq!(
            (l.step.as_deref(), l.progress.percent, l.progress.files),
            (Some("a/x/two"), Some(50.0), 4)
        );
        l.phase("media");
        assert_eq!((l.phase.as_str(), l.step.as_deref()), ("media", None));
    }

    #[test]
    fn orphaned_runs_are_interrupted() {
        let now = 1_000_000_000;
        let fresh = status("a", "running", now - 1000, now - 1000);
        assert_eq!(
            effective_state(&fresh, now, "h", |_| Some(false)),
            "running"
        );
        let quiet = status("b", "running", now - 60_000, now - 20_000);
        assert_eq!(effective_state(&quiet, now, "h", |_| Some(true)), "running");
        assert_eq!(
            effective_state(&quiet, now, "h", |_| Some(false)),
            "interrupted"
        );
        // Other computer: PID is meaningless, only the missing heartbeat counts.
        assert_eq!(
            effective_state(&quiet, now, "anders", |_| Some(false)),
            "running"
        );
        let stale = status("c", "running", now - 600_000, now - STALE_MS - 1);
        assert_eq!(
            effective_state(&stale, now, "anders", |_| None),
            "interrupted"
        );
        let done = status("d", "done", now - 600_000, now - 500_000);
        assert_eq!(effective_state(&done, now, "h", |_| Some(false)), "done");
    }

    #[test]
    fn tracker_writes_atomically_and_finishes() {
        let dir = tempfile::tempdir().unwrap();
        let t = Tracker::start(
            Some(dir.path()),
            "processing",
            "/img.E01",
            Some("/f/case.db"),
        );
        let id = t.id().unwrap();
        assert!(valid_id(&id));
        let file = dir.path().join("runs").join(format!("{id}.json"));
        let s: RunStatus = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!((s.state.as_str(), s.phase.as_str()), ("running", "start"));
        assert_eq!(s.pid, std::process::id());
        t.set_descriptions(["a/x", "b/y", "c/z", "d/w"]);
        t.observe("10 files in the image (directory), 4 description files");
        t.observe("c/z: 3 file(s)");
        // A phase change is written immediately.
        t.phase("media");
        let s: RunStatus = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(s.phase, "media");
        assert_eq!(s.progress.total, 4);
        assert_eq!(s.progress.image_files, Some(10));
        t.finish("done", Some(42), None, None);
        let s: RunStatus = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(s.state, "done");
        assert_eq!(s.artifacts, Some(42));
        assert_eq!(s.progress.percent, Some(100.0));
        assert!(s.finished_ms.is_some());
        // No temporary files left.
        let names: Vec<String> = std::fs::read_dir(dir.path().join("runs"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec![format!("{id}.json")]);
        let listed = list(&dir.path().join("runs"));
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].state, "done");
    }

    /// A heartbeat that took its snapshot before completion and only writes afterwards leaves
    /// the file of the finished run untouched.
    #[test]
    fn late_heartbeat_does_not_overwrite_the_final_state() {
        let dir = tempfile::tempdir().unwrap();
        let t = Tracker::start(Some(dir.path()), "processing", "img", None);
        let inner = t.inner.as_ref().unwrap().clone();
        let running = inner.status.lock().unwrap().clone();
        assert_eq!(running.state, "running");
        t.finish("done", Some(1), None, None);
        inner.write(&running);
        let s: RunStatus = serde_json::from_slice(&std::fs::read(&inner.path).unwrap()).unwrap();
        assert_eq!(s.state, "done");
        assert_eq!(list(&dir.path().join("runs"))[0].state, "done");
    }

    #[test]
    fn nonsense_times_in_a_status_file_do_not_overflow() {
        let now = 1_000_000_000;
        let mut s = status("x", "running", i64::MIN, i64::MIN);
        assert_eq!(effective_state(&s, now, "h", |_| Some(true)), "interrupted");
        s.updated_ms = i64::MAX;
        assert_eq!(effective_state(&s, now, "h", |_| Some(false)), "running");
        let dir = tempfile::tempdir().unwrap();
        let mut old = status("old", "done", 0, 0);
        old.finished_ms = Some(i64::MIN);
        write_atomic(
            &dir.path().join("old.json"),
            &serde_json::to_vec(&old).unwrap(),
        )
        .unwrap();
        assert_eq!(prune(dir.path(), now, PRUNE_AGE_MS, 10), 1);
    }

    #[test]
    fn tracker_dropped_without_finish_fails() {
        let dir = tempfile::tempdir().unwrap();
        let id = {
            let t = Tracker::start(Some(dir.path()), "cli", "img", None);
            t.observe("x: 1 file(s)");
            t.id().unwrap()
        };
        let s: RunStatus = serde_json::from_slice(
            &std::fs::read(dir.path().join("runs").join(format!("{id}.json"))).unwrap(),
        )
        .unwrap();
        assert_eq!(s.state, "failed");
        assert!(s.error.is_some());
    }

    #[test]
    fn progress_numbers() {
        let dir = tempfile::tempdir().unwrap();
        let t = Tracker::start(Some(dir.path()), "processing", "img", None);
        t.set_descriptions(["a", "b", "c", "d"]);
        t.observe("c: 5 file(s)");
        let s = t.inner.as_ref().unwrap().status.lock().unwrap().clone();
        assert_eq!(s.progress.current, 2);
        assert_eq!(s.progress.percent, Some(50.0));
        assert_eq!(s.progress.files, 5);
        assert_eq!(s.step.as_deref(), Some("c"));
        t.finish("cancelled", None, None, None);
    }

    #[test]
    fn remove_and_prune() {
        let dir = tempfile::tempdir().unwrap();
        let runs = dir.path().join("runs");
        let now = now_ms();
        let write = |s: &RunStatus| {
            write_atomic(
                &runs.join(format!("{}.json", s.id)),
                &serde_json::to_vec(s).unwrap(),
            )
            .unwrap();
        };
        let mut live = status("live", "running", now - 1000, now - 1000);
        live.pid = std::process::id();
        live.host = host_name();
        write(&live);
        write(&status(
            "old",
            "done",
            now - PRUNE_AGE_MS - 10_000,
            now - PRUNE_AGE_MS - 5_000,
        ));
        for n in 0..5 {
            write(&status(
                &format!("r{n}"),
                "failed",
                now - 10_000 + n,
                now - 9_000 + n,
            ));
        }
        assert_eq!(
            remove(&runs, "live"),
            Err("The run is still active.".into())
        );
        assert!(remove(&runs, "../x").is_err());
        assert_eq!(remove(&runs, "r0"), Ok(true));
        assert_eq!(remove(&runs, "r0"), Ok(false));
        // Age > 30 days: gone; of the remaining finished ones the 2 newest stay.
        assert_eq!(prune(&runs, now, PRUNE_AGE_MS, 2), 3);
        let ids: Vec<String> = list(&runs).into_iter().map(|s| s.id).collect();
        assert_eq!(ids, vec!["live", "r4", "r3"]);
    }

    #[test]
    fn own_process_is_alive_and_unused_pid_is_not() {
        assert_eq!(pid_alive(std::process::id()), Some(true));
        // Above the default pid_max (Linux 4 194 304); kill(2) answers ESRCH elsewhere.
        assert_eq!(pid_alive(2_000_000_000), Some(false));
        #[cfg(unix)]
        assert_eq!(pid_alive_os(std::process::id()), Some(true));
    }
}
