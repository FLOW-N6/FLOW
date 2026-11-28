//! Memory budget of the viewer and server process, shared by all open cases.
//!
//! The caches that grow with use (responses, sort orders, relation logs) used to have a fixed
//! size per case: 256 MiB + 64 MiB + 512 MiB for every case, whatever the machine. A large
//! machine left most of its memory idle while a single big case re-read what it had just
//! dropped; a server with twenty cases open multiplied the sizes by twenty. Now there is one
//! budget for the process, derived from the machine's memory
//! ([`flown6_engine::resources::viewer_memory_budget`]) or configured, split into a [`Share`] per
//! kind of cache. A share counts the bytes of all cases together: one case alone may fill all
//! of it (fast on big machines), many cases share it, and when it is full the least recently
//! used entry of whichever case goes first.
//!
//! Configured (in this order): `flowN6 view --memory-budget-mib/--max-open-cases/
//! --vector-threads`, the keys `memoryBudgetMiB`, `maxOpenCases` and `vectorSearchThreads` in
//! `flown6-defaults.json` (ADR 0062), otherwise from the hardware. `0` or a missing key means
//! automatic.

use crate::ViewOptions;
use flown6_engine::resources;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, RwLock, Weak};

const MIB: u64 = 1 << 20;

/// What the user set; `None` (or 0) = automatic.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    /// Memory for the caches of all open cases together, in MiB.
    #[serde(rename = "memoryBudgetMiB", default)]
    pub memory_budget_mib: Option<u64>,
    /// Cases held open at the same time (server mode, case node, `/c/<handle>/` addresses).
    #[serde(default)]
    pub max_open_cases: Option<usize>,
    /// Threads of one vector search (ADR 0080).
    #[serde(rename = "vectorSearchThreads", default)]
    pub vector_threads: Option<usize>,
}

impl Config {
    /// Per value `self`, otherwise `other`.
    pub fn or(self, other: Config) -> Config {
        let set = |v: Option<u64>| v.filter(|n| *n > 0);
        let set_n = |v: Option<usize>| v.filter(|n| *n > 0);
        Config {
            memory_budget_mib: set(self.memory_budget_mib).or(set(other.memory_budget_mib)),
            max_open_cases: set_n(self.max_open_cases).or(set_n(other.max_open_cases)),
            vector_threads: set_n(self.vector_threads).or(set_n(other.vector_threads)),
        }
    }
}

/// The budget and its split, as derived from [`Config`] and the machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Limits {
    /// Bytes for all caches of all cases together.
    pub total: u64,
    /// Whether `total` was configured (otherwise derived from the hardware).
    pub configured: bool,
    /// Kept responses (counts, histograms, conversations, …: [`crate::cache::Lru`]).
    pub responses: u64,
    /// Complete orders of sorts without an index ([`crate::cache::IdLists`]).
    pub orders: u64,
    /// Rows read for relations ([`crate::relations`]).
    pub relations: u64,
    /// SQLite page caches of all connections together ([`Limits::sqlite_cache_kib`]).
    pub sqlite: u64,
    pub max_open_cases: usize,
    /// Threads of one vector search.
    pub vector_threads: usize,
    /// Vector searches at the same time; `vector_threads × vector_searches` ≈ cores.
    pub vector_searches: usize,
}

/// A case holds more than its caches: catalog, derived structures (time and path orders of a
/// large case reach hundreds of MiB), similarity index, connections with their schema. The
/// number of cases held open is derived from the budget with this much per case.
const PER_CASE: u64 = 512 * MIB;

impl Limits {
    pub fn derive(cfg: Config, processing_alongside: bool) -> Limits {
        let cfg = cfg.or(Config::default());
        let auto = resources::viewer_memory_budget(processing_alongside);
        let total = cfg
            .memory_budget_mib
            .map_or(auto, |m| m.saturating_mul(MIB))
            .max(256 * MIB);
        let pct = |p: u64, floor: u64| (total / 100 * p).max(floor);
        let cores = resources::cores();
        // Measured (docs/performance.md, vector search): the scan stops gaining beyond about
        // eight threads (memory bandwidth); the other cores serve further searches.
        let vector_threads = cfg.vector_threads.unwrap_or_else(|| cores.min(8)).max(1);
        Limits {
            total,
            configured: cfg.memory_budget_mib.is_some(),
            responses: pct(15, 64 * MIB),
            orders: pct(15, 128 * MIB),
            relations: pct(30, 128 * MIB),
            sqlite: pct(25, 64 * MIB),
            max_open_cases: cfg
                .max_open_cases
                .unwrap_or_else(|| (total / PER_CASE).clamp(4, 64) as usize),
            vector_threads,
            vector_searches: (cores / vector_threads).clamp(1, 8),
        }
    }

