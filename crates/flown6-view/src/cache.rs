//! Small caches of the viewer (ADR 0013): counts and histograms per identical
//! query (LRU) and weak ETags for the API's GET requests (canonical-data-layer §6:
//! `ETag` + `Cache-Control: private, no-cache`, `304` on `If-None-Match`).
//!
//! Both hang on the state's revision: every change in the sidecar (tags, notes, bookmarks,
//! settings, reports) and the completion of the case hash increment it. The case file itself
//! is immutable while it is open.

use crate::api::AppRef;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::Value as J;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Condvar, Mutex};

use crate::budget::{Member, Share};
use std::sync::{Arc, Weak};

/// Entries of one case at most (the byte budget is shared by all cases, [`crate::budget`]);
/// bounds the bookkeeping of a case whose entries are all tiny.
const CAPACITY: usize = 8192;

struct Entry {
    value: J,
    tick: u64,
    bytes: usize,
}

#[derive(Default)]
struct LruInner {
    map: HashMap<String, Entry>,
    /// Keys by last use (tick of the share), oldest first.
    order: BTreeMap<u64, String>,
    bytes: usize,
}

struct LruCore {
    inner: Mutex<LruInner>,
    share: Arc<Share>,
}

impl LruCore {
    fn lock(&self) -> std::sync::MutexGuard<'_, LruInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Drops the oldest entry; the caller holds the lock.
    fn pop_oldest(&self, g: &mut LruInner) -> bool {
        let Some((_, old)) = g.order.pop_first() else {
            return false;
        };
        if let Some(e) = g.map.remove(&old) {
            g.bytes -= e.bytes;
            self.share.adjust(e.bytes as u64, 0);
        }
        true
    }
}

impl Member for LruCore {
    fn oldest(&self) -> Option<u64> {
        self.lock().order.first_key_value().map(|(t, _)| *t)
    }

    fn evict_oldest(&self) -> bool {
        let mut g = self.lock();
        self.pop_oldest(&mut g)
    }
}

impl Drop for LruCore {
    fn drop(&mut self) {
        let bytes = self.inner.get_mut().map_or(0, |g| g.bytes);
        self.share.adjust(bytes as u64, 0);
    }
}

/// LRU over key (SQL + values + revision) → JSON, bounded in bytes by the process-wide share
/// [`crate::budget::Shares::responses`]: cached rows of conversations or a histogram per filter
/// can be large, and with many users each one's filters fill the cache.
pub struct Lru {
    core: Arc<LruCore>,
    flights: Flights,
}

impl Default for Lru {
    fn default() -> Self {
        Lru::with_share(crate::budget::shares().responses.clone())
    }
}

impl Lru {
    pub fn with_share(share: Arc<Share>) -> Lru {
        let core = Arc::new(LruCore {
            inner: Mutex::default(),
            share: share.clone(),
        });
        let weak: Weak<dyn Member> = Arc::downgrade(&(core.clone() as Arc<dyn Member>));
        share.register(weak);
        Lru {
            core,
            flights: Flights::default(),
        }
    }

    pub fn get(&self, key: &str) -> Option<J> {
        let tick = self.core.share.tick();
        let mut g = self.core.lock();
        let e = g.map.get_mut(key)?;
        let old = std::mem::replace(&mut e.tick, tick);
        let v = e.value.clone();
        if let Some(k) = g.order.remove(&old) {
            g.order.insert(tick, k);
        }
        Some(v)
    }

    pub fn put(&self, key: String, value: J) {
        let bytes = key.len() + approx_bytes(&value);
        let share = &self.core.share;
        {
            let mut g = self.core.lock();
            if let Some(old) = g.map.remove(&key) {
                g.order.remove(&old.tick);
                g.bytes -= old.bytes;
                share.adjust(old.bytes as u64, 0);
            }
            if bytes as u64 > share.entry_limit() {
                return;
            }
            let tick = share.tick();
            g.order.insert(tick, key.clone());
            g.map.insert(key, Entry { value, tick, bytes });
            g.bytes += bytes;
            share.adjust(0, bytes as u64);
            // One case alone may use the whole share; the share then takes from all cases.
            while g.map.len() > CAPACITY || g.bytes as u64 > share.limit() {
                if !self.core.pop_oldest(&mut g) {
                    break;
                }
            }
        }
        share.enforce();
    }

