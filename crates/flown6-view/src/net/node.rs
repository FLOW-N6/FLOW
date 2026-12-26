//! Node side (ADR 0034): `/api/node/*` and access to FLOW's router for paired
//! orchestrators.
//!
//! Allowed is what the areas Processing, Imager and FLOW Identify need (file picker, runs,
//! cancellation, priority). Blocked are window functions of this machine: starting programs, opening the
//! file manager, changing settings, requesting administrator rights, clearing the list of
//! runs. A node accepts jobs (Processing, image, agent) only with a matching role and only with
//! the same engine and catalog version.

use super::{H_CATALOG, H_ENGINE, H_USER, decode_header};
use crate::api::{ApiError, ApiResult};
use crate::launcher::{HubRef, RemoteUser, blocking};
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use flown6_net::{Fingerprint, PeerEntry, Role, pairing};
use serde::Deserialize;
use serde_json::{Value as J, json};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

/// How long a pairing nonce is valid.
const PAIR_TTL_SECS: u64 = 300;
/// At most this many open pairing attempts at the same time.
const MAX_PAIRS: usize = 64;
/// … and at most this many from one address: a single computer with throwaway certificates must
/// not be able to block pairing for everyone else.
const MAX_PAIRS_PER_IP: usize = 8;

/// Peer of a TLS connection (put into every request by the server).
#[derive(Clone, Debug)]
pub struct Peer {
    pub fingerprint: Fingerprint,
    pub addr: String,
}

/// Runtime of the node in this process.
#[derive(Default)]
pub struct NodeRuntime {
    /// Current pairing code (only while this process serves as a node).
    pub(crate) code: Mutex<Option<String>>,
    /// Open pairing attempts: fingerprint of the orchestrator → (nonce of the node, time,
    /// source address).
    pairs: Mutex<HashMap<Fingerprint, (String, Instant, std::net::IpAddr)>>,
    /// Rate limit and lockout of pairing attempts per source address.
    throttle: Mutex<pairing::Throttle>,
    /// FLOW Identify sessions started by orchestrators: session → fingerprint.
    sessions: Mutex<std::collections::BTreeMap<u64, String>>,
    pub(crate) server: Mutex<Option<super::server::ServerHandle>>,
    /// Last error when starting the server (e.g. port in use).
    pub(crate) server_error: Mutex<Option<String>>,
    pub(crate) catalog: Mutex<Option<(Instant, u64, J)>>,
    /// Held while the catalog hash is computed ([`super::status::catalog_version`]).
    pub(crate) catalog_loading: Mutex<()>,
    pub(crate) cases: crate::cases::OpenCases,
    /// The scan for pending exhibits is running (case node).
    pub(crate) case_scanner: std::sync::atomic::AtomicBool,
    pub(crate) scan_lock: Mutex<()>,
    /// Browser access (ADR 0079).
    pub(crate) browser: super::browser::BrowserRuntime,
    /// Last reread of `net.json` for a peer that is not (yet) paired ([`RELOAD_EVERY`]).
    last_reload: Mutex<Option<Instant>>,
}

/// At most one reread of `net.json` per this interval for requests of unknown peers.
const RELOAD_EVERY: std::time::Duration = std::time::Duration::from_secs(2);

impl NodeRuntime {
    pub fn server_json(&self) -> J {
        let s = self.server.lock().unwrap_or_else(|e| e.into_inner());
        let err = self
            .server_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        json!({
            "running": s.is_some(),
            "addr": s.as_ref().map(|s| s.addr.to_string()),
            "error": err,
        })
    }

