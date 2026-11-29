//! HTTP routes of the hub (ADR 0024). Errors as `{"error", "code"}` as in the viewer.
//!
//! Nothing about reviewers is logged: neither alias nor identity nor key.
//!
//! Abuse limits (ADR 0024 addendum 2026-11-17), per client address (IPv6 per /56, the
//! smallest block a provider usually hands to one customer) and only in memory: requests per
//! minute, submissions per minute, and new submissions of unconfirmed reviewers per day; plus
//! a cap on all stored submissions of unconfirmed reviewers ([`crate::Limits`]) and the body
//! limit [`MAX_SUBMISSION_BYTES`]. Submissions signed by a confirmed reviewer pass when the
//! per-address limits are used up (addendum 2026-11-26). Behind a reverse proxy the client
//! address comes from `X-Forwarded-For` only with [`Config::trust_proxy`].

use crate::SubmitError;
use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use flown6_case::verification::format::MAX_SUBMISSION_BYTES;
use rusqlite::Connection;
use serde_json::json;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const INDEX_HTML: &str = include_str!("index.html");

/// Content Security Policy of the website: no foreign sources, requests only to the hub itself.
const CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; \
connect-src 'self'; img-src 'self' data:; form-action 'none'; frame-ancestors 'none'; base-uri 'none'";

/// Limits of the web server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// Requests per client address and minute (all routes).
    pub requests_per_minute: u32,
    /// Submissions (`POST /api/v1/submissions`) per client address and minute.
    pub submissions_per_minute: u32,
    /// New submissions of unconfirmed reviewers per client address and day.
    pub pending_per_day: u32,
    /// Stored submissions of unconfirmed reviewers in total.
    pub max_pending_total: u64,
    /// Take the client address from the last `X-Forwarded-For` entry (only behind a reverse
    /// proxy that sets it; otherwise clients could choose their address).
    pub trust_proxy: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            requests_per_minute: 300,
            submissions_per_minute: 20,
            pending_per_day: 50,
            max_pending_total: crate::Limits::default().max_pending_total,
            trust_proxy: false,
        }
    }
}

/// Time to receive the body of a submission.
const BODY_TIMEOUT: Duration = Duration::from_secs(60);

/// Client addresses tracked at most per counter (bounded memory).
const MAX_TRACKED: usize = 10_000;
const MINUTE: Duration = Duration::from_secs(60);
const DAY: Duration = Duration::from_secs(24 * 3600);

/// Fixed-window counter per client address.
#[derive(Debug)]
struct Counter {
    window: Duration,
    max: u32,
    slots: HashMap<IpAddr, (Instant, u32)>,
}

impl Counter {
    fn new(window: Duration, max: u32) -> Self {
        Counter {
            window,
            max,
            slots: HashMap::new(),
        }
    }

    /// Room for one more? `Err(wait)` otherwise. With `take`, counts it.
    fn check(&mut self, ip: IpAddr, now: Instant, take: bool) -> Result<(), Duration> {
        let window = self.window;
        if !self.slots.contains_key(&ip) && self.slots.len() >= MAX_TRACKED {
            self.slots
                .retain(|_, (start, _)| now.duration_since(*start) < window);
            if self.slots.len() >= MAX_TRACKED {
                // Still full: forget the oldest windows (closest to their end) instead of
                // refusing every new address – otherwise one sender with many addresses would
                // lock everybody else out. A tenth at once, so that a flood of new addresses
                // does not scan the table on every request.
                let mut starts: Vec<Instant> = self.slots.values().map(|v| v.0).collect();
                let n = (MAX_TRACKED / 10).max(1);
                let (_, cut, _) = starts.select_nth_unstable(n - 1);
                let cut = *cut;
                let mut left = n;
                self.slots.retain(|_, (start, _)| {
                    if left > 0 && *start <= cut {
                        left -= 1;
                        false
                    } else {
                        true
                    }
                });
            }
        }
        let slot = self.slots.entry(ip).or_insert((now, 0));
        if now.duration_since(slot.0) >= window {
            *slot = (now, 0);
        }
        if slot.1 >= self.max {
            return Err(window.saturating_sub(now.duration_since(slot.0)));
        }
        if take {
            slot.1 += 1;
        }
        Ok(())
    }
}

