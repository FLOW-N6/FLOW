//! Base maps of the viewer (ADR 0070).
//!
//! - Local detail map: a `.pmtiles` file, either `map.pmtiles` next to the case (portable case)
//!   or the file chosen in the settings (`<config>/map.json`). Tiles are served from
//!   `/api/map/local/{z}/{x}/{y}`; nothing leaves the machine.
//! - Online map (OpenStreetMap): only on explicit request of the user in the map. The server
//!   fetches the tiles itself (`/api/map/osm/{z}/{x}/{y}`) so the browser page keeps its
//!   `connect-src 'self'` and the tile server sees a proper User-Agent (OSM tile usage policy).
//!   `/api/map/online` checks reachability with the world tile 0/0/0, which says nothing about
//!   the case. The map asks for it only when the OpenStreetMap entry is chosen (G13), and the
//!   setting `neverOnline` (`<config>/map.json`) switches the online map off altogether: the
//!   entry is hidden, and the server neither probes nor fetches tiles.

use crate::api::{ApiError, ApiResult, AppRef};
use crate::pmtiles::{PmError, Reader};
use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::{Path as AxPath, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde::{Deserialize, Serialize};
use serde_json::{Value as J, json};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

/// File name of the map that travels with a portable case.
pub const CASE_MAP_FILE: &str = "map.pmtiles";
const OSM_URL: &str = "https://tile.openstreetmap.org";
const OSM_MAX_ZOOM: u8 = 19;
const ONLINE_TIMEOUT: Duration = Duration::from_secs(4);
const TILE_TIMEOUT: Duration = Duration::from_secs(15);
/// Tiles kept in memory (OSM asks clients to cache; ~20 KB each).
const OSM_CACHE: usize = 2000;

pub fn routes() -> Router<AppRef> {
    Router::new()
        .route("/api/map/status", get(status))
        .route("/api/map/config", axum::routing::post(set_config))
        .route("/api/map/online", get(online))
        .route("/api/map/local/{z}/{x}/{y}", get(local_tile))
        .route("/api/map/osm/{z}/{x}/{y}", get(osm_tile))
}

// ------------------------------------------------------------------ settings

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    /// Path of the `.pmtiles` file of the detail map.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pmtiles: Option<String>,
    /// Never contact the online map (G13): no reachability probe, no tiles, entry hidden.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub never_online: bool,
}

/// Whether the online map is switched off on this machine ([`Settings::never_online`]).
fn never_online(st: &AppRef) -> bool {
    read_settings(st.config_dir.as_deref()).never_online
}

pub fn read_settings(dir: Option<&Path>) -> Settings {
    dir.and_then(|d| std::fs::read(d.join("map.json")).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// The map file in use and where it comes from: next to the case first, then the settings.
pub fn local_map(st: &AppRef) -> Option<(PathBuf, &'static str)> {
    let dir = st.case_path.parent()?;
    let p = dir.join(CASE_MAP_FILE);
    if p.is_file() {
        return Some((p, "case"));
    }
    if let Some(f) = &st.fall {
        let p = f.dir.join(CASE_MAP_FILE);
        if p.is_file() {
            return Some((p, "case"));
        }
    }
    let s = read_settings(st.config_dir.as_deref());
    s.pmtiles
        .filter(|p| !p.trim().is_empty())
        .map(|p| (PathBuf::from(p), "settings"))
}

// ------------------------------------------------------------------ reader cache

type Key = (PathBuf, u64, Option<SystemTime>);
type Cached = Mutex<Option<(Key, Arc<Reader>)>>;

fn readers() -> &'static Cached {
    static R: OnceLock<Cached> = OnceLock::new();
    R.get_or_init(|| Mutex::new(None))
}

/// Open reader for `path`; reopened when the file changes (size or modification time).
pub fn reader(path: &Path) -> Result<Arc<Reader>, PmError> {
    let m = std::fs::metadata(path)?;
    let key: Key = (path.to_path_buf(), m.len(), m.modified().ok());
    let mut g = readers().lock().unwrap_or_else(|e| e.into_inner());
    if let Some((k, r)) = g.as_ref()
        && *k == key
    {
        return Ok(r.clone());
    }
    let r = Arc::new(Reader::open(path)?);
    *g = Some((key, r.clone()));
    Ok(r)
}

/// Protomaps basemap schema (layers `earth`, `water`, `roads` …), drawn with its own style.
fn schema_of(meta: &J) -> &'static str {
    let names: Vec<&str> = meta["vector_layers"]
        .as_array()
        .map(|a| a.iter().filter_map(|l| l["id"].as_str()).collect())
        .unwrap_or_default();
    if ["earth", "water", "roads"]
        .iter()
        .all(|n| names.contains(n))
    {
        "protomaps"
    } else if ["water", "transportation", "landcover"]
        .iter()
        .all(|n| names.contains(n))
    {
        "openmaptiles"
    } else {
        "other"
    }
}

