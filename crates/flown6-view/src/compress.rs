//! gzip for large text responses (JSON of the API, scripts and styles of the UI) to callers
//! that are not on this machine (browser access, ADR 0079). On the machine itself (loopback,
//! the desktop app's own scheme) compressing costs more time than the transfer it saves, so
//! responses stay as they are there.

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::middleware::Next;
use axum::response::Response;
use std::io::Write;

/// Smaller responses go out as they are.
const MIN_BYTES: usize = 16 * 1024;
/// Larger ones are compressed on a blocking thread.
const INLINE_MAX: usize = 256 * 1024;
/// Responses are read into memory for compressing only up to this size.
const MAX_BYTES: usize = 256 << 20;

/// Does the request accept gzip (`Accept-Encoding`, not with `q=0`)?
fn accepts_gzip(h: &HeaderMap) -> bool {
    h.get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|e| {
            let mut it = e.split(';').map(str::trim);
            let name = it.next().unwrap_or("");
            let zero = it.any(|p| {
                p.strip_prefix("q=")
                    .and_then(|q| q.trim().parse::<f32>().ok())
                    .is_some_and(|q| q <= 0.0)
            });
            (name.eq_ignore_ascii_case("gzip") || name == "*") && !zero
        })
}

/// Is the request addressed to this machine (`Host` loopback or `*.localhost`)? Without a
/// `Host` (in-process calls of the desktop app) it is.
fn local_host(h: &HeaderMap) -> bool {
    let Some(host) = h.get(header::HOST).and_then(|v| v.to_str().ok()) else {
        return true;
    };
    let host = host.trim();
    let name = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        host.rsplit_once(':').map_or(host, |(n, _)| n)
    };
    let name = name.to_ascii_lowercase();
    name == "localhost"
        || name.ends_with(".localhost")
        || name == "::1"
        || name
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback())
}

fn compressible(h: &HeaderMap) -> bool {
    if h.contains_key(header::CONTENT_ENCODING) || h.contains_key(header::CONTENT_RANGE) {
        return false;
    }
    h.get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|t| {
            let t = t.to_ascii_lowercase();
            t.starts_with("application/json")
                || t.starts_with("text/javascript")
                || t.starts_with("text/css")
                || t.starts_with("text/html")
        })
}

fn gzip(data: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut enc = flate2::write::GzEncoder::new(
        Vec::with_capacity(data.len() / 4),
        flate2::Compression::fast(),
    );
    enc.write_all(data)?;
    enc.finish()
}

/// Middleware: compresses large text responses with gzip for callers on other machines.
pub async fn gzip_remote(req: Request, next: Next) -> Response {
    let wanted = accepts_gzip(req.headers()) && !local_host(req.headers());
    let resp = next.run(req).await;
    if !wanted || !compressible(resp.headers()) {
        return resp;
    }
    // Only bodies of known size (JSON, embedded files); streams stay streams.
    let size = axum::body::HttpBody::size_hint(resp.body()).exact();
    if size.is_none_or(|n| (n as usize) < MIN_BYTES || n as usize > MAX_BYTES) {
        return resp;
    }
    let (mut parts, body) = resp.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, MAX_BYTES).await else {
        return Response::from_parts(parts, Body::empty());
    };
    let packed = if bytes.len() > INLINE_MAX {
        let b = bytes.clone();
        tokio::task::spawn_blocking(move || gzip(&b))
            .await
            .ok()
            .and_then(Result::ok)
    } else {
        gzip(&bytes).ok()
    };
    let h = &mut parts.headers;
    h.append(header::VARY, HeaderValue::from_static("accept-encoding"));
    match packed {
        Some(p) if p.len() < bytes.len() => {
            h.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
            h.insert(header::CONTENT_LENGTH, HeaderValue::from(p.len()));
            Response::from_parts(parts, Body::from(p))
        }
        _ => Response::from_parts(parts, Body::from(bytes)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.append(*k, HeaderValue::from_str(v).expect("header"));
        }
        h
    }

    #[test]
    fn gzip_only_for_remote_callers_that_accept_it() {
        assert!(accepts_gzip(&headers(&[(
            "accept-encoding",
            "gzip, deflate, br"
        )])));
        assert!(accepts_gzip(&headers(&[(
            "accept-encoding",
            "br;q=1.0, gzip;q=0.8"
        )])));
        assert!(!accepts_gzip(&headers(&[("accept-encoding", "gzip;q=0")])));
        assert!(!accepts_gzip(&headers(&[("accept-encoding", "br")])));
        assert!(!accepts_gzip(&HeaderMap::new()));
        for local in [
            "127.0.0.1:8080",
            "localhost:3000",
            "flown6.localhost",
            "[::1]:9000",
            "LOCALHOST",
        ] {
            assert!(local_host(&headers(&[("host", local)])), "{local}");
        }
        assert!(local_host(&HeaderMap::new()));
        for remote in ["192.168.1.20:8443", "case-node.example:443", "[fe80::1]:80"] {
            assert!(!local_host(&headers(&[("host", remote)])), "{remote}");
        }
    }

    #[tokio::test]
    async fn large_json_is_compressed_and_round_trips() {
        use axum::Router;
        use axum::routing::get;
        use tower::ServiceExt;
        let big = format!("[{}]", vec!["{\"a\":\"x\"}"; 5000].join(","));
        let body = big.clone();
        let app =
            Router::new()
                .route(
                    "/j",
                    get(move || async move {
                        ([(header::CONTENT_TYPE, "application/json")], body.clone())
                    }),
                )
                .layer(axum::middleware::from_fn(gzip_remote));
        let req = |host: &str| {
            axum::http::Request::get("/j")
                .header("host", host)
                .header("accept-encoding", "gzip")
                .body(Body::empty())
                .expect("request")
        };
        let r = app
            .clone()
            .oneshot(req("10.0.0.5:8443"))
            .await
            .expect("resp");
        assert_eq!(r.headers()[header::CONTENT_ENCODING], "gzip");
        let packed = axum::body::to_bytes(r.into_body(), usize::MAX)
            .await
            .expect("body");
        assert!(packed.len() < big.len() / 10);
        let mut out = String::new();
        std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(&packed[..]), &mut out)
            .expect("gunzip");
        assert_eq!(out, big);
        let r = app.oneshot(req("127.0.0.1:8080")).await.expect("resp");
        assert!(r.headers().get(header::CONTENT_ENCODING).is_none());
    }
}
