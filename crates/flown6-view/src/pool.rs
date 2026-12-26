//! Read-only connections to the case file (ADR 0013): a small pool instead of one connection behind
//! a mutex, so a slow query does not hold up another. Every connection is opened read-only
//! (`flown6_case::open_read_only`, `query_only`) and has the sidecar attached read-only as `notes`,
//! like the single one before.
//!
//! Cancellation: every query runs with a [`Cancel`]. If the client discards the request (new search,
//! leaving the page), axum drops the future; the guard then calls `sqlite3_interrupt` on
//! the connection, the query ends immediately and the connection is free again. The same after
//! the time budget expires.

use crate::ViewError;
use rusqlite::{Connection, InterruptHandle};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};

pub struct Pool {
    case: PathBuf,
    notes: PathBuf,
    max: usize,
    inner: Mutex<Inner>,
    freed: Condvar,
}

struct Inner {
    idle: Vec<Connection>,
    open: usize,
}

/// Switches off SQLite's memory statistics, once per process and only effective before the first
/// connection (afterwards SQLite rejects the setting without changing anything). With statistics
/// every memory allocation of all connections goes through a shared mutex; queries that allocate
/// memory per row (`json_extract`, sorting) then slow each other down across several connections.
/// FLOW does not use the statistics (`sqlite3_memory_used`).
pub fn tune_sqlite() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: `sqlite3_config` with `SQLITE_CONFIG_MEMSTATUS` expects exactly one `int`. If
        // SQLite is already initialized, the call only returns `SQLITE_MISUSE`.
        let _ = unsafe {
            rusqlite::ffi::sqlite3_config(
                rusqlite::ffi::SQLITE_CONFIG_MEMSTATUS,
                0 as std::os::raw::c_int,
            )
        };
        // After the configuration (registering initializes SQLite): the folding tokenizer of
        // the opt-in full-text index for every connection of the process.
        flown6_case::fold::register();
    });
}

/// Size of the pool: this many queries run concurrently. Others wait for a free connection.
/// One per core (queries are bound by the processor once the pages are in memory), at least
/// four (a slow query must not hold up the page); large servers get up to 64, not a fixed 12.
pub fn default_size() -> usize {
    flown6_engine::resources::cores().clamp(4, 64)
}

/// Connections opened in advance per case ([`Pool::warm_up`]); further ones open on demand.
/// Every connection reads the schema (hundreds of views) and keeps it: with dozens of cores and
/// many open cases, opening all of them up front would cost memory nobody uses.
const WARM_MAX: usize = 16;

