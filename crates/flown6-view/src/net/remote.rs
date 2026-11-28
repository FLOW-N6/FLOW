//! FLOW Explore and a case whose case node is another machine (ADR 0034): the queries
//! run on the case node, close to the data; the viewer gets only result pages and media.
//! The UI itself still comes from this program.

use super::{H_USER, encode_header, local_user, relay};
use crate::launcher::HubRef;
use axum::Router;
use axum::extract::Request;
use axum::http::Method;
use axum::response::IntoResponse;
use flown6_case::fall::Fall;
use flown6_net::Fingerprint;
use serde_json::json;
use std::path::Path;
use std::time::Duration;

/// Deadline for the response head of a relayed viewer request. Generous: on a case with tens of
/// millions of records an unusual sort or a large export can take minutes on the case node, and
/// locally the same query would not be cut off either. An unreachable node still fails within the
/// connect limit of the client ([`flown6_net::client::CONNECT_TIMEOUT`]), a node that dies while
/// streaming within its stall limit.
const RELAY_TIMEOUT: Duration = Duration::from_secs(300);

/// Case node, `share:` path and name of `case`, if it is a case kept by another machine.
/// `Err`: such a case that cannot be reached from here (network mode off, node not paired);
/// it must not be opened locally either, as only the case node writes its notes and index.
pub(crate) fn remote_target(
    net: &super::NetState,
    case: &Path,
) -> Result<Option<(flown6_net::NodeEntry, String, String)>, String> {
    let cfg = net.reload();
    if !flown6_case::fall::is_fall(case) {
        return Ok(None);
    }
    let Ok(f) = Fall::open(case) else {
        return Ok(None);
    };
    let Some(cn) = f.manifest.case_node.clone() else {
        return Ok(None);
    };
    if net.self_id().as_deref() == Some(cn.id.as_str()) {
        return Ok(None);
    }
    if !cfg.enabled {
        return Err(format!(
            "The case “{}” is maintained by the case node “{}”. To open it, switch on network mode and pair the node (FLOW › Settings › Network mode).",
            f.manifest.name, cn.name
        ));
    }
    let n = cfg.node(&cn.id).cloned().ok_or_else(|| {
        format!(
            "The case node “{}” is not paired on this computer (FLOW › Settings › Network mode › Nodes).",
            cn.name
        )
    })?;
    let share = cfg
        .local_to_share(case)
        .ok_or("The case is not on a configured share")?;
    Ok(Some((n, share, f.manifest.name)))
}

/// If `case` is a case with a case node on another machine, opens it there and returns
/// a router that passes `/api/*` and `/media/*` on to it, plus the case's name.
/// `Ok(None)`: open locally (no case, no case node, network mode off, or this machine).
pub async fn open_remote(h: &HubRef, case: &Path) -> Result<Option<(Router, String)>, String> {
    // Reading `net.json`, the identity and `fall.json` (often on a network share) does not belong
    // on the async runtime: a slow share would stall every other request of this program.
    let found = {
        let h = h.clone();
        let case = case.to_path_buf();
        tokio::task::spawn_blocking(move || remote_target(&h.net, &case))
            .await
            .map_err(|e| e.to_string())??
    };
    let Some((n, share, manifest_name)) = found else {
        return Ok(None);
    };
    let fp = Fingerprint::parse(&n.fingerprint).ok_or("Invalid fingerprint")?;
    let client = h.net.client()?;
    let user = encode_header(&local_user(&h.base));
    let (st, v, _) = client
        .json(
            &n.addr,
            Some(fp),
            Method::POST,
            "/api/node/cases/open",
            Some(&json!({ "path": share })),
            &[(H_USER, user.clone())],
            Duration::from_secs(30),
        )
        .await
        .map_err(|e| format!("Case node “{}” not reachable: {e}", n.name))?;
    if !st.is_success() {
        return Err(format!(
            "Case node “{}”: {}",
            n.name,
            v["error"].as_str().unwrap_or("rejected")
        ));
    }
    let handle = v["handle"].as_str().unwrap_or("").to_string();
    let name = v["name"].as_str().unwrap_or(&manifest_name).to_string();
    let router = Router::new().fallback(move |req: Request| {
        let client = client.clone();
        let n = n.clone();
        let handle = handle.clone();
        let user = user.clone();
        async move {
            let path = req.uri().path().to_string();
            if !(path.starts_with("/api/") || path.starts_with("/media/")) {
                return crate::assets::static_asset_for(req.uri(), req.headers());
            }
            let pq = match req.uri().query() {
                Some(q) => format!("/api/node/cases/{handle}{path}?{q}"),
                None => format!("/api/node/cases/{handle}{path}"),
            };
            match relay(&client, &n, pq, req, vec![(H_USER, user)], RELAY_TIMEOUT).await {
                Ok(r) => r,
                Err(e) => e.into_response(),
            }
        }
    });
    Ok(Some((router, name)))
}