    /// The cached value of `key`, or `compute`d and kept. Concurrent callers with the same key
    /// (many users opening the same view, a burst of identical requests) compute it once: the
    /// others wait for the first and take its result. `gave_up` ends the wait (cancelled
    /// request); the caller then computes on its own.
    pub fn get_or_compute<E>(
        &self,
        key: &str,
        gave_up: &dyn Fn() -> bool,
        compute: impl FnOnce() -> Result<J, E>,
    ) -> Result<J, E> {
        if let Some(v) = self.get(key) {
            return Ok(v);
        }
        match self.flights.lead(key, gave_up) {
            Lead::Leader(_flight) => {
                let v = compute()?;
                self.put(key.to_string(), v.clone());
                Ok(v)
            }
            // The leader finished. Without its result (failed, cancelled, too large to keep)
            // compute on one's own: waiting for each other in turn would serialize them.
            Lead::Waited => match self.get(key) {
                Some(v) => Ok(v),
                None => compute(),
            },
            Lead::GaveUp => compute(),
        }
    }

    /// Single-flight of a computation that is kept only under a condition (e.g. it took long):
    /// see [`Flights::lead`].
    pub fn lead(&self, key: &str, gave_up: &dyn Fn() -> bool) -> Lead<'_> {
        self.flights.lead(key, gave_up)
    }
}

/// Rough size of a JSON value in memory (allocation of strings, vectors and maps).
fn approx_bytes(v: &J) -> usize {
    match v {
        J::Null | J::Bool(_) | J::Number(_) => 16,
        J::String(s) => 24 + s.len(),
        J::Array(a) => 24 + a.iter().map(approx_bytes).sum::<usize>(),
        J::Object(o) => {
            48 + o
                .iter()
                .map(|(k, v)| 32 + k.len() + approx_bytes(v))
                .sum::<usize>()
        }
    }
}

/// Keys being computed right now ([`Lru::get_or_compute`]).
#[derive(Default)]
pub struct Flights {
    running: Mutex<HashMap<String, usize>>,
    done: Condvar,
}

/// Outcome of [`Flights::lead`].
pub enum Lead<'a> {
    /// Nobody computes the key: the caller does; the computation ends when this is dropped.
    Leader(Flight<'a>),
    /// Another caller computed the key in the meantime (successfully or not).
    Waited,
    /// `gave_up` returned true while waiting.
    GaveUp,
}

impl Flights {
    /// Lead the computation of `key`, or wait until the running one ends.
    pub fn lead(&self, key: &str, gave_up: &dyn Fn() -> bool) -> Lead<'_> {
        let mut g = self.running.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(waiting) = g.get_mut(key) {
            *waiting += 1;
            loop {
                if gave_up() {
                    if let Some(w) = g.get_mut(key) {
                        *w = w.saturating_sub(1);
                    }
                    return Lead::GaveUp;
                }
                g = self
                    .done
                    .wait_timeout(g, std::time::Duration::from_millis(100))
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
                if !g.contains_key(key) {
                    return Lead::Waited;
                }
            }
        }
        g.insert(key.to_string(), 0);
        Lead::Leader(Flight {
            flights: self,
            key: key.to_string(),
        })
    }
}

/// A running computation ([`Lead::Leader`]); dropping it wakes the waiting callers.
pub struct Flight<'a> {
    flights: &'a Flights,
    key: String,
}

impl Flight<'_> {
    /// Whether other callers are waiting for this result (then it is worth keeping).
    pub fn awaited(&self) -> bool {
        self.flights
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&self.key)
            .is_some_and(|n| *n > 0)
    }
}

impl Drop for Flight<'_> {
    fn drop(&mut self) {
        self.flights
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
        self.flights.done.notify_all();
    }
}

