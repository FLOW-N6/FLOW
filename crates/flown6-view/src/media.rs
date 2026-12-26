//! `GET /media/{sha256}` (with HTTP range) and `GET /media/{sha256}/thumb`.
//!
//! Source order: media store `case.media/<aa>/<sha256>` → image (if `--image`) → 404 with
//! hash and paths. A hash set match blocks both: 403 with hash and paths, no bytes.

use crate::api::{ApiError, AppRef, with_conn};
use crate::hooks;
use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use rusqlite::OptionalExtension;
use serde_json::json;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncSeekExt, ReadBuf};

pub fn valid_sha(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

#[derive(Debug, Clone)]
pub struct MediaInfo {
    pub md5: String,
    pub mime: Option<String>,
    pub size: i64,
    pub paths: Vec<String>,
}

/// Hash, type and size of a media item; with `with_paths` also where it occurs (up to 20 paths),
/// which only an error response shows: for an item linked by many records that lookup reads all
/// its links.
pub fn media_info(
    conn: &rusqlite::Connection,
    sha: &str,
    with_paths: bool,
) -> rusqlite::Result<Option<MediaInfo>> {
    let row: Option<(String, Option<String>, i64, Option<String>)> = conn
        .query_row(
            "SELECT m.md5, m.mime, m.size, s.path FROM media m LEFT JOIN source_files s ON s.id = m.source_file_id WHERE m.sha256 = ?1",
            [sha],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((md5, mime, size, own)) = row else {
        return Ok(None);
    };
    let mut paths: Vec<String> = own.into_iter().collect();
    if !with_paths {
        return Ok(Some(MediaInfo {
            md5,
            mime,
            size,
            paths,
        }));
    }
    let mut st = conn.prepare(
        "SELECT DISTINCT s.path FROM artifact_media am JOIN artifacts a ON a.id = am.artifact_id JOIN source_files s ON s.id = a.source_file_id \
         WHERE am.media_sha256 = ?1 ORDER BY s.path LIMIT 20",
    )?;
    for p in st.query_map([sha], |r| Ok(crate::api::text_lossy(r, 0)))? {
        let Some(p) = p? else { continue };
        if !paths.contains(&p) {
            paths.push(p);
        }
    }
    Ok(Some(MediaInfo {
        md5,
        mime,
        size,
        paths,
    }))
}

fn unavailable(
    status: StatusCode,
    msg: &str,
    sha: &str,
    info: Option<&MediaInfo>,
    blocked: bool,
) -> Response {
    (
        status,
        Json(json!({
            "error": msg,
            "sha256": sha,
            "md5": info.map(|i| i.md5.clone()),
            "size": info.map(|i| i.size),
            "paths": info.map(|i| i.paths.clone()).unwrap_or_default(),
            "blocked": blocked,
        })),
    )
        .into_response()
}

/// Single range from `Range: bytes=a-b` (`a-`, `-n`). Multiple ranges → None (whole file).
#[derive(Debug, PartialEq, Eq)]
pub enum RangeReq {
    Full,
    Part(u64, u64),
    Unsatisfiable,
}

pub fn parse_range(h: Option<&HeaderValue>, size: u64) -> RangeReq {
    let Some(v) = h.and_then(|h| h.to_str().ok()) else {
        return RangeReq::Full;
    };
    let Some(spec) = v.trim().strip_prefix("bytes=") else {
        return RangeReq::Full;
    };
    if spec.contains(',') {
        return RangeReq::Full;
    }
    let Some((a, b)) = spec.split_once('-') else {
        return RangeReq::Unsatisfiable;
    };
    let (a, b) = (a.trim(), b.trim());
    let range = if a.is_empty() {
        match b.parse::<u64>() {
            Ok(0) | Err(_) => return RangeReq::Unsatisfiable,
            Ok(n) => (size.saturating_sub(n), size.saturating_sub(1)),
        }
    } else {
        let Ok(start) = a.parse::<u64>() else {
            return RangeReq::Unsatisfiable;
        };
        let end = if b.is_empty() {
            size.saturating_sub(1)
        } else {
            b.parse::<u64>()
                .map(|e| e.min(size.saturating_sub(1)))
                .unwrap_or(u64::MAX)
        };
        (start, end)
    };
    if size == 0 || range.0 >= size || range.1 < range.0 || range.1 == u64::MAX {
        return RangeReq::Unsatisfiable;
    }
    RangeReq::Part(range.0, range.1)
}

fn base_headers(resp: &mut Response, mime: &str, sha: &str) {
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(mime).unwrap_or(HeaderValue::from_static("application/octet-stream")),
    );
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    h.insert(
        header::CACHE_CONTROL,
        // No caching (ADR 0087): a newly loaded hash set must block immediately, and evidence
        // must not land in the browser's disk cache.
        HeaderValue::from_static("no-store"),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    // Embedded SVG/HTML media must not load or execute anything.
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; sandbox"),
    );
    if let Ok(v) = HeaderValue::from_str(&format!("inline; filename=\"{}\"", header_file_name(sha)))
    {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
}

/// File name for `Content-Disposition`: the name may come from the evidence (`/api/files/content`),
/// so a `"` must not end the quoted value and add parameters of its own (`filename*=…`).
/// Only printable ASCII without `"` and `\`; everything else becomes `_`.
fn header_file_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if (c.is_ascii_graphic() && c != '"' && c != '\\') || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

pub(crate) fn range_response(
    range: &RangeReq,
    size: u64,
) -> Result<(StatusCode, u64, u64), Box<Response>> {
    // Empty file: ignore the range (RFC 9110 allows that) instead of 416 – browsers always request
    // `bytes=0-` for media/PDF and otherwise report 416 as a load error.
    if size == 0 {
        return Ok((StatusCode::OK, 0, 0));
    }
    match range {
        RangeReq::Full => Ok((StatusCode::OK, 0, size)),
        RangeReq::Part(a, b) => Ok((StatusCode::PARTIAL_CONTENT, *a, b - a + 1)),
        RangeReq::Unsatisfiable => {
            let mut r = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
            if let Ok(v) = HeaderValue::from_str(&format!("bytes */{size}")) {
                r.headers_mut().insert(header::CONTENT_RANGE, v);
            }
            Err(Box::new(r))
        }
    }
}

pub(crate) fn finish(
    mut resp: Response,
    status: StatusCode,
    start: u64,
    len: u64,
    size: u64,
    mime: &str,
    sha: &str,
) -> Response {
    *resp.status_mut() = status;
    base_headers(&mut resp, mime, sha);
    resp.headers_mut()
        .insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    if status == StatusCode::PARTIAL_CONTENT
        && let Ok(v) = HeaderValue::from_str(&format!(
            "bytes {start}-{}/{size}",
            // `len` 0: the source delivered less than its stated size (no underflow).
            (start + len).saturating_sub(1)
        ))
    {
        resp.headers_mut().insert(header::CONTENT_RANGE, v);
    }
    resp
}

/// A media item held in memory (read from a row), with the request's range.
fn memory_response(data: Vec<u8>, headers: &HeaderMap, mime: &str, sha: &str) -> Response {
    let size = data.len() as u64;
    let (status, start, len) =
        match range_response(&parse_range(headers.get(header::RANGE), size), size) {
            Ok(x) => x,
            Err(r) => return *r,
        };
    let slice = Bytes::from(data).slice(start as usize..(start + len) as usize);
    finish(
        Response::new(Body::from(slice)),
        status,
        start,
        len,
        size,
        mime,
        sha,
    )
}

/// Buffer sizes and limits of streamed downloads, chosen once from the machine (see
/// [`tuning`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Tuning {
    /// Bytes per chunk handed to the HTTP connection.
    pub chunk: usize,
    /// Chunks in flight per streamed response (reader ahead of the client).
    pub in_flight: usize,
    /// Streams from blocking threads at the same time ([`blocking_stream`]).
    pub max_streams: usize,
}

impl Tuning {
    /// Memory one stream holds at most: the chunks in the channel, the one being read and the one
    /// the connection is writing.
    pub fn per_stream(&self) -> u64 {
        (self.chunk * (self.in_flight + 2)) as u64
    }

    /// Derives the values from available memory and cores.
    ///
    /// Measured (docs/performance.md, "Downloads"): 1 MiB chunks instead of 256 KiB cut the
    /// per-chunk work (channel hand-over, write call, wake-up of the connection task, and for the
    /// media store one trip to tokio's blocking pool per read) to a quarter; the store download
    /// gained most (~1.7×). 4 MiB or eight chunks in flight gained nothing measurable but cost
    /// 2.5–4× the memory per stream. Four chunks in flight still let the reader run ahead of the
    /// client (overlapping E01 decompression or a network drive with the client's reading). On
    /// a machine short of memory the old, small chunks apply.
    ///
    /// The number of streams is bounded by cores (each holds a thread of the blocking pool,
    /// shared with every query, while its client reads) and by an eighth of the available memory,
    /// so many slow clients never hold more than that in buffers.
    pub fn for_machine(avail: Option<u64>, cores: usize) -> Tuning {
        let avail = avail.unwrap_or(2 << 30);
        let chunk = if avail >= 1 << 30 { 1 << 20 } else { 256 << 10 };
        let in_flight = 4;
        let mut t = Tuning {
            chunk,
            in_flight,
            max_streams: 0,
        };
        let by_memory = (avail / 8 / t.per_stream()) as usize;
        t.max_streams = (cores * 8).clamp(32, 256).min(by_memory).max(8);
        t
    }
}

/// Download tuning of this process: from [`flown6_engine::resources`] at the first download.
pub(crate) fn tuning() -> &'static Tuning {
    static T: std::sync::OnceLock<Tuning> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        Tuning::for_machine(
            flown6_engine::resources::memory().map(|(_, avail)| avail),
            flown6_engine::resources::cores(),
        )
    })
}

