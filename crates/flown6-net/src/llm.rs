//! Access to a language model via an OpenAI-compatible interface (`/chat/completions`,
//! `/models`) for the viewer's agent search (ADR 0045). Local (LM Studio, Ollama, vLLM …) over
//! HTTP or HTTPS, cloud providers over HTTPS with the root certificates from `webpki-roots`.
//!
//! This is only called when the agent search is switched on in the settings and the user asks a
//! question; otherwise the viewer opens no connection (rule 2).

use crate::{NetError, Result};
use bytes::Bytes;
use http_body_util::Full;
use hyper_util::rt::TokioIo;
use rustls::pki_types::ServerName;
use serde_json::Value;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// Maximum size of a model response.
const MAX_BODY: usize = 16 << 20;
/// Longest wait for the connection to a model or AI service (the request then has its own budget).
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Base URL of an endpoint, split into parts (`https://api.example.com/v1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub https: bool,
    pub host: String,
    pub port: u16,
    /// Path before `/chat/completions`, without a trailing `/` (e.g. `/v1`).
    pub base_path: String,
}

impl Endpoint {
    /// Parses a base URL. `http://` and `https://` are allowed, without user info, query or
    /// fragment.
    pub fn parse(url: &str) -> Result<Endpoint> {
        let url = url.trim();
        let (https, rest) = if let Some(r) = url.strip_prefix("https://") {
            (true, r)
        } else if let Some(r) = url.strip_prefix("http://") {
            (false, r)
        } else {
            return Err(NetError::Other(
                "The address must start with http:// or https://".into(),
            ));
        };
        if rest.contains(['?', '#', '@', ' ', '\\']) {
            return Err(NetError::Other(
                "The address must not contain a query, a fragment or user info".into(),
            ));
        }
        let (authority, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, ""),
        };
        let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
            let (h, after) = v6
                .split_once(']')
                .ok_or_else(|| NetError::Other("Invalid IPv6 address".into()))?;
            let port = match after.strip_prefix(':') {
                Some(p) => Some(p),
                None if after.is_empty() => None,
                None => return Err(NetError::Other("Invalid address".into())),
            };
            (h.to_string(), port)
        } else {
            match authority.rsplit_once(':') {
                Some((h, p)) => (h.to_string(), Some(p)),
                None => (authority.to_string(), None),
            }
        };
        if host.is_empty() {
            return Err(NetError::Other("Host name missing".into()));
        }
        let port = match port {
            Some(p) => p
                .parse::<u16>()
                .ok()
                .filter(|p| *p > 0)
                .ok_or_else(|| NetError::Other("Invalid port".into()))?,
            None if https => 443,
            None => 80,
        };
        Ok(Endpoint {
            https,
            host: host.to_ascii_lowercase(),
            port,
            base_path: path.trim_end_matches('/').to_string(),
        })
    }

    /// Is the endpoint on this machine or on the local network (loopback, private addresses,
    /// `localhost`, `*.local`)? Host names are not resolved: a name that points to a private
    /// address counts as cloud, to be on the safe side.
    pub fn is_local(&self) -> bool {
        let h = self.host.as_str();
        if h == "localhost" || h.ends_with(".localhost") || h.ends_with(".local") {
            return true;
        }
        match h.parse::<IpAddr>() {
            Ok(IpAddr::V4(a)) => local_v4(a),
            Ok(IpAddr::V6(a)) => {
                a.is_loopback()
                    || (a.segments()[0] & 0xfe00) == 0xfc00
                    || (a.segments()[0] & 0xffc0) == 0xfe80
                    || a.to_ipv4_mapped().is_some_and(local_v4)
            }
            Err(_) => false,
        }
    }

    /// `host[:port]` for display and approval.
    pub fn authority(&self) -> String {
        let default = if self.https { 443 } else { 80 };
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        if self.port == default {
            host
        } else {
            format!("{host}:{}", self.port)
        }
    }
}

fn local_v4(a: Ipv4Addr) -> bool {
    a.is_loopback() || a.is_private() || a.is_link_local()
}

