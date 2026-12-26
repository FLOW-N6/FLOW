//! Protects a run against broken data (hardening, ADR 0065).
//!
//! Real storage media are more broken than any test collection. A single artifact must neither
//! hang a run nor crash it. There are four building blocks for this:
//!
//! - **Activities with a budget** ([`enter`]): Every risky piece of work (an artifact, a volume, a
//!   preview) runs as an activity with a time and memory budget. If the budget is exceeded,
//!   [`check`] reports an error; readers (see [`GuardedRead`]) then abort and the activity
//!   ends as a file error. The run continues.
//! - **Hard limit in the supervised process**: If an activity still hangs (endless loop without
//!   reading) or its memory grows far beyond the budget, the process exits and records
//!   the cause in the crash journal. Without supervision, only the soft abort applies.
//! - **Supervision with restart** ([`supervise`]): The actual run is a child process. If it
//!   dies (stack overflow, out of memory, access violation, hard limit), the journal tells which
//!   activities were running. These are skipped on the next attempt (unambiguous) or run
//!   alone (suspect, see [`Exclusive`]); the run starts over and runs to completion.
//! - **Compact error log** ([`problems`]): `errors.jsonl` per run, errors of the same kind
//!   grouped and counted.
//! - **Temp-space budget** ([`temp`]): temp copies of evidence count against one budget per
//!   run and stop before the temp folder runs full.

pub mod alloc;
pub mod files;
pub mod problems;
mod supervise;
pub mod temp;

pub use supervise::{Crash, CrashKind, Outcome, Supervised, supervise};

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

/// Environment variable: path of the crash journal (set by the supervisor in the child process).
pub const ENV_JOURNAL: &str = "FLOWN6_GUARD_JOURNAL";
/// Environment variable: path of the list of skipped or suspect activities.
pub const ENV_SKIP: &str = "FLOWN6_GUARD_SKIP";
/// Time budget per artifact in seconds (base value; large files get more, see [`Budget`]).
pub const ENV_TIME: &str = "FLOWN6_JOB_SECONDS";
/// Memory budget per activity in MiB.
pub const ENV_MEMORY: &str = "FLOWN6_JOB_MEMORY_MB";
/// Fault injection for tests (`<kind>:<part of the key>`, kind: `abort`, `stack`, `hang`,
/// `oom`, `panic`): the first matching activity triggers the fault.
pub const ENV_TEST_FAULT: &str = "FLOWN6_GUARD_TEST_FAULT";
/// Grace period of the hard time limit in seconds (default 60).
pub const ENV_GRACE: &str = "FLOWN6_GUARD_GRACE_SECONDS";
/// Exit code of a process that terminated a hanging activity.
pub const EXIT_HUNG: i32 = 87;
/// Deadline of an SQLite connection on image data in seconds (base value, default 300); plus
/// [`ENV_SQLITE_PER_MIB`] per MiB of the database. After that the query is interrupted.
pub const ENV_SQLITE_TIME: &str = "FLOWN6_SQLITE_SECONDS";
/// Additional seconds per MiB of database for SQLite (default 2).
pub const ENV_SQLITE_PER_MIB: &str = "FLOWN6_SQLITE_SECONDS_PER_MIB";
/// Deadline of a LevelDB reader in seconds (base value, default 300); plus
/// [`ENV_LEVELDB_PER_MIB`] per MiB of the directory. After that reading aborts.
pub const ENV_LEVELDB_TIME: &str = "FLOWN6_LEVELDB_SECONDS";
/// Additional seconds per MiB for LevelDB (default 2).
pub const ENV_LEVELDB_PER_MIB: &str = "FLOWN6_LEVELDB_SECONDS_PER_MIB";
/// Default of the database deadlines: base value and seconds per MiB.
pub const READER_BASE_SECONDS: u64 = 300;
pub const READER_SECONDS_PER_MIB: u64 = 2;

