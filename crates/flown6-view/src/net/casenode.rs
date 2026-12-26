//! Case node (ADR 0034): alone maintains the case index and notes of a case and provides its
//! viewer API.
//!
//! - **Adopt** (`/api/node/falls/adopt`): enters this node as `caseNode` in `fall.json`.
//!   If the case already belongs to another node, only with `force` – a human decides that
//!   after checking that the old node no longer writes.
//! - **Pending markers**: processor nodes put `exhibit.pending.json` next to the finished case file.
//!   The case node adds such exhibits to the case every 10 s (and on trigger) and updates
//!   the case index.
//! - **Viewer API** (`/api/node/cases/<handle>/…`): the same API as locally
//!   (`docs/canonical-data-layer.md`, section 6). One state per case, shared by everyone who has it open;
//!   the author of tags and notes (`user@orchestrator`) travels with each request
//!   ([`crate::api::Actor`]), so a change by one user also invalidates the others' caches.

use crate::api::{Actor, ApiError, ApiResult, NoLocalPaths};
use crate::launcher::{HubRef, RemoteUser, blocking, user_path};
use crate::state::AppState;
use axum::extract::{Path as AxPath, Request, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use flown6_case::fall::{self, CaseNode, Fall};
use serde::Deserialize;
use serde_json::{Value as J, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;
use tower::ServiceExt;

const SCAN_EVERY: Duration = Duration::from_secs(10);

fn self_node(h: &HubRef) -> Result<CaseNode, String> {
    let id = h.net.identity()?.fingerprint.id();
    Ok(CaseNode::new(&id, &h.net.config().name))
}

fn conflict(msg: String, code: &str, extra: J) -> ApiError {
    let _ = (code, extra);
    ApiError(StatusCode::CONFLICT, msg)
}

#[derive(Deserialize)]
pub struct AdoptRequest {
    pub path: String,
    #[serde(default)]
    pub force: bool,
}

/// Makes this machine the case node of the case (also for the orchestrator itself).
pub fn adopt_local(h: &HubRef, path: &str, force: bool) -> ApiResult<J> {
    let cfg = h.net.config();
    if !(cfg.enabled && cfg.serve && cfg.has_role(flown6_net::Role::Case)) {
        return Err(ApiError::bad(
            "This computer is not a case node (Network mode › Share this computer as a node, role Case)",
        ));
    }
    let dir = user_path(path);
    let mut f = Fall::open(&dir).map_err(|e| ApiError::bad(&e.to_string()))?;
    let me = self_node(h).map_err(|e| ApiError::bad(&e))?;
    if let Some(cur) = &f.manifest.case_node
        && cur.id != me.id
        && !force
    {
        return Err(conflict(
            format!(
                "The case belongs to the case node “{}”. Take it over only if it is certain that this node no longer writes (check for an outage).",
                cur.name
            ),
            "other_case_node",
            json!(cur),
        ));
    }
    let previous = f.manifest.case_node.clone();
    if previous.as_ref().map(|c| &c.id) != Some(&me.id) {
        f.set_case_node(Some(me.clone()))
            .map_err(|e| ApiError::bad(&e.to_string()))?;
        let n = f.notes().map_err(|e| ApiError::bad(&e.to_string()))?;
        let detail = match &previous {
            Some(p) => format!("{} (vorher {})", me.name, p.name),
            None => me.name.clone(),
        };
        n.log(&me.name, "fall.case_node", None, Some(&detail))
            .map_err(|e| ApiError::bad(&e.to_string()))?;
    }
    let local = f.dir.canonicalize().unwrap_or_else(|_| f.dir.clone());
    let key = local.display().to_string();
    h.net
        .update(|c| {
            if !c.adopted.contains(&key) {
                c.adopted.push(key.clone());
            }
        })
        .map_err(|e| ApiError::bad(&e))?;
    // Adding waiting exhibits rebuilds the case index, which takes minutes on a large case: not
    // while the caller waits (its limit would report a failure although the node took over).
    {
        let h = h.clone();
        let _ = std::thread::Builder::new()
            .name("flown6-case-adopt".into())
            .spawn(move || scan_fall(&h, &local));
    }
    Ok(json!({
        "fall": f.manifest.name,
        "caseNode": me,
        "previous": previous,
    }))
}

pub async fn adopt(State(h): State<HubRef>, Json(r): Json<AdoptRequest>) -> ApiResult<Json<J>> {
    blocking(move || adopt_local(&h, &r.path, r.force).map(Json)).await
}

pub async fn scan_now(State(h): State<HubRef>) -> ApiResult<Json<J>> {
    blocking(move || Ok(Json(json!({ "added": scan_all(&h) })))).await
}

/// Adds pending exhibits of a case (only if this machine is its case node).
fn scan_fall(h: &HubRef, dir: &Path) -> Vec<String> {
    let _g = h
        .net
        .node
        .scan_lock
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let Ok(me) = self_node(h) else {
        return vec![];
    };
    let Ok(mut f) = Fall::open(dir) else {
        return vec![];
    };
    if f.manifest.case_node.as_ref().map(|c| &c.id) != Some(&me.id) {
        return vec![];
    }
    let mut added = vec![];
    for (marker, p) in f.pending() {
        let case = marker.with_file_name("case.db");
        let image = Some(user_path(&p.image)).filter(|i| i.exists());
        let r = f
            .add_exhibit(&p.id, &p.name, &case, image.as_deref(), &p.author)
            .map_err(|e| e.to_string())
            .and_then(|_| f.build_index(&mut |_| {}).map_err(|e| e.to_string()));
        match r {
            Ok(_) => {
                let _ = std::fs::rename(&marker, marker.with_file_name(fall::PENDING_DONE));
                flown6_log::info!(crate::diag::codes::EXHIBIT_ADDED);
                flown6_log::say(&format!(
                    "FLOW Node: exhibit {} added to “{}”",
                    p.id, f.manifest.name
                ));
                added.push(p.id.clone());
            }
            Err(e) => {
                if p.error.as_deref() != Some(e.as_str()) {
                    flown6_log::warn!(crate::diag::codes::EXHIBIT_NOT_ADDED);
                    flown6_log::say(&format!("FLOW Node: exhibit {} not added: {e}", p.id));
                    let mut q = p.clone();
                    q.error = Some(e);
                    let _ = fall::write_pending(&case, &q);
                }
            }
        }
    }
    added
}

/// If this machine is the case node of the case, it goes into the list of maintained cases.
pub fn register_if_mine(h: &HubRef, dir: &Path) {
    let Some(me) = h.net.self_id() else {
        return;
    };
    let Ok(f) = Fall::open(dir) else {
        return;
    };
    if f.manifest.case_node.as_ref().map(|c| &c.id) != Some(&me) {
        return;
    }
    let key = f
        .dir
        .canonicalize()
        .unwrap_or_else(|_| f.dir.clone())
        .display()
        .to_string();
    if !h.net.config().adopted.contains(&key) {
        let _ = h.net.update(|c| c.adopted.push(key.clone()));
    }
    scan_fall(h, Path::new(&key));
}

/// Go through all adopted cases; cases that meanwhile belong to another node drop
/// out of the list.
pub fn scan_all(h: &HubRef) -> Vec<String> {
    let cfg = h.net.config();
    let Some(me) = h.net.self_id() else {
        return vec![];
    };
    let mut added = vec![];
    let mut gone = vec![];
    for d in &cfg.adopted {
        let p = PathBuf::from(d);
        match Fall::open(&p) {
            Ok(f) if f.manifest.case_node.as_ref().map(|c| &c.id) == Some(&me) => {
                added.extend(
                    scan_fall(h, &p)
                        .into_iter()
                        .map(|id| format!("{}:{id}", f.manifest.name)),
                );
            }
            Ok(_) => gone.push(d.clone()),
            // Share not reachable right now: keep.
            Err(_) => {}
        }
    }
    if !gone.is_empty() {
        let _ = h.net.update(|c| c.adopted.retain(|a| !gone.contains(a)));
    }
    added
}

/// Starts the background scan once per process (runs as long as the node is a case node).
pub fn ensure_scanner(h: &HubRef) {
    if h.net.node.case_scanner.swap(true, Ordering::SeqCst) {
        return;
    }
    let weak = std::sync::Arc::downgrade(h);
    let _ = std::thread::Builder::new()
        .name("flown6-case-node".into())
        .spawn(move || {
            loop {
                std::thread::sleep(SCAN_EVERY);
                let Some(h) = weak.upgrade() else { return };
                let cfg = h.net.config();
                if cfg.enabled && cfg.serve && cfg.has_role(flown6_net::Role::Case) {
                    scan_all(&h);
                }
                h.net.node.cases.close_idle(crate::cases::IDLE_CLOSE);
                // Settings of the browser access changed by another process
                // (`flowN6 node browser …`): start, stop or move the listener.
                super::browser::apply(&h);
            }
        });
}

/// Cases whose case node is this machine (for status and dashboard).
pub fn falls_json(h: &HubRef) -> Vec<J> {
    let cfg = h.net.config();
    if !cfg.enabled {
        return vec![];
    }
    cfg.adopted
        .iter()
        .map(|d| {
            let p = PathBuf::from(d);
            match Fall::open(&p) {
                Ok(f) => json!({
                    "path": d,
                    "share": cfg.local_to_share(&p),
                    "name": f.manifest.name,
                    "reference": f.manifest.reference,
                    "exhibits": f.manifest.exhibits.len(),
                    "pending": f.pending().iter().map(|(_, p)| json!({ "id": p.id, "name": p.name, "error": p.error })).collect::<Vec<_>>(),
                    "caseNode": f.manifest.case_node,
                }),
                Err(e) => json!({ "path": d, "share": cfg.local_to_share(&p), "error": e.to_string() }),
            }
        })
        .collect()
}

#[derive(Deserialize)]
pub struct OpenRequest {
    path: String,
}

/// Opens a case for the viewer API; only cases whose case node is this machine.
pub async fn open(State(h): State<HubRef>, Json(r): Json<OpenRequest>) -> ApiResult<Json<J>> {
    blocking(move || {
        let dir = user_path(&r.path);
        let f = Fall::open(&dir).map_err(|e| ApiError::bad(&e.to_string()))?;
        let me = self_node(&h).map_err(|e| ApiError::bad(&e))?;
        match &f.manifest.case_node {
            Some(c) if c.id == me.id => {}
            Some(c) => {
                return Err(ApiError(
                    StatusCode::CONFLICT,
                    format!("The case node of this case is “{}”", c.name),
                ));
            }
            None => {
                return Err(ApiError(
                    StatusCode::CONFLICT,
                    "The case has no case node; please set one first".into(),
                ));
            }
        }
        // The canonical path, as in the list of maintained cases: the browser access compares it
        // with that list, and both share the handle.
        let dir = f.dir.canonicalize().unwrap_or_else(|_| f.dir.clone());
        let handle = h.net.node.cases.register(&dir);
        Ok(Json(json!({
            "handle": handle,
            "name": f.manifest.name,
            "path": f.dir.display().to_string(),
        })))
    })
    .await
}

pub(super) fn state_for(h: &HubRef, handle: &str) -> ApiResult<Router> {
    // After a restart of the node the handles of open viewers are not registered yet.
    if h.net.node.cases.path(handle).is_none()
        && let Some(d) = h
            .net
            .config()
            .adopted
            .iter()
            .map(PathBuf::from)
            .find(|d| crate::cases::handle_of(d) == handle)
    {
        h.net.node.cases.register(&d);
    }
    h.net.node.cases.router(handle, |dir| {
        let mut opts = h.base.clone();
        opts.app = crate::App::Viewer;
        opts.case = dir;
        opts.image = None;
        if opts.catalog.is_none() {
            opts.catalog = h.catalog_root(None);
        }
        AppState::open_shared(&opts).map_err(|e| ApiError::bad(&e.to_string()))
    })
}

/// Settings of this machine behind the case API and consent to what this machine sends to a cloud
/// service: not for a paired orchestrator, just as the administration of the node is not
/// ([`super::node`]; ADR 0034 addendum 2026-12-26). What belongs to the case alone (tags, lists,
/// reports) stays open to it.
pub(super) fn machine_settings(method: &Method, rest: &str) -> bool {
    method != Method::GET
        && method != Method::HEAD
        && [
            "api/agent/config",
            "api/agent/forget-key",
            "api/agent/reset",
            "api/agent/test",
            "api/agent/consent",
            "api/enrich/consent",
            "api/embed/consent",
            "api/map/config",
            // Identity and signing key of device verification, and the coverage snapshot: one per
            // computer (ADR 0024 addendum 2026-11-27).
            "api/verification/reviewer",
            "api/verification/coverage",
        ]
        .contains(&rest.trim_matches('/'))
}

/// `/api/node/cases/<handle>/<rest>` → `/<rest>` to the case's viewer API.
pub async fn forward(
    State(h): State<HubRef>,
    AxPath((handle, rest)): AxPath<(String, String)>,
    req: Request,
) -> Response {
    if machine_settings(req.method(), &rest) {
        return ApiError(StatusCode::FORBIDDEN, super::only_at_the_node(&h)).into_response();
    }
    let author = req
        .extensions()
        .get::<RemoteUser>()
        .map(|r| format!("{}@{}", r.user, r.orchestrator))
        .unwrap_or_else(|| "?".into());
    let router = {
        let h = h.clone();
        let handle = handle.clone();
        match blocking(move || state_for(&h, &handle)).await {
            Ok(r) => r,
            Err(e) => return e.into_response(),
        }
    };
    let (parts, body) = req.into_parts();
    let pq = match parts.uri.query() {
        Some(q) => format!("/{rest}?{q}"),
        None => format!("/{rest}"),
    };
    let Ok(uri) = pq.parse::<axum::http::Uri>() else {
        return ApiError::bad("Invalid path").into_response();
    };
    // Fresh request so outer path parameters (`handle`, `rest`) are not counted by case routes.
    let mut inner = Request::new(body);
    *inner.method_mut() = parts.method;
    *inner.uri_mut() = uri;
    *inner.version_mut() = parts.version;
    *inner.headers_mut() = parts.headers;
    inner.extensions_mut().insert(Actor(author));
    // Paths in the case API name files of this machine, not of the orchestrator.
    inner.extensions_mut().insert(NoLocalPaths);
    match router.oneshot(inner).await {
        Ok(r) => r,
        Err(never) => match never {},
    }
}
