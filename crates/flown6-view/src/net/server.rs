//! TLS server of a node on `0.0.0.0:<port>` (ADR 0034). Runs in its own thread with
//! its own Tokio runtime so it works the same in the desktop program (no web server) and in the
//! CLI.

use super::node::Peer;
use crate::launcher::HubRef;
use hyper_util::rt::TokioIo;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

/// Open connections of the node listener (the browser access has its own, larger cap, see
/// [`Limits`]). Further connections wait in the operating system's queue until one is closed: a
/// client in the LAN that opens thousands of connections cannot exhaust the node's memory or file
/// handles.
pub(super) const MAX_CONNECTIONS: usize = 512;

/// A request body that is read ahead (sign-in, pairing, JSON) must arrive within this time.
pub(super) const BODY_TIMEOUT: Duration = Duration::from_secs(30);

/// Largest body read ahead by [`body_deadline`].
const BODY_MAX: usize = 4 << 20;

/// Reads the body of a changing request completely within [`BODY_TIMEOUT`] (at most 4 MiB)
/// before the handler runs. The header timeout of the connection does not cover the body: a
/// client could otherwise hold a handler (and its connection) open by sending a declared body
/// a byte at a time. Only for routes with small bodies.
pub(super) async fn body_deadline(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::http::{Method, StatusCode};
    use axum::response::IntoResponse;
    if req.method() == Method::GET || req.method() == Method::HEAD {
        return next.run(req).await;
    }
    let (parts, body) = req.into_parts();
    match read_ahead(body, BODY_TIMEOUT).await {
        Ok(b) => {
            next.run(axum::extract::Request::from_parts(
                parts,
                axum::body::Body::from(b),
            ))
            .await
        }
        Err(status) => {
            let msg = if status == StatusCode::REQUEST_TIMEOUT {
                "Request body too slow"
            } else {
                "Request too large"
            };
            (status, msg).into_response()
        }
    }
}

async fn read_ahead(
    body: axum::body::Body,
    limit: Duration,
) -> Result<axum::body::Bytes, axum::http::StatusCode> {
    use axum::http::StatusCode;
    match tokio::time::timeout(limit, axum::body::to_bytes(body, BODY_MAX)).await {
        Ok(Ok(b)) => Ok(b),
        Ok(Err(_)) => Err(StatusCode::PAYLOAD_TOO_LARGE),
        Err(_) => Err(StatusCode::REQUEST_TIMEOUT),
    }
}

pub struct ServerHandle {
    pub addr: SocketAddr,
    stop: Option<tokio::sync::watch::Sender<bool>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl ServerHandle {
    pub(super) fn new(
        addr: SocketAddr,
        stop: tokio::sync::watch::Sender<bool>,
        thread: std::thread::JoinHandle<()>,
    ) -> ServerHandle {
        ServerHandle {
            addr,
            stop: Some(stop),
            thread: Some(thread),
        }
    }

    pub fn stop(mut self) {
        if let Some(s) = self.stop.take() {
            let _ = s.send(true);
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// TLS stream of an accepted connection.
pub(super) type TlsStream = tokio_rustls::server::TlsStream<tokio::net::TcpStream>;

/// Binds `0.0.0.0:<port>` for a TLS listener; `in_use` is the message when the port is taken.
pub(super) fn bind(
    port: u16,
    in_use: impl FnOnce() -> String,
) -> Result<std::net::TcpListener, String> {
    let listener =
        std::net::TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], port))).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AddrInUse {
                in_use()
            } else {
                format!("Port {port}: {e}")
            }
        })?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    Ok(listener)
}

/// Limits of one listener ([`serve`]).
#[derive(Debug, Clone, Copy)]
pub(super) struct Limits {
    /// Open connections at the same time; further ones wait in the operating system's queue.
    pub connections: usize,
    /// Worker threads of the listener's runtime (TLS handshakes and encoding of answers; the
    /// queries themselves run on the blocking pool).
    pub workers: usize,
    /// Requests (HTTP/2 streams) one connection may have open at the same time; 0: HTTP/1.1
    /// only. Only takes effect where the TLS configuration offers `h2` (ALPN).
    pub streams: u32,
}