/// Base value of the time budget.
const DEFAULT_SECONDS: u64 = 120;
/// Throughput by which large files get more time (bytes per second).
const SLOW_BYTES_PER_SEC: u64 = 8 << 20;
/// At most this much memory per activity, regardless of RAM.
const MAX_MEMORY: u64 = 4 << 30;

/// Time and memory budget of an activity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    pub time: Duration,
    /// Net memory newly allocated by the thread during the activity; 0 = unlimited.
    pub memory: u64,
}

impl Budget {
    /// Budget for work over `bytes` of input data: base value plus time for slow reading.
    pub fn for_bytes(bytes: u64) -> Budget {
        let base = env_u64(ENV_TIME).unwrap_or(DEFAULT_SECONDS);
        Budget {
            time: Duration::from_secs(base.saturating_add(bytes / SLOW_BYTES_PER_SEC)),
            memory: default_memory(),
        }
    }

    /// Fixed time, default memory budget.
    pub fn seconds(s: u64) -> Budget {
        Budget {
            time: Duration::from_secs(s),
            memory: default_memory(),
        }
    }

    /// Without limits (only journal and exclusion after a crash).
    pub fn unlimited() -> Budget {
        Budget {
            time: Duration::MAX,
            memory: 0,
        }
    }
}

fn env_u64(name: &str) -> Option<u64> {
    std::env::var(name).ok()?.trim().parse().ok()
}

/// Deadline of a database reader (SQLite, LevelDB) over `bytes` of data: base value from `base_env`
/// plus seconds per MiB from `per_mib_env`; without a (valid) variable [`READER_BASE_SECONDS`] or
/// [`READER_SECONDS_PER_MIB`]. Independent of the activity's budget (which applies in addition).
pub fn reader_limit(base_env: &str, per_mib_env: &str, bytes: u64) -> Duration {
    reader_limit_with(env_u64(base_env), env_u64(per_mib_env), bytes)
}

/// Like [`reader_limit`], with the values instead of the variables.
pub fn reader_limit_with(base: Option<u64>, per_mib: Option<u64>, bytes: u64) -> Duration {
    let base = base.unwrap_or(READER_BASE_SECONDS);
    let per_mib = per_mib.unwrap_or(READER_SECONDS_PER_MIB);
    Duration::from_secs(base.saturating_add(per_mib.saturating_mul(bytes >> 20)))
}

/// A quarter of RAM, at most 4 GiB, at least 512 MiB.
fn default_memory() -> u64 {
    static M: OnceLock<u64> = OnceLock::new();
    *M.get_or_init(|| {
        if let Some(mb) = env_u64(ENV_MEMORY) {
            return mb.saturating_mul(1 << 20);
        }
        total_memory()
            .map(|t| (t / 4).clamp(512 << 20, MAX_MEMORY))
            .unwrap_or(2 << 30)
    })
}

fn total_memory() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let s = std::fs::read_to_string("/proc/meminfo").ok()?;
        let line = s.lines().find(|l| l.starts_with("MemTotal:"))?;
        let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
        Some(kb * 1024)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Why an activity was aborted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exceeded {
    Time,
    Memory,
}

impl Exceeded {
    pub fn message(self) -> &'static str {
        match self {
            Exceeded::Time => "Time limit exceeded (data probably damaged), aborted",
            Exceeded::Memory => "Memory limit exceeded (data probably damaged), aborted",
        }
    }
}

impl std::fmt::Display for Exceeded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for Exceeded {}

impl From<Exceeded> for io::Error {
    fn from(e: Exceeded) -> io::Error {
        io::Error::new(io::ErrorKind::TimedOut, e)
    }
}

// ------------------------------------------------------------------ Activities

const OK: u8 = 0;
const TIME: u8 = 1;
const MEMORY: u8 = 2;

