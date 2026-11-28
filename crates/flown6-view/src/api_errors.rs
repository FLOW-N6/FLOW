//! Every error of the JSON API in the API's error shape `{error, code}` (canonical-data-layer
//! §6).
//!
//! The handlers answer errors with [`ApiError`]; what the framework answers itself does not pass
//! through them: rejected path, query and body extractors (`400`, `413`, `415`, `422`, plain
//! text), unknown methods (`405`, empty) and routes without a handler. This middleware turns
//! every such error response below `/api/` into the same shape; the text (the framework's
//! explanation) is kept as `error`, other headers (e.g. `Allow`) stay.
//!
//! Not touched: responses outside `/api/` (user interface, media) and map tiles (their `404`
//! is "no tile here" for the map renderer).

use crate::api::ApiError;
use axum::extract::Request;
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

/// Largest error body that is converted (rejection texts are short); a larger body is replaced
/// by a generic text.
const MAX_BODY: usize = 16 * 1024;

/// Paths below `/api/` whose errors stay as they are.
const EXEMPT: [&str; 2] = ["/api/map/local/", "/api/map/osm/"];

/// Middleware: error responses of `/api/*` that are not JSON become `{error, code}`.
pub async fn json_errors(req: Request, next: Next) -> Response {
    let path = req.uri().path();
    let api = path.starts_with("/api/") && !EXEMPT.iter().any(|p| path.starts_with(p));
    let r = next.run(req).await;
    let status = r.status();
    if !api || !(status.is_client_error() || status.is_server_error()) || is_json(&r) {
        return r;
    }
    let (mut parts, body) = r.into_parts();
    let text = match axum::body::to_bytes(body, MAX_BODY).await {
        Ok(b) => String::from_utf8_lossy(&b).trim().to_string(),
        Err(_) => String::new(),
    };
    let text = if text.is_empty() {
        default_text(status).to_string()
    } else {
        text
    };
    let mut out = ApiError(status, text).into_response();
    parts.headers.remove(header::CONTENT_TYPE);
    parts.headers.remove(header::CONTENT_LENGTH);
    for (k, v) in parts.headers.iter() {
        if !out.headers().contains_key(k) {
            out.headers_mut().insert(k.clone(), v.clone());
        }
    }
    out
}

fn is_json(r: &Response) -> bool {
    r.headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| {
            let ct = ct.trim().to_ascii_lowercase();
            ct.starts_with("application/json") || ct.starts_with("application/problem+json")
        })
}

/// Text for an error response without a body.
fn default_text(status: StatusCode) -> &'static str {
    match status {
        StatusCode::NOT_FOUND => "Unknown endpoint",
        StatusCode::METHOD_NOT_ALLOWED => "Method not allowed",
        StatusCode::PAYLOAD_TOO_LARGE => "Request body too large",
        StatusCode::UNSUPPORTED_MEDIA_TYPE => "Unsupported content type",
        s if s.is_server_error() => "Internal error",
        _ => "Invalid request",
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::body::Body;
    use axum::extract::{Path, Query};
    use axum::routing::{get, post};
    use serde::Deserialize;
    use tower::ServiceExt;

    #[derive(Deserialize)]
    struct Q {
        #[allow(dead_code)]
        n: i64,
    }

    fn app() -> Router {
        Router::new()
            .route(
                "/api/item/{id}",
                get(|Path(id): Path<i64>| async move { id.to_string() }),
            )
            .route("/api/q", get(|Query(_): Query<Q>| async { "ok" }))
            .route(
                "/api/body",
                post(|axum::Json(_): axum::Json<Q>| async { "ok" }),
            )
            .route(
                "/api/map/local/{z}",
                get(|| async { StatusCode::NOT_FOUND }),
            )
            .route("/api/own", get(|| async { ApiError::bad("Own error") }))
            .route(
                "/media/x",
                get(|| async { (StatusCode::NOT_FOUND, "no media") }),
            )
            .layer(axum::middleware::from_fn(json_errors))
    }

    async fn call(
        method: &str,
        uri: &str,
        body: &str,
        ct: Option<&str>,
    ) -> (StatusCode, String, String) {
        let mut b = axum::http::Request::builder().method(method).uri(uri);
        if let Some(ct) = ct {
            b = b.header(header::CONTENT_TYPE, ct);
        }
        let r = app()
            .oneshot(b.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = r.status();
        let ct = r
            .headers()
            .get(header::CONTENT_TYPE)
            .map(|v| v.to_str().unwrap().to_string())
            .unwrap_or_default();
        let body = axum::body::to_bytes(r.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, ct, String::from_utf8_lossy(&body).to_string())
    }

    fn shape(body: &str) -> (String, String) {
        let v: serde_json::Value = serde_json::from_str(body).unwrap();
        (
            v["error"].as_str().unwrap().to_string(),
            v["code"].as_str().unwrap().to_string(),
        )
    }

    #[tokio::test]
    async fn rejections_and_unknown_routes_below_api_are_json() {
        let (s, ct, b) = call("GET", "/api/item/abc", "", None).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert!(ct.starts_with("application/json"));
        let (error, code) = shape(&b);
        assert_eq!(code, "validation_error");
        assert!(error.contains("abc"), "{error}");

        let (s, _, b) = call("GET", "/api/q?n=x", "", None).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert_eq!(shape(&b).1, "validation_error");

        let (s, _, b) = call(
            "POST",
            "/api/body",
            "{\"n\":\"x\"}",
            Some("application/json"),
        )
        .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(shape(&b).1, "validation_error");

        let (s, _, b) = call("POST", "/api/body", "n=1", Some("text/plain")).await;
        assert_eq!(s, StatusCode::UNSUPPORTED_MEDIA_TYPE);
        assert_eq!(shape(&b).1, "validation_error");

        let (s, _, b) = call("DELETE", "/api/q", "", None).await;
        assert_eq!(s, StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(
            shape(&b),
            ("Method not allowed".into(), "method_not_allowed".into())
        );

        let (s, _, b) = call("GET", "/api/nothing", "", None).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        assert_eq!(shape(&b), ("Unknown endpoint".into(), "not_found".into()));

        // Own errors pass unchanged.
        let (s, _, b) = call("GET", "/api/own", "", None).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert_eq!(shape(&b), ("Own error".into(), "validation_error".into()));
    }

    #[tokio::test]
    async fn tiles_and_routes_outside_api_are_untouched() {
        let (s, ct, b) = call("GET", "/api/map/local/3", "", None).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        assert!(!ct.starts_with("application/json"));
        assert!(b.is_empty());
        let (s, ct, b) = call("GET", "/media/x", "", None).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        assert!(ct.starts_with("text/plain"));
        assert_eq!(b, "no media");
        let (s, _, b) = call("GET", "/elsewhere", "", None).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        assert!(b.is_empty());
    }
}
