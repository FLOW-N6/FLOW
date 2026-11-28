//! Shared bits: writer interface, time, identifiers, parallel compression.

use crate::hash::Digests;
use crate::source::SourceInfo;
use crate::{Compression, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// An unreadable range in bytes (start, length), always aligned to sectors.
pub type BadRange = (u64, u64);

/// State of an interrupted writer from which the acquisition continues.
#[derive(Debug, Clone)]
pub struct Suspended {
    /// This many bytes from byte 0 are safely in the target.
    pub kept: u64,
    /// State for resuming (E01, AFF4); `None` for raw (the file is the working file).
    pub state: Option<serde_json::Value>,
}

/// What a writer needs for finishing.
pub struct Finish<'a> {
    pub digests: &'a Digests,
    pub bad: &'a [BadRange],
    pub meta: &'a Metadata,
    pub source: &'a SourceInfo,
    pub started: i64,
    pub finished: i64,
}

/// A target format. Data arrives strictly sequentially; the total size is known in advance.
pub trait ImageWriter: Send {
    fn write(&mut self, data: &[u8]) -> io::Result<()>;
    /// Finalizes the image and returns the written files in order.
    fn finish(self: Box<Self>, fin: &Finish) -> io::Result<Vec<PathBuf>>;
    /// Aborts and removes the incomplete files.
    fn abort(self: Box<Self>);
    /// Aborts (target full, disk gone), but keeps what has been written so far if the
    /// acquisition can be resumed from it: raw in one file (working file of a rescue), E01
    /// and AFF4 up to the last saved state (ADR 0065). Otherwise like [`ImageWriter::abort`].
    fn suspend(self: Box<Self>) -> Option<Suspended> {
        self.abort();
        None
    }
    /// Like [`ImageWriter::finish`]; if finalizing fails (target full), the state is – where possible –
    /// saved as with [`ImageWriter::suspend`] instead of removing everything.
    fn finish_or_suspend(
        self: Box<Self>,
        fin: &Finish,
    ) -> std::result::Result<Vec<PathBuf>, (io::Error, Option<Suspended>)> {
        self.finish(fin).map_err(|e| (e, None))
    }
    /// Periodic checkpoint (ADR 0021 addendum): makes everything up to the last saved state
    /// durable (flushed and fsynced) and returns that state, without interrupting the writer.
    /// The state never claims more than is on disk, so after a crash or power failure the
    /// acquisition can be resumed from it. `None`: this writer is not resumable.
    fn checkpoint(&mut self) -> io::Result<Option<Suspended>> {
        Ok(None)
    }
}

/// Makes the directory entries in `dir` durable (new files, renames). Best effort: on
/// Windows directories cannot be fsynced this way (NTFS journals metadata itself).
pub fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(d) = std::fs::File::open(if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    }) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// UTC date from Unix seconds: (year, month, day, hour, minute, second).
pub fn utc(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Howard Hinnant, days_from_civil inverted.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (
        y,
        m,
        d,
        (rem / 3600) as u32,
        ((rem % 3600) / 60) as u32,
        (rem % 60) as u32,
    )
}