impl Limits {
    /// Node listener: orchestrators open one connection per request; HTTP/1.1 only (their
    /// client speaks nothing else, and a request at a time per connection is all it needs).
    pub const NODE: Limits = Limits {
        connections: MAX_CONNECTIONS,
        workers: 4,
        streams: 0,
    };
}

/// HTTP/1.1: the request head must arrive within this time, also the next one on a kept-alive
/// connection, which closes an idle connection after this time. Anyone in the LAN can connect:
/// without it a peer could hold connections open forever.
const HEADER_TIMEOUT: Duration = Duration::from_secs(30);
/// HTTP/2 has no header timeout: a connection without any open request is closed (GOAWAY) after
/// this time, the counterpart of [`HEADER_TIMEOUT`]. Longer, because one HTTP/2 connection
/// carries everything a browser tab does; a tab that polls keeps it.
const H2_IDLE: Duration = Duration::from_secs(60);
/// HTTP/2 ping while a connection is open, and how long the answer may take. Finds peers that
/// vanished (laptop closed, network gone) while a request of theirs waits, e.g. a 20 s long-poll
/// of the agent search: without it their streams and the connection's place would stay taken
/// until the operating system gives up on the TCP connection.
const H2_PING: Duration = Duration::from_secs(30);
const H2_PING_TIMEOUT: Duration = Duration::from_secs(20);
/// Receive windows (HTTP/2 flow control) for request bodies: what a client may send before the
/// server has read it. Request bodies are small here (JSON, at most [`BODY_MAX`] read ahead);
/// downloads are governed by the browser's own windows (several MiB), not by these.
const H2_STREAM_WINDOW: u32 = 1 << 20;
const H2_CONNECTION_WINDOW: u32 = 2 << 20;

/// Requests of one connection that are still running (until their answer is sent completely),
/// and when the last one ended: for [`H2_IDLE`].
#[derive(Default)]
struct Activity {
    open: std::sync::atomic::AtomicUsize,
    /// Milliseconds since `born` when the connection last had an open request.
    last_ms: std::sync::atomic::AtomicU64,
    born: std::sync::OnceLock<std::time::Instant>,
}

impl Activity {
    fn new() -> Arc<Activity> {
        let a = Activity::default();
        let _ = a.born.set(std::time::Instant::now());
        Arc::new(a)
    }

    fn now_ms(&self) -> u64 {
        self.born
            .get()
            .map_or(0, |b| b.elapsed().as_millis() as u64)
    }

    fn start(self: &Arc<Self>) -> InFlight {
        use std::sync::atomic::Ordering;
        self.open.fetch_add(1, Ordering::SeqCst);
        InFlight(self.clone())
    }

    /// No request open for at least `idle`?
    fn idle_for(&self, idle: Duration) -> bool {
        use std::sync::atomic::Ordering;
        self.open.load(Ordering::SeqCst) == 0
            && self
                .now_ms()
                .saturating_sub(self.last_ms.load(Ordering::SeqCst))
                >= idle.as_millis() as u64
    }
}

/// One running request; ends when its answer is sent or the request is dropped.
struct InFlight(Arc<Activity>);