impl Pool {
    /// Opens the first connection immediately (errors on opening show up at start); further ones
    /// are created on demand.
    pub fn new(case: PathBuf, notes: PathBuf, max: usize) -> Result<(Pool, Connection), ViewError> {
        let pool = Pool {
            case,
            notes,
            max: max.max(1),
            inner: Mutex::new(Inner {
                idle: vec![],
                open: 0,
            }),
            freed: Condvar::new(),
        };
        let first = pool.connect()?;
        pool.lock().open = 1;
        Ok((pool, first))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Own connection outside the pool (long background work), with attached sidecar.
    pub fn connect(&self) -> Result<Connection, ViewError> {
        // Newer schema version: `AppState::open` decided to open it restricted.
        let mut conn = flown6_case::open_read_only_with(&self.case, true)?;
        conn.busy_timeout(std::time::Duration::from_secs(3))?;
        // `FLOWN6_SQL_TRACE=<ms>`: queries from this duration on with values on stderr (measurements on
        // large cases, docs/performance.md).
        if let Some(ms) = std::env::var("FLOWN6_SQL_TRACE")
            .ok()
            .and_then(|v| v.trim().parse::<u128>().ok())
        {
            conn.trace_v2(
                rusqlite::trace::TraceEventCodes::SQLITE_TRACE_PROFILE,
                Some(move |e: rusqlite::trace::TraceEvent<'_>| {
                    if let rusqlite::trace::TraceEvent::Profile(s, d) = e
                        && d.as_millis() >= ms
                    {
                        let sql = s.expanded_sql().unwrap_or_else(|| s.sql().into_owned());
                        let cut: String = sql.chars().take(200_000).collect();
                        // Developer timing (FLOWN6_TIMING): the SQL carries values of the
                        // case, so terminal only, never a log.
                        flown6_log::say(&format!("[sql] {:>6} ms {cut}", d.as_millis()));
                    }
                }),
            )?;
        }
        // The case file is immutable and open read-only: memory mapping shares the pages
        // of all connections via the system's page cache.
        // 64 GiB: address space only, no allocated memory. The bundled SQLite's upper limit is raised by
        // `.cargo/config.toml` (`SQLITE_MAX_MMAP_SIZE`); without it SQLite silently caps at 2 GiB.
        // `trusted_schema = OFF` (also set by `open_read_only_with`, applies to the attached
        // sidecar too): case files are passed on and only semi-trusted.
        // Page cache per connection from the memory budget (`crate::budget`): 32 MiB on a
        // small machine as before, more where memory allows.
        conn.execute_batch(&format!(
            "PRAGMA mmap_size = 68719476736; PRAGMA cache_size = -{}; PRAGMA trusted_schema = OFF;",
            crate::budget::limits().sqlite_cache_kib()
        ))?;
        // Sorting in memory. Not for case files before schema 4: changing `temp_store`
        // deletes all temporary objects, including the compatibility views of `open_read_only`.
        if flown6_case::schema_version(&conn).unwrap_or(0) >= flown6_case::RECORD_KEY_SCHEMA {
            conn.execute_batch("PRAGMA temp_store = MEMORY;")?;
        }
        // Read access to the sidecar from the same connection, so tag/comment filters
        // run in one query. The connection is READ_ONLY + query_only: the attached
        // sidecar is never written through it either (writing only via `Notes`).
        conn.execute(
            "ATTACH DATABASE ?1 AS notes",
            [self.notes.to_string_lossy().as_ref()],
        )?;
        // Folder filter (ADR 0069).
        crate::folders::register(&conn)?;
        Ok(conn)
    }

    /// Returns a connection, including the first one already opened in [`Pool::new`].
    pub fn put(&self, conn: Connection) {
        self.lock().idle.push(conn);
        self.freed.notify_one();
    }

    /// A free connection; opens a new one while the maximum is not reached. If all are
    /// busy (many slow queries at once), there is an additional connection only for
    /// this query, up to four times the maximum; only then it waits. This way no
    /// query holds up another, only the processor is shared.
    pub fn get(&self) -> Result<Pooled<'_>, ViewError> {
        let mut g = self.lock();
        loop {
            if let Some(c) = g.idle.pop() {
                return Ok(Pooled {
                    pool: self,
                    conn: Some(c),
                    extra: false,
                });
            }
            if g.open < self.max * 4 {
                let extra = g.open >= self.max;
                g.open += 1;
                drop(g);
                return match self.connect() {
                    Ok(c) => Ok(Pooled {
                        pool: self,
                        conn: Some(c),
                        extra,
                    }),
                    Err(e) => {
                        self.closed();
                        Err(e)
                    }
                };
            }
            g = self.freed.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn closed(&self) {
        self.lock().open -= 1;
        self.freed.notify_one();
    }

    /// Closes the idle connections (and with them their attachment of the sidecar), e.g.
    /// before the program ends ([`crate::state::settle_for_exit`]).
    pub fn close_idle(&self) {
        let idle = {
            let mut g = self.lock();
            let idle = std::mem::take(&mut g.idle);
            g.open = g.open.saturating_sub(idle.len());
            idle
        };
        drop(idle);
        self.freed.notify_all();
    }

    /// Like [`Pool::get`], without waiting: `None` if no connection is free and no further one
    /// may be opened (or opening fails).
    ///
    /// For helpers of a split query: they leave some of the connections free for other
    /// requests and open none above the maximum (every new connection reads the whole
    /// schema, over 10 ms with hundreds of views).
    fn try_get(&self) -> Option<Pooled<'_>> {
        let reserve = (self.max / 4).max(1);
        let mut g = self.lock();
        let busy = g.open.saturating_sub(g.idle.len());
        if busy + reserve >= self.max {
            return None;
        }
        if let Some(c) = g.idle.pop() {
            return Some(Pooled {
                pool: self,
                conn: Some(c),
                extra: false,
            });
        }
        if g.open >= self.max {
            return None;
        }
        g.open += 1;
        drop(g);
        match self.connect() {
            Ok(c) => Some(Pooled {
                pool: self,
                conn: Some(c),
                extra: false,
            }),
            Err(_) => {
                self.closed();
                None
            }
        }
    }