/// `2026-11-08T21:05:00Z`
pub fn iso(secs: i64) -> String {
    let (y, mo, d, h, mi, s) = utc(secs);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

/// UUID (version 4, variant bits set) from SHA-256 over time, process, counter and `salt`.
pub fn uuid(salt: &str) -> String {
    use sha2::{Digest, Sha256};
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut h = Sha256::new();
    h.update(nanos.to_le_bytes());
    h.update(std::process::id().to_le_bytes());
    h.update(SEQ.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    h.update(salt.as_bytes());
    let mut b: [u8; 16] = h.finalize()[..16].try_into().unwrap_or([0; 16]);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let x = crate::hash::hex(&b);
    format!(
        "{}-{}-{}-{}-{}",
        &x[0..8],
        &x[8..12],
        &x[12..16],
        &x[16..20],
        &x[20..32]
    )
}

/// Applies `f` to all elements in parallel and returns the results in input order.
pub fn par_map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(items.len().max(1));
    if threads <= 1 {
        return items.iter().map(&f).collect();
    }
    let per = items.len().div_ceil(threads);
    std::thread::scope(|s| {
        let handles: Vec<_> = items
            .chunks(per)
            .map(|part| {
                let f = &f;
                s.spawn(move || part.iter().map(f).collect::<Vec<R>>())
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap_or_default())
            .collect()
    })
}

/// Chunks a [`ChunkPool`] keeps in flight per worker thread.
const POOL_DEPTH: usize = 4;

type PoolJob = (u64, Vec<u8>);
type PoolResult<R> = (u64, Vec<u8>, std::thread::Result<R>);
type PoolFn<R> = std::sync::Arc<dyn Fn(&[u8]) -> R + Send + Sync>;

/// Encodes (compresses) chunks on a fixed set of worker threads while the caller goes on
/// reading, hashing and writing; the results come back strictly in submission order. This
/// replaces a fork/join per batch: there the writer waited for the slowest thread of every
/// batch and compression never overlapped with writing.
///
/// The caller keeps the number of chunks in flight bounded ([`ChunkPool::full`]), so memory
/// stays at a few MiB. The input buffer of every chunk is handed back with its result for reuse.
///
/// Threads: one per core; while a FLOW processing run is active on this computer at most half
/// of them work ([`compress_threads`], checked again every [`RECHECK`]), so that an acquisition
/// does not starve the run (and vice versa).
pub struct ChunkPool<R: Send + 'static> {
    jobs: Option<std::sync::mpsc::Sender<PoolJob>>,
    results: std::sync::mpsc::Receiver<PoolResult<R>>,
    ready: std::collections::BTreeMap<u64, (Vec<u8>, std::thread::Result<R>)>,
    workers: Vec<std::thread::JoinHandle<()>>,
    next_in: u64,
    next_out: u64,
    limit: u64,
    /// Input buffers back from the workers, for the next chunks.
    free: Vec<Vec<u8>>,
    /// The encoder itself, for encoding inline if no thread could be started.
    inline: PoolFn<R>,
    /// Workers with an index below this take chunks; the others wait.
    allowed: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Set when the pool is dropped (ends waiting workers).
    closed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    checked: std::time::Instant,
}

/// How often a [`ChunkPool`] checks again whether a processing run is active.
const RECHECK: std::time::Duration = std::time::Duration::from_secs(30);

/// Compression threads out of `cores`: all, but at most half (at least one) while a FLOW
/// processing run is active on this computer ([`processing_run_active`]).
pub fn compress_threads(cores: usize) -> usize {
    if processing_run_active() {
        (cores / 2).max(1)
    } else {
        cores.max(1)
    }
}

/// A run status file (ADR 0014) counts as active for this long after its last heartbeat (the
/// heartbeat comes every 5 s; a crashed run stops counting after this).
const RUN_FRESH_MS: i64 = 20_000;

/// Is a FLOW processing run (FLOW Processing or `flowN6 run`) active on this computer? Reads the
/// run status files `<config>/runs/*.json` (ADR 0014) of the configuration folders a run may
/// use: `FLOWN6_CONFIG_DIR`, portable mode (`flown6-data` next to the program) and the user's
/// system folder. A run counts while its state is `running`, its heartbeat is at most
/// [`RUN_FRESH_MS`] old and it belongs to this computer. With `FLOWN6_NO_RUN_STATUS` runs write no
/// status files and are not seen.
pub fn processing_run_active() -> bool {
    let os = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let mut dirs: Vec<PathBuf> = Vec::new();
    dirs.extend(os("FLOWN6_CONFIG_DIR"));
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| {
        let d = e.parent()?;
        d.join("portable.txt")
            .is_file()
            .then(|| d.join("flown6-data"))
    }) {
        dirs.push(dir);
    }
    let system = if cfg!(windows) {
        os("APPDATA")
    } else if cfg!(target_os = "macos") {
        os("HOME").map(|h| h.join("Library/Application Support"))
    } else {
        os("XDG_CONFIG_HOME").or_else(|| os("HOME").map(|h| h.join(".config")))
    };
    dirs.extend(system.map(|d| d.join("flown6")));
    // Host names as the status writers may have recorded them.
    let mut hosts: Vec<String> = ["COMPUTERNAME", "HOSTNAME"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .collect();
    hosts.extend(
        std::fs::read_to_string("/etc/hostname")
            .ok()
            .map(|s| s.trim().to_string()),
    );
    runs_active_in(&dirs, &hosts, now_ms())
}

/// [`processing_run_active`] for the given configuration folders, host names and time.
fn runs_active_in(dirs: &[PathBuf], hosts: &[String], now: i64) -> bool {
    dirs.iter().any(|d| {
        let Ok(rd) = std::fs::read_dir(d.join("runs")) else {
            return false;
        };
        rd.flatten().any(|e| {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) != Some("json") {
                return false;
            }
            let Some(v) = std::fs::read(&p)
                .ok()
                .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            else {
                return false;
            };
            let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("");
            let updated = v.get("updatedMs").and_then(|x| x.as_i64()).unwrap_or(0);
            s("state") == "running"
                && matches!(s("program"), "processing" | "cli")
                && now.saturating_sub(updated) <= RUN_FRESH_MS
                && (s("host").is_empty() || hosts.iter().any(|h| h.eq_ignore_ascii_case(s("host"))))
        })
    })
}