struct Slot {
    id: u64,
    key: String,
    start: Instant,
    budget: Budget,
    state: AtomicU8,
    /// Sum of pauses in ns (waiting for the writer does not count against the budget).
    paused_ns: AtomicU64,
    /// Start of the current pause in ns since `start` plus 1; 0 = no pause.
    pause_since: AtomicU64,
    /// Open pauses (nested): only the outermost one starts and ends the pause.
    pause_depth: AtomicU64,
}

impl Slot {
    /// Elapsed time without pauses.
    fn busy(&self, now: Instant) -> Duration {
        let el = now.saturating_duration_since(self.start);
        let el_ns = u64::try_from(el.as_nanos()).unwrap_or(u64::MAX);
        // In this order, see `Drop for Pause`: a pause that ends right now is counted once or, for
        // a moment, twice (too little working time), never not at all (a false "hangs").
        let since = self.pause_since.load(Ordering::Acquire);
        let mut p = self.paused_ns.load(Ordering::Relaxed);
        if since > 0 {
            p = p.saturating_add(el_ns.saturating_sub(since - 1));
        }
        Duration::from_nanos(el_ns.saturating_sub(p))
    }

    /// Books the running pause. Only then it is marked as ended: the other way round the watchdog
    /// could see neither, take the whole pause for working time and end the process.
    fn end_pause(&self, now: Instant) {
        let since = self.pause_since.load(Ordering::Relaxed);
        if since == 0 {
            return;
        }
        let ns =
            u64::try_from(now.saturating_duration_since(self.start).as_nanos()).unwrap_or(u64::MAX);
        self.paused_ns
            .fetch_add(ns.saturating_sub(since - 1), Ordering::Relaxed);
        self.pause_since.store(0, Ordering::Release);
    }
}

thread_local! {
    static STACK: RefCell<Vec<Arc<Slot>>> = const { RefCell::new(Vec::new()) };
    /// Lock of the top-level activity (see [`Exclusive`]) and whether it runs alone.
    static LOCK: RefCell<Option<Exclusive>> = const { RefCell::new(None) };
    static LAST_PANIC: RefCell<Option<String>> = const { RefCell::new(None) };
    static PANIC_NEXT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn slots() -> &'static Mutex<Vec<Arc<Slot>>> {
    static S: OnceLock<Mutex<Vec<Arc<Slot>>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(Vec::new()))
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// A running activity; ends on `drop`.
pub struct Activity {
    slot: Arc<Slot>,
    saved_alloc: alloc::Saved,
    top: bool,
}

/// Starts an activity. `key` identifies it across restarts (e.g.
/// `job:<description>:<path>`); it should be deterministic.
pub fn enter(key: &str, budget: Budget) -> Activity {
    let st = state();
    st.start_watchdog();
    let key = sanitize(key);
    let top = STACK.with(|s| s.borrow().is_empty());
    // Suspects run alone (see [`Exclusive`]); only at the top level, otherwise an
    // activity could wait for its own outer one. The lock is taken before the clock starts.
    if top && st.supervised {
        let alone = st.is_suspect(&key);
        let l = Exclusive::acquire(alone);
        LOCK.with(|c| *c.borrow_mut() = Some(l));
    }
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let slot = Arc::new(Slot {
        id,
        key,
        start: Instant::now(),
        budget,
        state: AtomicU8::new(OK),
        paused_ns: AtomicU64::new(0),
        pause_since: AtomicU64::new(0),
        pause_depth: AtomicU64::new(0),
    });
    st.journal_line(&format!("S {id} {}", slot.key));
    if let Ok(mut v) = slots().lock() {
        v.push(slot.clone());
    }
    STACK.with(|s| s.borrow_mut().push(slot.clone()));
    let saved_alloc = alloc::begin(&slot.key, budget.memory);
    test_fault(&slot.key);
    Activity {
        slot,
        saved_alloc,
        top,
    }
}

impl Activity {
    pub fn key(&self) -> &str {
        &self.slot.key
    }

    /// Elapsed time without pauses.
    pub fn elapsed(&self) -> Duration {
        self.slot.busy(Instant::now())
    }