    /// SQLite page cache of one connection in KiB: the SQLite share over all places of the
    /// admission ([`crate::pool::admission`]), i.e. over the queries that can run at once
    /// across all cases. With memory mapping the case file's pages are not copied into this
    /// cache; it bounds what a sort or grouping keeps in memory before it spills.
    pub fn sqlite_cache_kib(&self) -> u64 {
        let places = (crate::pool::default_size() * 4) as u64;
        (self.sqlite / places).clamp(16 * MIB, 512 * MIB) / 1024
    }
}

struct Current {
    cfg: Config,
    processing: bool,
    limits: Limits,
}

static CURRENT: LazyLock<RwLock<Current>> = LazyLock::new(|| {
    let cfg = defaults_file_config(&ViewOptions::default());
    RwLock::new(Current {
        cfg,
        processing: false,
        limits: Limits::derive(cfg, false),
    })
});

/// The limits in effect.
pub fn limits() -> Limits {
    CURRENT.read().unwrap_or_else(|e| e.into_inner()).limits
}

/// Sets the budget: `cfg` (command line) before the defaults file, then the hardware.
/// `processing_alongside`: this process may also process cases (FLOW), which then need memory
/// of their own. Shares already in use shrink or grow at once.
pub fn configure(cfg: Config, defaults: Config, processing_alongside: bool) -> Limits {
    let cfg = cfg.or(defaults);
    let limits = Limits::derive(cfg, processing_alongside);
    {
        let mut g = CURRENT.write().unwrap_or_else(|e| e.into_inner());
        *g = Current {
            cfg,
            processing: processing_alongside,
            limits,
        };
    }
    apply(&limits);
    limits
}

/// [`configure`] from the options of the program: their values, then the defaults file.
pub fn configure_from(opts: &ViewOptions) -> Limits {
    configure(
        opts.memory.or(browser_config(opts)),
        defaults_file_config(opts),
        opts.app != crate::App::Viewer,
    )
}

/// Values of the browser access settings (`<config>/net/browser.json`, server mode ADR 0079),
/// when FLOW serves cases to browsers from its window instead of `flowN6 node`.
pub fn browser_config(opts: &ViewOptions) -> Config {
    #[cfg(not(feature = "net"))]
    {
        let _ = opts;
        Config::default()
    }
    #[cfg(feature = "net")]
    browser_config_net(opts)
}

#[cfg(feature = "net")]
fn browser_config_net(opts: &ViewOptions) -> Config {
    let Some(dir) = crate::launcher::config_dir(opts) else {
        return Config::default();
    };
    let b = flown6_net::browser::BrowserConfig::load(&dir.join("net"));
    Config {
        memory_budget_mib: b.memory_budget_mib,
        max_open_cases: b.max_open_cases,
        vector_threads: b.vector_search_threads,
    }
}

/// The configuration in effect (for the status page).
pub fn config() -> (Config, bool) {
    let g = CURRENT.read().unwrap_or_else(|e| e.into_inner());
    (g.cfg, g.processing)
}

/// `memoryBudgetMiB`, `maxOpenCases`, `vectorSearchThreads` from `flown6-defaults.json`.
pub fn defaults_file_config(opts: &ViewOptions) -> Config {
    crate::launcher::defaults_file(opts)
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice::<Config>(&b).ok())
        .unwrap_or_default()
}

fn apply(l: &Limits) {
    let s = shares();
    s.responses.set_limit(l.responses);
    s.orders.set_limit(l.orders);
    s.relations.set_limit(l.relations);
}

/// The shares of the process.
pub struct Shares {
    pub responses: Arc<Share>,
    pub orders: Arc<Share>,
    pub relations: Arc<Share>,
}

pub fn shares() -> &'static Shares {
    static S: LazyLock<Shares> = LazyLock::new(|| {
        let l = limits();
        Shares {
            responses: Arc::new(Share::new(l.responses, true)),
            orders: Arc::new(Share::new(l.orders, true)),
            relations: Arc::new(Share::new(l.relations, true)),
        }
    });
    &S
}