    /// Splits a query over all rows into `jobs` pieces and computes them on up to `workers`
    /// connections concurrently: `f(connection, piece)`; the results come back in the order
    /// of the pieces. `own` is the caller's connection and computes too; further ones come
    /// from the pool without waiting for them (if all are busy, the caller computes alone). A
    /// cancellation of the request ([`current`]) hits all involved connections.
    pub fn scatter<T: Send>(
        &self,
        own: &Connection,
        jobs: usize,
        workers: usize,
        f: &(dyn Fn(&Connection, usize) -> rusqlite::Result<T> + Sync),
    ) -> rusqlite::Result<Vec<T>> {
        use std::sync::atomic::AtomicUsize;
        let next = AtomicUsize::new(0);
        let failed = AtomicBool::new(false);
        let slots: Vec<Mutex<Option<rusqlite::Result<T>>>> =
            (0..jobs).map(|_| Mutex::new(None)).collect();
        let cancel = current();
        let run = |conn: &Connection| {
            loop {
                if failed.load(Ordering::SeqCst)
                    || cancel.as_ref().is_some_and(|c| c.is_cancelled())
                {
                    return;
                }
                let i = next.fetch_add(1, Ordering::SeqCst);
                if i >= jobs {
                    return;
                }
                let r = f(conn, i);
                if r.is_err() {
                    failed.store(true, Ordering::SeqCst);
                }
                *slots[i].lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
            }
        };
        std::thread::scope(|s| {
            for _ in 1..workers.min(jobs) {
                s.spawn(|| {
                    let Some(conn) = self.try_get() else { return };
                    // Released before the connection (reverse order): a late cancellation never
                    // hits the next query on the same connection.
                    let _armed = match &cancel {
                        Some(c) => match c.arm_extra(&conn) {
                            Some(a) => Some(a),
                            None => return,
                        },
                        None => None,
                    };
                    run(&conn);
                });
            }
            run(own);
        });
        let mut out = Vec::with_capacity(jobs);
        let mut first_err = None;
        for s in slots {
            match s.into_inner().unwrap_or_else(|e| e.into_inner()) {
                Some(Ok(v)) => out.push(v),
                Some(Err(e)) => {
                    first_err.get_or_insert(e);
                }
                None => {}
            }
        }
        if let Some(e) = first_err {
            return Err(e);
        }
        if out.len() != jobs {
            // Cancelled before all pieces have started.
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_INTERRUPT),
                None,
            ));
        }
        Ok(out)
    }

    /// Opens some connections in advance (in the background after start) so the first wave
    /// of parallel requests does not wait for opening. Not all: for case files before schema 4
    /// every connection costs a pass over the artifacts (compatibility views).
    pub fn warm_up(&self) {
        // From schema 4 on a connection costs almost nothing: open the pool (up to [`WARM_MAX`])
        // so that split queries ([`Pool::scatter`]) and the first wave of parallel requests need
        // not open first.
        let mut target = self.max.min(4);
        let most = self.max.min(WARM_MAX);
        loop {
            let mut g = self.lock();
            if g.open >= target {
                return;
            }
            g.open += 1;
            drop(g);
            match self.connect() {
                Ok(c) => {
                    if flown6_case::schema_version(&c).unwrap_or(0)
                        >= flown6_case::RECORD_KEY_SCHEMA
                    {
                        target = most;
                    }
                    self.put(c)
                }
                Err(_) => {
                    self.closed();
                    return;
                }
            }
        }
    }
}