/// Above [`Tuning::max_streams`] a request waits up to this long for a free stream, then gets
/// 503.
const STREAM_WAIT: std::time::Duration = std::time::Duration::from_secs(30);
/// A client that takes nothing for this long has its stream ended.
const STREAM_STALL: std::time::Duration = std::time::Duration::from_secs(300);

fn streams() -> &'static tokio::sync::Semaphore {
    static S: std::sync::OnceLock<tokio::sync::Semaphore> = std::sync::OnceLock::new();
    S.get_or_init(|| tokio::sync::Semaphore::new(tuning().max_streams))
}

/// Reads from `r` until `buf` is full or `r` ends: sources that return small pieces (E01 chunks,
/// decompressing readers) still give full chunks, so the per-chunk cost stays rare.
fn fill(r: &mut dyn std::io::Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

/// Writes chunks of a streamed body from a blocking thread (see [`blocking_stream`]).
pub(crate) struct Sink {
    tx: tokio::sync::mpsc::Sender<Result<Bytes, std::io::Error>>,
    /// For the time limit of [`Sink::push`] on the blocking thread.
    rt: tokio::runtime::Handle,
}

impl Sink {
    /// Sends one chunk; `false` if the client went away or stalled (stop reading).
    pub(crate) fn send(&self, b: Bytes) -> bool {
        self.push(Ok(b))
    }

    /// Waits at most [`STREAM_STALL`] for the client to take something: a paused video or a
    /// forgotten tab must not keep its slot for good (a player asks for the rest with a new
    /// range).
    fn push(&self, item: Result<Bytes, std::io::Error>) -> bool {
        let sent = self
            .rt
            .block_on(tokio::time::timeout(STREAM_STALL, self.tx.send(item)));
        matches!(sent, Ok(Ok(())))
    }

    /// Ends the body with an error: the connection is cut before `Content-Length` bytes arrived,
    /// so the client sees an aborted transfer, never a complete file.
    pub(crate) fn abort(&self, e: std::io::Error) {
        let _ = self.push(Err(e));
    }

    /// Copies up to `len` bytes from `r` (less if `r` ends first). A read error ends the body
    /// with an error, so the client sees an aborted transfer instead of a short file.
    pub(crate) fn copy(&self, r: &mut dyn std::io::Read, mut len: u64) {
        let mut buf = vec![0u8; tuning().chunk];
        while len > 0 {
            let want = len.min(buf.len() as u64) as usize;
            match fill(r, &mut buf[..want]) {
                Ok(0) => return,
                Ok(n) => {
                    len -= n as u64;
                    if !self.send(Bytes::copy_from_slice(&buf[..n])) {
                        return;
                    }
                }
                Err(e) => return self.abort(e),
            }
        }
    }
}

/// Start of a streamed response on a blocking thread: [`Starter::start`] hands over the
/// response metadata (status, sizes, type …) and returns the [`Sink`] for the body.
pub(crate) struct Starter<M> {
    meta: Option<tokio::sync::oneshot::Sender<Result<M, Box<Response>>>>,
    tx: Option<tokio::sync::mpsc::Sender<Result<Bytes, std::io::Error>>>,
}

impl<M> Starter<M> {
    pub(crate) fn start(&mut self, meta: M) -> Option<Sink> {
        let tx = self.tx.take()?;
        self.meta.take()?.send(Ok(meta)).ok()?;
        Some(Sink {
            tx,
            rt: tokio::runtime::Handle::current(),
        })
    }
}

struct ChannelStream(tokio::sync::mpsc::Receiver<Result<Bytes, std::io::Error>>);

impl futures_core::Stream for ChannelStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.get_mut().0.poll_recv(cx)
    }
}