/// A cache of one case that keeps its entries in a [`Share`].
pub trait Member: Send + Sync {
    /// Tick ([`Share::tick`]) of the least recently used entry; `None` when empty.
    fn oldest(&self) -> Option<u64>;
    /// Drops the least recently used entry (and gives its bytes back to the share). `false`:
    /// nothing left to drop.
    fn evict_oldest(&self) -> bool;
}

/// Byte budget of one kind of cache, for all cases together.
pub struct Share {
    limit: AtomicU64,
    used: AtomicU64,
    /// Use counter of all members: comparable across cases.
    tick: AtomicU64,
    members: Mutex<Vec<Weak<dyn Member>>>,
    /// One eviction pass at a time (two would each drop entries for the same excess).
    enforcing: Mutex<()>,
    /// Shrink when the machine runs short of memory ([`under_pressure`]).
    watch_pressure: bool,
}

impl Share {
    pub fn new(limit: u64, watch_pressure: bool) -> Share {
        Share {
            limit: AtomicU64::new(limit),
            used: AtomicU64::new(0),
            tick: AtomicU64::new(0),
            members: Mutex::new(vec![]),
            enforcing: Mutex::new(()),
            watch_pressure,
        }
    }

    pub fn set_limit(&self, limit: u64) {
        self.limit.store(limit, Ordering::Relaxed);
        self.enforce();
    }

    /// The configured limit (what one case alone may use).
    pub fn limit(&self) -> u64 {
        self.limit.load(Ordering::Relaxed)
    }

    /// The limit right now: a quarter of it while the machine is short of memory.
    pub fn effective_limit(&self) -> u64 {
        let l = self.limit();
        if self.watch_pressure && under_pressure() {
            l / 4
        } else {
            l
        }
    }

    /// Largest single entry worth keeping: an eighth of the limit, so one huge value does not
    /// push out everything else.
    pub fn entry_limit(&self) -> u64 {
        (self.limit() / 8).min(1 << 30)
    }

    pub fn used(&self) -> u64 {
        self.used.load(Ordering::Relaxed)
    }