/// Admission of request queries, for all open cases of the process together.
///
/// Every query of a request runs on a blocking thread with a connection. Without a limit, a
/// burst of requests (many users in server mode, ADR 0079, or several cases open at once)
/// started one blocking thread per request that then waited inside [`Pool::get`] for a
/// connection: threads of the runtime's blocking pool held only to wait, not released when the
/// client left, and served in no particular order. Here requests wait asynchronously and in
/// arrival order (`tokio` semaphores are fair) before they get a thread; one user can hold at
/// most [`Admission::per_user`] of the places, so a user with many slow queries does not
/// lock out the others.
pub struct Admission {
    total: Arc<tokio::sync::Semaphore>,
    users: Mutex<HashMap<String, Arc<tokio::sync::Semaphore>>>,
    per_user: usize,
}

/// Places held by one admitted query; released when dropped.
pub struct Admitted {
    _total: tokio::sync::OwnedSemaphorePermit,
    _user: Option<tokio::sync::OwnedSemaphorePermit>,
}

impl Admission {
    pub fn new(total: usize, per_user: usize) -> Admission {
        Admission {
            total: Arc::new(tokio::sync::Semaphore::new(total.max(1))),
            users: Mutex::default(),
            per_user: per_user.clamp(1, total.max(1)),
        }
    }

    /// Places one user may hold at the same time.
    pub fn per_user(&self) -> usize {
        self.per_user
    }

    /// Waits for a place (first the user's own, then one of all). `user`: who asks (the request's
    /// actor); `None` counts only against the total.
    pub async fn admit(&self, user: Option<&str>) -> Result<Admitted, ViewError> {
        let closed = |_| ViewError::Other("query admission closed".into());
        let own = match user {
            Some(u) => Some(self.user(u).acquire_owned().await.map_err(closed)?),
            None => None,
        };
        let total = self.total.clone().acquire_owned().await.map_err(closed)?;
        Ok(Admitted {
            _total: total,
            _user: own,
        })
    }

    fn user(&self, user: &str) -> Arc<tokio::sync::Semaphore> {
        let mut g = self.users.lock().unwrap_or_else(|e| e.into_inner());
        // Forget users without a held or awaited place (bounded with many sign-ins).
        if g.len() >= 256 {
            let n = self.per_user;
            g.retain(|_, s| Arc::strong_count(s) > 1 || s.available_permits() < n);
        }
        g.entry(user.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(self.per_user)))
            .clone()
    }
}

/// The admission of this process: as many places as one case's pool may open connections
/// ([`Pool::get`]: four times [`default_size`]), half of them for one user.
pub fn admission() -> &'static Admission {
    static A: std::sync::LazyLock<Admission> = std::sync::LazyLock::new(|| {
        let total = default_size() * 4;
        Admission::new(total, (total / 2).max(4))
    });
    &A
}

/// A borrowed connection; goes back when leaving scope.
pub struct Pooled<'a> {
    pool: &'a Pool,
    conn: Option<Connection>,
    /// Additional connection above the maximum: closed after use.
    extra: bool,
}

impl std::ops::Deref for Pooled<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        self.conn
            .as_ref()
            .unwrap_or_else(|| unreachable!("connection missing"))
    }
}

impl Drop for Pooled<'_> {
    fn drop(&mut self) {
        if let Some(c) = self.conn.take() {
            if self.extra {
                drop(c);
                self.pool.closed();
            } else {
                self.pool.put(c);
            }
        }
    }
}

/// Cancellation of a running query, also before it has a connection.
#[derive(Default)]
pub struct Cancel(Arc<CancelState>);