#[derive(Debug)]
struct Limiter {
    requests: Counter,
    submissions: Counter,
    pending: Counter,
}

/// Key of a client address: IPv4 (also IPv4-mapped IPv6) as is, IPv6 per /56 (a customer
/// usually gets a /56 or /48 and could otherwise rotate through 256 or more /64s).
fn client_key(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => {
            let s = v6.segments();
            IpAddr::from([s[0], s[1], s[2], s[3] & 0xff00, 0, 0, 0, 0])
        }
        v4 => v4,
    }
}

/// Client address: the socket peer, or behind a trusted proxy the last `X-Forwarded-For` entry
/// (the one the proxy appended). Unknown → unspecified (one shared bucket).
fn client_ip(cfg: &Config, peer: Option<SocketAddr>, headers: &HeaderMap) -> IpAddr {
    if cfg.trust_proxy
        && let Some(ip) = headers
            .get_all("x-forwarded-for")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .filter_map(|x| x.trim().parse::<IpAddr>().ok())
            .next_back()
    {
        return client_key(ip);
    }
    client_key(
        peer.map(|a| a.ip())
            .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
    )
}

#[derive(Clone)]
pub struct AppState {
    db: Arc<Mutex<Connection>>,
    /// Second, read-only connection for `/api/v1/coverage` and `/api/v1/stats` (file database
    /// only; WAL lets it read while a submission writes). A cache miss evaluates all results; on
    /// the only connection that would block every submission for the duration, and a stream of
    /// submissions would in turn make every coverage request wait. `None`: in-memory database,
    /// everything goes through `db`.
    reader: Option<Arc<Mutex<Connection>>>,
    cache: Arc<Mutex<Cache>>,
    config: Config,
    limiter: Arc<Mutex<Limiter>>,
}

/// The sender's per-address limits are used up: the submission passes only if a confirmed
/// reviewer signed it; otherwise 429 after this wait (set by [`limit`]).
#[derive(Clone, Copy)]
struct Throttled(Duration);

/// Client address of the request (set by [`limit`]).
#[derive(Clone, Copy)]
struct Client(IpAddr);

/// Ready responses of `/api/v1/coverage` and `/api/v1/stats`. Both are public and compute over
/// all results; without a cache every request would hold the only database connection for a
/// full evaluation. Valid as long as the database does not change: own submissions clear the
/// cache; changes by other connections (`flown6-hub reviewers confirm`) show up in
/// `PRAGMA data_version`.
#[derive(Default)]
struct Cache {
    data_version: i64,
    coverage: Option<axum::body::Bytes>,
    stats: Option<axum::body::Bytes>,
}

/// Router over an opened database ([`crate::open`]) with the default [`Config`].
pub fn router(conn: Connection) -> Router {
    router_with(conn, Config::default())
}

/// Router with explicit limits.
pub fn router_with(conn: Connection, config: Config) -> Router {
    let reader = open_reader(&conn).map(|c| Arc::new(Mutex::new(c)));
    let state = AppState {
        db: Arc::new(Mutex::new(conn)),
        reader,
        cache: Arc::default(),
        config,
        limiter: Arc::new(Mutex::new(Limiter {
            requests: Counter::new(MINUTE, config.requests_per_minute),
            submissions: Counter::new(MINUTE, config.submissions_per_minute),
            pending: Counter::new(DAY, config.pending_per_day),
        })),
    };
    Router::new()
        .route("/", get(index))
        .route("/api/v1/submissions", post(submit))
        .route("/api/v1/coverage", get(coverage))
        .route("/api/v1/stats", get(stats))
        .fallback(not_found)
        .layer(DefaultBodyLimit::max(MAX_SUBMISSION_BYTES))
        .layer(middleware::from_fn_with_state(state.clone(), limit))
        .with_state(state)
}