impl Drop for InFlight {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering;
        self.0.last_ms.store(self.0.now_ms(), Ordering::SeqCst);
        self.0.open.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Answer body that holds its request's [`InFlight`] until it is sent completely (or dropped).
struct Tracked {
    inner: axum::body::Body,
    _req: InFlight,
}

impl hyper::body::Body for Tracked {
    type Data = axum::body::Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<hyper::body::Frame<Self::Data>, Self::Error>>> {
        std::pin::Pin::new(&mut self.inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        self.inner.size_hint()
    }
}

/// An HTTP/2 request carries host and scheme in its URI (`https://host:port/path`) and has no
/// `Host` header. The routers and their guards (origin check, compression only for remote
/// hosts) look at `Host` and the path, as with HTTP/1.1: give them the same shape.
fn like_http1<B>(req: &mut hyper::Request<B>) {
    if req.version() != hyper::Version::HTTP_2 {
        return;
    }
    if let Some(a) = req.uri().authority().cloned() {
        if !req.headers().contains_key(hyper::header::HOST)
            && let Ok(v) = hyper::header::HeaderValue::from_str(a.as_str())
        {
            req.headers_mut().insert(hyper::header::HOST, v);
        }
        if let Some(pq) = req.uri().path_and_query().cloned() {
            *req.uri_mut() = hyper::Uri::from(pq);
        }
    }
}

/// HTTP/1.1 and, with `limits.streams`, HTTP/2 on the same port; which one a connection speaks
/// follows from its first bytes (browsers choose via ALPN in the TLS handshake).
fn connection_builder(
    limits: Limits,
) -> hyper_util::server::conn::auto::Builder<hyper_util::rt::TokioExecutor> {
    use hyper_util::rt::{TokioExecutor, TokioTimer};
    let mut b = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new());
    if limits.streams == 0 {
        b = b.http1_only();
    }
    b.http1()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_TIMEOUT)
        .keep_alive(true);
    if limits.streams > 0 {
        b.http2()
            .timer(TokioTimer::new())
            .max_concurrent_streams(limits.streams)
            .keep_alive_interval(H2_PING)
            .keep_alive_timeout(H2_PING_TIMEOUT)
            .initial_stream_window_size(H2_STREAM_WINDOW)
            .initial_connection_window_size(H2_CONNECTION_WINDOW);
    }
    b
}

/// Serves `router` over TLS on `listener` in its own thread with its own Tokio runtime.
/// `extension` decides per connection after the handshake: `None` closes it, `Some(x)` puts `x`
/// into every request of the connection. `name` labels thread and messages.
pub(super) fn serve<E>(
    name: &'static str,
    limits: Limits,
    listener: std::net::TcpListener,
    tls: Arc<rustls::ServerConfig>,
    router: axum::Router,
    extension: fn(&TlsStream, SocketAddr) -> Option<E>,
) -> Result<ServerHandle, String>
where
    E: Clone + Send + Sync + 'static,
{
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let (tx, rx) = tokio::sync::watch::channel(false);
    let thread = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .worker_threads(limits.workers.max(1))
                .thread_name(format!("{name}-io"))
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    flown6_log::report_any!(e);
                    flown6_log::error!(crate::diag::codes::SERVER_FAILED);
                    flown6_log::say(&format!("{name}: runtime cannot be started: {e}"));
                    return;
                }
            };
            rt.block_on(accept_loop(
                name, limits, listener, tls, router, extension, rx,
            ));
            // Open connections were asked to close (HTTP/2: GOAWAY, so browsers retry elsewhere
            // instead of seeing an error); do not wait for them beyond this.
            rt.shutdown_timeout(Duration::from_millis(200));
        })
        .map_err(|e| e.to_string())?;
    Ok(ServerHandle::new(addr, tx, thread))
}

/// Starts the server. Errors (port in use, no identity) as text.
pub fn start(hub: &HubRef) -> Result<ServerHandle, String> {
    let cfg = hub.net.config();
    let identity = hub.net.identity()?;
    let tls = flown6_net::tls::server_config(&identity).map_err(|e| e.to_string())?;
    let listener = bind(cfg.port, || {
        format!(
            "Port {} is in use (is the node already running, e.g. as `flowN6 node` or via autostart?)",
            cfg.port
        )
    })?;
    let router = super::node::router(hub.clone());
    // The handshake accepts every client certificate (pairing); the router checks the peer.
    serve(
        "flown6-node",
        Limits::NODE,
        listener,
        tls,
        router,
        |tls, remote| {
            let fingerprint =
                flown6_net::tls::peer_fingerprint(tls.get_ref().1.peer_certificates())?;
            Some(Peer {
                fingerprint,
                addr: remote.to_string(),
            })
        },
    )
}