#[derive(Default)]
struct CancelState {
    cancelled: AtomicBool,
    handle: Mutex<Option<InterruptHandle>>,
    /// Further connections of the same request ([`Pool::scatter`]), with a running number.
    extra: Mutex<(u64, Vec<(u64, InterruptHandle)>)>,
}

impl CancelState {
    /// Interrupts what runs on the tied connections; `false`: none is tied any more.
    fn interrupt(&self) -> bool {
        let own = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        let extra = self.extra.lock().unwrap_or_else(|e| e.into_inner());
        for h in own.iter().chain(extra.1.iter().map(|(_, h)| h)) {
            h.interrupt();
        }
        own.is_some() || !extra.1.is_empty()
    }
}

impl Cancel {
    /// Cancels the running query and every further one of the request. `sqlite3_interrupt` only
    /// reaches a statement that is running: if it falls between two statements it is lost, and the
    /// next one would run to its end. It is therefore repeated until the connections are released.
    pub fn cancel(&self) {
        let first = !self.0.cancelled.swap(true, Ordering::SeqCst);
        if !self.0.interrupt() || !first {
            return;
        }
        let state = self.0.clone();
        let repeat = move || {
            let mut pause = std::time::Duration::from_millis(2);
            loop {
                std::thread::sleep(pause);
                if !state.interrupt() {
                    return;
                }
                pause = (pause * 2).min(std::time::Duration::from_millis(100));
            }
        };
        // Without a thread the first interrupt has to do, as it mostly does.
        let _ = std::thread::Builder::new()
            .name("flown6-cancel".into())
            .spawn(repeat);
    }

    /// Interrupts the helper connections of a split query ([`Pool::scatter`]) without
    /// cancelling the request (a time budget of one step ran out).
    pub fn interrupt_extra(&self) {
        for (_, h) in &self.0.extra.lock().unwrap_or_else(|e| e.into_inner()).1 {
            h.interrupt();
        }
    }

    /// Additionally ties the cancellation to `conn` (helper of a split query) until the
    /// return value is dropped. `None`: already cancelled.
    pub fn arm_extra<'a>(&'a self, conn: &Connection) -> Option<ArmedExtra<'a>> {
        let id = {
            let mut g = self.0.extra.lock().unwrap_or_else(|e| e.into_inner());
            g.0 += 1;
            let id = g.0;
            g.1.push((id, conn.get_interrupt_handle()));
            id
        };
        let armed = ArmedExtra(self, id);
        if self.is_cancelled() {
            return None;
        }
        Some(armed)
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::SeqCst)
    }

    /// Ties the cancellation to `conn` until the return value is dropped. `false`: already cancelled.
    pub fn arm<'a>(&'a self, conn: &Connection) -> Option<Armed<'a>> {
        *self.0.handle.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(conn.get_interrupt_handle());
        if self.is_cancelled() {
            self.disarm();
            return None;
        }
        Some(Armed(self))
    }

    fn disarm(&self) {
        // Release first, then return the connection: a late cancellation thus never hits the
        // next query on the same connection.
        *self.0.handle.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

pub struct Armed<'a>(&'a Cancel);

impl Drop for Armed<'_> {
    fn drop(&mut self) {
        self.0.disarm();
    }
}

pub struct ArmedExtra<'a>(&'a Cancel, u64);

impl Drop for ArmedExtra<'_> {
    fn drop(&mut self) {
        self.0
            .0
            .extra
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .1
            .retain(|(id, _)| *id != self.1);
    }
}

thread_local! {
    /// Cancellation of the request this thread is currently handling ([`enter`]).
    static CURRENT: std::cell::RefCell<Option<std::sync::Arc<Cancel>>> =
        const { std::cell::RefCell::new(None) };
}

/// Remembers `cancel` as the cancellation of this thread's request until the return value is dropped.
/// Helpers of a split query ([`Pool::scatter`]) attach their connections to it.
pub fn enter(cancel: &std::sync::Arc<Cancel>) -> Entered {
    CURRENT.with(|c| *c.borrow_mut() = Some(cancel.clone()));
    Entered(())
}