impl<R: Send + 'static> ChunkPool<R> {
    pub fn new(f: impl Fn(&[u8]) -> R + Send + Sync + 'static) -> ChunkPool<R> {
        use std::sync::{Arc, Mutex, mpsc};
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .max(1);
        let (jtx, jrx) = mpsc::channel::<PoolJob>();
        let (rtx, rrx) = mpsc::channel::<PoolResult<R>>();
        let jrx = Arc::new(Mutex::new(jrx));
        let f: PoolFn<R> = Arc::new(f);
        let allowed = Arc::new(std::sync::atomic::AtomicUsize::new(compress_threads(
            threads,
        )));
        let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut workers = Vec::with_capacity(threads);
        for idx in 0..threads {
            let (jrx, rtx, f) = (Arc::clone(&jrx), rtx.clone(), Arc::clone(&f));
            let (allowed, closed) = (Arc::clone(&allowed), Arc::clone(&closed));
            let spawned = std::thread::Builder::new()
                .name("flown6-compress".into())
                .spawn(move || {
                    use std::sync::atomic::Ordering;
                    loop {
                        // Throttled (processing run active): this worker waits.
                        if idx >= allowed.load(Ordering::Relaxed) {
                            if closed.load(Ordering::Relaxed) {
                                return;
                            }
                            std::thread::sleep(std::time::Duration::from_millis(200));
                            continue;
                        }
                        let job = match jrx.lock() {
                            Ok(rx) => rx.recv(),
                            Err(_) => return,
                        };
                        let Ok((i, chunk)) = job else { return };
                        // A panic in the encoder must not leave the writer waiting for this
                        // chunk: it is returned as an error result.
                        let r =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&chunk)));
                        if rtx.send((i, chunk, r)).is_err() {
                            return;
                        }
                    }
                });
            if let Ok(h) = spawned {
                workers.push(h);
            }
        }
        let limit = (POOL_DEPTH * workers.len().max(1)) as u64;
        ChunkPool {
            jobs: Some(jtx),
            results: rrx,
            ready: std::collections::BTreeMap::new(),
            workers,
            next_in: 0,
            next_out: 0,
            limit,
            free: Vec::new(),
            inline: f,
            allowed,
            closed,
            checked: std::time::Instant::now(),
        }
    }

    /// An empty buffer for the next chunk (reused from finished chunks if possible).
    pub fn buffer(&mut self) -> Vec<u8> {
        let mut b = self.free.pop().unwrap_or_default();
        b.clear();
        b
    }

    /// True if no further chunk may be queued before the oldest result is taken.
    pub fn full(&self) -> bool {
        self.next_in - self.next_out >= self.limit
    }

    /// Queues a chunk (does not block; callers keep the queue bounded with
    /// [`ChunkPool::full`] and [`ChunkPool::next`]).
    pub fn submit(&mut self, chunk: Vec<u8>) -> io::Result<()> {
        if self.checked.elapsed() >= RECHECK {
            self.checked = std::time::Instant::now();
            self.allowed.store(
                compress_threads(self.workers.len()),
                std::sync::atomic::Ordering::Relaxed,
            );
        }
        let i = self.next_in;
        if self.workers.is_empty() {
            // No thread could be started: encode on the calling thread.
            let r = (self.inline)(&chunk);
            self.ready.insert(i, (chunk, Ok(r)));
        } else {
            self.jobs
                .as_ref()
                .ok_or_else(|| io::Error::other("compression pool closed"))?
                .send((i, chunk))
                .map_err(|_| io::Error::other("compression threads ended"))?;
        }
        self.next_in += 1;
        Ok(())
    }

    /// The next result in submission order: `None` if nothing is in flight, or – without
    /// `wait` – if the next one is not finished yet.
    pub fn next(&mut self, wait: bool) -> io::Result<Option<R>> {
        if self.next_out >= self.next_in {
            return Ok(None);
        }
        loop {
            while let Ok((i, buf, r)) = self.results.try_recv() {
                self.ready.insert(i, (buf, r));
            }
            if let Some((buf, r)) = self.ready.remove(&self.next_out) {
                self.next_out += 1;
                if self.free.len() < self.limit as usize {
                    self.free.push(buf);
                }
                return r
                    .map(Some)
                    .map_err(|_| io::Error::other("Compression failed"));
            }
            if !wait {
                return Ok(None);
            }
            let (i, buf, r) = self
                .results
                .recv()
                .map_err(|_| io::Error::other("compression threads ended"))?;
            self.ready.insert(i, (buf, r));
        }
    }
}