    /// Like [`check`], for exactly this activity.
    pub fn exceeded(&self) -> Option<Exceeded> {
        state_of(&self.slot)
    }
}

impl Drop for Activity {
    fn drop(&mut self) {
        alloc::end(self.saved_alloc);
        STACK.with(|s| {
            let mut s = s.borrow_mut();
            if let Some(i) = s.iter().rposition(|x| Arc::ptr_eq(x, &self.slot)) {
                s.remove(i);
            }
        });
        if let Ok(mut v) = slots().lock()
            && let Some(i) = v.iter().position(|x| Arc::ptr_eq(x, &self.slot))
        {
            v.swap_remove(i);
        }
        state().journal_line(&format!("E {}", self.slot.id));
        if self.top {
            LOCK.with(|c| c.borrow_mut().take());
        }
    }
}

/// Pause of this thread's activities (e.g. waiting for the writer): does not count against the
/// time budget, releases the lock (a waiting thread runs no parser and cannot cause a
/// crash) and is recorded as such in the journal. Ends on `drop`.
pub struct Pause {
    slots: Vec<Arc<Slot>>,
    alone: Option<bool>,
}

pub fn pause() -> Pause {
    let slots: Vec<Arc<Slot>> =
        STACK.with(|s| s.try_borrow().map(|s| s.clone()).unwrap_or_default());
    if slots.is_empty() {
        return Pause { slots, alone: None };
    }
    let now = Instant::now();
    for s in &slots {
        // Nested (a pause within a pause): the activity is already paused.
        if s.pause_depth.fetch_add(1, Ordering::Relaxed) > 0 {
            continue;
        }
        let ns =
            u64::try_from(now.saturating_duration_since(s.start).as_nanos()).unwrap_or(u64::MAX);
        s.pause_since.store(ns.saturating_add(1), Ordering::Relaxed);
        state().journal_line(&format!("P {}", s.id));
    }
    let alone = LOCK.with(|c| {
        c.borrow_mut()
            .take()
            .map(|l| matches!(l, Exclusive::Alone(_)))
    });
    Pause { slots, alone }
}

impl Drop for Pause {
    fn drop(&mut self) {
        if let Some(alone) = self.alone {
            let l = Exclusive::acquire(alone);
            LOCK.with(|c| *c.borrow_mut() = Some(l));
        }
        let now = Instant::now();
        for s in &self.slots {
            // Only the outermost pause really ends; otherwise the rest of the outer one would
            // count as working time against the budget.
            if s.pause_depth.fetch_sub(1, Ordering::Relaxed) != 1 {
                continue;
            }
            s.end_pause(now);
            state().journal_line(&format!("R {}", s.id));
        }
    }
}

fn state_of(slot: &Slot) -> Option<Exceeded> {
    match slot.state.load(Ordering::Relaxed) {
        TIME => Some(Exceeded::Time),
        MEMORY => Some(Exceeded::Memory),
        _ => None,
    }
}

/// Is the budget of the current activity (or an outer one) exceeded? Cheap enough for
/// every read operation and every loop iteration.
pub fn check() -> Result<(), Exceeded> {
    if PANIC_NEXT.with(|p| p.replace(false)) {
        panic!("Test fault (FLOWN6_GUARD_TEST_FAULT)");
    }
    if alloc::tripped() {
        STACK.with(|s| {
            if let Ok(s) = s.try_borrow()
                && let Some(top) = s.last()
            {
                let _ =
                    top.state
                        .compare_exchange(OK, MEMORY, Ordering::Relaxed, Ordering::Relaxed);
            }
        });
    }
    STACK.with(|s| {
        let Ok(s) = s.try_borrow() else { return Ok(()) };
        for slot in s.iter() {
            if let Some(e) = state_of(slot) {
                return Err(e);
            }
        }
        Ok(())
    })
}

/// Key of the innermost running activity of this thread.
pub fn current_key() -> Option<String> {
    STACK.with(|s| s.try_borrow().ok()?.last().map(|x| x.key.clone()))
}