pub(crate) fn tls_config() -> Arc<rustls::ClientConfig> {
    static C: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    C.get_or_init(|| {
        let roots =
            rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let mut c = rustls::ClientConfig::builder_with_provider(crate::tls::provider())
            .with_safe_default_protocol_versions()
            .expect("TLS versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
        c.alpn_protocols = vec![b"http/1.1".to_vec()];
        Arc::new(c)
    })
    .clone()
}

/// Sends a request to `<base>/<path>` and returns status and JSON (for text without JSON:
/// `{"error": text}`). `timeout` applies to the whole request including the response.
pub async fn request(
    ep: &Endpoint,
    method: http::Method,
    path: &str,
    api_key: Option<&str>,
    body: Option<&Value>,
    timeout: Duration,
) -> Result<(u16, Value)> {
    let (ctype, bytes) = match body {
        Some(v) => (
            Some("application/json"),
            Bytes::from(serde_json::to_vec(v).map_err(|e| NetError::Other(e.to_string()))?),
        ),
        None => (None, Bytes::new()),
    };
    request_bytes(ep, method, path, api_key, ctype, bytes, timeout).await
}

/// One exchange with its exact bytes: what was sent and what came back, for an attestation
/// of a model answer (hashes of request and response).
#[derive(Debug, Clone)]
pub struct Exchange {
    pub status: u16,
    pub value: Value,
    /// Request body as sent.
    pub sent: Bytes,
    /// Response body as received (before JSON parsing).
    pub received: Bytes,
}

/// Like [`request`], also returning the request and response bodies as bytes.
pub async fn exchange(
    ep: &Endpoint,
    method: http::Method,
    path: &str,
    api_key: Option<&str>,
    body: &Value,
    timeout: Duration,
) -> Result<Exchange> {
    let bytes = Bytes::from(serde_json::to_vec(body).map_err(|e| NetError::Other(e.to_string()))?);
    let (status, value, received) = request_raw(
        ep,
        method,
        path,
        api_key,
        Some("application/json"),
        bytes.clone(),
        timeout,
    )
    .await?;
    Ok(Exchange {
        status,
        value,
        sent: bytes,
        received,
    })
}

/// Like [`request`] with a ready body and its content type (e.g. `multipart/form-data` for an
/// audio upload to `/audio/transcriptions`, ADR 0071).
pub async fn request_bytes(
    ep: &Endpoint,
    method: http::Method,
    path: &str,
    api_key: Option<&str>,
    content_type: Option<&str>,
    bytes: Bytes,
    timeout: Duration,
) -> Result<(u16, Value)> {
    request_raw(ep, method, path, api_key, content_type, bytes, timeout)
        .await
        .map(|(s, v, _)| (s, v))
}

async fn request_raw(
    ep: &Endpoint,
    method: http::Method,
    path: &str,
    api_key: Option<&str>,
    content_type: Option<&str>,
    bytes: Bytes,
    timeout: Duration,
) -> Result<(u16, Value, Bytes)> {
    let uri = format!("{}/{}", ep.base_path, path.trim_start_matches('/'));
    let mut b = http::Request::builder()
        .method(method)
        .uri(&uri)
        .header(http::header::HOST, ep.authority())
        .header(http::header::ACCEPT, "application/json")
        .header(http::header::USER_AGENT, "FLOW-Explore");
    if let Some(k) = api_key.filter(|k| !k.is_empty()) {
        b = b.header(http::header::AUTHORIZATION, format!("Bearer {k}"));
    }
    if let Some(ct) = content_type {
        b = b.header(http::header::CONTENT_TYPE, ct);
    }
    let req = b
        .body(Full::new(bytes))
        .map_err(|e| NetError::Http(e.to_string()))?;
    let addr = format!(
        "{}:{}",
        if ep.host.contains(':') {
            format!("[{}]", ep.host)
        } else {
            ep.host.clone()
        },
        ep.port
    );
    let fut = async {
        let tcp = connect(&addr, &ep.authority(), CONNECT_TIMEOUT).await?;
        let response = if ep.https {
            let name = ServerName::try_from(ep.host.clone())
                .map_err(|e| NetError::Tls(format!("{}: {e}", ep.host)))?;
            let tls = tokio_rustls::TlsConnector::from(tls_config())
                .connect(name, tcp)
                .await
                .map_err(|e| NetError::Tls(format!("{}: {e}", ep.authority())))?;
            send(TokioIo::new(tls), req).await?
        } else {
            send(TokioIo::new(tcp), req).await?
        };
        let status = response.status().as_u16();
        let body = crate::client::collect(response.into_body(), MAX_BODY).await?;
        let v = if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&body).unwrap_or_else(|_| {
                let text = String::from_utf8_lossy(&body);
                let text: String = text.trim().chars().take(2000).collect();
                serde_json::json!({ "error": text })
            })
        };
        Ok((status, v, body))
    };
    tokio::time::timeout(timeout, fut).await.map_err(|_| {
        NetError::Timeout(format!(
            "{}: no answer within {} s",
            ep.authority(),
            timeout.as_secs()
        ))
    })?
}