fn describe_local(path: &Path, origin: &str) -> J {
    match reader(path) {
        Ok(r) => {
            let h = &r.header;
            let meta = r.metadata().unwrap_or(J::Null);
            let layers: Vec<J> = meta["vector_layers"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|l| l["id"].as_str().map(|s| json!(s)))
                        .collect()
                })
                .unwrap_or_default();
            json!({
                "path": path.to_string_lossy(),
                "name": path.file_name().map(|n| n.to_string_lossy().into_owned()),
                "origin": origin,
                "size": r.size,
                "kind": h.kind(),
                "format": h.format(),
                "minZoom": h.min_zoom,
                "maxZoom": h.max_zoom,
                "bounds": h.bounds(),
                "schema": if h.kind() == "vector" { schema_of(&meta) } else { "raster" },
                "vectorLayers": layers,
                "attribution": meta["attribution"].as_str(),
                // Tiles change with the file: part of the tile URL, so the browser does not
                // mix tiles of two files.
                "version": format!("{}-{}", r.size, h.data_length),
            })
        }
        Err(e) => json!({
            "path": path.to_string_lossy(),
            "name": path.file_name().map(|n| n.to_string_lossy().into_owned()),
            "origin": origin,
            "error": e.to_string(),
        }),
    }
}

// ------------------------------------------------------------------ routes

async fn status(
    State(st): State<AppRef>,
    crate::api::LocalPaths(here): crate::api::LocalPaths,
) -> ApiResult<Json<J>> {
    tokio::task::spawn_blocking(move || {
        let mut local = local_map(&st).map(|(p, o)| describe_local(&p, o));
        let mut s = read_settings(st.config_dir.as_deref());
        // Paths stay on this machine (ADR 0079); elsewhere the file name is enough.
        if !here {
            if let Some(J::Object(m)) = &mut local {
                let name = m["name"].clone();
                m.insert("path".into(), name);
            }
            s.pmtiles = s
                .pmtiles
                .map(|p| p.rsplit(['/', '\\']).next().unwrap_or_default().to_string());
        }
        Json(json!({
            "local": local,
            "configured": s.pmtiles,
            "persistent": st.config_dir.is_some(),
            "online": { "provider": "osm", "maxZoom": OSM_MAX_ZOOM },
            "neverOnline": s.never_online,
        }))
    })
    .await
    .map_err(internal)
}

/// A failure on the server's side (thread, writing the settings): 500, not 400.
fn internal(e: impl ToString) -> ApiError {
    ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetConfig {
    /// New path; empty or null = no detail map. Absent: unchanged.
    #[serde(default, deserialize_with = "present")]
    pmtiles: Option<Option<String>>,
    /// Switch the online map off or on again (G13). Absent: unchanged.
    #[serde(default)]
    never_online: Option<bool>,
}

/// A field that is present (also as `null`) becomes `Some`, an absent one stays `None`.
fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(d).map(Some)
}