/// Read-only connection to the same database file as `conn`; `None` for an in-memory database
/// or if it cannot be opened (then the writer connection serves the reads, as before).
fn open_reader(conn: &Connection) -> Option<Connection> {
    use rusqlite::OpenFlags;
    let path = conn.path().filter(|p| !p.is_empty())?;
    let c = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    c.busy_timeout(Duration::from_secs(5)).ok()?;
    Some(c)
}

/// Serves `listener` until `shutdown` ends.
pub async fn serve(
    listener: tokio::net::TcpListener,
    conn: Connection,
    config: Config,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    axum::serve(
        listener,
        router_with(conn, config).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown)
    .await
}

fn too_many(wait: Duration, msg: &str) -> Response {
    let mut r = error(StatusCode::TOO_MANY_REQUESTS, "rate_limited", msg);
    if let Ok(v) = HeaderValue::from_str(&wait.as_secs().max(1).to_string()) {
        r.headers_mut().insert(header::RETRY_AFTER, v);
    }
    r
}

/// Per-address rate limits; a declared body above the limit is refused before reading it.
async fn limit(State(st): State<AppState>, mut req: Request, next: Next) -> Response {
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0);
    let ip = client_ip(&st.config, peer, req.headers());
    let submission = req.method() == Method::POST && req.uri().path() == "/api/v1/submissions";
    let throttled = {
        let now = Instant::now();
        let mut l = st.limiter.lock().unwrap_or_else(|p| p.into_inner());
        let requests = l.requests.check(ip, now, true);
        if !submission {
            if let Err(w) = requests {
                return too_many(w, "Too many requests; please try again later");
            }
            None
        } else {
            let submissions = l.submissions.check(ip, now, true);
            // Decided in `submit` once the signature shows whether a confirmed reviewer sent it.
            match (requests, submissions) {
                (Ok(()), Ok(())) => None,
                (Err(a), Err(b)) => Some(Throttled(a.max(b))),
                (Err(w), _) | (_, Err(w)) => Some(Throttled(w)),
            }
        }
    };
    if submission
        && req
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok())
            .is_some_and(|n| n > MAX_SUBMISSION_BYTES as u64)
    {
        return too_large();
    }
    req.extensions_mut().insert(Client(ip));
    if let Some(t) = throttled {
        req.extensions_mut().insert(t);
    }
    next.run(req).await
}

fn too_large() -> Response {
    error(
        StatusCode::PAYLOAD_TOO_LARGE,
        "payload_too_large",
        format!("Submission larger than {} KiB", MAX_SUBMISSION_BYTES / 1024),
    )
}

fn error(status: StatusCode, code: &str, msg: impl Into<String>) -> Response {
    (
        status,
        axum::Json(json!({ "error": msg.into(), "code": code })),
    )
        .into_response()
}

fn internal(msg: impl std::fmt::Display) -> Response {
    let _ = &msg;
    flown6_log::error!(crate::diag::codes::INTERNAL);
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "internal",
        "Internal error",
    )
}

/// Runs database work outside the async runtime.
async fn with_db<T: Send + 'static>(
    st: &AppState,
    f: impl FnOnce(&mut Connection) -> T + Send + 'static,
) -> Result<T, tokio::task::JoinError> {
    run_on(st.db.clone(), f).await
}

/// Read-only work: on the reader connection if there is one.
async fn with_reader<T: Send + 'static>(
    st: &AppState,
    f: impl FnOnce(&mut Connection) -> T + Send + 'static,
) -> Result<T, tokio::task::JoinError> {
    run_on(st.reader.clone().unwrap_or_else(|| st.db.clone()), f).await
}

async fn run_on<T: Send + 'static>(
    db: Arc<Mutex<Connection>>,
    f: impl FnOnce(&mut Connection) -> T + Send + 'static,
) -> Result<T, tokio::task::JoinError> {
    tokio::task::spawn_blocking(move || {
        let mut c = db.lock().unwrap_or_else(|p| p.into_inner());
        f(&mut c)
    })
    .await
}

async fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "not_found", "Not found")
}

async fn index() -> Response {
    let mut r = (
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        INDEX_HTML,
    )
        .into_response();
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    r
}