/// Cancellation of this thread's request, if it runs via [`enter`].
pub fn current() -> Option<std::sync::Arc<Cancel>> {
    CURRENT.with(|c| c.borrow().clone())
}

pub struct Entered(());

impl Drop for Entered {
    fn drop(&mut self) {
        CURRENT.with(|c| *c.borrow_mut() = None);
    }
}

/// Calls [`Cancel::cancel`] on drop, unless the query is finished.
pub struct CancelOnDrop(pub Option<std::sync::Arc<Cancel>>);

impl CancelOnDrop {
    pub fn done(mut self) {
        self.0 = None;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(c) = self.0.take() {
            c.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_interrupts_running_query() {
        let cancel = Arc::new(Cancel::default());
        let c2 = cancel.clone();
        let started = std::time::Instant::now();
        let worker = std::thread::spawn(move || {
            let conn = Connection::open_in_memory().expect("mem");
            let _armed = c2.arm(&conn).expect("armed");
            conn.query_row(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n) SELECT count(*) FROM n",
                [],
                |r| r.get::<_, i64>(0),
            )
        });
        std::thread::sleep(std::time::Duration::from_millis(100));
        cancel.cancel();
        let err = worker.join().expect("join").expect_err("cancelled");
        assert!(
            matches!(err, rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::OperationInterrupted),
            "{err}"
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    /// The cancellation arrives while no statement runs (between two of a request, or before the
    /// first): it still ends the next one, and nothing after the connection is released.
    #[test]
    fn cancel_between_two_queries_is_not_lost() {
        let cancel = Cancel::default();
        let conn = Connection::open_in_memory().expect("mem");
        let armed = cancel.arm(&conn).expect("armed");
        cancel.cancel();
        // Bounded, so that a lost cancellation fails the test instead of hanging it.
        let r = conn.query_row(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n LIMIT 200000000) SELECT count(*) FROM n",
            [],
            |r| r.get::<_, i64>(0),
        );
        assert!(
            matches!(&r, Err(rusqlite::Error::SqliteFailure(f, _)) if f.code == rusqlite::ErrorCode::OperationInterrupted),
            "{r:?}"
        );
        drop(armed);
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_millis(5));
            let n: i64 = conn
                .query_row("SELECT 1", [], |r| r.get(0))
                .expect("released");
            assert_eq!(n, 1);
        }
    }

    /// One user with many slow queries holds at most their share; another user still gets in,
    /// and waiting requests hold no thread.
    #[test]
    fn admission_keeps_places_for_other_users() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        rt.block_on(async {
            let a = Admission::new(4, 2);
            let x1 = a.admit(Some("x")).await.expect("x1");
            let _x2 = a.admit(Some("x")).await.expect("x2");
            // A third query of x waits for one of x's own places …
            let wait =
                tokio::time::timeout(std::time::Duration::from_millis(50), a.admit(Some("x")))
                    .await;
            assert!(wait.is_err());
            // … while y gets in at once.
            let _y = a.admit(Some("y")).await.expect("y");
            drop(x1);
            let _x3 = tokio::time::timeout(std::time::Duration::from_secs(1), a.admit(Some("x")))
                .await
                .expect("x3 after x1 ended")
                .expect("x3");
            let _y2 = a.admit(Some("y")).await.expect("y2");
            // Total full (x2, x3, y, y2): nobody else until a place is free.
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), a.admit(None))
                    .await
                    .is_err()
            );
        });
    }

    #[test]
    fn cancel_before_arm_refuses() {
        let cancel = Cancel::default();
        cancel.cancel();
        let conn = Connection::open_in_memory().expect("mem");
        assert!(cancel.arm(&conn).is_none());
        // A late cancellation does not hit the next query on the connection.
        let n: i64 = conn.query_row("SELECT 1", [], |r| r.get(0)).expect("query");
        assert_eq!(n, 1);
    }
}