/// Runs `f` on a blocking thread and streams what it writes into the [`Sink`] as the response
/// body. For readers that only exist on a blocking thread (files in an image borrow the image):
/// instead of reading the requested bytes into memory first, at most [`Tuning::in_flight`] chunks
/// are buffered, whatever the size of the file and however slow the client; a client that
/// disconnects stops the reading at the next chunk.
///
/// `f` returns an error response before calling [`Starter::start`] (e.g. 404, 416); after it,
/// errors can only abort the body.
pub(crate) async fn blocking_stream<M: Send + 'static>(
    f: impl FnOnce(&mut Starter<M>) -> Result<(), Box<Response>> + Send + 'static,
) -> Result<(M, Body), Box<Response>> {
    let Ok(Ok(permit)) = tokio::time::timeout(STREAM_WAIT, streams().acquire()).await else {
        let mut r = ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "Too many downloads from the image at the same time; try again shortly".into(),
        )
        .into_response();
        r.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
        return Err(Box::new(r));
    };
    let (mtx, mrx) = tokio::sync::oneshot::channel();
    let (tx, rx) = tokio::sync::mpsc::channel(tuning().in_flight);
    tokio::task::spawn_blocking(move || {
        // Held until the body is read or the client has gone.
        let _permit = permit;
        let mut s = Starter {
            meta: Some(mtx),
            tx: Some(tx),
        };
        let r = f(&mut s);
        if let Some(m) = s.meta.take() {
            let _ = m.send(Err(r.err().unwrap_or_else(|| {
                Box::new(
                    ApiError(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "Stream ended without a response".into(),
                    )
                    .into_response(),
                )
            })));
        }
    });
    match mrx.await {
        Ok(Ok(meta)) => Ok((meta, Body::from_stream(ChannelStream(rx)))),
        Ok(Err(r)) => Err(r),
        Err(_) => Err(Box::new(
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Reading thread ended unexpectedly".into(),
            )
            .into_response(),
        )),
    }
}

/// Body from a file of the media store. Async (tokio runs each read on its blocking pool for a
/// moment only), so it needs no stream slot; reads in chunks of [`Tuning::chunk`] (tokio's file
/// buffer is raised to match, its default of 2 MiB would otherwise cap larger chunks).
struct FileStream {
    file: tokio::fs::File,
    remaining: u64,
    buf: Vec<u8>,
}

impl futures_core::Stream for FileStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.remaining == 0 {
            return Poll::Ready(None);
        }
        let n = this.remaining.min(tuning().chunk as u64) as usize;
        this.buf.resize(n, 0);
        let mut rb = ReadBuf::new(&mut this.buf[..n]);
        match Pin::new(&mut this.file).poll_read(cx, &mut rb) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Err(e)) => Poll::Ready(Some(Err(e))),
            Poll::Ready(Ok(())) => {
                let filled = rb.filled().len();
                if filled == 0 {
                    // Shorter than announced (file shrank while streaming): an error, so the
                    // client does not take a cut-off body as complete.
                    this.remaining = 0;
                    return Poll::Ready(Some(Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "media file ended before its stated length",
                    ))));
                }
                this.remaining -= filled as u64;
                Poll::Ready(Some(Ok(Bytes::copy_from_slice(&this.buf[..filled]))))
            }
        }
    }
}

/// Query of `/media/<sha>`: `download=1` asks for a download (`attachment`), `name` is the
/// original file name the record has (decision D7b).
#[derive(Debug, Default, serde::Deserialize)]
pub struct MediaQuery {
    #[serde(default)]
    download: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

/// File name of a downloaded original (decision D7b): the first 8 hex digits of the SHA-256,
/// `_`, then the original name, cleaned for every file system (no path, no separators, control
/// or reserved characters, no leading/trailing dots or spaces, at most 120 characters). Without
/// a usable name the full hash.
pub(crate) fn download_file_name(sha: &str, name: Option<&str>) -> String {
    let base = name.unwrap_or("").rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .take(120)
        .collect();
    let cleaned = cleaned.trim_matches(|c: char| c == '.' || c.is_whitespace());
    let short = &sha[..sha.len().min(8)];
    if cleaned.is_empty() {
        sha.to_string()
    } else if cleaned.starts_with(&format!("{short}_")) {
        cleaned.to_string()
    } else {
        format!("{short}_{cleaned}")
    }
}

/// `Content-Disposition` of a download: the ASCII fallback (`filename`, see
/// [`header_file_name`]) and the exact UTF-8 name (`filename*`, RFC 6266/8187, percent-encoded,
/// so it cannot add parameters of its own).
fn attachment_disposition(file_name: &str) -> Option<HeaderValue> {
    let mut star = String::new();
    for b in file_name.bytes() {
        if b.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&b) {
            star.push(b as char);
        } else {
            star.push_str(&format!("%{b:02X}"));
        }
    }
    HeaderValue::from_str(&format!(
        "attachment; filename=\"{}\"; filename*=UTF-8''{star}",
        header_file_name(file_name)
    ))
    .ok()
}

