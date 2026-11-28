//! Orchestrator side (ADR 0034): network mode settings, pairing nodes, passing requests on to nodes,
//! overview for the dashboard, setting the case node of a case.
//!
//! Everything under `/api/net/*` is reachable only locally (the node router blocks it).

use super::status::{incompatibility, status_json, versions};
use super::{H_CATALOG, H_ENGINE, H_USER, encode_header, local_user};
use crate::api::{ApiError, ApiResult};
use crate::launcher::{HubRef, blocking, user_path};
use axum::extract::{Path, Request, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, delete, get, post};
use axum::{Json, Router};
use flown6_net::{Fingerprint, NodeEntry, Role, Share, pairing};
use serde::Deserialize;
use serde_json::{Value as J, json};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Deadline for connection and response head when passing on.
const PROXY_TIMEOUT: Duration = Duration::from_secs(20);
const STATUS_TIMEOUT: Duration = Duration::from_secs(4);
/// How long a check of a node's versions is valid.
const COMPAT_TTL: Duration = Duration::from_secs(30);

pub fn routes(r: Router<HubRef>) -> Router<HubRef> {
    let r = super::browser::settings_routes(r);
    r.route("/api/net/config", get(get_config).post(set_config))
        .route("/api/net/shares/check", post(check_shares))
        .route("/api/net/pairing-code", post(new_code))
        .route("/api/net/peers/{id}", delete(remove_peer))
        .route("/api/net/nodes", get(list_nodes).post(pair_node))
        .route("/api/net/nodes/{id}", delete(remove_node))
        .route("/api/net/overview", get(overview))
        .route("/api/net/falls/case-node", post(set_case_node))
        .route("/api/net/open-viewer", post(open_viewer))
        .route("/api/net/n/{id}/{*rest}", any(proxy))
}

/// Node → (checked at, reason of the incompatibility).
type CompatCache = Mutex<HashMap<String, (Instant, Option<String>)>>;

fn compat_cache() -> &'static CompatCache {
    static C: OnceLock<CompatCache> = OnceLock::new();
    C.get_or_init(Default::default)
}

// ------------------------------------------------------------------ Settings