/// Is the activity `key` known from an earlier, crashed attempt as the unambiguous cause?
/// Then the reason, and the activity must not run again.
pub fn skipped(key: &str) -> Option<CrashKind> {
    state().skip.get(&sanitize(key)).copied()
}

/// All unambiguously skipped activities (for the report).
pub fn skipped_all() -> Vec<(String, CrashKind)> {
    let mut v: Vec<_> = state().skip.iter().map(|(k, c)| (k.clone(), *c)).collect();
    v.sort();
    v
}

/// Does this process run under a supervisor (hard limits active)?
pub fn supervised() -> bool {
    state().supervised
}

/// Tells the supervisor that the process ends regularly (also with a reported error).
/// Without this line, an exit counts as a crash.
pub fn clean_exit() {
    state().journal_line("X");
}

fn sanitize(key: &str) -> String {
    key.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

// ------------------------------------------------------------------ Suspects alone

/// Exclusion for suspect activities: if several activities were running at the time of a crash,
/// it is unknown which one was at fault. On the next attempt they run one at a time (write lock),
/// all others in parallel (read lock). If the process crashes again, the cause is unambiguous.
pub enum Exclusive {
    Shared(RwLockReadGuard<'static, ()>),
    Alone(RwLockWriteGuard<'static, ()>),
}

impl Exclusive {
    fn acquire(alone: bool) -> Exclusive {
        static L: RwLock<()> = RwLock::new(());
        if alone {
            Exclusive::Alone(L.write().unwrap_or_else(|e| e.into_inner()))
        } else {
            Exclusive::Shared(L.read().unwrap_or_else(|e| e.into_inner()))
        }
    }
}

// ------------------------------------------------------------------ Process state

struct State {
    journal: Option<Mutex<File>>,
    supervised: bool,
    skip: HashMap<String, CrashKind>,
    suspects: std::collections::HashSet<String>,
    watchdog: AtomicBool,
}

fn state() -> &'static State {
    static S: OnceLock<State> = OnceLock::new();
    S.get_or_init(|| {
        let journal_path = std::env::var_os(ENV_JOURNAL).map(PathBuf::from);
        let journal = journal_path.as_ref().and_then(|p| {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(p)
                .ok()
        });
        if let Some(f) = &journal
            && let Ok(dup) = f.try_clone()
        {
            alloc::set_journal(dup);
        }
        let (skip, suspects) = std::env::var_os(ENV_SKIP)
            .map(PathBuf::from)
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|s| supervise::parse_skip(&s))
            .unwrap_or_default();
        State {
            supervised: journal.is_some(),
            journal: journal.map(Mutex::new),
            skip,
            suspects,
            watchdog: AtomicBool::new(false),
        }
    })
}

impl State {
    fn is_suspect(&self, key: &str) -> bool {
        self.suspects.contains(key)
    }

    fn journal_line(&self, line: &str) {
        if let Some(j) = &self.journal
            && let Ok(mut f) = j.lock()
        {
            // One line, one write call: what the kernel has survives the crash.
            let mut buf = Vec::with_capacity(line.len() + 1);
            buf.extend_from_slice(line.as_bytes());
            buf.push(b'\n');
            let _ = f.write_all(&buf);
        }
    }

    fn start_watchdog(&'static self) {
        if self.watchdog.swap(true, Ordering::Relaxed) {
            return;
        }
        let _ = std::thread::Builder::new()
            .name("flown6-guard".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(Duration::from_millis(250));
                    self.tick();
                }
            });
    }

    fn tick(&self) {
        let now = Instant::now();
        let Ok(v) = slots().lock() else { return };
        for s in v.iter() {
            let el = s.busy(now);
            if el > s.budget.time {
                let _ = s
                    .state
                    .compare_exchange(OK, TIME, Ordering::Relaxed, Ordering::Relaxed);
            }
            // Hard limit: twice the budget plus one minute. Only under a supervisor, otherwise
            // a test or a UI without restart would be terminated too.
            if self.supervised && el > hard_limit(s.budget.time) {
                self.journal_line(&format!("T {}", s.key));
                std::process::exit(EXIT_HUNG);
            }
        }
    }
}