impl<R: Send + 'static> Drop for ChunkPool<R> {
    fn drop(&mut self) {
        // Closing the job queue ends the workers (after their current chunk); waiting
        // (throttled) workers end through `closed`.
        self.jobs = None;
        self.closed
            .store(true, std::sync::atomic::Ordering::Relaxed);
        for h in self.workers.drain(..) {
            let _ = h.join();
        }
    }
}

/// Throttles progress messages (at most every 250 ms unless forced) and computes a smoothed
/// rate in bytes per second.
pub(crate) struct Pace {
    last: std::time::Instant,
    last_done: u64,
    rate: f64,
}

impl Pace {
    pub(crate) fn new() -> Pace {
        Pace {
            last: std::time::Instant::now(),
            last_done: 0,
            rate: 0.0,
        }
    }

    /// `Some(rate)` if a progress message is due for `done` bytes.
    pub(crate) fn due(&mut self, done: u64, force: bool) -> Option<f64> {
        let dt = self.last.elapsed();
        if !force && dt < std::time::Duration::from_millis(250) {
            return None;
        }
        let inst = done.saturating_sub(self.last_done) as f64 / dt.as_secs_f64().max(1e-3);
        self.rate = if self.rate == 0.0 {
            inst
        } else {
            self.rate * 0.7 + inst * 0.3
        };
        self.last = std::time::Instant::now();
        self.last_done = done;
        Some(self.rate)
    }
}

/// zlib compression (EWF, AFF4 `zlib`); level from the compression choice.
pub fn zlib(data: &[u8], c: Compression) -> Vec<u8> {
    use flate2::write::ZlibEncoder;
    use std::io::Write;
    let level = match c {
        Compression::Best | Compression::Deflate => flate2::Compression::best(),
        _ => flate2::Compression::fast(),
    };
    let mut e = ZlibEncoder::new(Vec::with_capacity(data.len() / 2), level);
    let _ = e.write_all(data);
    e.finish().unwrap_or_default()
}