async fn submit(
    State(st): State<AppState>,
    client: Option<axum::Extension<Client>>,
    throttled: Option<axum::Extension<Throttled>>,
    body: Body,
) -> Response {
    // A client that announces a body and then trickles it would hold this request (and a
    // connection) open for as long as it likes; a submission is at most a few hundred KiB.
    let bytes = match tokio::time::timeout(
        BODY_TIMEOUT,
        axum::body::to_bytes(body, MAX_SUBMISSION_BYTES),
    )
    .await
    {
        Ok(Ok(b)) => b,
        Ok(Err(_)) => return too_large(),
        Err(_) => {
            return error(
                StatusCode::REQUEST_TIMEOUT,
                "timeout",
                "The submission did not arrive in time",
            );
        }
    };
    let ip = client
        .map(|c| c.0.0)
        .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    // Quota of new submissions of unconfirmed reviewers from this address.
    let allow_pending = st
        .limiter
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .pending
        .check(ip, Instant::now(), false)
        .is_ok();
    let limits = crate::Limits {
        allow_pending,
        max_pending_total: st.config.max_pending_total,
        confirmed_only: throttled.is_some(),
    };
    let cache = st.cache.clone();
    let res = match with_db(&st, move |c| {
        let r = crate::submit_limited(c, &bytes, limits);
        if r.is_ok() {
            // Still under the database lock: no request sees old numbers as fresh.
            let mut g = cache.lock().unwrap_or_else(|p| p.into_inner());
            g.coverage = None;
            g.stats = None;
        }
        r
    })
    .await
    {
        Ok(r) => r,
        Err(e) => return internal(e),
    };
    match res {
        Ok(a) => {
            if a.created && a.status != crate::Status::Confirmed {
                let _ = st
                    .limiter
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .pending
                    .check(ip, Instant::now(), true);
            }
            let code = if a.created {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            };
            (
                code,
                axum::Json(json!({
                    "id": a.id,
                    "reviewer": { "alias": a.alias, "status": a.status.as_str() },
                    "replaced": a.replaced,
                })),
            )
                .into_response()
        }
        Err(e @ SubmitError::Validation(_)) => {
            error(StatusCode::BAD_REQUEST, "validation_error", e.to_string())
        }
        Err(e @ SubmitError::IdConflict(_)) => {
            error(StatusCode::CONFLICT, "id_conflict", e.to_string())
        }
        Err(e @ SubmitError::AliasTaken(_)) => {
            error(StatusCode::CONFLICT, "alias_taken", e.to_string())
        }
        Err(e @ SubmitError::Revoked) => error(StatusCode::FORBIDDEN, "revoked", e.to_string()),
        Err(SubmitError::PendingLimit(m)) => too_many(Duration::from_secs(3600), &m),
        Err(e @ SubmitError::RateLimited) => {
            too_many(throttled.map_or(MINUTE, |t| t.0.0), &e.to_string())
        }
        Err(SubmitError::Db(e)) => internal(e),
    }
}

