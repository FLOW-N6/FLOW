//! HTTP/1.1 over mutual TLS to a node. One connection per request; TLS sessions are resumed (same
//! client configuration per fingerprint), which costs little on a LAN.
//!
//! Deadlines: connecting and the TLS handshake are bounded by [`CONNECT_TIMEOUT`] (a switched-off
//! node fails fast), the response head by the caller's timeout. A response body (media of a
//! remote case, large result pages) has no overall deadline, so a long transfer is never cut
//! off; instead it fails once the node sends nothing for [`BODY_IDLE_TIMEOUT`] while the reader
//! waits for data ([`NodeBody`]). Without that, a node that disappears mid-transfer (power
//! loss, cable pulled: no FIN, no RST) would keep the request and its connection open forever.

use crate::identity::{Fingerprint, Identity};
use crate::{NetError, Result, tls};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::{Body, Frame, SizeHint};
use hyper_util::rt::TokioIo;
use serde_json::Value;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

/// Maximum size of a JSON response that [`Client::json`] reads.
const MAX_JSON: usize = 64 << 20;
/// Deadline for TCP connect plus TLS handshake (at most the caller's timeout).
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// A response body fails after this long without data while it is being read.
pub const BODY_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

pub struct Client {
    identity: Arc<Identity>,
    configs: Mutex<HashMap<Option<Fingerprint>, Arc<rustls::ClientConfig>>>,
    body_idle: Duration,
}

/// Error of a [`NodeBody`].
pub type BodyError = Box<dyn std::error::Error + Send + Sync>;