/// `p` as an absolute path (relative to the current folder), without resolving links;
/// unchanged if that is not possible. Device paths (`\\.\PhysicalDrive1`, `\\?\Volume{…}`)
/// and a bare Windows drive (`E:`, which would become the current folder on that drive) stay
/// as they are.
pub fn absolute(p: &std::path::Path) -> PathBuf {
    let s = p.to_string_lossy();
    let bare_drive = s.len() == 2 && s.ends_with(':');
    if p.as_os_str().is_empty() || bare_drive || crate::source::is_device_path(p) {
        return p.to_path_buf();
    }
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

/// Segment name like `name.001`, `name.002` (raw) – base without extension.
pub fn numbered(base: &std::path::Path, n: usize) -> PathBuf {
    let mut s = base.as_os_str().to_os_string();
    s.push(format!(".{n:03}"));
    PathBuf::from(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Relative paths become absolute; device names and a bare drive stay as typed.
    #[test]
    fn absolute_paths() {
        let cwd = std::env::current_dir().expect("cwd");
        assert_eq!(absolute(Path::new("out/A1")), cwd.join("out/A1"));
        for p in [r"\\.\PhysicalDrive1", r"\\?\Volume{1}\", "E:", ""] {
            assert_eq!(absolute(Path::new(p)), PathBuf::from(p));
        }
    }

    #[test]
    fn utc_dates() {
        assert_eq!(utc(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(iso(1_794_168_949), "2026-11-08T20:15:49Z");
        assert_eq!(utc(951_782_400), (2000, 2, 29, 0, 0, 0));
    }

    #[test]
    fn uuid_shape() {
        let u = uuid("x");
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
        assert_ne!(u, uuid("x"));
    }

    /// Results come back in submission order although the workers finish out of order; a
    /// panicking encoder is an error, not a lost chunk.
    #[test]
    fn chunk_pool_keeps_order() {
        let mut pool = ChunkPool::new(|c: &[u8]| {
            // Uneven work so that later chunks often finish first.
            std::thread::sleep(std::time::Duration::from_micros(u64::from(c[0] % 7) * 50));
            c.iter().map(|b| u64::from(*b)).sum::<u64>()
        });
        let mut got = Vec::new();
        for i in 0..2000u32 {
            while pool.full() {
                got.extend(pool.next(true).expect("next"));
            }
            let mut b = pool.buffer();
            b.extend_from_slice(&i.to_le_bytes());
            pool.submit(b).expect("submit");
            while let Some(r) = pool.next(false).expect("next") {
                got.push(r);
            }
        }
        while let Some(r) = pool.next(true).expect("next") {
            got.push(r);
        }
        let want: Vec<u64> = (0..2000u32)
            .map(|i| i.to_le_bytes().iter().map(|b| u64::from(*b)).sum())
            .collect();
        assert_eq!(got, want);

        let mut bad = ChunkPool::new(|c: &[u8]| {
            assert!(c[0] != 3, "boom");
            c[0]
        });
        for i in 0..5u8 {
            bad.submit(vec![i]).expect("submit");
        }
        let mut res = Vec::new();
        loop {
            match bad.next(true) {
                Ok(Some(r)) => res.push(r),
                Ok(None) => break,
                Err(_) => {
                    res.push(255);
                    break;
                }
            }
        }
        assert_eq!(res, vec![0, 1, 2, 255]);
    }

    /// Only fresh `running` status files of processing runs on this computer count.
    #[test]
    fn processing_runs_from_status_files() {
        let dir = tempfile::tempdir().expect("tmp");
        let runs = dir.path().join("runs");
        std::fs::create_dir_all(&runs).expect("mkdir");
        let now = 1_000_000_000;
        let hosts = vec!["lab-1".to_string()];
        let dirs = vec![dir.path().to_path_buf()];
        let put = |name: &str, program: &str, state: &str, age: i64, host: &str| {
            let v = serde_json::json!({
                "version": 1, "id": name, "pid": 1, "host": host, "program": program,
                "state": state, "startedMs": 0, "updatedMs": now - age,
            });
            std::fs::write(runs.join(format!("{name}.json")), v.to_string()).expect("write");
        };
        assert!(!runs_active_in(&dirs, &hosts, now));
        put("a", "image", "running", 0, "lab-1");
        put("b", "processing", "done", 0, "lab-1");
        put("c", "processing", "running", 60_000, "lab-1");
        put("d", "cli", "running", 0, "other-machine");
        assert!(!runs_active_in(&dirs, &hosts, now));
        put("e", "processing", "running", 3_000, "LAB-1");
        assert!(runs_active_in(&dirs, &hosts, now));
        assert_eq!(compress_threads(1), 1);
    }

    #[test]
    fn par_map_keeps_order() {
        let v: Vec<u32> = (0..1000).collect();
        assert_eq!(
            par_map(&v, |x| x * 2),
            v.iter().map(|x| x * 2).collect::<Vec<_>>()
        );
    }
}
