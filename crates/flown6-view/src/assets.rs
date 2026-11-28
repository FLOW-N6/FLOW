//! Embedded frontend (`web/dist`, rust-embed): one binary, no files next to it.

use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "../../web/dist"]
pub struct Assets;

/// Content security policy of the UI: own origin only, no external requests (rule 2/§7).
/// `worker-src blob:`: the map renderer (MapLibre, ADR 0070) starts its worker from a blob of
/// its own bundled code; online map tiles come through the server (`/api/map/osm`), not directly.
pub const CSP: &str = "default-src 'self'; script-src 'self'; worker-src 'self' blob:; style-src 'self' 'unsafe-inline'; img-src 'self' blob: data:; \
media-src 'self' blob:; font-src 'self' data:; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'";

pub fn mime_for(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "wasm" => "application/wasm",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

pub fn get(path: &str) -> Option<Vec<u8>> {
    Assets::get(path).map(|f| f.data.into_owned())
}

/// Text assets worth compressing (the script bundle is several MB, the stylesheet ~0.4 MB).
fn compressible(name: &str) -> bool {
    matches!(
        name.rsplit('.').next().unwrap_or(""),
        "js" | "mjs" | "css" | "json" | "svg" | "html" | "txt" | "wasm"
    )
}

type GzCache = std::sync::Mutex<std::collections::HashMap<String, std::sync::Arc<Vec<u8>>>>;

fn gz_cache() -> &'static GzCache {
    static CACHE: std::sync::OnceLock<GzCache> = std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

fn cached_gzip(name: &str) -> Option<std::sync::Arc<Vec<u8>>> {
    gz_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(name)
        .cloned()
}

/// Gzip of an embedded asset, computed once per process (the files never change while it runs).
fn gzipped(name: &str, data: &[u8]) -> Option<std::sync::Arc<Vec<u8>>> {
    use std::io::Write;
    use std::sync::Arc;
    if let Some(v) = cached_gzip(name) {
        return Some(v);
    }
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::new(6));
    enc.write_all(data).ok()?;
    let out = Arc::new(enc.finish().ok()?);
    gz_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(name.to_string(), out.clone());
    Some(out)
}

/// Compresses the large assets in the background, so the first page load does not wait for it.
pub fn prewarm() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("asset-gzip".into())
            .spawn(|| {
                for name in Assets::iter() {
                    if compressible(&name)
                        && let Some(f) = Assets::get(&name)
                        && f.data.len() >= 1024
                    {
                        gzipped(&name, &f.data);
                    }
                }
            });
    });
}

fn accepts_gzip(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|e| {
            let mut parts = e.split(';');
            let coding = parts.next().unwrap_or("").trim();
            let q0 = parts.any(|p| {
                p.trim()
                    .strip_prefix("q=")
                    .and_then(|q| q.trim().parse::<f32>().ok())
                    == Some(0.0)
            });
            coding.eq_ignore_ascii_case("gzip") && !q0
        })
}

/// Fallback handler: the embedded UI, gzip-compressed where the browser accepts it (several MB of
/// script otherwise go uncompressed over the network in server mode, ADR 0079).
pub async fn static_asset(uri: Uri, headers: HeaderMap) -> Response {
    static_asset_for(&uri, &headers)
}

pub fn static_asset_for(uri: &Uri, req_headers: &HeaderMap) -> Response {
    let path = uri.path().trim_start_matches('/');
    if path.starts_with("api/") || path.starts_with("media/") {
        return crate::api::ApiError(StatusCode::NOT_FOUND, "Unknown endpoint".into())
            .into_response();
    }
    let (data, name) = match Assets::get(path) {
        Some(f) if !path.is_empty() => (f.data.into_owned(), path.to_string()),
        _ => match Assets::get("index.html") {
            Some(f) => (f.data.into_owned(), "index.html".to_string()),
            None => {
                return (
                    StatusCode::NOT_FOUND,
                    "The user interface is missing from this build",
                )
                    .into_response();
            }
        },
    };
    let cache = if name.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    // Only what the background pass (`prewarm`) already compressed: the first page load right
    // after the start never waits for the compression (on loopback it would gain nothing).
    let gz = (compressible(&name) && data.len() >= 1024 && accepts_gzip(req_headers))
        .then(|| cached_gzip(&name))
        .flatten();
    let mut resp = match &gz {
        Some(z) => z.as_ref().clone().into_response(),
        None => data.into_response(),
    };
    let h = resp.headers_mut();
    if gz.is_some() {
        h.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    }
    h.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(mime_for(&name)),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    resp
}