    /// New pairing code; also stored in `<config>/net/pairing-code.txt` (readable only by the
    /// owner) so that `flowN6 node code` and FLOW on this machine can show it.
    /// Orchestrator (fingerprint) that started a FLOW Identify session, if any.
    pub(crate) fn session_owner(&self, id: u64) -> Option<String> {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&id)
            .cloned()
    }

    pub(crate) fn set_session_owner(&self, id: u64, fingerprint: &str, max: usize) {
        let mut s = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        s.insert(id, fingerprint.to_string());
        while s.len() > max {
            s.pop_first();
        }
    }

    /// Forgets all pairing lockouts (the node server was stopped; switching the node off and on
    /// is how the user lifts a lockout).
    pub(crate) fn reset_throttle(&self) {
        *self.throttle.lock().unwrap_or_else(|e| e.into_inner()) = pairing::Throttle::default();
    }

    /// Is a reread of `net.json` for an unknown peer due? Counts it as done.
    fn reload_due(&self) -> bool {
        let mut g = self.last_reload.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_some_and(|t| t.elapsed() < RELOAD_EVERY) {
            return false;
        }
        *g = Some(Instant::now());
        true
    }

    /// The pairing code in force: the one in [`CODE_FILE`] if another process of this machine
    /// replaced it (`flowN6 node code --new`), otherwise this process's. `None`: no node server
    /// runs here.
    pub(crate) fn current_code(&self, dir: Option<&std::path::Path>) -> Option<String> {
        let mut g = self.code.lock().unwrap_or_else(|e| e.into_inner());
        let mine = g.clone()?;
        let in_file = dir
            .and_then(|d| std::fs::read_to_string(d.join(CODE_FILE)).ok())
            .map(|s| s.trim().to_string())
            .filter(|s| flown6_net::pairing::looks_like_code(s));
        match in_file {
            Some(c) if c != mine => {
                *g = Some(c.clone());
                drop(g);
                self.throttle
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .code_replaced();
                Some(c)
            }
            _ => Some(mine),
        }
    }

    pub(crate) fn rotate_code(&self, dir: Option<&std::path::Path>) -> String {
        let c = pairing::new_code();
        *self.code.lock().unwrap_or_else(|e| e.into_inner()) = Some(c.clone());
        self.throttle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .code_replaced();
        if let Some(d) = dir {
            let _ = flown6_net::config::write_private(&d.join(CODE_FILE), c.as_bytes());
        }
        c
    }
}

pub const CODE_FILE: &str = "pairing-code.txt";

/// Router of a node: `/api/node/*` and FLOW's router, everything behind [`auth`].
pub fn router(hub: HubRef) -> Router {
    let flow = crate::launcher::router(hub.clone());
    Router::new()
        .route("/api/node/hello", get(hello))
        // Reachable without pairing: the body must arrive in time.
        .route(
            "/api/node/pair",
            post(pair).layer(middleware::from_fn(super::server::body_deadline)),
        )
        .route("/api/node/status", get(status))
        .route("/api/node/share-path", get(share_path))
        .route("/api/node/falls/adopt", post(super::casenode::adopt))
        .route("/api/node/falls/scan", post(super::casenode::scan_now))
        .route("/api/node/cases/open", post(super::casenode::open))
        .route(
            "/api/node/cases/{handle}/{*rest}",
            any(super::casenode::forward),
        )
        .fallback_service(flow)
        .layer(middleware::from_fn_with_state(hub.clone(), auth))
        .with_state(hub)
}

fn deny(status: StatusCode, msg: &str, code: &str) -> Response {
    (status, Json(json!({ "error": msg, "code": code }))).into_response()
}

/// Source address of a peer (`ip:port` from the server); unknown → unspecified (one bucket).
fn peer_ip(peer: &Peer) -> std::net::IpAddr {
    peer.addr
        .parse::<std::net::SocketAddr>()
        .map(|a| a.ip())
        .unwrap_or(std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED))
}

/// 429 with `Retry-After` for a throttled pairing attempt.
fn throttled(wait: std::time::Duration) -> Response {
    let n = wait.as_secs().max(1);
    let mut r = deny(
        StatusCode::TOO_MANY_REQUESTS,
        &format!("Too many pairing attempts from this address; please try again in {n} s"),
        "rate_limited",
    );
    if let Ok(v) = axum::http::HeaderValue::from_str(&n.to_string()) {
        r.headers_mut().insert(axum::http::header::RETRY_AFTER, v);
    }
    r
}