async fn accept_loop<E>(
    name: &'static str,
    limits: Limits,
    listener: std::net::TcpListener,
    tls: Arc<rustls::ServerConfig>,
    router: axum::Router,
    extension: fn(&TlsStream, SocketAddr) -> Option<E>,
    mut stop: tokio::sync::watch::Receiver<bool>,
) where
    E: Clone + Send + Sync + 'static,
{
    let listener = match tokio::net::TcpListener::from_std(listener) {
        Ok(l) => l,
        Err(e) => {
            flown6_log::report_any!(e);
            flown6_log::error!(crate::diag::codes::SERVER_FAILED);
            flown6_log::say(&format!("{name}: {e}"));
            return;
        }
    };
    let acceptor = tokio_rustls::TlsAcceptor::from(tls);
    let permits = Arc::new(tokio::sync::Semaphore::new(limits.connections.max(1)));
    let builder = Arc::new(connection_builder(limits));
    loop {
        // One permit per open connection; it is returned when the connection task ends. With
        // HTTP/2 a connection carries up to `limits.streams` requests at once.
        let permit = tokio::select! {
            _ = stop.changed() => break,
            p = permits.clone().acquire_owned() => p,
        };
        let Ok(permit) = permit else { break };
        tokio::select! {
            _ = stop.changed() => break,
            r = listener.accept() => {
                let (stream, remote) = match r {
                    Ok(x) => x,
                    Err(_) => {
                        // E.g. out of file descriptors: do not spin at full speed.
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                let _ = stream.set_nodelay(true);
                let acceptor = acceptor.clone();
                let router = router.clone();
                let builder = builder.clone();
                let stop = stop.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    let Ok(Ok(tls)) = tokio::time::timeout(Duration::from_secs(10), acceptor.accept(stream)).await else {
                        return;
                    };
                    let Some(ext) = extension(&tls, remote) else {
                        return;
                    };
                    serve_connection(&builder, tls, router, ext, stop).await;
                });
            }
        }
    }
}

/// Serves one accepted connection until it ends, it stays idle too long ([`H2_IDLE`]) or the
/// listener stops. Every request runs as its own future: when the client gives a request up
/// (HTTP/1.1: closes the connection; HTTP/2: resets the stream) only that future is dropped,
/// which cancels its query (`sqlite3_interrupt`, [`crate::pool`]); the others go on.
async fn serve_connection<E>(
    builder: &hyper_util::server::conn::auto::Builder<hyper_util::rt::TokioExecutor>,
    tls: TlsStream,
    router: axum::Router,
    ext: E,
    mut stop: tokio::sync::watch::Receiver<bool>,
) where
    E: Clone + Send + Sync + 'static,
{
    let activity = Activity::new();
    let act = activity.clone();
    let svc = hyper::service::service_fn(move |mut req: hyper::Request<hyper::body::Incoming>| {
        req.extensions_mut().insert(ext.clone());
        like_http1(&mut req);
        let r = router.clone();
        let running = act.start();
        async move {
            let resp = r.oneshot(req.map(axum::body::Body::new)).await?;
            Ok::<_, std::convert::Infallible>(resp.map(|inner| Tracked {
                inner,
                _req: running,
            }))
        }
    });
    let conn = builder.serve_connection(TokioIo::new(tls), svc);
    tokio::pin!(conn);
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut closing = false;
    loop {
        tokio::select! {
            _ = conn.as_mut() => return,
            _ = stop.changed(), if !closing => {
                closing = true;
                conn.as_mut().graceful_shutdown();
            }
            _ = tick.tick(), if !closing => {
                // HTTP/1.1 closes idle connections itself (header timeout); this covers HTTP/2
                // and a connection that never sent a request.
                if activity.idle_for(H2_IDLE) {
                    closing = true;
                    conn.as_mut().graceful_shutdown();
                }
            }
        }
    }
}