/// Response compression for browser access across the network (server mode, ADR 0079; used by
/// `net::browser::router` only — on 127.0.0.1 it would cost CPU without saving any time;
/// docs/performance.md, "Compression").
///
/// Compressed: JSON and text answers (meta, lists, tree, timeline, CSV export …) and the UI's
/// text files (HTML, JS, CSS, SVG, WASM). They shrink 5–15× – the difference between seconds and
/// a fraction over a WAN or a busy LAN, while on 127.0.0.1 the cost is a few milliseconds of CPU.
///
/// Never compressed (the predicate below): anything with `Accept-Ranges` (file contents and media
/// – they stay streamed with exact `Content-Length` and range support), ranges themselves and
/// answers already encoded (tower-http skips `Content-Range`/`Content-Encoding` itself),
/// already-compressed types (images, video, audio, fonts, ZIP, PMTiles, PDF – not in the list),
/// and tiny answers where the headers outweigh the gain. Streamed bodies (CSV export) are
/// compressed on the fly in bounded memory, never buffered whole.
///
/// Level [`COMPRESSION_LEVEL`] (3) for brotli and gzip alike: measured on a 3.5 MB meta answer
/// (docs/performance.md), brotli 3 shrinks it 7.3× at about half the CPU of gzip 1 (5.2×); level 4
/// costs twice as much for 10 % fewer bytes, brotli's default (11) a thousand times as much.
pub fn compression() -> tower_http::compression::CompressionLayer<CompressWhen> {
    tower_http::compression::CompressionLayer::new()
        .no_deflate()
        .no_zstd()
        .quality(tower_http::CompressionLevel::Precise(COMPRESSION_LEVEL))
        .compress_when(compressible_response as CompressWhen)
}

/// See [`compression`].
pub const COMPRESSION_LEVEL: i32 = 3;

/// Predicate of [`compression`].
pub type CompressWhen =
    fn(StatusCode, axum::http::Version, &axum::http::HeaderMap, &axum::http::Extensions) -> bool;

/// Smallest body worth compressing (bytes); bodies of unknown length (streams) always are.
const MIN_COMPRESS: u64 = 1024;

fn compressible_response(
    status: StatusCode,
    _: axum::http::Version,
    h: &axum::http::HeaderMap,
    _: &axum::http::Extensions,
) -> bool {
    if status == StatusCode::PARTIAL_CONTENT || h.contains_key(header::ACCEPT_RANGES) {
        return false;
    }
    if h.get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse::<u64>().ok())
        .is_some_and(|n| n < MIN_COMPRESS)
    {
        return false;
    }
    let ct = h
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let mime = ct.split(';').next().unwrap_or("").trim();
    mime.starts_with("text/")
        || matches!(
            mime,
            "application/json"
                | "application/javascript"
                | "application/xml"
                | "application/geo+json"
                | "application/x-ndjson"
                | "application/wasm"
                | "image/svg+xml"
        )
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod gzip_tests {
    use super::*;

    fn h(v: &str) -> HeaderMap {
        let mut m = HeaderMap::new();
        m.insert(header::ACCEPT_ENCODING, HeaderValue::from_str(v).unwrap());
        m
    }

    #[test]
    fn accept_encoding_is_parsed() {
        assert!(accepts_gzip(&h("gzip, deflate, br")));
        assert!(accepts_gzip(&h("br;q=1.0, GZIP;q=0.5")));
        assert!(!accepts_gzip(&h("gzip;q=0, br")));
        assert!(!accepts_gzip(&h("identity")));
        assert!(!accepts_gzip(&HeaderMap::new()));
    }

    #[test]
    fn gzip_round_trips() {
        use std::io::Read;
        let data = b"hello hello hello hello hello".repeat(100);
        let z = gzipped("test-asset.js", &data).unwrap();
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(z.as_slice())
            .read_to_end(&mut out)
            .unwrap();
        assert_eq!(out, data);
        assert!(cached_gzip("test-asset.js").is_some());
    }
}