/// Blocked for orchestrators: window functions and administration of this machine.
fn forbidden(method: &Method, path: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "/api/launcher/start",
        "/api/launcher/reveal",
        "/api/launcher/open-viewer",
        "/api/launcher/settings",
        "/api/launcher/image/elevate",
        // The saved keys of this machine's own model access.
        "/api/launcher/analyse/forget-key",
        "/api/launcher/runs/cleanup",
        "/api/launcher/cases",
        "/api/launcher/mkdir",
        "/api/net/",
    ];
    // AI settings and models of this machine (ADR 0071); only the service itself is open.
    if path.starts_with("/api/ai/") && !path.starts_with("/api/ai/service/") {
        return true;
    }
    // Helper programs of this machine (ffmpeg, ADR 0074): choosing a file would install any
    // file of the node as a program it then runs; downloading and removing are settings.
    if path.starts_with("/api/tools/") && method != Method::GET {
        return true;
    }
    if PREFIXES.iter().any(|p| path.starts_with(p)) {
        // Reading cases and creating folders (choosing a destination folder) are allowed.
        let readonly_cases = path == "/api/launcher/cases" && method == Method::GET;
        let mkdir = path == "/api/launcher/mkdir";
        return !(readonly_cases || mkdir);
    }
    path.starts_with("/api/launcher/runs/") && method == Method::DELETE
}

/// Role that a request needs.
fn required_role(method: &Method, path: &str) -> Option<Role> {
    let post = method == Method::POST;
    if (path == "/api/launcher/run" || path == "/api/launcher/run-batch") && post {
        return Some(Role::Processor);
    }
    if (path == "/api/launcher/image"
        || path == "/api/launcher/image/check-target"
        || path == "/api/launcher/image/verify")
        && post
        || path == "/api/launcher/image/devices"
    {
        return Some(Role::Imager);
    }
    // Acquiring memory and volatile data of this machine (ADR 0063) and switching the
    // write block for storage media (ADR 0035) belong to the Imager.
    if post && (path.starts_with("/api/launcher/live/") || path == "/api/launcher/image/writeblock")
    {
        return Some(Role::Imager);
    }
    // "Share on GitHub" (`flowN6 pr`) too is started only by a node with the role Agent.
    if (path == "/api/launcher/analyse"
        || path == "/api/launcher/analyse/share"
        || path == "/api/launcher/analyse/test")
        && post
    {
        return Some(Role::Agent);
    }
    if path.starts_with("/api/node/cases") || path.starts_with("/api/node/falls") {
        return Some(Role::Case);
    }
    // Transcription and translation for other machines (ADR 0071).
    if path.starts_with("/api/ai/service/") {
        return Some(Role::Ai);
    }
    if path.starts_with("/api/launcher/fall/") {
        return Some(Role::Case);
    }
    None
}

/// New jobs only with the same engine and the same catalog (reproducibility).
fn is_submission(method: &Method, path: &str) -> bool {
    method == Method::POST
        && matches!(
            path,
            "/api/launcher/run"
                | "/api/launcher/run-batch"
                | "/api/launcher/image"
                | "/api/launcher/analyse"
        )
}