pub async fn media(
    st: State<AppRef>,
    sha: Path<String>,
    axum::extract::Query(q): axum::extract::Query<MediaQuery>,
    headers: HeaderMap,
) -> Response {
    let download = matches!(q.download.as_deref(), Some("1" | "true"));
    let name = download.then(|| download_file_name(&sha.0, q.name.as_deref()));
    let audit = (st.0.clone(), sha.0.clone());
    let mut resp = media_inner(st, sha, headers).await;
    if resp.status().is_success() {
        let (st, sha) = audit;
        let actor = crate::api::request_user().unwrap_or_else(|| st.default_author.clone());
        drop(tokio::task::spawn_blocking(move || {
            crate::audit::viewed(&st.notes, &actor, crate::audit::MEDIA, &format!("m:{sha}"));
        }));
    }
    // Only a delivered original becomes a download; error pages stay as they are.
    if let Some(name) = name
        && resp.status().is_success()
        && let Some(v) = attachment_disposition(&name)
    {
        resp.headers_mut().insert(header::CONTENT_DISPOSITION, v);
    }
    resp
}

async fn media_inner(
    State(st): State<AppRef>,
    Path(sha): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !valid_sha(&sha) {
        return ApiError::bad("Invalid SHA-256").into_response();
    }
    let s = sha.clone();
    let info = match with_conn(&st, move |c| Ok(media_info(c, &s, false)?)).await {
        Ok(i) => i,
        Err(e) => return e.into_response(),
    };
    let Some(info) = info else {
        return unavailable(
            StatusCode::NOT_FOUND,
            "Media item not in the case file",
            &sha,
            None,
            false,
        );
    };
    if st.blocked(&sha, Some(&info.md5)) {
        let full = with_paths(&st, &sha).await;
        return unavailable(
            StatusCode::FORBIDDEN,
            "Hash set match: content blocked",
            &sha,
            Some(full.as_ref().unwrap_or(&info)),
            true,
        );
    }
    let mime = info
        .mime
        .clone()
        .unwrap_or_else(|| "application/octet-stream".into());

    // 1. Media store (folder or ZIP, ADR 0036): range from `loc.offset`. A range cannot be
    //    re-hashed, but a copy whose size differs from the case file is certainly not the
    //    medium: it is not served (the image may still have it, otherwise "unavailable").
    let st_loc = st.clone();
    let s_loc = sha.clone();
    let loc = tokio::task::spawn_blocking(move || st_loc.media_file(&s_loc))
        .await
        .ok()
        .flatten();
    let store_damaged = loc
        .as_ref()
        .is_some_and(|l| !store_size_matches(l.len, info.size));
    // "Verify media store" found the copy damaged: not served as if it were the medium.
    let verified_damaged = loc.is_some() && st.verify.media_damaged(&sha);
    let store_damaged = store_damaged || verified_damaged;
    let loc = loc.filter(|_| !store_damaged);
    if let Some(loc) = loc
        && let Ok(mut file) = tokio::fs::File::open(&loc.file).await
        && file
            .metadata()
            .await
            .is_ok_and(|m| m.len() >= loc.offset.saturating_add(loc.len))
    {
        let size = loc.len;
        let (status, start, len) =
            match range_response(&parse_range(headers.get(header::RANGE), size), size) {
                Ok(x) => x,
                Err(r) => return *r,
            };
        let at = loc.offset.saturating_add(start);
        if at > 0 && file.seek(std::io::SeekFrom::Start(at)).await.is_err() {
            let full = with_paths(&st, &sha).await;
            return unavailable(
                StatusCode::NOT_FOUND,
                "Media item not readable",
                &sha,
                Some(full.as_ref().unwrap_or(&info)),
                false,
            );
        }
        file.set_max_buf_size(tuning().chunk);
        let body = Body::from_stream(FileStream {
            file,
            remaining: len,
            buf: vec![],
        });
        return finish(Response::new(body), status, start, len, size, &mime, &sha);
    }

    // 2. Image
    if st.image.is_some() {
        // Only the lookup runs under the case DB lock; reading and hashing afterwards without
        // it, otherwise every media item blocks all other queries.
        let s2 = sha.clone();
        let loc = with_conn(&st, move |c| Ok(hooks::media_location(c, &s2))).await;
        if let Ok(Some(loc)) = loc {
            let st2 = st.clone();
            let s = sha.clone();
            let range = headers.get(header::RANGE).cloned();
            match blocking_stream(move |start| image_media(&st2, &loc, &s, range.as_ref(), start))
                .await
            {
                Ok((Some((status, start, len, size)), body)) => {
                    return finish(Response::new(body), status, start, len, size, &mime, &sha);
                }
                Ok((None, _)) => {}
                Err(r) => return *r,
            }
        }
    }

    // 3. Embedded (blob in a row, e.g. decrypted attachments): re-read the row via the engine,
    //    deliver only with a matching SHA-256.
    if st.image.is_some() {
        let s2 = sha.clone();
        let loc = with_conn(&st, move |c| {
            Ok(flown6_engine::media_store::embedded_location(c, &s2))
        })
        .await;
        if let Ok(Some((path, source_ref, yaml, field))) = loc {
            let st2 = st.clone();
            let s3 = sha.clone();
            let data = tokio::task::spawn_blocking(move || {
                let root = st2
                    .catalog_root
                    .clone()
                    .unwrap_or_else(|| std::path::PathBuf::from("."));
                let image = st2.image.as_deref()?;
                flown6_engine::media_store::embedded_from_row(
                    image,
                    &root,
                    &path,
                    &source_ref,
                    &yaml,
                    &field,
                )
                .filter(|d| flown6_catalog::sha256_hex(d) == s3)
            })
            .await
            .ok()
            .flatten();
            if let Some(data) = data {
                return memory_response(data, &headers, &mime, &sha);
            }
        }
    }

    // 4. Only hash and path
    let full = with_paths(&st, &sha).await;
    unavailable(
        StatusCode::NOT_FOUND,
        if verified_damaged {
            "The copy in the media store does not match its SHA-256 (media store check); not delivered"
        } else if store_damaged {
            "The copy in the media store does not match the case file (size); not delivered"
        } else {
            "Media item available neither in the media store nor in the image"
        },
        &sha,
        Some(full.as_ref().unwrap_or(&info)),
        false,
    )
}

/// [`media_info`] with the paths, for an error response.
async fn with_paths(st: &AppRef, sha: &str) -> Option<MediaInfo> {
    let s = sha.to_string();
    with_conn(st, move |c| Ok(media_info(c, &s, true)?))
        .await
        .ok()
        .flatten()
}