    /// Next use tick.
    pub fn tick(&self) -> u64 {
        self.tick.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub fn register(&self, m: Weak<dyn Member>) {
        let mut g = self.members.lock().unwrap_or_else(|e| e.into_inner());
        g.retain(|w| w.strong_count() > 0);
        g.push(m);
    }

    /// A member's bytes changed from `before` to `after`.
    pub fn adjust(&self, before: u64, after: u64) {
        if after >= before {
            self.used.fetch_add(after - before, Ordering::Relaxed);
        } else {
            let d = before - after;
            // Never below zero, even if a member miscounted.
            let mut u = self.used.load(Ordering::Relaxed);
            while let Err(now) = self.used.compare_exchange_weak(
                u,
                u.saturating_sub(d),
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                u = now;
            }
        }
    }

    /// Drops least recently used entries of all members until the share is within its limit.
    /// Must be called without holding a member's lock.
    pub fn enforce(&self) {
        if self.used() <= self.effective_limit() {
            return;
        }
        let _one = self.enforcing.lock().unwrap_or_else(|e| e.into_inner());
        while self.used() > self.effective_limit() {
            let members: Vec<Arc<dyn Member>> = {
                let mut g = self.members.lock().unwrap_or_else(|e| e.into_inner());
                g.retain(|w| w.strong_count() > 0);
                g.iter().filter_map(Weak::upgrade).collect()
            };
            let victim = members
                .iter()
                .filter_map(|m| m.oldest().map(|t| (t, m)))
                .min_by_key(|(t, _)| *t);
            match victim {
                Some((_, m)) if m.evict_oldest() => {}
                _ => break,
            }
        }
    }
}

/// Is the machine short of memory (less than a tenth of it available)? Checked at most every
/// two seconds.
fn under_pressure() -> bool {
    static LAST: AtomicU64 = AtomicU64::new(0);
    static STATE: AtomicBool = AtomicBool::new(false);
    static START: LazyLock<std::time::Instant> = LazyLock::new(std::time::Instant::now);
    let now = START.elapsed().as_millis() as u64 + 1;
    let last = LAST.load(Ordering::Relaxed);
    if last == 0 || now.saturating_sub(last) >= 2000 {
        LAST.store(now, Ordering::Relaxed);
        let short = resources::memory().is_some_and(|(total, avail)| avail < total / 10);
        STATE.store(short, Ordering::Relaxed);
    }
    STATE.load(Ordering::Relaxed)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    struct Fake {
        share: Arc<Share>,
        entries: Mutex<Vec<(u64, u64)>>,
    }

    impl Fake {
        fn put(&self, bytes: u64) {
            let t = self.share.tick();
            self.entries.lock().unwrap().push((t, bytes));
            self.share.adjust(0, bytes);
            self.share.enforce();
        }
        fn bytes(&self) -> u64 {
            self.entries.lock().unwrap().iter().map(|e| e.1).sum()
        }
    }

    impl Member for Fake {
        fn oldest(&self) -> Option<u64> {
            self.entries.lock().unwrap().first().map(|e| e.0)
        }
        fn evict_oldest(&self) -> bool {
            let mut g = self.entries.lock().unwrap();
            if g.is_empty() {
                return false;
            }
            let (_, b) = g.remove(0);
            self.share.adjust(b, 0);
            true
        }
    }

    fn member(share: &Arc<Share>) -> Arc<Fake> {
        let m = Arc::new(Fake {
            share: share.clone(),
            entries: Mutex::new(vec![]),
        });
        let w: Weak<dyn Member> = Arc::downgrade(&(m.clone() as Arc<dyn Member>));
        share.register(w);
        m
    }

    /// One case alone may fill the whole share; a second one takes from the least recently
    /// used entries of either, and the sum never exceeds the limit.
    #[test]
    fn share_is_one_budget_for_all_cases() {
        let share = Arc::new(Share::new(100, false));
        let a = member(&share);
        for _ in 0..10 {
            a.put(10);
        }
        assert_eq!(a.bytes(), 100);
        let b = member(&share);
        b.put(30);
        assert_eq!(share.used(), 100);
        assert_eq!(a.bytes(), 70, "the oldest of a went");
        assert_eq!(b.bytes(), 30);
        // Least recently used first, whichever case it belongs to: a's old entries go before
        // b's newer one …
        a.put(30);
        assert_eq!((a.bytes(), b.bytes()), (70, 30));
        a.put(30);
        assert_eq!((a.bytes(), b.bytes()), (70, 30));
        // … and once b's is the oldest, it goes.
        a.put(10);
        assert_eq!(b.bytes(), 30);
        a.put(10);
        assert_eq!((a.bytes(), b.bytes()), (80, 0));
        assert_eq!(share.used(), 80);
        // Shrinking the limit evicts at once.
        share.set_limit(40);
        assert!(share.used() <= 40);
        // A closed case gives its bytes back (its member is gone).
        drop(b);
        let c = member(&share);
        c.put(10);
        assert!(share.used() <= 40);
    }

    #[test]
    fn limits_scale_with_budget_and_respect_configuration() {
        let small = Limits::derive(
            Config {
                memory_budget_mib: Some(1024),
                ..Config::default()
            },
            false,
        );
        assert_eq!(small.total, 1 << 30);
        assert!(small.configured);
        assert!(small.responses + small.orders + small.relations + small.sqlite <= small.total);
        assert_eq!(small.max_open_cases, 4);
        let big = Limits::derive(
            Config {
                memory_budget_mib: Some(64 * 1024),
                max_open_cases: None,
                vector_threads: Some(3),
            },
            false,
        );
        assert_eq!(big.max_open_cases, 64);
        assert_eq!(big.vector_threads, 3);
        assert!(big.relations > small.relations);
        let fixed = Limits::derive(
            Config {
                max_open_cases: Some(2),
                ..Config::default()
            },
            true,
        );
        assert_eq!(fixed.max_open_cases, 2);
        assert!(!fixed.configured);
        // Command line before defaults file; 0 means automatic.
        let c = Config {
            memory_budget_mib: Some(0),
            max_open_cases: Some(5),
            vector_threads: None,
        }
        .or(Config {
            memory_budget_mib: Some(2048),
            max_open_cases: Some(9),
            vector_threads: Some(2),
        });
        assert_eq!(c.memory_budget_mib, Some(2048));
        assert_eq!(c.max_open_cases, Some(5));
        assert_eq!(c.vector_threads, Some(2));
        let parsed: Config = serde_json::from_str(
            r#"{"lang":"de","memoryBudgetMiB":4096,"maxOpenCases":12,"vectorSearchThreads":4}"#,
        )
        .unwrap();
        assert_eq!(
            parsed,
            Config {
                memory_budget_mib: Some(4096),
                max_open_cases: Some(12),
                vector_threads: Some(4)
            }
        );
    }
}