async fn auth(State(h): State<HubRef>, mut req: Request, next: Next) -> Response {
    let Some(peer) = req.extensions().get::<Peer>().cloned() else {
        return deny(StatusCode::FORBIDDEN, "Over TLS only", "no_peer");
    };
    let path = req.uri().path().to_string();
    // A pairing removed in another process applies within seconds ([`NetState::config_fresh`]).
    let cfg = h.net.config_fresh();
    if !cfg.enabled || !cfg.serve {
        return deny(
            StatusCode::SERVICE_UNAVAILABLE,
            "This computer is not a node (network mode off)",
            "not_serving",
        );
    }
    if path == "/api/node/hello" || path == "/api/node/pair" {
        return next.run(req).await;
    }
    // A pairing in another process of this machine (FLOW and `flowN6 node`): reread, but not
    // per request. Every certificate gets through the handshake, so an unpaired client could
    // otherwise make every one of its requests read and parse `net.json` (and take the write
    // lock of the configuration) on the async runtime.
    let cfg =
        if cfg.peer_by_fingerprint(&peer.fingerprint.hex()).is_none() && h.net.node.reload_due() {
            let h2 = h.clone();
            tokio::task::spawn_blocking(move || h2.net.reload())
                .await
                .unwrap_or(cfg)
        } else {
            cfg
        };
    let Some(p) = cfg.peer_by_fingerprint(&peer.fingerprint.hex()).cloned() else {
        return deny(
            StatusCode::FORBIDDEN,
            "This orchestrator is not paired on the node",
            "not_paired",
        );
    };
    let method = req.method().clone();
    // The same behind the case API of a node whose program is FLOW Explore.
    if super::casenode::machine_settings(&method, &path) {
        let msg = super::only_at_the_node(&h);
        return deny(StatusCode::FORBIDDEN, &msg, "forbidden");
    }
    if forbidden(&method, &path) {
        // Settings (not window functions): say where they can be changed.
        let setting = [
            "/api/ai/",
            "/api/tools/",
            "/api/launcher/settings",
            "/api/net/",
        ]
        .iter()
        .any(|p| path.starts_with(p));
        let msg = if setting {
            super::only_at_the_node(&h)
        } else {
            "Not allowed on a node".into()
        };
        return deny(StatusCode::FORBIDDEN, &msg, "forbidden");
    }
    if let Some(role) = required_role(&method, &path)
        && !cfg.has_role(role)
    {
        return deny(
            StatusCode::FORBIDDEN,
            &format!("The node does not have the role “{}”", role.as_str()),
            "role",
        );
    }
    if is_submission(&method, &path) {
        // Loads the catalog when its cached hash has expired (seconds): not on the runtime.
        let local = {
            let h2 = h.clone();
            match tokio::task::spawn_blocking(move || super::status::versions(&h2)).await {
                Ok(v) => v,
                Err(_) => {
                    return deny(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "Versions not readable",
                        "internal",
                    );
                }
            }
        };
        let header = |k: &str| {
            req.headers()
                .get(k)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        let remote = json!({
            "protocol": flown6_net::PROTOCOL,
            "engine": header(H_ENGINE),
            "catalog": { "hash": header(H_CATALOG) },
        });
        if let Some(why) = super::status::incompatibility(&local, &remote) {
            return deny(
                StatusCode::CONFLICT,
                &format!("Node not compatible: {why}"),
                "incompatible",
            );
        }
    }
    let user = req
        .headers()
        .get(H_USER)
        .and_then(|v| v.to_str().ok())
        .map(decode_header)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "?".into());
    req.extensions_mut().insert(RemoteUser {
        orchestrator: p.name.clone(),
        user,
        fingerprint: p.fingerprint.clone(),
    });
    // Paths only inside the shares, own FLOW Identify sessions only.
    super::access::enforce(h, p.fingerprint.to_ascii_lowercase(), req, next).await
}

// ------------------------------------------------------------------ Pairing

/// Name, identifier and roles; plus a nonce for pairing this peer. Reachable without
/// pairing, but reveals nothing about the code.
async fn hello(State(h): State<HubRef>, req: Request) -> ApiResult<Response> {
    let peer = req
        .extensions()
        .get::<Peer>()
        .cloned()
        .ok_or_else(|| ApiError(StatusCode::FORBIDDEN, "Over TLS only".into()))?;
    let cfg = h.net.config();
    let id = h.net.identity().map_err(|e| ApiError::bad(&e))?;
    let paired = cfg.peer_by_fingerprint(&peer.fingerprint.hex()).is_some();
    if !paired
        && let Some(wait) = h
            .net
            .node
            .throttle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .locked(peer_ip(&peer), Instant::now())
    {
        return Ok(throttled(wait));
    }
    let nonce = pairing::nonce();
    {
        let mut p = h.net.node.pairs.lock().unwrap_or_else(|e| e.into_inner());
        p.retain(|_, (_, t, _)| t.elapsed().as_secs() < PAIR_TTL_SECS);
        let ip = peer_ip(&peer);
        let from_here = p.values().filter(|(_, _, a)| *a == ip).count();
        // Reachable without pairing: not arbitrarily many open attempts (many certificates).
        if (p.len() >= MAX_PAIRS || from_here >= MAX_PAIRS_PER_IP)
            && !p.contains_key(&peer.fingerprint)
        {
            return Err(ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                "Too many open pairing attempts; please try again later".into(),
            ));
        }
        p.insert(peer.fingerprint, (nonce.clone(), Instant::now(), ip));
    }
    Ok(Json(json!({
        "id": id.fingerprint.id(),
        "name": cfg.name,
        "roles": cfg.roles,
        "protocol": flown6_net::PROTOCOL,
        "program": env!("CARGO_PKG_VERSION"),
        "nonce": nonce,
        "paired": paired,
    }))
    .into_response())
}