/// Opens the TCP connection, at most `limit` long (name resolution included). Without its own
/// limit an address that drops the attempt waits for the operating system's connect timeout
/// (about two minutes on Linux, several times per test) instead of failing at once.
async fn connect(addr: &str, authority: &str, limit: Duration) -> Result<tokio::net::TcpStream> {
    let tcp = tokio::time::timeout(limit, tokio::net::TcpStream::connect(addr))
        .await
        .map_err(|_| {
            NetError::Http(format!(
                "{authority} not reachable: no connection within {} s",
                limit.as_secs()
            ))
        })?
        .map_err(|e| NetError::Http(format!("{authority} not reachable: {e}")))?;
    let _ = tcp.set_nodelay(true);
    Ok(tcp)
}

pub(crate) async fn send<I>(
    io: I,
    req: http::Request<Full<Bytes>>,
) -> Result<http::Response<hyper::body::Incoming>>
where
    I: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
{
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .map_err(|e| NetError::Http(e.to_string()))?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    sender
        .send_request(req)
        .await
        .map_err(|e| NetError::Http(e.to_string()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// An address that never answers fails within the connect limit, not after the operating
    /// system's connect timeout (address from a range that is not routed: dropped or refused).
    #[tokio::test]
    async fn an_unreachable_address_fails_quickly() {
        let started = std::time::Instant::now();
        let r = connect(
            "10.255.255.1:9",
            "10.255.255.1:9",
            Duration::from_millis(300),
        )
        .await;
        assert!(r.is_err());
        assert!(started.elapsed() < Duration::from_secs(5));
        let msg = r.err().map(|e| e.to_string()).unwrap_or_default();
        assert!(msg.contains("not reachable"), "{msg}");
    }

    #[test]
    fn parses_endpoints() {
        let e = Endpoint::parse("https://api.openai.com/v1/").unwrap();
        assert_eq!(
            e,
            Endpoint {
                https: true,
                host: "api.openai.com".into(),
                port: 443,
                base_path: "/v1".into()
            }
        );
        assert!(!e.is_local());
        assert_eq!(e.authority(), "api.openai.com");
        let e = Endpoint::parse("http://localhost:1234/v1").unwrap();
        assert!(e.is_local());
        assert_eq!(e.authority(), "localhost:1234");
        let e = Endpoint::parse("http://[::1]:11434/v1").unwrap();
        assert_eq!(e.host, "::1");
        assert!(e.is_local());
        assert_eq!(e.authority(), "[::1]:11434");
        for (u, local) in [
            ("http://192.168.1.20:8000/v1", true),
            ("http://10.0.0.5/v1", true),
            ("http://172.20.0.1/v1", true),
            ("http://172.40.0.1/v1", false),
            ("http://llm.local:1234/v1", true),
            ("http://8.8.8.8/v1", false),
            ("https://example.com", false),
        ] {
            assert_eq!(Endpoint::parse(u).unwrap().is_local(), local, "{u}");
        }
        for bad in [
            "ftp://x",
            "localhost:1234",
            "http://user@host/v1",
            "http://host/v1?x=1",
            "http://:80/v1",
            "http://host:0/v1",
            "http://host:99999/v1",
        ] {
            assert!(Endpoint::parse(bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn talks_plain_http() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = s.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let body = r#"{"ok":true}"#;
            s.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
            req
        });
        let ep = Endpoint::parse(&format!("http://127.0.0.1:{port}/v1")).unwrap();
        let (status, v) = request(
            &ep,
            http::Method::POST,
            "chat/completions",
            Some("sk-test"),
            Some(&serde_json::json!({"a": 1})),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert_eq!(status, 200);
        assert_eq!(v["ok"], true);
        let req = server.await.unwrap();
        assert!(
            req.starts_with("POST /v1/chat/completions HTTP/1.1"),
            "{req}"
        );
        assert!(req.contains("authorization: Bearer sk-test"), "{req}");
    }
}