/// Complete orders (IDs) of sorts without an index, for further pages of the same list.
/// One list can hold millions of IDs: bounded in bytes by the process-wide share
/// [`crate::budget::Shares::orders`]. Running readers may keep using evicted lists.
pub struct IdLists {
    core: Arc<IdCore>,
}

/// Key, order and last use (tick of the share); least recently used first.
type IdEntry = (String, Arc<Vec<i64>>, u64);

struct IdCore {
    inner: Mutex<VecDeque<IdEntry>>,
    share: Arc<Share>,
}

fn id_bytes(list: &Vec<i64>) -> u64 {
    list.capacity().saturating_mul(std::mem::size_of::<i64>()) as u64
}

impl IdCore {
    fn lock(&self) -> std::sync::MutexGuard<'_, VecDeque<IdEntry>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Member for IdCore {
    fn oldest(&self) -> Option<u64> {
        self.lock().front().map(|e| e.2)
    }

    fn evict_oldest(&self) -> bool {
        let Some(old) = self.lock().pop_front() else {
            return false;
        };
        self.share.adjust(id_bytes(&old.1), 0);
        true
    }
}

impl Drop for IdCore {
    fn drop(&mut self) {
        let g = self.inner.get_mut().unwrap_or_else(|e| e.into_inner());
        let bytes: u64 = g.iter().map(|e| id_bytes(&e.1)).sum();
        self.share.adjust(bytes, 0);
    }
}

impl Default for IdLists {
    fn default() -> Self {
        IdLists::with_share(crate::budget::shares().orders.clone())
    }
}

impl IdLists {
    /// Orders of one case at most (they are few and large; the bytes are bounded by the share).
    const KEEP: usize = 32;

    pub fn with_share(share: Arc<Share>) -> IdLists {
        let core = Arc::new(IdCore {
            inner: Mutex::default(),
            share: share.clone(),
        });
        let weak: Weak<dyn Member> = Arc::downgrade(&(core.clone() as Arc<dyn Member>));
        share.register(weak);
        IdLists { core }
    }

    /// Would an order of `n` IDs fit into the memory budget at all? Up to half the share: a
    /// second order of the same size still fits beside it.
    pub fn fits(n: usize) -> bool {
        Self::fits_in(&crate::budget::shares().orders, n)
    }

    fn fits_in(share: &Share, n: usize) -> bool {
        (n as u64).saturating_mul(std::mem::size_of::<i64>() as u64) <= share.limit() / 2
    }

    pub fn get(&self, key: &str) -> Option<Arc<Vec<i64>>> {
        let tick = self.core.share.tick();
        let mut g = self.core.lock();
        let pos = g.iter().position(|(k, _, _)| k == key)?;
        let mut entry = g.remove(pos)?;
        entry.2 = tick;
        let value = entry.1.clone();
        g.push_back(entry);
        Some(value)
    }

    /// Keeps `list` (without spare capacity: a list collected in place from wider sort tuples
    /// keeps their allocation, several times its length, and then never fit the budget) and
    /// returns it shared.
    pub fn put(&self, key: String, mut list: Vec<i64>) -> Arc<Vec<i64>> {
        list.shrink_to_fit();
        let list = Arc::new(list);
        self.keep(key, list.clone());
        list
    }

    fn keep(&self, key: String, list: Arc<Vec<i64>>) {
        let share = &self.core.share;
        {
            let mut g = self.core.lock();
            let mut freed = 0;
            g.retain(|(k, v, _)| {
                let same = *k == key;
                if same {
                    freed += id_bytes(v);
                }
                !same
            });
            share.adjust(freed, 0);
            let bytes = id_bytes(&list);
            if bytes > share.limit() / 2 {
                return;
            }
            let mut used: u64 = g.iter().map(|e| id_bytes(&e.1)).sum();
            while g.len() >= Self::KEEP || used + bytes > share.limit() {
                let Some(old) = g.pop_front() else { break };
                used -= id_bytes(&old.1);
                share.adjust(id_bytes(&old.1), 0);
            }
            g.push_back((key, list, share.tick()));
            share.adjust(0, bytes);
        }
        share.enforce();
    }
}