async fn set_config(
    State(st): State<AppRef>,
    crate::api::LocalPaths(local): crate::api::LocalPaths,
    Json(b): Json<SetConfig>,
) -> ApiResult<Json<J>> {
    let set_path = b.pmtiles.is_some();
    let path = b
        .pmtiles
        .flatten()
        .map(|p| p.trim().trim_matches('"').to_string())
        .filter(|p| !p.is_empty());
    // A path names a file on this machine: not from someone at the browser access (ADR 0079).
    if !local && path.is_some() {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "A path on the server cannot be named from the browser".into(),
        ));
    }
    // Going online again is a decision of this machine, not of someone at the browser access.
    if !local && b.never_online == Some(false) {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "The online map can only be switched on at this computer".into(),
        ));
    }
    if path.as_ref().is_some_and(|p| p.len() > 4096) {
        return Err(ApiError::bad("Invalid setting"));
    }
    let st2 = st.clone();
    tokio::task::spawn_blocking(move || {
        let Some(dir) = st2.config_dir.clone() else {
            return Err(ApiError::bad("No configuration folder"));
        };
        if let Some(p) = &path {
            let pb = PathBuf::from(p);
            if !pb.is_file() {
                return Err(ApiError::bad("Map file not found"));
            }
            reader(&pb).map_err(|e| ApiError::bad(&e.to_string()))?;
        }
        let mut s = read_settings(Some(&dir));
        if set_path {
            s.pmtiles = path;
        }
        if let Some(n) = b.never_online {
            s.never_online = n;
        }
        // Writing the settings failing is the server's problem, not the request's (500).
        std::fs::create_dir_all(&dir).map_err(internal)?;
        let body = serde_json::to_vec_pretty(&s).unwrap_or_default();
        std::fs::write(dir.join("map.json"), body).map_err(internal)?;
        Ok(())
    })
    .await
    .map_err(internal)??;
    status(State(st), crate::api::LocalPaths(local)).await
}

fn parse_zxy(z: &str, x: &str, y: &str, max_zoom: u8) -> Option<(u8, u32, u32)> {
    let z: u8 = z.parse().ok()?;
    // `y` may carry an extension (`12.png`, `12.pbf`).
    let y = y.split('.').next()?;
    let (x, y): (u32, u32) = (x.parse().ok()?, y.parse().ok()?);
    if z > max_zoom || u64::from(x) >= (1u64 << z) || u64::from(y) >= (1u64 << z) {
        return None;
    }
    Some((z, x, y))
}

fn no_tile() -> Response {
    // 204: MapLibre draws an empty tile instead of reporting an error.
    StatusCode::NO_CONTENT.into_response()
}

