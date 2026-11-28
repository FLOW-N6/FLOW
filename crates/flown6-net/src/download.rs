//! Downloads over HTTP(S) for the AI models (ADR 0071): following redirects (model hosts hand
//! out signed URLs on a CDN), resuming with `Range`, streaming to a file with progress and
//! cancellation. Only called when the user chooses "Download" in the AI settings.

use crate::{NetError, Result};
use bytes::Bytes;
use http_body_util::{BodyExt, Empty};
use hyper_util::rt::TokioIo;
use rustls::pki_types::ServerName;
use serde_json::Value;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Redirects followed per request.
const MAX_REDIRECTS: usize = 8;
/// Largest JSON response of [`get_json`].
const MAX_JSON: usize = 32 << 20;

/// Parts of an absolute URL; unlike [`crate::llm::Endpoint`] a query is allowed (signed URLs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Url {
    pub https: bool,
    pub host: String,
    pub port: u16,
    /// Path with query, starting with `/`.
    pub path: String,
}

impl Url {
    pub fn parse(url: &str) -> Result<Url> {
        let url = url.trim();
        let (https, rest) = if let Some(r) = url.strip_prefix("https://") {
            (true, r)
        } else if let Some(r) = url.strip_prefix("http://") {
            (false, r)
        } else {
            return Err(NetError::Other(format!("Not an http(s) address: {url}")));
        };
        let rest = rest.split('#').next().unwrap_or("");
        let (authority, path) = match rest.find(['/', '?']) {
            Some(i) if rest.as_bytes()[i] == b'/' => (&rest[..i], rest[i..].to_string()),
            Some(i) => (&rest[..i], format!("/{}", &rest[i..])),
            None => (rest, "/".to_string()),
        };
        if authority.contains('@') || authority.is_empty() || path.contains([' ', '\\']) {
            return Err(NetError::Other(format!("Invalid address: {url}")));
        }
        let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
            let (h, after) = v6
                .split_once(']')
                .ok_or_else(|| NetError::Other("Invalid IPv6 address".into()))?;
            (h.to_string(), after.strip_prefix(':'))
        } else {
            match authority.rsplit_once(':') {
                Some((h, p)) => (h.to_string(), Some(p)),
                None => (authority.to_string(), None),
            }
        };
        let port = match port {
            Some(p) => p
                .parse::<u16>()
                .ok()
                .filter(|p| *p > 0)
                .ok_or_else(|| NetError::Other("Invalid port".into()))?,
            None if https => 443,
            None => 80,
        };
        Ok(Url {
            https,
            host: host.to_ascii_lowercase(),
            port,
            path,
        })
    }

    fn authority(&self) -> String {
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

    /// Target of a `Location` header (absolute, scheme-relative or path).
    fn join(&self, location: &str) -> Result<Url> {
        if location.starts_with("http://") || location.starts_with("https://") {
            Url::parse(location)
        } else if let Some(rest) = location.strip_prefix("//") {
            Url::parse(&format!(
                "{}://{rest}",
                if self.https { "https" } else { "http" }
            ))
        } else if location.starts_with('/') {
            Ok(Url {
                path: location.to_string(),
                ..self.clone()
            })
        } else {
            let base = self.path.split('?').next().unwrap_or("/");
            let dir = &base[..base.rfind('/').map(|i| i + 1).unwrap_or(1)];
            Ok(Url {
                path: format!("{dir}{location}"),
                ..self.clone()
            })
        }
    }

    pub fn display(&self) -> String {
        format!(
            "{}://{}{}",
            if self.https { "https" } else { "http" },
            self.authority(),
            self.path.split('?').next().unwrap_or("")
        )
    }
}

async fn open(
    url: &Url,
    headers: &[(&str, String)],
    timeout: Duration,
) -> Result<http::Response<hyper::body::Incoming>> {
    let mut b = http::Request::builder()
        .method(http::Method::GET)
        .uri(&url.path)
        .header(http::header::HOST, url.authority());
    if !headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("user-agent"))
    {
        b = b.header(http::header::USER_AGENT, "FLOW");
    }
    for (k, v) in headers {
        b = b.header(*k, v);
    }
    let req = b
        .body(Empty::<Bytes>::new())
        .map_err(|e| NetError::Http(e.to_string()))?;
    let addr = format!(
        "{}:{}",
        if url.host.contains(':') {
            format!("[{}]", url.host)
        } else {
            url.host.clone()
        },
        url.port
    );
    let fut = async {
        let tcp = tokio::net::TcpStream::connect(&addr)
            .await
            .map_err(|e| NetError::Http(format!("{} not reachable: {e}", url.authority())))?;
        let _ = tcp.set_nodelay(true);
        if url.https {
            let name = ServerName::try_from(url.host.clone())
                .map_err(|e| NetError::Tls(format!("{}: {e}", url.host)))?;
            let tls = tokio_rustls::TlsConnector::from(crate::llm::tls_config())
                .connect(name, tcp)
                .await
                .map_err(|e| NetError::Tls(format!("{}: {e}", url.authority())))?;
            send(TokioIo::new(tls), req).await
        } else {
            send(TokioIo::new(tcp), req).await
        }
    };
    tokio::time::timeout(timeout, fut)
        .await
        .map_err(|_| NetError::Timeout(url.authority()))?
}