/// Does a copy of `len` bytes in the media store fit the size the case file records? Without a
/// recorded size (negative) any length passes.
fn store_size_matches(len: u64, recorded: i64) -> bool {
    u64::try_from(recorded).map_or(true, |r| r == len)
}

// Media items from the image: how the SHA-256 check and fast delivery go together.
//
// A media item read from the image is delivered only if it still matches the SHA-256 the case
// recorded (the image could have been swapped or damaged since the run). Formerly the whole item
// was read and hashed before the first byte went out, and a full download then read it a second
// time: for a multi-GB video twice the disk time, with the client waiting through the first.
//
// Now:
// - Verified items (cache [`VERIFIED`]) are served directly, any range, without hashing.
// - The first request for an item that covers all of it (a plain GET, or `Range: bytes=0-` as
//   every browser sends for video/audio) streams *and* hashes in one pass ([`stream_verified`]).
//   The last chunk is held back until the hash is final: only on a match is it sent (and the item
//   cached as verified); on a mismatch the body is aborted instead. With `Content-Length` set, the
//   client therefore never receives a complete response for content that does not match its
//   SHA-256 – it sees a broken transfer.
// - Any other range of an unverified item (a seek before the first request finished) waits for
//   the check: reading and hashing the whole item once, then the range.
// - Checks run once per item at a time ([`PENDING`]): concurrent requests (a player's seeks, a
//   second viewer) wait for the running check instead of reading the item again. If the client
//   of a streaming check goes away, the check still reads to the end, so those waiting get their
//   answer and the next seek is fast – never more reading than the old verify-first approach.
//   While a streaming check runs at its client's pace (slow download), others do not wait for
//   it but check on their own.

/// Media items from the image whose SHA-256 was checked, with their size. Key: case, image,
/// location and hash. Bounded; cleared when full.
static VERIFIED: std::sync::Mutex<Option<std::collections::HashMap<String, u64>>> =
    std::sync::Mutex::new(None);
const VERIFIED_MAX: usize = 4096;

fn verified_key(st: &crate::state::AppState, loc: &hooks::MediaLocation, sha: &str) -> String {
    format!(
        "{}\0{}\0{}\0{:?}\0{:?}\0{sha}",
        st.case_path.display(),
        st.image_path
            .as_deref()
            .unwrap_or(std::path::Path::new(""))
            .display(),
        loc.path,
        loc.offset,
        loc.length
    )
}

fn verified(key: &str) -> Option<u64> {
    VERIFIED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|m| m.get(key).copied())
}

fn set_verified(key: &str, size: u64) {
    let mut m = VERIFIED.lock().unwrap_or_else(|e| e.into_inner());
    let m = m.get_or_insert_with(Default::default);
    if m.len() >= VERIFIED_MAX {
        m.clear();
    }
    m.insert(key.to_string(), size);
}

/// A running check of one item; those waiting for it get its result (size if it matched).
#[derive(Default)]
struct Pending {
    result: std::sync::Mutex<Option<Option<u64>>>,
    done: std::sync::Condvar,
    /// The check streams to a client and so runs at the client's pace (a slow download over a
    /// WAN): others do not wait for it but check on their own, at the speed of the disk.
    paced: std::sync::atomic::AtomicBool,
}

/// Checks running now, by [`verified_key`].
static PENDING: std::sync::Mutex<
    Option<std::collections::HashMap<String, std::sync::Arc<Pending>>>,
> = std::sync::Mutex::new(None);

/// The right to run the check of an item; publishes its result (also on early return or panic:
/// then "not verified", so nobody waits forever) and caches a match.
struct CheckGuard {
    key: String,
    pending: std::sync::Arc<Pending>,
    result: Option<u64>,
}

impl CheckGuard {
    fn finish(mut self, result: Option<u64>) {
        self.result = result;
    }
}

impl Drop for CheckGuard {
    fn drop(&mut self) {
        if let Some(n) = self.result {
            set_verified(&self.key, n);
        }
        if let Some(m) = PENDING.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            m.remove(&self.key);
        }
        *self
            .pending
            .result
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(self.result);
        self.pending.done.notify_all();
    }
}

enum Check {
    /// Already verified: the size.
    Known(u64),
    /// This request runs the check.
    Run(CheckGuard),
    /// Another request runs it: wait with [`Pending::wait`].
    Wait(std::sync::Arc<Pending>),
    /// Another request runs it at its client's pace: check here as well, without registering.
    Alone,
}

impl Pending {
    fn wait(&self) -> Option<u64> {
        let mut r = self.result.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(v) = *r {
                return v;
            }
            r = self.done.wait(r).unwrap_or_else(|e| e.into_inner());
        }
    }
}

fn check(key: &str) -> Check {
    // Under the lock of `PENDING`: a check that finishes in between has already cached its
    // result (the guard caches before it unregisters).
    let mut p = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(n) = verified(key) {
        return Check::Known(n);
    }
    let m = p.get_or_insert_with(Default::default);
    if let Some(w) = m.get(key) {
        if w.paced.load(std::sync::atomic::Ordering::Relaxed) {
            return Check::Alone;
        }
        return Check::Wait(w.clone());
    }
    let pending = std::sync::Arc::new(Pending::default());
    m.insert(key.to_string(), pending.clone());
    Check::Run(CheckGuard {
        key: key.to_string(),
        pending,
        result: None,
    })
}

/// Start and length of a media item in its source file (whole file if no carved region).
fn image_region(loc: &hooks::MediaLocation) -> (u64, Option<u64>) {
    match (loc.offset, loc.length) {
        (Some(o), Some(l)) if o >= 0 && l >= 0 => (o as u64, Some(l as u64)),
        _ => (0, None),
    }
}

/// Reader positioned at `at` within the item.
fn open_at<'a>(
    image: &'a dyn flown6_image::ImageSource,
    loc: &hooks::MediaLocation,
    at: u64,
) -> Option<Box<dyn flown6_image::ReadSeek + 'a>> {
    use std::io::{Seek, SeekFrom};
    let (offset, _) = image_region(loc);
    let mut f = image.open(&loc.path).ok()?;
    if offset + at > 0 {
        f.seek(SeekFrom::Start(offset + at)).ok()?;
    }
    Some(f)
}