/// Starts or stops the server according to the setting; sets the queue's slots.
pub fn apply(hub: &HubRef) {
    let cfg = hub.net.config();
    let want = cfg.enabled && cfg.serve;
    let slots = match (want, cfg.process_slots) {
        (false, _) => 0,
        (true, flown6_net::config::AUTO_SLOTS) => crate::processing::NODE_AUTO,
        (true, n) => n,
    };
    hub.jobs
        .slots
        .store(slots, std::sync::atomic::Ordering::SeqCst);
    let mut g = hub
        .net
        .node
        .server
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let restart = g.as_ref().is_some_and(|s| s.addr.port() != cfg.port);
    if (!want || restart)
        && let Some(s) = g.take()
    {
        s.stop();
        *hub.net.node.code.lock().unwrap_or_else(|e| e.into_inner()) = None;
        hub.net.node.reset_throttle();
        if let Some(d) = hub.net.dir() {
            let _ = std::fs::remove_file(d.join(super::node::CODE_FILE));
        }
    }
    if want && g.is_none() {
        // `flowN6 node` prints the address or the error itself.
        let quiet = super::NODE_REPORTS_START.load(std::sync::atomic::Ordering::SeqCst);
        match start(hub) {
            Ok(s) => {
                if !quiet {
                    flown6_log::say(&format!("FLOW Node “{}” listening on {}", cfg.name, s.addr));
                }
                *g = Some(s);
                *hub.net
                    .node
                    .server_error
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = None;
                if hub
                    .net
                    .node
                    .code
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_none()
                {
                    hub.net.node.rotate_code(hub.net.dir());
                }
            }
            Err(e) => {
                flown6_log::error!(crate::diag::codes::SERVER_FAILED);
                if !quiet {
                    flown6_log::say(&format!("FLOW Node: {e}"));
                }
                *hub.net
                    .node
                    .server_error
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(e);
            }
        }
    }
    drop(g);
    super::browser::apply(hub);
    if want {
        super::casenode::ensure_scanner(hub);
    }
    crate::processing::schedule(hub);
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use axum::http::StatusCode;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    /// A body whose sender never sends anything.
    struct Stalled;

    impl hyper::body::Body for Stalled {
        type Data = axum::body::Bytes;
        type Error = std::convert::Infallible;
        fn poll_frame(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
        ) -> Poll<Option<Result<hyper::body::Frame<Self::Data>, Self::Error>>> {
            Poll::Pending
        }
    }

    /// TLS client that trusts the test server and offers exactly `alpn`.
    fn client_tls(alpn: &[&[u8]]) -> tokio_rustls::TlsConnector {
        let id = flown6_net::Identity::generate().unwrap();
        let mut c = (*flown6_net::tls::client_config(&id, None).unwrap()).clone();
        c.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
        tokio_rustls::TlsConnector::from(Arc::new(c))
    }

    async fn connect(
        addr: SocketAddr,
        alpn: &[&[u8]],
    ) -> tokio_rustls::client::TlsStream<tokio::net::TcpStream> {
        let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
        client_tls(alpn)
            .connect(flown6_net::tls::server_name(), tcp)
            .await
            .unwrap()
    }

    fn get(uri: &str) -> hyper::Request<http_body_util::Empty<axum::body::Bytes>> {
        hyper::Request::get(uri)
            .body(http_body_util::Empty::new())
            .unwrap()
    }

    async fn text(r: hyper::Response<hyper::body::Incoming>) -> String {
        use http_body_util::BodyExt;
        let b = r.into_body().collect().await.unwrap().to_bytes();
        String::from_utf8_lossy(&b).into_owned()
    }

    /// Over HTTP/2 the requests of one connection are independent streams: a long query does not
    /// hold up the others, and a stream the client gives up cancels only its own query
    /// (`sqlite3_interrupt` via the dropped request future), while the connection and the other
    /// streams go on. HTTP/1.1 is still served on the same port.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn http2_streams_are_independent_and_cancel_their_own_query() {
        use axum::routing::get as route;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (started_tx, mut started) = tokio::sync::mpsc::unbounded_channel::<()>();
        let (ended_tx, mut ended) = tokio::sync::mpsc::unbounded_channel::<bool>();
        let hosts = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let fast_calls = Arc::new(AtomicUsize::new(0));
        let router = {
            let hosts = hosts.clone();
            let fast_calls = fast_calls.clone();
            axum::Router::new()
                // Like `api::with_conn`: the query runs on a blocking thread; dropping the request
                // future cancels it.
                .route(
                    "/slow",
                    route(move || {
                        let (started_tx, ended_tx) = (started_tx.clone(), ended_tx.clone());
                        async move {
                            let cancel = Arc::new(crate::pool::Cancel::default());
                            let c2 = cancel.clone();
                            let guard = crate::pool::CancelOnDrop(Some(cancel));
                            let r = tokio::task::spawn_blocking(move || {
                                let conn = rusqlite::Connection::open_in_memory().unwrap();
                                let _armed = c2.arm(&conn).unwrap();
                                let _ = started_tx.send(());
                                let r = conn.query_row(
                                    "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n) SELECT count(*) FROM n",
                                    [],
                                    |r| r.get::<_, i64>(0),
                                );
                                let _ = ended_tx.send(matches!(
                                    &r,
                                    Err(rusqlite::Error::SqliteFailure(f, _))
                                        if f.code == rusqlite::ErrorCode::OperationInterrupted
                                ));
                                r.is_ok()
                            })
                            .await;
                            guard.done();
                            format!("{r:?}")
                        }
                    }),
                )
                .route(
                    "/fast",
                    route(move |headers: axum::http::HeaderMap, uri: axum::http::Uri| {
                        fast_calls.fetch_add(1, Ordering::SeqCst);
                        let host = headers
                            .get(axum::http::header::HOST)
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_string();
                        hosts.lock().unwrap().push(format!("{host} {uri}"));
                        async { "ok" }
                    }),
                )
        };
        let id = flown6_net::Identity::generate().unwrap();
        let tls = flown6_net::tls::browser_server_config(&id, "", "").unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let limits = Limits {
            connections: 8,
            workers: 2,
            streams: 32,
        };
        let server = serve("test-h2", limits, listener, tls, router, |_, _| Some(())).unwrap();
        let addr = server.addr;

        // ---- HTTP/2, chosen via ALPN.
        let io = connect(addr, &[b"h2", b"http/1.1"]).await;
        assert_eq!(io.get_ref().1.alpn_protocol(), Some(&b"h2"[..]));
        let (send, conn) = hyper::client::conn::http2::handshake(
            hyper_util::rt::TokioExecutor::new(),
            TokioIo::new(io),
        )
        .await
        .unwrap();
        tokio::spawn(conn);
        let base = format!("https://flow.example:{}", addr.port());

        // A long query on one stream …
        let slow = {
            let mut s = send.clone();
            let req = get(&format!("{base}/slow"));
            tokio::spawn(async move { s.send_request(req).await })
        };
        tokio::time::timeout(Duration::from_secs(10), started.recv())
            .await
            .unwrap()
            .unwrap();
        // … does not hold up others on the same connection, in parallel.
        let fast: Vec<_> = (0..20)
            .map(|_| {
                let mut s = send.clone();
                let req = get(&format!("{base}/fast?x=1"));
                tokio::spawn(async move { s.send_request(req).await })
            })
            .collect();
        for f in fast {
            let r = tokio::time::timeout(Duration::from_secs(10), f)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(r.version(), hyper::Version::HTTP_2);
            assert_eq!(r.status(), 200);
            assert_eq!(text(r).await, "ok");
        }
        assert_eq!(fast_calls.load(Ordering::SeqCst), 20);
        // The routers see `Host` and a path, as with HTTP/1.1.
        let seen = hosts.lock().unwrap().clone();
        assert!(
            seen.iter()
                .all(|h| *h == format!("flow.example:{} /fast?x=1", addr.port())),
            "{seen:?}"
        );
        assert!(!slow.is_finished(), "the long query is still running");

        // Giving the long stream up (RST_STREAM) cancels its query …
        slow.abort();
        let interrupted = tokio::time::timeout(Duration::from_secs(10), ended.recv())
            .await
            .expect("the query must end when its stream is reset")
            .unwrap();
        assert!(interrupted, "ended by sqlite3_interrupt");
        // … and the connection goes on.
        let mut s = send.clone();
        let r = s.send_request(get(&format!("{base}/fast"))).await.unwrap();
        assert_eq!(text(r).await, "ok");

        // ---- HTTP/1.1 on the same port.
        let io = connect(addr, &[b"http/1.1"]).await;
        assert_eq!(io.get_ref().1.alpn_protocol(), Some(&b"http/1.1"[..]));
        let (mut send1, conn1) = hyper::client::conn::http1::handshake(TokioIo::new(io))
            .await
            .unwrap();
        tokio::spawn(conn1);
        let req = hyper::Request::get("/fast")
            .header(hyper::header::HOST, "flow.example")
            .body(http_body_util::Empty::<axum::body::Bytes>::new())
            .unwrap();
        let r = send1.send_request(req).await.unwrap();
        assert_eq!(r.version(), hyper::Version::HTTP_11);
        assert_eq!(text(r).await, "ok");

        // A long query on HTTP/1.1 ends when the client closes the connection, as before.
        let io = connect(addr, &[b"http/1.1"]).await;
        let (mut send1, conn1) = hyper::client::conn::http1::handshake(TokioIo::new(io))
            .await
            .unwrap();
        let conn1 = tokio::spawn(conn1);
        let req = hyper::Request::get("/slow")
            .header(hyper::header::HOST, "flow.example")
            .body(http_body_util::Empty::<axum::body::Bytes>::new())
            .unwrap();
        let pending = tokio::spawn(async move { send1.send_request(req).await });
        tokio::time::timeout(Duration::from_secs(10), started.recv())
            .await
            .unwrap()
            .unwrap();
        pending.abort();
        conn1.abort();
        let interrupted = tokio::time::timeout(Duration::from_secs(10), ended.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(interrupted);
        server.stop();
    }

    /// The node listener stays HTTP/1.1 only, also for a client that would like HTTP/2.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn node_listener_speaks_http1_only() {
        let id = flown6_net::Identity::generate().unwrap();
        let tls = flown6_net::tls::server_config(&id).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let router = axum::Router::new().route("/x", axum::routing::get(|| async { "ok" }));
        let server = serve("test-node", Limits::NODE, listener, tls, router, |_, _| {
            Some(())
        })
        .unwrap();
        let io = connect(server.addr, &[b"h2", b"http/1.1"]).await;
        assert_eq!(io.get_ref().1.alpn_protocol(), Some(&b"http/1.1"[..]));
        server.stop();
    }

    #[test]
    fn http2_requests_get_the_shape_of_http1() {
        let mut req = hyper::Request::get("https://flow.example:7347/c/ab/api/meta?x=1")
            .version(hyper::Version::HTTP_2)
            .body(())
            .unwrap();
        like_http1(&mut req);
        assert_eq!(req.uri().to_string(), "/c/ab/api/meta?x=1");
        assert_eq!(req.headers()[hyper::header::HOST], "flow.example:7347");
        // HTTP/1.1 stays untouched.
        let mut req = hyper::Request::get("/x")
            .header(hyper::header::HOST, "a")
            .body(())
            .unwrap();
        like_http1(&mut req);
        assert_eq!(req.uri().to_string(), "/x");
        assert_eq!(req.headers()[hyper::header::HOST], "a");
    }

    #[tokio::test]
    async fn slow_or_large_bodies_are_cut_off() {
        let ok = read_ahead(axum::body::Body::from("{}"), Duration::from_millis(200)).await;
        assert_eq!(ok.unwrap().as_ref(), b"{}");
        let slow = read_ahead(axum::body::Body::new(Stalled), Duration::from_millis(50)).await;
        assert_eq!(slow.unwrap_err(), StatusCode::REQUEST_TIMEOUT);
        let big = vec![b'x'; BODY_MAX + 1];
        let large = read_ahead(axum::body::Body::from(big), Duration::from_secs(5)).await;
        assert_eq!(large.unwrap_err(), StatusCode::PAYLOAD_TOO_LARGE);
    }
}