fn hard_limit(t: Duration) -> Duration {
    static GRACE: OnceLock<u64> = OnceLock::new();
    let grace = *GRACE.get_or_init(|| env_u64(ENV_GRACE).unwrap_or(60));
    t.saturating_mul(2)
        .saturating_add(Duration::from_secs(grace))
}

/// See [`ENV_TEST_FAULT`].
fn test_fault(key: &str) {
    static FAULT: OnceLock<Option<(String, String)>> = OnceLock::new();
    let f = FAULT.get_or_init(|| {
        let v = std::env::var(ENV_TEST_FAULT).ok()?;
        let (kind, pat) = v.split_once(':')?;
        Some((kind.to_string(), pat.to_string()))
    });
    let Some((kind, pat)) = f else { return };
    if !key.contains(pat.as_str()) {
        return;
    }
    match kind.as_str() {
        "abort" => std::process::abort(),
        "stack" => {
            #[allow(unconditional_recursion)]
            fn deep(n: u64, b: &mut [u8; 4096]) -> u64 {
                b[0] = n as u8;
                let mut c = [0u8; 4096];
                deep(n + 1, &mut c).wrapping_add(std::hint::black_box(c[1]) as u64)
            }
            let mut b = [0u8; 4096];
            std::hint::black_box(deep(0, &mut b));
        }
        "hang" => loop {
            std::thread::sleep(Duration::from_millis(100));
        },
        "oom" => {
            let v: Vec<u8> = vec![1u8; usize::MAX / 4];
            std::hint::black_box(v);
        }
        // Only on the next read (like a parser error in the middle of work).
        "panic" => PANIC_NEXT.with(|p| p.set(true)),
        _ => {}
    }
}

// ------------------------------------------------------------------ Compact panics

/// Panic hook: panics inside an activity are not printed but remembered with their location for
/// [`take_panic`] (the activity reports them as a file error). Outside an activity
/// the previous hook applies.
pub fn install_panic_hook() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let in_activity =
                STACK.with(|s| s.try_borrow().map(|s| !s.is_empty()).unwrap_or(false));
            if in_activity {
                // Location and code only (ADR 0090 §6.3): the message of a panic in a parser may
                // contain values of the evidence; it goes neither to a log nor to a case record.
                flown6_log::record_panic(info);
                let text = format!(
                    "{} at {}",
                    flown6_log::codes::PANIC.code,
                    flown6_log::panic_location(info)
                );
                LAST_PANIC.with(|p| {
                    if let Ok(mut p) = p.try_borrow_mut() {
                        *p = Some(text);
                    }
                });
            } else {
                prev(info);
            }
        }));
    });
}

/// Text of the last panic in an activity of this thread (with source location).
pub fn take_panic() -> Option<String> {
    // It has been caught: the next one is another panic, even at the same place.
    flown6_log::panic_caught();
    LAST_PANIC.with(|p| p.try_borrow_mut().ok()?.take())
}

// ------------------------------------------------------------------ Reader with budget

/// Reader that asks [`check`] before every read: if the budget is exceeded, it returns
/// `ErrorKind::TimedOut`, and the parser aborts through its normal error path.
pub struct GuardedRead<R>(pub R);

impl<R: Read> Read for GuardedRead<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        check()?;
        self.0.read(buf)
    }
}