/// Reads the whole item once in chunks and returns its size if the SHA-256 matches; never holds
/// more than one chunk in memory.
fn verify_image_media(
    image: &dyn flown6_image::ImageSource,
    loc: &hooks::MediaLocation,
    sha: &str,
) -> Option<u64> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let (_, length) = image_region(loc);
    let f = open_at(image, loc, 0)?;
    let mut r: Box<dyn Read> = match length {
        Some(l) => Box::new(f.take(l)),
        None => Box::new(f),
    };
    let mut h = Sha256::new();
    let mut buf = vec![0u8; tuning().chunk];
    let mut n = 0u64;
    loop {
        match fill(&mut r, &mut buf) {
            Ok(0) => break,
            Ok(k) => {
                h.update(&buf[..k]);
                n += k as u64;
            }
            Err(_) => return None,
        }
    }
    (flown6_catalog::hex(&h.finalize()) == sha).then_some(n)
}

/// Streams the whole item (`size` bytes) to `sink` while hashing it; see the comment above
/// [`VERIFIED`]. Returns the size if the content matched `sha`. If the client goes away, reading
/// and hashing go on to the end (without sending), so the check still gets its result.
fn stream_verified(
    sink: Option<&Sink>,
    r: &mut dyn std::io::Read,
    size: u64,
    sha: &str,
    paced: &std::sync::atomic::AtomicBool,
) -> Option<u64> {
    use sha2::{Digest, Sha256};
    use std::sync::atomic::Ordering;
    paced.store(sink.is_some(), Ordering::Relaxed);
    let mut h = Sha256::new();
    let mut buf = vec![0u8; tuning().chunk];
    let mut sink = sink;
    let mut left = size;
    let mut last: Option<Bytes> = None;
    while left > 0 {
        let want = left.min(buf.len() as u64) as usize;
        let n = match fill(r, &mut buf[..want]) {
            Ok(n) => n,
            Err(e) => {
                if let Some(s) = sink {
                    s.abort(e);
                }
                return None;
            }
        };
        if n == 0 {
            break;
        }
        left -= n as u64;
        h.update(&buf[..n]);
        if sink.is_some() {
            let chunk = Bytes::copy_from_slice(&buf[..n]);
            if left == 0 {
                last = Some(chunk);
            } else if !sink.is_some_and(|s| s.send(chunk)) {
                // Client gone: finish the check at the speed of the disk.
                sink = None;
                paced.store(false, Ordering::Relaxed);
            }
        }
    }
    let ok = left == 0 && flown6_catalog::hex(&h.finalize()) == sha;
    if let Some(s) = sink {
        match last {
            Some(b) if ok => {
                s.send(b);
            }
            _ => s.abort(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "media item in the image does not match its SHA-256",
            )),
        }
    }
    ok.then_some(size)
}

/// Media item from the image, streamed with range (see [`blocking_stream`]); `None` as metadata if
/// it is not readable there or does not match its hash (then the next source is tried).
type ImageMeta = Option<(StatusCode, u64, u64, u64)>;

fn image_media(
    st: &crate::state::AppState,
    loc: &hooks::MediaLocation,
    sha: &str,
    range: Option<&HeaderValue>,
    starter: &mut Starter<ImageMeta>,
) -> Result<(), Box<Response>> {
    let Some(image) = st.image.as_deref() else {
        starter.start(None);
        return Ok(());
    };
    // Embedded in its source file (a blob in a row): the file as a whole can never match the
    // hash. Without this, a plain GET announced the container's size, streamed it and aborted on
    // the hash mismatch, so the client got a broken transfer and the embedded source (step 3)
    // was never tried.
    if loc.embedded_in_file(image) {
        starter.start(None);
        return Ok(());
    }
    let key = verified_key(st, loc, sha);
    let size = match check(&key) {
        Check::Known(n) => Some(n),
        Check::Wait(p) => p.wait(),
        Check::Alone => {
            let r = verify_image_media(image, loc, sha);
            if let Some(n) = r {
                set_verified(&key, n);
            }
            r
        }
        Check::Run(guard) => {
            // Size as the image states it: the carved region, else the file's entry.
            let stated = image_region(loc)
                .1
                .or_else(|| image.entry(&loc.path).map(|e| e.size));
            let whole = stated.filter(|&n| {
                n > 0
                    && match parse_range(range, n) {
                        RangeReq::Full => true,
                        RangeReq::Part(a, b) => a == 0 && b + 1 == n,
                        RangeReq::Unsatisfiable => false,
                    }
            });
            if let Some(n) = whole {
                // First request for all of it: stream and hash in one pass.
                let (status, start, len) = range_response(&parse_range(range, n), n)?;
                let Some(mut f) = open_at(image, loc, 0) else {
                    starter.start(None);
                    return Ok(());
                };
                let sink = starter.start(Some((status, start, len, n)));
                let r = stream_verified(sink.as_ref(), &mut f, n, sha, &guard.pending.paced);
                guard.finish(r);
                return Ok(());
            }
            let r = verify_image_media(image, loc, sha);
            guard.finish(r);
            r
        }
    };
    let Some(size) = size else {
        starter.start(None);
        return Ok(());
    };
    let (status, start, len) = range_response(&parse_range(range, size), size)?;
    let Some(mut f) = open_at(image, loc, start) else {
        starter.start(None);
        return Ok(());
    };
    if let Some(sink) = starter.start(Some((status, start, len, size))) {
        sink.copy(&mut f, len);
    }
    Ok(())
}

pub async fn thumb(State(st): State<AppRef>, Path(sha): Path<String>) -> Response {
    if !valid_sha(&sha) {
        return ApiError::bad("Invalid SHA-256").into_response();
    }
    let s = sha.clone();
    let row = with_conn(&st, move |c| {
        Ok(c.query_row(
            "SELECT md5, thumb FROM media WHERE sha256 = ?1",
            [&s],
            |r| {
                Ok((
                    crate::api::text_lossy(r, 0).unwrap_or_default(),
                    r.get::<_, Option<Vec<u8>>>(1).unwrap_or(None),
                ))
            },
        )
        .optional()?)
    })
    .await;
    match row {
        Err(e) => e.into_response(),
        Ok(None) => unavailable(
            StatusCode::NOT_FOUND,
            "Media item not in the case file",
            &sha,
            None,
            false,
        ),
        Ok(Some((md5, _))) if st.blocked(&sha, Some(&md5)) => unavailable(
            StatusCode::FORBIDDEN,
            "Hash set match: content blocked",
            &sha,
            None,
            true,
        ),
        Ok(Some((_, None))) => {
            unavailable(StatusCode::NOT_FOUND, "No thumbnail", &sha, None, false)
        }
        Ok(Some((_, Some(bytes)))) => {
            let len = bytes.len() as u64;
            finish(
                Response::new(Body::from(bytes)),
                StatusCode::OK,
                0,
                len,
                len,
                "image/jpeg",
                &sha,
            )
        }
    }
}