fn tile_response(
    bytes: Vec<u8>,
    mime: &str,
    encoding: Option<&str>,
    cache: &'static str,
) -> Response {
    let mut r = Response::new(Body::from(bytes));
    let h = r.headers_mut();
    if let Ok(v) = HeaderValue::from_str(mime) {
        h.insert(header::CONTENT_TYPE, v);
    }
    if let Some(e) = encoding.and_then(|e| HeaderValue::from_str(e).ok()) {
        h.insert(header::CONTENT_ENCODING, e);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    r
}

async fn local_tile(
    State(st): State<AppRef>,
    AxPath((z, x, y)): AxPath<(String, String, String)>,
) -> Response {
    let Some((z, x, y)) = parse_zxy(&z, &x, &y, crate::pmtiles::MAX_ZOOM) else {
        return no_tile();
    };
    let res = tokio::task::spawn_blocking(move || {
        let (path, _) = local_map(&st).ok_or(PmError::NotPmtiles)?;
        let r = reader(&path)?;
        Ok::<_, PmError>(r.tile(z, x, y)?.map(|b| (b, r.header.clone())))
    })
    .await;
    match res {
        Ok(Ok(Some((b, h)))) => tile_response(
            b,
            h.mime(),
            h.tile_compression.content_encoding(),
            // The URL carries the file version (see `describe_local`).
            "private, max-age=86400",
        ),
        Ok(Ok(None)) => no_tile(),
        Ok(Err(e)) => (StatusCode::NOT_FOUND, e.to_string()).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

// ------------------------------------------------------------------ online (OpenStreetMap)

/// GET of a tile; `Ok(None)` for a 404, `Err` for no connection or another status.
/// The HTTP client lives in flown6-net (network code only there, ADR 0034); without the
/// `net` feature there is no online map.
#[cfg(feature = "net")]
async fn fetch(url: &str, timeout: Duration) -> Result<Option<(Vec<u8>, String)>, String> {
    // OSM tile usage policy: identify the application.
    let ua = format!(
        "flowN6-viewer/{} (+https://github.com/FLOW-N6/FLOW)",
        env!("CARGO_PKG_VERSION")
    );
    let (status, mime, b) = flown6_net::download::get_bytes(url, timeout, 4 * 1024 * 1024, &ua)
        .await
        .map_err(|e| e.to_string())?;
    if status == 404 {
        return Ok(None);
    }
    if status != 200 {
        return Err(format!("HTTP {status}"));
    }
    let mime = mime.unwrap_or_else(|| "image/png".to_string());
    // Only raster images: the tile is served from the viewer's origin, and an SVG (or anything
    // else) opened directly there could run script.
    let Some(mime) = raster_tile_mime(&mime) else {
        return Err(format!("unexpected content type {mime}"));
    };
    Ok(Some((b, mime.to_string())))
}

/// Content type of an online tile, normalised, if it is a raster image type (parameters such
/// as `; charset` are dropped).
#[cfg_attr(not(feature = "net"), allow(dead_code))]
fn raster_tile_mime(mime: &str) -> Option<&'static str> {
    match mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "image/png" => Some("image/png"),
        "image/jpeg" | "image/jpg" => Some("image/jpeg"),
        "image/webp" => Some("image/webp"),
        _ => None,
    }
}

#[cfg(not(feature = "net"))]
async fn fetch(_url: &str, _timeout: Duration) -> Result<Option<(Vec<u8>, String)>, String> {
    Err("online map not available in this build".to_string())
}

type Zxy = (u8, u32, u32);

struct TileCache {
    map: HashMap<Zxy, (Arc<Vec<u8>>, String)>,
    order: VecDeque<Zxy>,
}

fn cache() -> &'static Mutex<TileCache> {
    static C: OnceLock<Mutex<TileCache>> = OnceLock::new();
    C.get_or_init(|| {
        Mutex::new(TileCache {
            map: HashMap::new(),
            order: VecDeque::new(),
        })
    })
}

/// Tile downloads from OpenStreetMap at the same time, for all users of this server together:
/// the tile usage policy allows at most two. Further requests wait (and find the tile in the
/// cache if another user just fetched it).
fn osm_slots() -> &'static tokio::sync::Semaphore {
    static S: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    &S
}

async fn osm_tile(
    State(st): State<AppRef>,
    AxPath((z, x, y)): AxPath<(String, String, String)>,
) -> Response {
    let Some(k) = parse_zxy(&z, &x, &y, OSM_MAX_ZOOM) else {
        return no_tile();
    };
    if never_online(&st) {
        return (StatusCode::FORBIDDEN, "The online map is switched off").into_response();
    }
    let cached = || {
        cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map
            .get(&k)
            .cloned()
    };
    if let Some((b, mime)) = cached() {
        return tile_response((*b).clone(), &mime, None, "private, max-age=86400");
    }
    let Ok(_slot) = osm_slots().acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    if let Some((b, mime)) = cached() {
        return tile_response((*b).clone(), &mime, None, "private, max-age=86400");
    }
    let url = format!("{OSM_URL}/{}/{}/{}.png", k.0, k.1, k.2);
    match fetch(&url, TILE_TIMEOUT).await {
        Ok(Some((b, mime))) => {
            let mut c = cache().lock().unwrap_or_else(|e| e.into_inner());
            // Two requests for the same tile may both have fetched it: keep one entry in
            // `order`, otherwise eviction removes a tile whose newer copy is still listed.
            if c.map
                .insert(k, (Arc::new(b.clone()), mime.clone()))
                .is_none()
            {
                c.order.push_back(k);
                if c.map.len() > OSM_CACHE
                    && let Some(old) = c.order.pop_front()
                {
                    c.map.remove(&old);
                }
            }
            drop(c);
            tile_response(b, &mime, None, "private, max-age=86400")
        }
        Ok(None) => no_tile(),
        Err(e) => (StatusCode::BAD_GATEWAY, e).into_response(),
    }
}

