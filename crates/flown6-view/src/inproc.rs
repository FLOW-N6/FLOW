//! Call the router without a socket: the desktop app (`desktop/`, Tauri) answers its webview's
//! requests in-process via its own URL scheme. No port, no network interface.

use axum::Router;
use axum::body::Body;
use axum::http::{Request, Response, StatusCode, Uri};
use tower::ServiceExt;

/// Largest response fetched into memory (media arrive in pieces via range requests).
const MAX_RESPONSE_BYTES: usize = 1 << 30;

/// Runs a webview request against the router. Scheme and host differ per platform
/// (`flown6://localhost/…`, on Windows `http://flown6.localhost/…`); only path and query
/// count.
pub async fn call(router: Router, req: Request<Vec<u8>>) -> Response<Vec<u8>> {
    let (mut parts, body) = req.into_parts();
    parts.uri = parts
        .uri
        .path_and_query()
        .and_then(|pq| pq.as_str().parse::<Uri>().ok())
        .unwrap_or_else(|| Uri::from_static("/"));
    let resp = match router
        .oneshot(Request::from_parts(parts, Body::from(body)))
        .await
    {
        Ok(r) => r,
        Err(never) => match never {},
    };
    let (parts, body) = resp.into_parts();
    match axum::body::to_bytes(body, MAX_RESPONSE_BYTES).await {
        Ok(b) => Response::from_parts(parts, b.to_vec()),
        Err(e) => {
            let mut r = Response::new(format!("Response not readable: {e}").into_bytes());
            *r.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
            r
        }
    }
}