impl<R: Seek> Seek for GuardedRead<R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        check()?;
        self.0.seek(pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_budget_trips_check() {
        let a = enter(
            "test:zeit",
            Budget {
                time: Duration::from_millis(50),
                memory: 0,
            },
        );
        assert!(check().is_ok());
        let t = Instant::now();
        while check().is_ok() {
            assert!(
                t.elapsed() < Duration::from_secs(5),
                "watchdog does not trip"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(a.exceeded(), Some(Exceeded::Time));
        drop(a);
        assert!(check().is_ok(), "no budget after the end");
    }

    #[test]
    fn nested_pause_keeps_outer_pause() {
        let a = enter("test:pause-verschachtelt", Budget::unlimited());
        let outer = pause();
        std::thread::sleep(Duration::from_millis(40));
        {
            let _inner = pause();
            std::thread::sleep(Duration::from_millis(40));
        }
        // The rest of the outer pause does not count as working time.
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            a.elapsed() < Duration::from_millis(150),
            "inner pause ended the outer one: {:?}",
            a.elapsed()
        );
        drop(outer);
        let before = a.elapsed();
        std::thread::sleep(Duration::from_millis(60));
        assert!(
            a.elapsed() >= before + Duration::from_millis(50),
            "after the outer pause the clock runs again"
        );
        // An activity that starts only during the pause pauses only with the inner pause.
        let outer = pause();
        let b = enter("test:pause-innen", Budget::unlimited());
        {
            let _inner = pause();
            std::thread::sleep(Duration::from_millis(300));
        }
        assert!(
            b.elapsed() < Duration::from_millis(200),
            "{:?}",
            b.elapsed()
        );
        drop(b);
        drop(outer);
        drop(a);
    }

    #[test]
    fn reader_limit_defaults_and_overrides() {
        assert_eq!(
            reader_limit_with(None, None, 10 << 20),
            Duration::from_secs(300 + 20)
        );
        assert_eq!(
            reader_limit_with(Some(5), Some(0), 10 << 20),
            Duration::from_secs(5)
        );
        assert_eq!(
            reader_limit_with(Some(u64::MAX), Some(u64::MAX), u64::MAX),
            Duration::from_secs(u64::MAX)
        );
        // Without a set variable the default applies.
        assert_eq!(
            reader_limit(
                "FLOWN6_TEST_GIBT_ES_NICHT",
                "FLOWN6_TEST_GIBT_ES_AUCH_NICHT",
                0
            ),
            Duration::from_secs(READER_BASE_SECONDS)
        );
    }

    #[test]
    fn guarded_read_stops() {
        let a = enter(
            "test:leser",
            Budget {
                time: Duration::from_millis(1),
                memory: 0,
            },
        );
        std::thread::sleep(Duration::from_millis(600));
        let mut r = GuardedRead(io::Cursor::new(vec![0u8; 16]));
        let mut b = [0u8; 4];
        let e = r.read(&mut b).expect_err("must abort");
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        drop(a);
    }

    /// A pause is booked completely when it ends, and only once. (That `busy` never sees it neither
    /// running nor booked in between follows from the order in `end_pause` and `busy`; the moment
    /// is too short to be hit by a test.)
    #[test]
    fn an_ended_pause_is_booked_once() {
        let a = enter("test:pause-end", Budget::unlimited());
        let slot = a.slot.clone();
        let hour = Duration::from_secs(3600);
        let (paused, later) = (slot.start + hour, slot.start + hour + hour);
        // Paused since the start of the activity.
        slot.pause_since.store(1, Ordering::Relaxed);
        assert_eq!(slot.busy(paused), Duration::ZERO);
        slot.end_pause(paused);
        slot.end_pause(later);
        assert_eq!(slot.busy(paused), Duration::ZERO);
        assert_eq!(slot.busy(later), hour);
        drop(a);
    }

    #[test]
    fn panic_in_activity_is_captured_quietly() {
        install_panic_hook();
        let a = enter("test:panic", Budget::unlimited());
        let r = std::panic::catch_unwind(|| {
            let v: Vec<u8> = Vec::new();
            #[allow(clippy::indexing_slicing)]
            let _ = v[3];
        });
        assert!(r.is_err());
        let p = take_panic().expect("remembered");
        assert!(p.contains("lib.rs"), "{p}");
        drop(a);
    }
}