/// Response body of a node: streamed, with stall detection ([`BODY_IDLE_TIMEOUT`]).
///
/// The idle timer only runs while the reader is actually waiting for the next frame. A slow
/// consumer (a browser that pauses a video) does not poll, applies backpressure to the node and
/// is never cut off; only a node that goes silent while data is wanted is.
pub struct NodeBody {
    inner: hyper::body::Incoming,
    idle: Duration,
    timer: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl NodeBody {
    fn new(inner: hyper::body::Incoming, idle: Duration) -> NodeBody {
        NodeBody {
            inner,
            idle,
            timer: None,
        }
    }
}

impl Body for NodeBody {
    type Data = Bytes;
    type Error = BodyError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<std::result::Result<Frame<Bytes>, BodyError>>> {
        let this = &mut *self;
        match Pin::new(&mut this.inner).poll_frame(cx) {
            Poll::Ready(r) => {
                this.timer = None;
                Poll::Ready(r.map(|f| f.map_err(BodyError::from)))
            }
            Poll::Pending => {
                let idle = this.idle;
                let t = this
                    .timer
                    .get_or_insert_with(|| Box::pin(tokio::time::sleep(idle)));
                match t.as_mut().poll(cx) {
                    Poll::Ready(()) => {
                        this.timer = None;
                        Poll::Ready(Some(Err(format!(
                            "the node sent no data for {} s",
                            idle.as_secs()
                        )
                        .into())))
                    }
                    Poll::Pending => Poll::Pending,
                }
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

/// Body of a request to a node.
pub fn full(b: Bytes) -> Full<Bytes> {
    Full::new(b)
}

/// Reads a response body up to `max` bytes.
pub async fn collect<B>(body: B, max: usize) -> Result<Bytes>
where
    B: Body<Data = Bytes>,
    B::Error: Into<BodyError>,
{
    Ok(http_body_util::Limited::new(body, max)
        .collect()
        .await
        .map_err(|e| NetError::Http(e.to_string()))?
        .to_bytes())
}

/// Response of a node; the body is streamed.
pub struct Reply {
    pub response: http::Response<NodeBody>,
    /// Fingerprint of the node (still unconfirmed during pairing).
    pub peer: Fingerprint,
}

impl Client {
    pub fn new(identity: Arc<Identity>) -> Client {
        Client {
            identity,
            configs: Mutex::new(HashMap::new()),
            body_idle: BODY_IDLE_TIMEOUT,
        }
    }

    /// Another stall limit for response bodies (default [`BODY_IDLE_TIMEOUT`]; tests).
    pub fn with_body_idle_timeout(mut self, idle: Duration) -> Client {
        self.body_idle = idle;
        self
    }

    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    fn config(&self, expected: Option<Fingerprint>) -> Result<Arc<rustls::ClientConfig>> {
        let mut m = self.configs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = m.get(&expected) {
            return Ok(c.clone());
        }
        let c = tls::client_config(&self.identity, expected)?;
        m.insert(expected, c.clone());
        Ok(c)
    }

    /// Sends a request to `addr` (`host:port`). Connection and handshake are bounded by
    /// [`CONNECT_TIMEOUT`] (or `timeout`, if shorter), the response head by `timeout`; the body is
    /// then streamed without an overall deadline but with stall detection ([`NodeBody`]).
    pub async fn send(
        &self,
        addr: &str,
        expected: Option<Fingerprint>,
        mut req: http::Request<Full<Bytes>>,
        timeout: Duration,
    ) -> Result<Reply> {
        let config = self.config(expected)?;
        let connect = async {
            let tcp = tokio::net::TcpStream::connect(addr)
                .await
                .map_err(|e| NetError::Http(format!("{addr} not reachable: {e}")))?;
            let _ = tcp.set_nodelay(true);
            let tls = tokio_rustls::TlsConnector::from(config)
                .connect(tls::server_name(), tcp)
                .await
                .map_err(|e| NetError::Tls(format!("{addr}: {e}")))?;
            let peer = tls::peer_fingerprint(tls.get_ref().1.peer_certificates())
                .ok_or_else(|| NetError::Tls(format!("{addr}: no certificate")))?;
            let (sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
                .await
                .map_err(|e| NetError::Http(e.to_string()))?;
            tokio::spawn(async move {
                let _ = conn.await;
            });
            Ok::<_, NetError>((sender, peer))
        };
        let (mut sender, peer) = tokio::time::timeout(timeout.min(CONNECT_TIMEOUT), connect)
            .await
            .map_err(|_| NetError::Timeout(addr.to_string()))??;
        req.headers_mut().insert(
            http::header::HOST,
            http::HeaderValue::from_static(tls::SERVER_NAME),
        );
        let response = tokio::time::timeout(timeout, sender.send_request(req))
            .await
            .map_err(|_| NetError::Timeout(addr.to_string()))?
            .map_err(|e| NetError::Http(e.to_string()))?;
        let idle = self.body_idle;
        Ok(Reply {
            response: response.map(|b| NodeBody::new(b, idle)),
            peer,
        })
    }

    /// JSON request; returns status, JSON (or `{"error": text}`) and the fingerprint of the node.
    #[allow(clippy::too_many_arguments)]
    pub async fn json(
        &self,
        addr: &str,
        expected: Option<Fingerprint>,
        method: http::Method,
        path: &str,
        body: Option<&Value>,
        headers: &[(&str, String)],
        timeout: Duration,
    ) -> Result<(http::StatusCode, Value, Fingerprint)> {
        let mut b = http::Request::builder().method(method).uri(path);
        for (k, v) in headers {
            b = b.header(*k, v);
        }
        let bytes = match body {
            Some(v) => {
                b = b.header(http::header::CONTENT_TYPE, "application/json");
                Bytes::from(serde_json::to_vec(v).map_err(|e| NetError::Other(e.to_string()))?)
            }
            None => Bytes::new(),
        };
        let req = b
            .body(Full::new(bytes))
            .map_err(|e| NetError::Http(e.to_string()))?;
        let fut = async {
            let r = self.send(addr, expected, req, timeout).await?;
            let status = r.response.status();
            let body = collect(r.response.into_body(), MAX_JSON).await?;
            let v = if body.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&body).unwrap_or_else(|_| {
                    serde_json::json!({ "error": String::from_utf8_lossy(&body).trim().to_string() })
                })
            };
            Ok((status, v, r.peer))
        };
        tokio::time::timeout(timeout * 2, fut)
            .await
            .map_err(|_| NetError::Timeout(addr.to_string()))?
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// TLS node that answers every request with a head announcing 1000 bytes, sends `sent` of
    /// them at intervals of `gap` and then keeps the connection open without sending more.
    async fn stalling_node(sent: usize, gap: Duration) -> (String, Fingerprint) {
        let id = Identity::generate().unwrap();
        let fp = id.fingerprint;
        let acceptor = tokio_rustls::TlsAcceptor::from(tls::server_config(&id).unwrap());
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap().to_string();
        tokio::spawn(async move {
            while let Ok((s, _)) = l.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let Ok(mut t) = acceptor.accept(s).await else {
                        return;
                    };
                    let mut buf = [0u8; 4096];
                    let _ = t.read(&mut buf).await;
                    let _ = t
                        .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 1000\r\n\r\n")
                        .await;
                    for _ in 0..sent {
                        let _ = t.write_all(b"x").await;
                        let _ = t.flush().await;
                        tokio::time::sleep(gap).await;
                    }
                    // Silent but open, like a node that lost power.
                    tokio::time::sleep(Duration::from_secs(3600)).await;
                });
            }
        });
        (addr, fp)
    }

    fn get() -> http::Request<Full<Bytes>> {
        http::Request::get("/x")
            .body(Full::new(Bytes::new()))
            .unwrap()
    }

    #[tokio::test]
    async fn a_silent_node_fails_the_body_but_a_slow_one_does_not() {
        let client = Client::new(Arc::new(Identity::generate().unwrap()))
            .with_body_idle_timeout(Duration::from_millis(300));
        // Slow but steady: 8 chunks 100 ms apart take longer than the idle limit in total and
        // still arrive; then the node goes silent and the read fails instead of hanging.
        let (addr, fp) = stalling_node(8, Duration::from_millis(100)).await;
        let r = client
            .send(&addr, Some(fp), get(), Duration::from_secs(5))
            .await
            .unwrap();
        let mut body = r.response.into_body();
        let mut got = 0;
        let err = loop {
            match tokio::time::timeout(Duration::from_secs(10), body.frame())
                .await
                .expect("the body must not hang")
            {
                Some(Ok(f)) => got += f.data_ref().map_or(0, |d| d.len()),
                Some(Err(e)) => break e,
                None => panic!("the body cannot end early"),
            }
        };
        assert_eq!(got, 8);
        assert!(err.to_string().contains("no data"), "{err}");
    }

    #[tokio::test]
    async fn connecting_to_a_dead_address_fails_within_the_connect_limit() {
        let client = Client::new(Arc::new(Identity::generate().unwrap()));
        // A listener that never accepts TLS: the handshake waits until the connect limit.
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let t = std::time::Instant::now();
        let r = client
            .send(&addr, None, get(), Duration::from_millis(500))
            .await;
        assert!(matches!(r, Err(NetError::Timeout(_))));
        assert!(t.elapsed() < Duration::from_secs(5));
        drop(l);
    }
}