/// Still `idx` of a video's filmstrip (schema 9) as JPEG; blocked like the thumbnail.
pub async fn frame(State(st): State<AppRef>, Path((sha, idx)): Path<(String, i64)>) -> Response {
    if !valid_sha(&sha) {
        return ApiError::bad("Invalid SHA-256").into_response();
    }
    if !st.catalog.filmstrip {
        return unavailable(StatusCode::NOT_FOUND, "No filmstrip", &sha, None, false);
    }
    let s = sha.clone();
    let row = with_conn(&st, move |c| {
        Ok(c.query_row(
            "SELECT m.md5, f.jpeg FROM media m LEFT JOIN video_frames f ON f.sha256 = m.sha256 AND f.idx = ?2 \
             WHERE m.sha256 = ?1",
            rusqlite::params![s, idx],
            |r| {
                Ok((
                    crate::api::text_lossy(r, 0).unwrap_or_default(),
                    r.get::<_, Option<Vec<u8>>>(1).unwrap_or(None),
                ))
            },
        )
        .optional()?)
    })
    .await;
    match row {
        Err(e) => e.into_response(),
        Ok(None) => unavailable(
            StatusCode::NOT_FOUND,
            "Media item not in the case file",
            &sha,
            None,
            false,
        ),
        Ok(Some((md5, _))) if st.blocked(&sha, Some(&md5)) => unavailable(
            StatusCode::FORBIDDEN,
            "Hash set match: content blocked",
            &sha,
            None,
            true,
        ),
        Ok(Some((_, None))) => {
            unavailable(StatusCode::NOT_FOUND, "No still image", &sha, None, false)
        }
        Ok(Some((_, Some(bytes)))) => {
            let len = bytes.len() as u64;
            finish(
                Response::new(Body::from(bytes)),
                StatusCode::OK,
                0,
                len,
                len,
                "image/jpeg",
                &sha,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_copy_must_have_the_recorded_size() {
        assert!(store_size_matches(10, 10));
        assert!(!store_size_matches(9, 10));
        assert!(!store_size_matches(11, 10));
        assert!(store_size_matches(5, -1));
    }

    #[test]
    fn ranges() {
        let h = |s: &str| HeaderValue::from_str(s).ok();
        assert_eq!(parse_range(None, 10), RangeReq::Full);
        assert_eq!(
            parse_range(h("bytes=0-3").as_ref(), 10),
            RangeReq::Part(0, 3)
        );
        assert_eq!(
            parse_range(h("bytes=5-").as_ref(), 10),
            RangeReq::Part(5, 9)
        );
        assert_eq!(
            parse_range(h("bytes=-4").as_ref(), 10),
            RangeReq::Part(6, 9)
        );
        assert_eq!(
            parse_range(h("bytes=8-100").as_ref(), 10),
            RangeReq::Part(8, 9)
        );
        assert_eq!(
            parse_range(h("bytes=10-").as_ref(), 10),
            RangeReq::Unsatisfiable
        );
        assert_eq!(parse_range(h("bytes=0-1,4-5").as_ref(), 10), RangeReq::Full);
        assert_eq!(
            parse_range(h("bytes=x-1").as_ref(), 10),
            RangeReq::Unsatisfiable
        );
        // Edge cases: suffix longer than the file, end before start, empty file, huge numbers.
        assert_eq!(
            parse_range(h("bytes=-100").as_ref(), 10),
            RangeReq::Part(0, 9)
        );
        assert_eq!(
            parse_range(h("bytes=5-3").as_ref(), 10),
            RangeReq::Unsatisfiable
        );
        assert_eq!(
            parse_range(h("bytes=-0").as_ref(), 10),
            RangeReq::Unsatisfiable
        );
        assert_eq!(
            parse_range(h("bytes=0-").as_ref(), 0),
            RangeReq::Unsatisfiable
        );
        assert_eq!(parse_range(None, 0), RangeReq::Full);
        assert_eq!(
            parse_range(h("bytes=0-18446744073709551615").as_ref(), 10),
            RangeReq::Part(0, 9)
        );
        assert_eq!(
            parse_range(h("bytes=18446744073709551615-").as_ref(), 10),
            RangeReq::Unsatisfiable
        );
        assert_eq!(
            parse_range(h("bytes=99999999999999999999-").as_ref(), 10),
            RangeReq::Unsatisfiable
        );
    }

    /// D7b: a download is named `<sha8>_<original name>`, cleaned; the UTF-8 name goes
    /// percent-encoded into `filename*`, the quoted ASCII fallback cannot add parameters.
    #[test]
    fn download_names_are_short_hash_and_cleaned_original_name() {
        let sha = "086e8c2d9fcc626ca73a11776b40c130e0d300fdf4f00cb8347b05c96fc41f0c";
        assert_eq!(
            download_file_name(sha, Some("tides.pdf")),
            "086e8c2d_tides.pdf"
        );
        assert_eq!(
            download_file_name(sha, Some("/private/var/x/Über: a?.pdf")),
            "086e8c2d_Über_ a_.pdf"
        );
        assert_eq!(download_file_name(sha, Some("C:\\dir\\..")), sha);
        assert_eq!(download_file_name(sha, None), sha);
        assert_eq!(download_file_name(sha, Some(" . ")), sha);
        assert_eq!(
            download_file_name(sha, Some("086e8c2d_tides.pdf")),
            "086e8c2d_tides.pdf"
        );
        assert_eq!(
            download_file_name(sha, Some(&"a".repeat(300))).len(),
            9 + 120
        );
        let v = attachment_disposition("086e8c2d_Ü\"; x=y.pdf").expect("header");
        assert_eq!(
            v,
            "attachment; filename=\"086e8c2d___; x=y.pdf\"; filename*=UTF-8''086e8c2d_%C3%9C%22%3B%20x%3Dy.pdf"
        );
    }

    /// A file name from the evidence stays one quoted value.
    #[test]
    fn evidence_file_name_cannot_add_disposition_parameters() {
        let mut r = Response::new(Body::empty());
        base_headers(&mut r, "text/plain", "a\"; filename*=UTF-8''x.html\\Ä.txt");
        assert_eq!(
            r.headers()[header::CONTENT_DISPOSITION],
            "inline; filename=\"a_; filename*=UTF-8''x.html__.txt\""
        );
    }

    /// Reader that counts what was read from it.
    struct Counting<'a>(&'a [u8], std::sync::Arc<std::sync::atomic::AtomicUsize>);

    impl std::io::Read for Counting<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = std::io::Read::read(&mut self.0, buf)?;
            self.1.fetch_add(n, std::sync::atomic::Ordering::SeqCst);
            Ok(n)
        }
    }

    /// The streamed body carries every byte; a client that goes away stops the reading after a
    /// few chunks instead of the whole file being read (bounded memory and work per download).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn blocking_stream_is_complete_and_stops_for_a_gone_client() {
        let data: std::sync::Arc<Vec<u8>> = std::sync::Arc::new(
            (0..(40 * tuning().chunk) as u32)
                .map(|i| (i % 251) as u8)
                .collect(),
        );
        let read = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (d, r) = (data.clone(), read.clone());
        let (meta, body) = blocking_stream(move |s| {
            if let Some(sink) = s.start(7u8) {
                sink.copy(&mut Counting(&d, r), d.len() as u64);
            }
            Ok(())
        })
        .await
        .expect("stream");
        assert_eq!(meta, 7);
        let got = axum::body::to_bytes(body, usize::MAX).await.expect("body");
        assert_eq!(&got[..], &data[..]);

        // Client gone right after the headers: at most the chunks in flight (+ one) are read.
        let read = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (d, r) = (data.clone(), read.clone());
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        let (_, body) = blocking_stream(move |s| {
            if let Some(sink) = s.start(()) {
                sink.copy(&mut Counting(&d, r), d.len() as u64);
            }
            let _ = done_tx.send(());
            Ok(())
        })
        .await
        .expect("stream");
        drop(body);
        tokio::time::timeout(std::time::Duration::from_secs(10), done_rx)
            .await
            .expect("reader stops")
            .expect("done");
        let n = read.load(std::sync::atomic::Ordering::SeqCst);
        assert!(n as u64 <= tuning().per_stream(), "{n} bytes read");

        // An error before the start is the response.
        let r = blocking_stream::<()>(|_| {
            Err(Box::new(StatusCode::RANGE_NOT_SATISFIABLE.into_response()))
        })
        .await;
        assert_eq!(
            r.err().map(|r| r.status()),
            Some(StatusCode::RANGE_NOT_SATISFIABLE)
        );
    }

    #[test]
    fn tuning_follows_the_machine() {
        let gib = 1u64 << 30;
        let big = Tuning::for_machine(Some(32 * gib), 32);
        assert_eq!(
            (big.chunk, big.in_flight, big.max_streams),
            (1 << 20, 4, 256)
        );
        let small = Tuning::for_machine(Some(gib / 2), 4);
        assert_eq!(
            (small.chunk, small.in_flight, small.max_streams),
            (256 << 10, 4, 32)
        );
        // Almost no memory: few streams, but never none.
        assert_eq!(Tuning::for_machine(Some(64 << 20), 2).max_streams, 8);
        // Many slow clients hold at most an eighth of the available memory in buffers.
        let t = Tuning::for_machine(Some(2 * gib), 64);
        assert!(t.max_streams as u64 * t.per_stream() <= 2 * gib / 8);
    }

    /// Hash while streaming: a match arrives complete; on a mismatch the last chunk is held back
    /// and the body ends with an error, so no client sees a complete response.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn streamed_check_never_completes_a_mismatch() {
        use sha2::{Digest, Sha256};
        let chunk = tuning().chunk;
        let data: std::sync::Arc<Vec<u8>> = std::sync::Arc::new(
            (0..(3 * chunk + 17) as u32)
                .map(|i| (i % 253) as u8)
                .collect(),
        );
        let good = flown6_catalog::hex(&Sha256::digest(&data[..]));
        for sha in [good.clone(), "0".repeat(64)] {
            let d = data.clone();
            let (result_tx, result_rx) = std::sync::mpsc::channel();
            let s = sha.clone();
            let (_, body) = blocking_stream(move |st| {
                let sink = st.start(());
                let paced = std::sync::atomic::AtomicBool::new(false);
                let r = stream_verified(sink.as_ref(), &mut &d[..], d.len() as u64, &s, &paced);
                let _ = result_tx.send(r);
                Ok(())
            })
            .await
            .expect("stream");
            let mut body = body.into_data_stream();
            let mut got = vec![];
            let mut failed = false;
            while let Some(c) = futures_util_next(&mut body).await {
                match c {
                    Ok(b) => got.extend_from_slice(&b),
                    Err(_) => failed = true,
                }
            }
            let r = result_rx.recv().expect("result");
            if sha == good {
                assert_eq!(r, Some(data.len() as u64));
                assert!(!failed);
                assert_eq!(got, data[..]);
            } else {
                assert_eq!(r, None);
                assert!(failed);
                assert!(got.len() < data.len(), "{} of {}", got.len(), data.len());
            }
        }
    }

    /// `StreamExt::next` without a futures-util dependency.
    async fn futures_util_next<S: futures_core::Stream + Unpin>(s: &mut S) -> Option<S::Item> {
        std::future::poll_fn(|cx| Pin::new(&mut *s).poll_next(cx)).await
    }

    /// Regression: a partial range without bytes (source shorter than stated) made `start + len - 1`
    /// underflow.
    #[test]
    fn empty_part_does_not_underflow() {
        let r = finish(
            Response::new(Body::empty()),
            StatusCode::PARTIAL_CONTENT,
            0,
            0,
            10,
            "text/html",
            "x",
        );
        assert_eq!(r.headers()[header::CONTENT_RANGE], "bytes 0-0/10");
        // Contents from the image never run in the viewer's origin.
        assert_eq!(r.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert!(
            r.headers()[header::CONTENT_SECURITY_POLICY]
                .to_str()
                .is_ok_and(|v| v.contains("sandbox") && v.contains("default-src 'none'"))
        );
    }
}