/// Up to this length (SQL plus values) a key is kept as text; longer ones as a digest.
const KEY_INLINE: usize = 1024;

/// Key of a query with its values. Long ones (a content filter or folder selection passes up to
/// 500 000 IDs as one JSON value, several MB) become a SHA-256 digest: the caches hold hundreds of
/// keys, and as text each such key would weigh as much as the value list itself.
pub fn key(revision: u64, sql: &str, values: &[rusqlite::types::Value]) -> String {
    use rusqlite::types::Value;
    use sha2::{Digest, Sha256};
    let len = |v: &Value| match v {
        Value::Text(t) => t.len(),
        Value::Blob(b) => b.len(),
        _ => 8,
    };
    if sql.len() + values.iter().map(len).sum::<usize>() <= KEY_INLINE {
        return format!("{revision}\u{1}{sql}\u{1}{values:?}");
    }
    let mut h = Sha256::new();
    h.update((sql.len() as u64).to_le_bytes());
    h.update(sql.as_bytes());
    for v in values {
        // Type tag and length first: no two value lists give the same byte stream.
        let (tag, bytes): (u8, std::borrow::Cow<'_, [u8]>) = match v {
            Value::Null => (0, (&[][..]).into()),
            Value::Integer(i) => (1, i.to_le_bytes().to_vec().into()),
            Value::Real(r) => (2, r.to_bits().to_le_bytes().to_vec().into()),
            Value::Text(t) => (3, t.as_bytes().into()),
            Value::Blob(b) => (4, b.as_slice().into()),
        };
        h.update([tag]);
        h.update((bytes.len() as u64).to_le_bytes());
        h.update(&bytes);
    }
    // Starts with `#`, the inline form with the revision's digits: the two never collide.
    format!("#{revision}\u{1}{}", flown6_catalog::hex(&h.finalize()))
}

fn fnv(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Responses that depend only on the case file, the sidecar and the hash. Lists with media are
/// missing: their availability (`available`) changes when `flowN6 extract` runs during the session.
const CACHEABLE: [&str; 12] = [
    "/api/meta",
    "/api/tree",
    "/api/artifacts/histogram",
    "/api/threads",
    "/api/thread",
    "/api/locations",
    "/api/timeline",
    "/api/timeline/lanes",
    "/api/tags",
    "/api/notes",
    "/api/bookmarks",
    "/api/reports",
];

/// Of [`CACHEABLE`], the responses that read the sidecar only through their filters (tags,
/// comments, lists in the URL); the others (`meta`, `tree` with alert counts, conversations
/// with their tags, the annotations themselves) depend on it in any case.
const DATA_ONLY: [&str; 4] = [
    "/api/artifacts/histogram",
    "/api/timeline",
    "/api/timeline/lanes",
    "/api/locations",
];

/// Middleware: weak ETag from session, revision, media store and URI. If `If-None-Match` matches,
/// it answers with `304` without running the query. Only for `GET` on [`CACHEABLE`].
pub async fn etag(State(st): State<AppRef>, req: Request, next: Next) -> Response {
    let cacheable = req.method() == Method::GET && CACHEABLE.contains(&req.uri().path());
    if !cacheable {
        return next.run(req).await;
    }
    let uri = req
        .uri()
        .path_and_query()
        .map(|p| p.as_str().to_string())
        .unwrap_or_default();
    // Responses that read only the case file keep their ETag across tag and comment changes
    // of other users ([`crate::state::AppState::rev_for`]). Decided from the parameters alone:
    // building the query here could resolve a content filter (seconds) on an async worker.
    let data_only = DATA_ONLY.contains(&req.uri().path())
        && axum::extract::Query::<crate::query::Params>::try_from_uri(req.uri())
            .is_ok_and(|axum::extract::Query(p)| !crate::query::may_read_sidecar(&p, &st.catalog));
    let revision = if data_only {
        format!("d{}", st.data_revision())
    } else {
        st.revision().to_string()
    };
    // Who asks: some answers depend on the person (`/api/meta` names the author, personal
    // settings in browser access). Without it, a second login in the same browser could get a
    // 304 for the first person's answer.
    let actor = req
        .extensions()
        .get::<crate::api::Actor>()
        .map(|a| fnv(&a.0))
        .unwrap_or(0);
    let tag = format!(
        "W/\"{}-{}-{}-{:016x}-{:016x}\"",
        st.session,
        revision,
        u8::from(st.has_store()),
        fnv(&uri),
        actor
    );
    let matches = req
        .headers()
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim() == tag));
    if matches {
        let mut r = StatusCode::NOT_MODIFIED.into_response();
        set_headers(&mut r, &tag);
        return r;
    }
    let mut r = next.run(req).await;
    if r.status() == StatusCode::OK {
        set_headers(&mut r, &tag);
    }
    r
}