/// Reachability of the online map; the result is kept for 30 s. Switched off (`neverOnline`):
/// no request leaves the machine.
async fn online(State(st): State<AppRef>) -> Json<J> {
    if never_online(&st) {
        return Json(json!({ "osm": false, "error": "switched off", "neverOnline": true }));
    }
    type Probe = Mutex<Option<(Instant, bool, Option<String>)>>;
    static LAST: OnceLock<Probe> = OnceLock::new();
    let last = LAST.get_or_init(|| Mutex::new(None));
    if let Some((at, ok, err)) = last.lock().unwrap_or_else(|e| e.into_inner()).clone()
        && at.elapsed() < Duration::from_secs(30)
    {
        return Json(json!({ "osm": ok, "error": err }));
    }
    let url = format!("{OSM_URL}/0/0/0.png");
    let r = fetch(&url, ONLINE_TIMEOUT).await;
    let (ok, err) = match r {
        Ok(Some(_)) => (true, None),
        Ok(None) => (false, Some("HTTP 404".to_string())),
        Err(e) => (false, Some(e)),
    };
    *last.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), ok, err.clone()));
    Json(json!({ "osm": ok, "error": err }))
}

// ------------------------------------------------------------------ portable case

/// Areas with locations of the case files: cells of 0.1° (about 10 km) that contain points,
/// with a small margin; the most frequent first, at most `limit`. Points at 0/0 and outside the
/// map projection are left out.
pub fn case_areas(cases: &[PathBuf], limit: usize) -> Vec<[f64; 4]> {
    let mut cells: HashMap<(i64, i64), i64> = HashMap::new();
    for c in cases {
        let Ok(conn) = flown6_case::open_read_only(c) else {
            continue;
        };
        let Ok(mut stmt) = conn.prepare(
            "SELECT CAST((lat + 90) * 10 AS INTEGER), CAST((lon + 180) * 10 AS INTEGER), count(*) \
             FROM locations WHERE lat BETWEEN -85 AND 85 AND lon BETWEEN -180 AND 180 \
             AND NOT (lat = 0 AND lon = 0) GROUP BY 1, 2",
        ) else {
            continue;
        };
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        });
        if let Ok(rows) = rows {
            for (a, b, n) in rows.flatten() {
                *cells.entry((a, b)).or_default() += n;
            }
        }
    }
    let mut v: Vec<((i64, i64), i64)> = cells.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    v.truncate(limit);
    const MARGIN: f64 = 0.05;
    v.into_iter()
        .map(|((a, b), _)| {
            let s = a as f64 / 10.0 - 90.0;
            let w = b as f64 / 10.0 - 180.0;
            [w - MARGIN, s - MARGIN, w + 0.1 + MARGIN, s + 0.1 + MARGIN]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zxy() {
        assert_eq!(parse_zxy("3", "7", "5.png", 19), Some((3, 7, 5)));
        assert_eq!(parse_zxy("3", "8", "5", 19), None);
        assert_eq!(parse_zxy("20", "0", "0", 19), None);
        assert_eq!(parse_zxy("a", "0", "0", 19), None);
    }

    #[test]
    fn online_tiles_only_raster() {
        assert_eq!(raster_tile_mime("image/png"), Some("image/png"));
        assert_eq!(raster_tile_mime("Image/JPEG; q=1"), Some("image/jpeg"));
        assert_eq!(raster_tile_mime("image/webp"), Some("image/webp"));
        assert_eq!(raster_tile_mime("image/svg+xml"), None);
        assert_eq!(raster_tile_mime("text/html"), None);
        assert_eq!(raster_tile_mime("image/png, text/html"), None);
    }

    #[test]
    fn schemas() {
        let p =
            json!({"vector_layers":[{"id":"earth"},{"id":"water"},{"id":"roads"},{"id":"places"}]});
        assert_eq!(schema_of(&p), "protomaps");
        let o =
            json!({"vector_layers":[{"id":"water"},{"id":"transportation"},{"id":"landcover"}]});
        assert_eq!(schema_of(&o), "openmaptiles");
        assert_eq!(schema_of(&J::Null), "other");
    }
}