fn config_view(h: &HubRef) -> J {
    let cfg = h.net.config();
    let identity = if cfg.enabled {
        h.net.identity().ok()
    } else {
        None
    };
    // Code: from this process or from the file of another process of this machine
    // (`flowN6 node`, autostart).
    let code = h
        .net
        .node
        .code
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .or_else(|| {
            let d = h.net.dir()?;
            std::fs::read_to_string(d.join(super::node::CODE_FILE))
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .filter(|_| cfg.enabled && cfg.serve);
    json!({
        "enabled": cfg.enabled,
        "name": cfg.name,
        "serve": cfg.serve,
        "port": cfg.port,
        "roles": cfg.roles,
        // 0: automatic; `processSlotsAuto` is what that means on this machine now.
        "processSlots": cfg.process_slots,
        "processSlotsAuto": crate::processing::auto_parallel_runs(
            flown6_engine::resources::cores(),
            flown6_engine::resources::memory().map(|(_, a)| a),
        ),
        "shares": cfg.shares,
        "allowRemoteSystemDisk": cfg.allow_remote_system_disk,
        "nodes": cfg.nodes,
        "peers": cfg.peers,
        "adopted": cfg.adopted,
        "identity": identity.map(|i| json!({
            "id": i.fingerprint.id(),
            "fingerprint": i.fingerprint.hex(),
            "short": i.fingerprint.short(),
        })),
        "pairingCode": code,
        "server": h.net.node.server_json(),
        "allRoles": Role::ALL,
        "configDir": h.net.dir().map(|d| d.display().to_string()),
    })
}

async fn get_config(State(h): State<HubRef>) -> ApiResult<Json<J>> {
    blocking(move || {
        h.net.reload();
        Ok(Json(config_view(&h)))
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfigRequest {
    enabled: Option<bool>,
    name: Option<String>,
    serve: Option<bool>,
    port: Option<u16>,
    roles: Option<Vec<Role>>,
    process_slots: Option<u32>,
    shares: Option<Vec<Share>>,
    allow_remote_system_disk: Option<bool>,
}

async fn set_config(State(h): State<HubRef>, Json(r): Json<ConfigRequest>) -> ApiResult<Json<J>> {
    blocking(move || {
        if r.enabled == Some(true) {
            // Create the identity immediately: the fingerprint belongs in the display.
            h.net.identity().map_err(|e| ApiError::bad(&e))?;
        }
        h.net
            .update(|c| {
                if let Some(v) = r.enabled {
                    c.enabled = v;
                }
                if let Some(v) = r.name {
                    c.name = v.trim().to_string();
                }
                if let Some(v) = r.serve {
                    c.serve = v;
                }
                if let Some(v) = r.port {
                    c.port = v;
                }
                if let Some(mut v) = r.roles {
                    v.sort();
                    v.dedup();
                    c.roles = v;
                }
                if let Some(v) = r.process_slots {
                    c.process_slots = flown6_net::config::clamp_slots(v);
                }
                if let Some(v) = r.allow_remote_system_disk {
                    c.allow_remote_system_disk = v;
                }
                if let Some(v) = r.shares {
                    c.shares = v
                        .into_iter()
                        .map(|s| Share {
                            name: s.name.trim().to_string(),
                            path: s.path.trim().to_string(),
                        })
                        .filter(|s| !(s.name.is_empty() && s.path.is_empty()))
                        .collect();
                }
            })
            .map_err(|e| ApiError::bad(&e))?;
        super::server::apply(&h);
        Ok(Json(config_view(&h)))
    })
    .await
}

#[derive(Deserialize)]
struct SharesCheck {
    shares: Vec<Share>,
}

async fn check_shares(Json(r): Json<SharesCheck>) -> ApiResult<Json<J>> {
    blocking(move || {
        let rows: Vec<J> = r
            .shares
            .iter()
            .map(|s| {
                let mut v = super::status::check_share(&s.path);
                v["name"] = json!(s.name);
                v["path"] = json!(s.path);
                v
            })
            .collect();
        Ok(Json(json!({ "rows": rows })))
    })
    .await
}

async fn new_code(State(h): State<HubRef>) -> ApiResult<Json<J>> {
    if h.net
        .node
        .server
        .lock()
        .map(|s| s.is_none())
        .unwrap_or(true)
    {
        return Err(ApiError::bad(
            "The node does not run in this program (generate a new code where it runs)",
        ));
    }
    let code = h.net.node.rotate_code(h.net.dir());
    Ok(Json(json!({ "pairingCode": code })))
}

async fn remove_peer(State(h): State<HubRef>, Path(id): Path<String>) -> ApiResult<Json<J>> {
    blocking(move || {
        h.net
            .update(|c| c.peers.retain(|p| p.id != id))
            .map_err(|e| ApiError::bad(&e))?;
        Ok(Json(config_view(&h)))
    })
    .await
}

// ------------------------------------------------------------------ Nodes

async fn list_nodes(State(h): State<HubRef>) -> ApiResult<Json<J>> {
    Ok(Json(json!({ "rows": h.net.config().nodes })))
}

#[derive(Deserialize)]
struct PairNodeRequest {
    addr: String,
    code: String,
}

/// `host` or `host:port` → `host:port`.
fn with_port(addr: &str) -> String {
    let a = addr.trim();
    let has_port = if let Some(rest) = a.strip_prefix('[') {
        rest.contains("]:")
    } else {
        a.matches(':').count() == 1
    };
    if has_port {
        a.to_string()
    } else if a.contains(':') {
        format!("[{a}]:{}", flown6_net::DEFAULT_PORT)
    } else {
        format!("{a}:{}", flown6_net::DEFAULT_PORT)
    }
}

fn net_err(e: flown6_net::NetError) -> ApiError {
    ApiError(StatusCode::BAD_GATEWAY, e.to_string())
}

/// Pairing with a node: address and the code the node displays.
async fn pair_node(State(h): State<HubRef>, Json(r): Json<PairNodeRequest>) -> ApiResult<Json<J>> {
    let cfg = h.net.config();
    if !cfg.enabled {
        return Err(ApiError::bad("Network mode is off"));
    }
    if pairing::normalize(&r.code).len() != pairing::CODE_LEN {
        return Err(ApiError::bad(
            "The code has 12 characters (e.g. K7QX-3MNA-PZ2R)",
        ));
    }
    let addr = with_port(&r.addr);
    let client = h.net.client().map_err(|e| ApiError::bad(&e))?;
    let me = client.identity().fingerprint;
    // 1. Hello: fingerprint of the node and its nonce.
    let (st, hello, node_fp) = client
        .json(
            &addr,
            None,
            Method::GET,
            "/api/node/hello",
            None,
            &[],
            STATUS_TIMEOUT,
        )
        .await
        .map_err(net_err)?;
    if !st.is_success() {
        return Err(ApiError(
            if st == StatusCode::TOO_MANY_REQUESTS {
                st
            } else {
                StatusCode::BAD_GATEWAY
            },
            hello["error"]
                .as_str()
                .unwrap_or("The node does not respond")
                .into(),
        ));
    }
    if node_fp == me {
        return Err(ApiError::bad("That is this computer itself"));
    }
    let nonce_n = hello["nonce"].as_str().unwrap_or("").to_string();
    let nonce_o = pairing::nonce();
    let proof = pairing::proof(&r.code, "orchestrator", &node_fp, &me, &nonce_o, &nonce_n);
    // 2. Send the proof; from here on the fingerprint from the hello applies.
    let (st, v, _) = client
        .json(
            &addr,
            Some(node_fp),
            Method::POST,
            "/api/node/pair",
            Some(&json!({ "name": cfg.name, "nonce": nonce_o, "proof": proof })),
            &[],
            STATUS_TIMEOUT,
        )
        .await
        .map_err(net_err)?;
    if !st.is_success() {
        return Err(ApiError(
            if st == StatusCode::FORBIDDEN || st == StatusCode::TOO_MANY_REQUESTS {
                st
            } else {
                StatusCode::BAD_GATEWAY
            },
            v["error"].as_str().unwrap_or("Pairing refused").into(),
        ));
    }
    // 3. Check the node's proof: otherwise someone sits in between.
    if !pairing::verify(
        &r.code,
        "node",
        &node_fp,
        &me,
        &nonce_o,
        &nonce_n,
        v["proof"].as_str().unwrap_or(""),
    ) {
        return Err(ApiError(
            StatusCode::BAD_GATEWAY,
            "The node did not confirm the code (wrong computer, or someone in between?). Remove the orchestrator on the node again.".into(),
        ));
    }
    let roles: Vec<Role> = serde_json::from_value(v["roles"].clone()).unwrap_or_default();
    let entry = NodeEntry {
        id: node_fp.id(),
        name: v["name"].as_str().unwrap_or(&addr).to_string(),
        addr,
        fingerprint: node_fp.hex(),
        roles,
        paired_ms: crate::time::now_ms(),
    };
    let e2 = entry.clone();
    blocking(move || {
        h.net
            .update(|c| {
                c.nodes.retain(|n| n.fingerprint != e2.fingerprint);
                c.nodes.push(e2);
            })
            .map_err(|e| ApiError::bad(&e))
    })
    .await?;
    Ok(Json(json!({ "node": entry, "short": node_fp.short() })))
}

async fn remove_node(State(h): State<HubRef>, Path(id): Path<String>) -> ApiResult<Json<J>> {
    blocking(move || {
        h.net
            .update(|c| c.nodes.retain(|n| n.id != id))
            .map_err(|e| ApiError::bad(&e))?;
        Ok(Json(json!({ "rows": h.net.config().nodes })))
    })
    .await
}

/// Headers to a node: user plus engine and catalog version. Computing the catalog hash loads the
/// whole catalog when the cached one has expired, so this runs outside the async runtime: it is
/// on the path of every relayed request and every dashboard poll.
async fn node_headers(h: &HubRef) -> Vec<(&'static str, String)> {
    let h2 = h.clone();
    match tokio::task::spawn_blocking(move || node_headers_sync(&h2)).await {
        Ok(v) => v,
        // Without versions a node refuses submissions; everything else still works.
        Err(_) => vec![(H_USER, encode_header(&local_user(&h.base)))],
    }
}

fn node_headers_sync(h: &HubRef) -> Vec<(&'static str, String)> {
    let v = versions(h);
    vec![
        (H_USER, encode_header(&local_user(&h.base))),
        (H_ENGINE, v["engine"].as_str().unwrap_or("").to_string()),
        (
            H_CATALOG,
            v["catalog"]["hash"].as_str().unwrap_or("").to_string(),
        ),
    ]
}

/// Query a node's status and compare it with the own versions.
async fn node_status(h: &HubRef, n: &NodeEntry, local: &J) -> J {
    let Some(fp) = Fingerprint::parse(&n.fingerprint) else {
        return json!({ "online": false, "error": "Invalid fingerprint" });
    };
    let client = match h.net.client() {
        Ok(c) => c,
        Err(e) => return json!({ "online": false, "error": e }),
    };
    let headers = node_headers(h).await;
    match client
        .json(
            &n.addr,
            Some(fp),
            Method::GET,
            "/api/node/status",
            None,
            &headers,
            STATUS_TIMEOUT,
        )
        .await
    {
        Ok((st, v, _)) if st.is_success() => {
            let why = incompatibility(local, &v["versions"]);
            compat_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(n.id.clone(), (Instant::now(), why.clone()));
            json!({ "online": true, "compatible": why.is_none(), "incompatible": why, "status": v })
        }
        Ok((st, v, _)) => json!({
            "online": st != StatusCode::SERVICE_UNAVAILABLE,
            "error": v["error"].as_str().map(str::to_string).unwrap_or_else(|| st.to_string()),
            "code": v["code"],
        }),
        Err(e) => json!({ "online": false, "error": e.to_string() }),
    }
}

/// How long the dashboard waits for the nodes' answers; a node answering later shows its last
/// known state (marked `checking`) until the check running in the background has ended.
const OVERVIEW_WAIT: Duration = Duration::from_millis(1500);

/// Per node: the last answer (when, status) and whether a check is running.
type StatusCache = Mutex<HashMap<String, (Option<(Instant, J)>, bool)>>;

fn status_cache() -> &'static StatusCache {
    static C: OnceLock<StatusCache> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// Dashboard: this machine and all nodes, checked in parallel. A node that does not answer within
/// [`OVERVIEW_WAIT`] (hanging, unreachable: up to [`STATUS_TIMEOUT`]) does not hold up the page:
/// its last known state comes back with `checking: true`, and only one check per node runs at a
/// time however many dashboards poll.
async fn overview(State(h): State<HubRef>) -> ApiResult<Json<J>> {
    let local = {
        let h = h.clone();
        blocking(move || Ok(status_json(&h))).await?
    };
    let cfg = h.net.config();
    let mut nodes = vec![];
    if cfg.enabled {
        let lv = local["versions"].clone();
        let mut tasks = vec![];
        for n in &cfg.nodes {
            let start = {
                let mut c = status_cache().lock().unwrap_or_else(|e| e.into_inner());
                let e = c.entry(n.id.clone()).or_insert((None, false));
                !std::mem::replace(&mut e.1, true)
            };
            if start {
                let (h, lv, n) = (h.clone(), lv.clone(), n.clone());
                tasks.push(tokio::spawn(async move {
                    let v = node_status(&h, &n, &lv).await;
                    let mut c = status_cache().lock().unwrap_or_else(|e| e.into_inner());
                    c.insert(n.id.clone(), (Some((Instant::now(), v)), false));
                }));
            }
        }
        // Not cancelled when the deadline passes: they finish in the background and fill the
        // cache for the next poll.
        let _ = tokio::time::timeout(OVERVIEW_WAIT, futures_all(tasks)).await;
        let c = status_cache().lock().unwrap_or_else(|e| e.into_inner());
        for n in &cfg.nodes {
            let (last, running) = c.get(&n.id).cloned().unwrap_or((None, false));
            let mut v = match last {
                Some((at, v)) => {
                    let mut v = v;
                    if running {
                        v["checking"] = json!(true);
                        v["checkedMs"] =
                            json!(crate::time::now_ms() - at.elapsed().as_millis() as i64);
                    }
                    v
                }
                None => json!({
                    "online": false,
                    "checking": true,
                    "error": "No answer yet (checking …)",
                }),
            };
            v["id"] = json!(n.id);
            v["name"] = json!(n.name);
            v["addr"] = json!(n.addr);
            v["roles"] = json!(n.roles);
            nodes.push(v);
        }
    }
    Ok(Json(json!({
        "enabled": cfg.enabled,
        "self": local,
        "nodes": nodes,
        "now": crate::time::now_ms(),
    })))
}

/// Waits for all `tasks` (results are not needed).
async fn futures_all(tasks: Vec<tokio::task::JoinHandle<()>>) {
    for t in tasks {
        let _ = t.await;
    }
}

// ------------------------------------------------------------------ Weiterreichen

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

/// Jobs only to nodes with the same engine and the same catalog.
async fn ensure_compatible(h: &HubRef, n: &NodeEntry) -> Result<(), String> {
    let cached = compat_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&n.id)
        .filter(|(t, _)| t.elapsed() < COMPAT_TTL)
        .map(|(_, w)| w.clone());
    let why = match cached {
        Some(w) => w,
        None => {
            let local = {
                let h = h.clone();
                tokio::task::spawn_blocking(move || versions(&h))
                    .await
                    .map_err(|e| e.to_string())?
            };
            let v = node_status(h, n, &local).await;
            if v["online"] != json!(true) || v.get("compatible").is_none() {
                return Err(format!(
                    "Node “{}” not reachable: {}",
                    n.name,
                    v["error"].as_str().unwrap_or("?")
                ));
            }
            v["incompatible"].as_str().map(str::to_string)
        }
    };
    match why {
        Some(w) => Err(format!("Node “{}” is not compatible: {w}", n.name)),
        None => Ok(()),
    }
}

/// `/api/net/n/<node>/<path>` → `<path>` on the node. Responses (media too) are streamed.
async fn proxy(
    State(h): State<HubRef>,
    Path((id, rest)): Path<(String, String)>,
    req: Request,
) -> Response {
    match proxy_inner(&h, &id, &rest, req).await {
        Ok(r) => r,
        Err(e) => e.into_response(),
    }
}

async fn proxy_inner(h: &HubRef, id: &str, rest: &str, req: Request) -> ApiResult<Response> {
    let cfg = h.net.config();
    if !cfg.enabled {
        return Err(ApiError(StatusCode::CONFLICT, "Network mode is off".into()));
    }
    let n = cfg
        .node(id)
        .cloned()
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Unknown node".into()))?;
    let fp =
        Fingerprint::parse(&n.fingerprint).ok_or_else(|| ApiError::bad("Invalid fingerprint"))?;
    let path = format!("/{rest}");
    if is_submission(req.method(), &path) {
        ensure_compatible(h, &n)
            .await
            .map_err(|e| ApiError(StatusCode::CONFLICT, e))?;
    }
    let pq = match req.uri().query() {
        Some(q) => format!("{path}?{q}"),
        None => path,
    };
    let _ = fp;
    let client = h.net.client().map_err(|e| ApiError::bad(&e))?;
    let headers = node_headers(h).await;
    super::relay(&client, &n, pq, req, headers, PROXY_TIMEOUT).await
}

// ------------------------------------------------------------------ FLOW Explore for results of a node

#[derive(Deserialize)]
struct OpenViewerRequest {
    node: String,
    case: String,
    #[serde(default)]
    image: Option<String>,
    #[serde(default, rename = "rebuildIndex")]
    rebuild_index: bool,
}

/// Translate a node's path via the share into a path of this machine.
async fn translate(h: &HubRef, n: &NodeEntry, path: &str) -> Result<Option<String>, ApiError> {
    let fp =
        Fingerprint::parse(&n.fingerprint).ok_or_else(|| ApiError::bad("Invalid fingerprint"))?;
    let client = h.net.client().map_err(|e| ApiError::bad(&e))?;
    let q: String = path
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect();
    let headers = node_headers(h).await;
    let (st, v, _) = client
        .json(
            &n.addr,
            Some(fp),
            Method::GET,
            &format!("/api/node/share-path?path={q}"),
            None,
            &headers,
            STATUS_TIMEOUT,
        )
        .await
        .map_err(net_err)?;
    if !st.is_success() {
        return Err(ApiError(st, v["error"].as_str().unwrap_or("?").into()));
    }
    let cfg = h.net.config();
    Ok(v["share"]
        .as_str()
        .and_then(|s| cfg.share_to_local(s))
        .map(|p| p.display().to_string()))
}

/// "Open in FLOW Explore" for a result on a node: open it here via the share.
async fn open_viewer(
    State(h): State<HubRef>,
    Json(r): Json<OpenViewerRequest>,
) -> ApiResult<Json<J>> {
    let n = h
        .net
        .config()
        .node(&r.node)
        .cloned()
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Unknown node".into()))?;
    let case = translate(&h, &n, &r.case).await?.ok_or_else(|| {
        ApiError::bad("The result is not on a common share; FLOW Explore cannot open it here")
    })?;
    let image = match r.image.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(i) => translate(&h, &n, i).await.ok().flatten(),
        None => None,
    };
    let req = serde_json::from_value(
        json!({ "case": case, "image": image, "rebuildIndex": r.rebuild_index }),
    )
    .map_err(|e| ApiError::bad(&e.to_string()))?;
    crate::programs::open_viewer(State(h), Json(req)).await
}

// ------------------------------------------------------------------ Case-Node eines Falls

#[derive(Deserialize)]
struct CaseNodeRequest {
    /// Case folder, as this machine sees it.
    fall: String,
    /// Identifier of the node or `self`.
    node: String,
    #[serde(default)]
    force: bool,
}

async fn set_case_node(
    State(h): State<HubRef>,
    Json(r): Json<CaseNodeRequest>,
) -> ApiResult<Json<J>> {
    let dir = user_path(&r.fall);
    if r.node == "self" {
        let path = dir.display().to_string();
        return blocking(move || super::casenode::adopt_local(&h, &path, r.force).map(Json)).await;
    }
    let cfg = h.net.config();
    let n = cfg
        .node(&r.node)
        .cloned()
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Unknown node".into()))?;
    let share = cfg.local_to_share(&dir).ok_or_else(|| {
        ApiError::bad("The case is not on a share; a case node needs shared storage")
    })?;
    let fp =
        Fingerprint::parse(&n.fingerprint).ok_or_else(|| ApiError::bad("Invalid fingerprint"))?;
    let client = h.net.client().map_err(|e| ApiError::bad(&e))?;
    let headers = node_headers(&h).await;
    let (st, v, _) = client
        .json(
            &n.addr,
            Some(fp),
            Method::POST,
            "/api/node/falls/adopt",
            Some(&json!({ "path": share, "force": r.force })),
            &headers,
            STATUS_TIMEOUT * 4,
        )
        .await
        .map_err(net_err)?;
    if !st.is_success() {
        return Err(ApiError(
            st,
            v["error"].as_str().unwrap_or("Refused").into(),
        ));
    }
    Ok(Json(v))
}

#[cfg(test)]
mod tests {
    #[test]
    fn default_port_is_added() {
        assert_eq!(super::with_port("lab-pc"), "lab-pc:7346");
        assert_eq!(super::with_port("10.0.0.5:9000"), "10.0.0.5:9000");
        assert_eq!(super::with_port(" 10.0.0.5 "), "10.0.0.5:7346");
        assert_eq!(super::with_port("fe80::1"), "[fe80::1]:7346");
        assert_eq!(super::with_port("[fe80::1]:9000"), "[fe80::1]:9000");
    }
}