fn set_headers(r: &mut Response<Body>, tag: &str) {
    if let Ok(v) = HeaderValue::from_str(tag) {
        r.headers_mut().insert(header::ETAG, v);
    }
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn replacing_lru_entry_refreshes_its_age() {
        let cache = Lru::with_share(Arc::new(Share::new(1 << 30, false)));
        for i in 0..CAPACITY {
            cache.put(i.to_string(), J::from(i));
        }
        cache.put("0".into(), J::from(42));
        cache.put("new".into(), J::Null);
        assert_eq!(cache.get("0"), Some(J::from(42)));
        assert_eq!(cache.get("1"), None);
    }

    #[test]
    fn id_lists_evict_least_recently_used_within_memory_budget() {
        let share = Arc::new(Share::new(64, false));
        let cache = IdLists::with_share(share.clone());
        let put = |key: &str| cache.keep(key.into(), Arc::new(vec![1, 2]));
        put("a");
        put("b");
        put("c");
        let active = cache.get("a").expect("cached");
        put("d");
        put("e");
        assert!(cache.get("a").is_some());
        assert!(cache.get("b").is_none());
        assert!(cache.get("e").is_some());
        assert!(share.used() <= 64);
        // The reserved capacity counts too, not just the current length.
        cache.keep("huge".into(), Arc::new(Vec::with_capacity(100)));
        assert!(cache.get("huge").is_none());
        assert!(cache.get("a").is_some());
        assert!(!IdLists::fits_in(&share, 5));
        assert!(IdLists::fits_in(&share, 4));
        // Another case's orders share the same budget: the least recently used of both go.
        let other = IdLists::with_share(share.clone());
        other.keep("x".into(), Arc::new(vec![1, 2, 3, 4]));
        assert!(share.used() <= 64, "{}", share.used());
        assert!(other.get("x").is_some());
        drop(other);
        assert!(share.used() <= 64 - 32);
        assert_eq!(*active, vec![1, 2]);
    }

    #[test]
    fn lru_is_bounded_in_bytes() {
        const LIMIT: u64 = 1 << 20;
        let share = Arc::new(Share::new(LIMIT, false));
        let cache = Lru::with_share(share.clone());
        let entry = share.entry_limit() as usize;
        let big = J::String("x".repeat(entry / 2));
        for i in 0..20 {
            cache.put(i.to_string(), big.clone());
        }
        let g = cache.core.lock();
        assert!(g.bytes as u64 <= LIMIT, "{}", g.bytes);
        assert_eq!(g.bytes as u64, share.used());
        assert!(g.map.len() < 20);
        assert_eq!(g.map.len(), g.order.len());
        drop(g);
        // The most recent ones stay, a value above the share of one entry is not kept.
        assert!(cache.get("19").is_some());
        cache.put("huge".into(), J::String("x".repeat(entry + 1)));
        assert!(cache.get("huge").is_none());
        // A second case fills the same share: the first one's oldest entries go, the total
        // stays within the limit, and closing a case gives its bytes back.
        let other = Lru::with_share(share.clone());
        for i in 0..20 {
            other.put(format!("o{i}"), big.clone());
        }
        assert!(share.used() <= LIMIT);
        assert!(cache.get("19").is_none());
        assert!(other.get("o19").is_some());
        drop(other);
        assert_eq!(share.used(), cache.core.lock().bytes as u64);
    }

    #[test]
    fn long_keys_are_digests_and_distinct() {
        use rusqlite::types::Value;
        let ids: String = format!(
            "[{}]",
            (0..500_000)
                .map(|i| i.to_string())
                .collect::<Vec<_>>()
                .join(",")
        );
        let a = key(
            3,
            "SELECT count(*) WHERE x IN (SELECT value FROM json_each(?))",
            &[Value::Text(ids.clone())],
        );
        assert!(a.len() < 100, "{}", a.len());
        assert_eq!(
            a,
            key(
                3,
                "SELECT count(*) WHERE x IN (SELECT value FROM json_each(?))",
                &[Value::Text(ids.clone())]
            )
        );
        let mut other = ids.clone();
        other.push(' ');
        assert_ne!(
            a,
            key(
                3,
                "SELECT count(*) WHERE x IN (SELECT value FROM json_each(?))",
                &[Value::Text(other)]
            )
        );
        assert_ne!(
            a,
            key(
                4,
                "SELECT count(*) WHERE x IN (SELECT value FROM json_each(?))",
                &[Value::Text(ids)]
            )
        );
        // Short keys stay readable.
        assert_eq!(
            key(1, "q", &[Value::Integer(2)]),
            "1\u{1}q\u{1}[Integer(2)]"
        );
    }

    /// Fifty identical requests at once (a team opening the same view) compute the value once.
    #[test]
    fn concurrent_identical_computations_run_once() {
        let cache = Arc::new(Lru::default());
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let threads: Vec<_> = (0..50)
            .map(|_| {
                let (cache, runs) = (cache.clone(), runs.clone());
                std::thread::spawn(move || {
                    cache
                        .get_or_compute("k", &|| false, || {
                            runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            std::thread::sleep(std::time::Duration::from_millis(200));
                            Ok::<_, ()>(J::from(7))
                        })
                        .unwrap()
                })
            })
            .collect();
        for t in threads {
            assert_eq!(t.join().unwrap(), J::from(7));
        }
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// A failing leader does not leave the others waiting; the next one computes.
    #[test]
    fn failed_leader_hands_over() {
        let cache = Arc::new(Lru::default());
        let c2 = cache.clone();
        let t = std::thread::spawn(move || {
            c2.get_or_compute("k", &|| false, || {
                std::thread::sleep(std::time::Duration::from_millis(150));
                Err::<J, &str>("cancelled")
            })
        });
        std::thread::sleep(std::time::Duration::from_millis(30));
        let v = cache.get_or_compute("k", &|| false, || Ok::<_, &str>(J::from(1)));
        assert_eq!(t.join().unwrap(), Err("cancelled"));
        assert_eq!(v, Ok(J::from(1)));
        // Giving up while waiting computes on one's own.
        let _lead = match cache.lead("x", &|| false) {
            Lead::Leader(f) => f,
            _ => panic!("leader"),
        };
        let v = cache.get_or_compute("x", &|| true, || Ok::<_, ()>(J::from(2)));
        assert_eq!(v, Ok(J::from(2)));
    }

    /// Regression: the order of a `data` sort (IDs collected in place from `(value, id)` pairs)
    /// carried five times its length as capacity, was never kept, and every further page sorted
    /// all records again (seconds per page).
    #[test]
    fn id_lists_keep_lists_with_spare_capacity() {
        let cache = IdLists::default();
        let wide: Vec<(String, i64)> = (0..1000).map(|i| (String::new(), i)).collect();
        let ids: Vec<i64> = wide.into_iter().map(|(_, id)| id).collect();
        assert!(ids.capacity() >= 2 * ids.len());
        let kept = cache.put("k".into(), ids);
        assert_eq!(kept.capacity(), 1000);
        assert!(cache.get("k").is_some());
    }
}