#[derive(Deserialize)]
struct PairRequest {
    name: String,
    nonce: String,
    proof: String,
}

/// The orchestrator proves that it knows the code; then the node proves it. Attempts are
/// throttled per source address ([`pairing::Throttle`]); the code is replaced after a successful
/// pairing or after [`pairing::WRONG_PER_CODE`] wrong attempts in total, so a single address
/// cannot keep invalidating it (ADR 0034 addendum 2026-11-17).
async fn pair(State(h): State<HubRef>, req: Request) -> Response {
    let Some(peer) = req.extensions().get::<Peer>().cloned() else {
        return deny(StatusCode::FORBIDDEN, "Over TLS only", "no_peer");
    };
    let ip = peer_ip(&peer);
    let attempt = h
        .net
        .node
        .throttle
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .attempt(ip, Instant::now());
    if let Err(wait) = attempt {
        flown6_log::warn!(crate::diag::codes::PAIRING_THROTTLED);
        flown6_log::say(&format!(
            "FLOW Node: pairing attempt from {} throttled.",
            peer.addr
        ));
        return throttled(wait);
    }
    let body = match axum::body::to_bytes(req.into_body(), 64 << 10).await {
        Ok(b) => b,
        Err(_) => return deny(StatusCode::BAD_REQUEST, "Request too large", "bad"),
    };
    let Ok(r) = serde_json::from_slice::<PairRequest>(&body) else {
        return deny(StatusCode::BAD_REQUEST, "Invalid request", "bad");
    };
    let nonce_n = h
        .net
        .node
        .pairs
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&peer.fingerprint)
        .filter(|(_, t, _)| t.elapsed().as_secs() < PAIR_TTL_SECS)
        .map(|(n, _, _)| n);
    let Some(nonce_n) = nonce_n else {
        return deny(
            StatusCode::BAD_REQUEST,
            "Pairing expired; please try again",
            "expired",
        );
    };
    let Ok(id) = h.net.identity() else {
        return deny(StatusCode::INTERNAL_SERVER_ERROR, "No identity", "identity");
    };
    let code = h.net.node.current_code(h.net.dir());
    let Some(code) = code else {
        return deny(StatusCode::CONFLICT, "No pairing code active", "no_code");
    };
    let node_fp = id.fingerprint;
    if !pairing::verify(
        &code,
        "orchestrator",
        &node_fp,
        &peer.fingerprint,
        &r.nonce,
        &nonce_n,
        &r.proof,
    ) {
        let replace = h
            .net
            .node
            .throttle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .wrong(ip, Instant::now());
        if replace {
            let next = h.net.node.rotate_code(h.net.dir());
            flown6_log::warn!(
                crate::diag::codes::PAIRING_REFUSED,
                code_rotated = flown6_log::tech(true)
            );
            flown6_log::say(&format!(
                "FLOW Node: pairing from {} refused (wrong code); too many wrong attempts, new pairing code: {next}",
                peer.addr
            ));
            return deny(
                StatusCode::FORBIDDEN,
                "Wrong pairing code. The node now shows a new code.",
                "wrong_code",
            );
        }
        flown6_log::warn!(
            crate::diag::codes::PAIRING_REFUSED,
            code_rotated = flown6_log::tech(false)
        );
        flown6_log::say(&format!(
            "FLOW Node: pairing from {} refused (wrong code).",
            peer.addr
        ));
        return deny(StatusCode::FORBIDDEN, "Wrong pairing code.", "wrong_code");
    }
    // One-time code: consumed by the successful pairing.
    h.net
        .node
        .throttle
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .success(ip);
    let next = h.net.node.rotate_code(h.net.dir());
    let name = super::clean_header(&r.name);
    let entry = PeerEntry {
        id: peer.fingerprint.id(),
        name: if name.is_empty() {
            peer.fingerprint.id()
        } else {
            name
        },
        fingerprint: peer.fingerprint.hex(),
        paired_ms: crate::time::now_ms(),
    };
    let saved = blocking({
        let h = h.clone();
        let entry = entry.clone();
        move || {
            h.net
                .update(|c| {
                    c.peers.retain(|p| p.fingerprint != entry.fingerprint);
                    c.peers.push(entry);
                })
                .map_err(|e| ApiError::bad(&e))
        }
    })
    .await;
    let cfg = match saved {
        Ok(c) => c,
        Err(e) => return e.into_response(),
    };
    // The console of a node without a window is where the next code is read.
    flown6_log::info!(crate::diag::codes::PAIRED);
    flown6_log::say(&format!(
        "FLOW Node: orchestrator “{}” ({}) paired; new pairing code: {next}",
        entry.name, peer.addr
    ));
    Json(json!({
        "proof": pairing::proof(&code, "node", &node_fp, &peer.fingerprint, &r.nonce, &nonce_n),
        "id": node_fp.id(),
        "name": cfg.name,
        "roles": cfg.roles,
    }))
    .into_response()
}