/// Response from the cache or newly computed (`slot` selects the field in [`Cache`]).
async fn cached(
    st: &AppState,
    slot: fn(&mut Cache) -> &mut Option<axum::body::Bytes>,
    compute: fn(&Connection) -> Result<Vec<u8>, String>,
) -> Response {
    let cache = st.cache.clone();
    // `PRAGMA data_version` of the reader changes with every commit of the writer connection
    // (and of `flown6-hub reviewers …` in another process), so the cache stays correct; a
    // result computed from a snapshot that was overtaken meanwhile is stored under the old
    // version and discarded by the next request.
    let res = with_reader(st, move |c| -> Result<axum::body::Bytes, String> {
        let version: i64 = c
            .query_row("PRAGMA data_version", [], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        {
            let mut g = cache.lock().unwrap_or_else(|p| p.into_inner());
            if g.data_version != version {
                *g = Cache {
                    data_version: version,
                    ..Default::default()
                };
            }
            if let Some(b) = slot(&mut g) {
                return Ok(b.clone());
            }
        }
        let b = axum::body::Bytes::from(compute(c)?);
        *slot(&mut cache.lock().unwrap_or_else(|p| p.into_inner())) = Some(b.clone());
        Ok(b)
    })
    .await;
    match res {
        Ok(Ok(b)) => ([(header::CONTENT_TYPE, "application/json")], b).into_response(),
        Ok(Err(e)) => internal(e),
        Err(e) => internal(e),
    }
}

async fn coverage(State(st): State<AppState>) -> Response {
    cached(
        &st,
        |c| &mut c.coverage,
        |c| {
            let v = crate::coverage(c).map_err(|e| e.to_string())?;
            serde_json::to_vec(&v).map_err(|e| e.to_string())
        },
    )
    .await
}

async fn stats(State(st): State<AppState>) -> Response {
    cached(
        &st,
        |c| &mut c.stats,
        |c| {
            let v = crate::stats(c).map_err(|e| e.to_string())?;
            serde_json::to_vec(&v).map_err(|e| e.to_string())
        },
    )
    .await
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn counter_limits_per_address_and_window() {
        let mut c = Counter::new(MINUTE, 2);
        let now = Instant::now();
        let a = IpAddr::from([10, 0, 0, 1]);
        let b = IpAddr::from([10, 0, 0, 2]);
        assert!(c.check(a, now, true).is_ok());
        assert!(c.check(a, now, false).is_ok());
        assert!(c.check(a, now, true).is_ok());
        assert!(c.check(a, now, true).is_err());
        assert!(c.check(b, now, true).is_ok());
        assert!(c.check(a, now + MINUTE, true).is_ok());
    }

    #[test]
    fn counter_memory_is_bounded() {
        let mut c = Counter::new(MINUTE, 5);
        let now = Instant::now();
        for i in 0..MAX_TRACKED as u32 {
            c.check(IpAddr::from(Ipv4Addr::from(i)), now, true).unwrap();
        }
        // Full table: the oldest windows make room instead of refusing the new address.
        let fresh = IpAddr::from([192, 168, 1, 1]);
        assert!(c.check(fresh, now + Duration::from_secs(1), true).is_ok());
        assert!(c.slots.len() <= MAX_TRACKED);
        assert!(c.slots.len() >= MAX_TRACKED - MAX_TRACKED / 10);
        // A newer, still tracked address keeps its count.
        let later = now + Duration::from_secs(2);
        let mut c = Counter::new(MINUTE, 1);
        for i in 0..MAX_TRACKED as u32 - 1 {
            c.check(IpAddr::from(Ipv4Addr::from(i)), now, true).unwrap();
        }
        let busy = IpAddr::from([172, 16, 0, 1]);
        c.check(busy, later, true).unwrap();
        c.check(fresh, later, true).unwrap();
        assert!(c.check(busy, later, true).is_err());
    }

    #[test]
    fn client_address_from_proxy_only_when_trusted() {
        let mut h = HeaderMap::new();
        h.insert(
            "x-forwarded-for",
            HeaderValue::from_static("1.2.3.4, 5.6.7.8"),
        );
        let peer = Some(SocketAddr::from(([127, 0, 0, 1], 9)));
        let plain = Config::default();
        assert_eq!(client_ip(&plain, peer, &h), IpAddr::from([127, 0, 0, 1]));
        let proxied = Config {
            trust_proxy: true,
            ..Config::default()
        };
        assert_eq!(client_ip(&proxied, peer, &h), IpAddr::from([5, 6, 7, 8]));
        let v6: IpAddr = "2001:db8:1:2:3:4:5:6".parse().unwrap();
        assert_eq!(
            client_ip(&plain, Some(SocketAddr::new(v6, 1)), &HeaderMap::new()),
            "2001:db8:1::".parse::<IpAddr>().unwrap()
        );
        // The same /56: one bucket.
        let a: IpAddr = "2001:db8:1:ab::1".parse().unwrap();
        let b: IpAddr = "2001:db8:1:ff:ffff::9".parse().unwrap();
        assert_eq!(client_key(a), client_key(b));
        let c: IpAddr = "2001:db8:1:100::1".parse().unwrap();
        assert_ne!(client_key(a), client_key(c));
    }
}