async fn send<I>(
    io: I,
    req: http::Request<Empty<Bytes>>,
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

/// Opens `url` and follows redirects; returns the final response and its URL.
async fn open_following(
    url: &str,
    headers: &[(&str, String)],
    timeout: Duration,
) -> Result<(Url, http::Response<hyper::body::Incoming>)> {
    let mut u = Url::parse(url)?;
    for _ in 0..=MAX_REDIRECTS {
        let r = open(&u, headers, timeout).await?;
        if r.status().is_redirection()
            && let Some(loc) = r
                .headers()
                .get(http::header::LOCATION)
                .and_then(|v| v.to_str().ok())
        {
            u = redirect_target(&u, loc)?;
            continue;
        }
        return Ok((u, r));
    }
    Err(NetError::Http(format!("Too many redirects: {url}")))
}

/// Target of a redirect. A redirect from `https` to plain `http` is refused: it would
/// silently drop transport security (downloads are checked against pinned hashes, but listings,
/// tiles and headers are not).
fn redirect_target(from: &Url, location: &str) -> Result<Url> {
    let to = from.join(location)?;
    if from.https && !to.https {
        return Err(NetError::Http(format!(
            "Refused redirect from https to http: http://{}{}",
            to.authority(),
            to.path
        )));
    }
    Ok(to)
}

/// GET with JSON response (model listings of a model host); follows redirects.
pub async fn get_json(url: &str, timeout: Duration) -> Result<(u16, Value)> {
    let fut = async {
        let (_, r) = open_following(url, &[("accept", "application/json".into())], timeout).await?;
        let status = r.status().as_u16();
        let body = http_body_util::Limited::new(r.into_body(), MAX_JSON)
            .collect()
            .await
            .map_err(|e| NetError::Http(e.to_string()))?
            .to_bytes();
        let v = serde_json::from_slice(&body).unwrap_or_else(|_| {
            let t: String = String::from_utf8_lossy(&body).chars().take(2000).collect();
            serde_json::json!({ "error": t })
        });
        Ok((status, v))
    };
    tokio::time::timeout(timeout * 2, fut)
        .await
        .map_err(|_| NetError::Timeout(url.to_string()))?
}

/// GET of a small binary resource (e.g. a map tile); follows redirects. Returns the status, the
/// content type and the body (at most `limit` bytes, larger bodies are an error).
pub async fn get_bytes(
    url: &str,
    timeout: Duration,
    limit: usize,
    user_agent: &str,
) -> Result<(u16, Option<String>, Vec<u8>)> {
    let fut = async {
        let (_, r) =
            open_following(url, &[("user-agent", user_agent.to_string())], timeout).await?;
        let status = r.status().as_u16();
        let mime = r
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body = http_body_util::Limited::new(r.into_body(), limit)
            .collect()
            .await
            .map_err(|e| NetError::Http(e.to_string()))?
            .to_bytes();
        Ok((status, mime, body.to_vec()))
    };
    tokio::time::timeout(timeout, fut)
        .await
        .map_err(|_| NetError::Timeout(url.to_string()))?
}

/// Downloads `url` into `file`, appending from `offset` (bytes already present; `0` = from the
/// start). If the server ignores `Range`, the file is written again from the start. `progress`
/// receives the bytes present so far and the total size, if known. `idle` is the longest pause
/// between two pieces of data. Returns the size of the file.
pub async fn download_to(
    url: &str,
    file: &mut std::fs::File,
    offset: u64,
    progress: &mut (dyn FnMut(u64, Option<u64>) + Send),
    cancel: &AtomicBool,
    idle: Duration,
) -> Result<u64> {
    use std::io::{Seek, SeekFrom};
    let headers: Vec<(&str, String)> = if offset > 0 {
        vec![("range", format!("bytes={offset}-"))]
    } else {
        vec![]
    };
    let (_, r) = open_following(url, &headers, idle).await?;
    let status = r.status().as_u16();
    let (mut have, total) = match status {
        206 => {
            // `Content-Range: bytes a-b/total`
            let total = r
                .headers()
                .get(http::header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.rsplit('/').next())
                .and_then(|t| t.parse::<u64>().ok());
            file.seek(SeekFrom::Start(offset))?;
            (offset, total)
        }
        200 => {
            let total = r
                .headers()
                .get(http::header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok());
            file.set_len(0)?;
            file.seek(SeekFrom::Start(0))?;
            (0, total)
        }
        // Range beyond the end: the file is already complete.
        416 if offset > 0 => return Ok(offset),
        s => {
            return Err(NetError::Http(format!(
                "{} answered with status {s}",
                Url::parse(url).map(|u| u.display()).unwrap_or_default()
            )));
        }
    };
    progress(have, total);
    let mut body = r.into_body();
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(NetError::Other("cancelled".into()));
        }
        let frame = tokio::time::timeout(idle, body.frame())
            .await
            .map_err(|_| NetError::Timeout(format!("no data for {} s", idle.as_secs())))?;
        let Some(frame) = frame else { break };
        let frame = frame.map_err(|e| NetError::Http(e.to_string()))?;
        if let Ok(data) = frame.into_data() {
            file.write_all(&data)?;
            have += data.len() as u64;
            progress(have, total);
        }
    }
    file.flush()?;
    if let Some(t) = total
        && have != t
    {
        return Err(NetError::Http(format!(
            "download incomplete: {have} of {t} bytes"
        )));
    }
    Ok(have)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    #[test]
    fn redirects_from_https_to_http_are_refused() {
        let from = Url::parse("https://example.org/a/b").unwrap();
        assert!(redirect_target(&from, "http://example.org/x").is_err());
        let same = redirect_target(&from, "/c").unwrap();
        assert!(same.https);
        assert_eq!(same.path, "/c");
        // Scheme-relative keeps https.
        assert!(
            redirect_target(&from, "//other.example.org/z")
                .unwrap()
                .https
        );
        assert!(redirect_target(&from, "https://cdn.example.org/y").is_ok());
        // Plain http may still move to https (or stay on http, e.g. a local model host).
        let plain = Url::parse("http://127.0.0.1:8080/m").unwrap();
        assert!(redirect_target(&plain, "https://example.org/x").is_ok());
        assert!(redirect_target(&plain, "/n").is_ok());
    }

    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn parses_and_joins() {
        let u = Url::parse("https://example.org/a/b/c.bin?x=1&y=2").unwrap();
        assert_eq!(u.path, "/a/b/c.bin?x=1&y=2");
        assert_eq!(u.port, 443);
        assert_eq!(u.display(), "https://example.org/a/b/c.bin");
        assert_eq!(u.join("/z").unwrap().path, "/z");
        assert_eq!(u.join("d.bin").unwrap().path, "/a/b/d.bin");
        assert_eq!(
            u.join("https://cdn.example.net/q?sig=1").unwrap().host,
            "cdn.example.net"
        );
        assert!(u.join("//cdn.example.net/q").unwrap().https);
        assert!(Url::parse("ftp://x").is_err());
        assert!(Url::parse("http://u@x/").is_err());
        assert_eq!(Url::parse("http://h:8080").unwrap().path, "/");
    }

    /// Minimal server: first a redirect, then the file (with `Range` support).
    async fn serve(l: tokio::net::TcpListener, data: &'static [u8]) {
        loop {
            let Ok((mut s, _)) = l.accept().await else {
                return;
            };
            let mut buf = vec![0u8; 4096];
            let n = s.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
            let resp = if path == "/start" {
                "HTTP/1.1 302 Found\r\nlocation: /file?sig=abc\r\ncontent-length: 0\r\n\r\n"
                    .as_bytes()
                    .to_vec()
            } else {
                let from = req
                    .lines()
                    .find_map(|l| l.strip_prefix("range: bytes="))
                    .and_then(|r| r.trim_end_matches('-').parse::<usize>().ok());
                match from {
                    Some(f) => {
                        let mut v = format!(
                            "HTTP/1.1 206 Partial Content\r\ncontent-range: bytes {f}-{}/{}\r\ncontent-length: {}\r\n\r\n",
                            data.len() - 1,
                            data.len(),
                            data.len() - f
                        )
                        .into_bytes();
                        v.extend_from_slice(&data[f..]);
                        v
                    }
                    None => {
                        let mut v =
                            format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n", data.len())
                                .into_bytes();
                        v.extend_from_slice(data);
                        v
                    }
                }
            };
            s.write_all(&resp).await.unwrap();
            let _ = s.shutdown().await;
        }
    }

    #[tokio::test]
    async fn get_bytes_follows_redirect_and_limits_size() {
        static DATA: &[u8] = b"0123456789abcdefghij";
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(serve(l, DATA));
        let url = format!("http://127.0.0.1:{port}/start");
        let (status, _, body) = get_bytes(&url, Duration::from_secs(5), 1024, "test/1")
            .await
            .unwrap();
        assert_eq!((status, body.as_slice()), (200, DATA));
        assert!(
            get_bytes(&url, Duration::from_secs(5), 5, "test/1")
                .await
                .is_err(),
            "body above the limit"
        );
    }

    #[tokio::test]
    async fn downloads_with_redirect_and_resume() {
        static DATA: &[u8] = b"0123456789abcdefghij";
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(serve(l, DATA));
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("f.bin");
        let url = format!("http://127.0.0.1:{port}/start");
        let cancel = AtomicBool::new(false);
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&p)
            .unwrap();
        let mut last = (0, None);
        let n = download_to(
            &url,
            &mut f,
            0,
            &mut |a, b| last = (a, b),
            &cancel,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert_eq!(n, 20);
        assert_eq!(last, (20, Some(20)));
        assert_eq!(std::fs::read(&p).unwrap(), DATA);
        // Resume: the first 7 bytes are there.
        f.set_len(7).unwrap();
        let n = download_to(
            &url,
            &mut f,
            7,
            &mut |_, _| {},
            &cancel,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert_eq!(n, 20);
        assert_eq!(std::fs::read(&p).unwrap(), DATA);
    }
}