#[derive(Deserialize)]
struct PathQuery {
    path: String,
}

/// Path of this node → `share:` path (for "Open in FLOW Explore" on the orchestrator).
async fn share_path(
    axum::extract::Query(q): axum::extract::Query<PathQuery>,
) -> ApiResult<Json<J>> {
    let p = crate::launcher::user_path(&q.path);
    Ok(Json(json!({ "share": super::share_path(&p) })))
}

async fn status(State(h): State<HubRef>) -> ApiResult<Json<J>> {
    blocking(move || Ok(Json(super::status::status_json(&h)))).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_functions_are_forbidden_for_remote_peers() {
        let get = Method::GET;
        let post = Method::POST;
        assert!(forbidden(&post, "/api/launcher/start"));
        assert!(forbidden(&post, "/api/launcher/settings"));
        assert!(forbidden(&post, "/api/launcher/image/elevate"));
        assert!(forbidden(&post, "/api/launcher/open-viewer"));
        assert!(forbidden(&post, "/api/launcher/cases"));
        assert!(forbidden(&post, "/api/launcher/cases/remove"));
        assert!(forbidden(&Method::DELETE, "/api/launcher/runs/x"));
        assert!(forbidden(&get, "/api/net/config"));
        for p in [
            "/api/tools/ffmpeg/file",
            "/api/tools/ffmpeg/download",
            "/api/tools/ffmpeg/remove",
            "/api/tools/ffmpeg/decline",
        ] {
            assert!(forbidden(&post, p), "{p}");
        }
        assert!(!forbidden(&get, "/api/tools/ffmpeg"));
        assert!(!forbidden(&get, "/api/launcher/cases"));
        assert!(!forbidden(&post, "/api/launcher/mkdir"));
        assert!(!forbidden(&post, "/api/launcher/run"));
        assert!(!forbidden(&get, "/api/launcher/fs"));
        assert!(!forbidden(&get, "/api/launcher/runs"));
        assert_eq!(
            required_role(&post, "/api/launcher/run"),
            Some(Role::Processor)
        );
        assert_eq!(required_role(&get, "/api/launcher/run"), None);
        assert_eq!(
            required_role(&get, "/api/launcher/image/devices"),
            Some(Role::Imager)
        );
        assert_eq!(
            required_role(&post, "/api/launcher/analyse"),
            Some(Role::Agent)
        );
        assert_eq!(
            required_role(&post, "/api/node/falls/adopt"),
            Some(Role::Case)
        );
        // Acquisition of the running system and write block: only with the role Imager.
        for p in [
            "/api/launcher/live/memory",
            "/api/launcher/live/volatile",
            "/api/launcher/image/writeblock",
        ] {
            assert_eq!(required_role(&post, p), Some(Role::Imager), "{p}");
        }
        assert_eq!(required_role(&get, "/api/launcher/live/3"), None);
        assert_eq!(
            required_role(&post, "/api/launcher/analyse/share"),
            Some(Role::Agent)
        );
    }
}
