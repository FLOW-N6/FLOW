//! Similarity index in the viewer (ADR 0019): stacks of nearly identical images, copy list and – for
//! case files before schema 7 – recomputing the PDQ hashes into the sidecar.
//!
//! The index is built in the background on opening (from `perceptual` in the case file and
//! `notes.perceptual`) and rebuilt after a recomputation.

use crate::api::{ApiError, ApiResult, AppRef, cell, text_lossy, with_conn};
use crate::state::AppState;
use axum::Json;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use flown6_case::similarity::{Level, Similarity};
use serde_json::{Value as J, json};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

/// Largest file read for recomputation.
const MAX_BYTES: u64 = 64 << 20;
/// Maximum number of locations or similar images in the copy list.
const MAX_LOCATIONS: i64 = 500;
const MAX_SIMILAR: usize = 60;

#[derive(Default)]
pub struct SimState {
    pub index: RwLock<Option<Arc<Similarity>>>,
    /// Index is being built.
    pub building: AtomicBool,
    /// Recomputation running; progress: images processed out of `total`.
    pub computing: AtomicBool,
    pub done: AtomicU64,
    pub total: AtomicU64,
    /// Someone asked for the index: the build no longer waits for a quiet moment.
    pub wanted: AtomicBool,
}

pub fn routes() -> Router<AppRef> {
    Router::new()
        .route("/api/similarity", get(status))
        .route("/api/similarity/compute", post(compute))
        .route("/api/media/{sha256}/copies", get(copies))
        .route("/api/stacks", get(stacks))
}

/// Maximum number of stack keys per request and images per stack.
const MAX_STACK_KEYS: usize = 500;
const MAX_STACK_MEMBERS: usize = 5000;

/// Size of the gallery stacks over the whole selection, not just over the loaded rows: per
/// key (`keys`, SHA-256) the number of records under the request's filters whose media item
/// belongs to the stack. `mode=identical` = the same file; `strict`/`normal` = stack of the
/// similarity index (without index: the same file).
pub fn stack_counts_json(
    c: &rusqlite::Connection,
    st: &AppState,
    p: &crate::query::Params,
) -> ApiResult<J> {
    let level = match p.get("mode").map(String::as_str) {
        Some("strict") => Some(Level::Strict),
        Some("normal") => Some(Level::Normal),
        _ => None,
    };
    let keys: Vec<String> = p
        .get("keys")
        .map(|k| {
            k.split(',')
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .take(MAX_STACK_KEYS)
                .collect()
        })
        .unwrap_or_default();
    let sim = level.and_then(|_| st.similarity());
    crate::api::time_filter_ok(st, p)?;
    let mut member: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    // Several keys of the same stack: counted once under the first of them.
    let mut stacks: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut counted: std::collections::HashMap<&str, String> = std::collections::HashMap::new();
    for k in &keys {
        let stack = match (&sim, level) {
            (Some(s), Some(l)) => s.stack(k, l).map(|(id, _)| id.to_string()),
            _ => None,
        };
        let first = stacks
            .entry(stack.unwrap_or_else(|| k.clone()))
            .or_insert_with(|| k.clone())
            .clone();
        let known = first != *k;
        counted.insert(k, first);
        if known {
            continue;
        }
        let ms = match (&sim, level) {
            (Some(s), Some(l)) => s.members(k, l),
            _ => vec![],
        };
        if ms.is_empty() {
            member.entry(k.clone()).or_insert_with(|| k.clone());
        }
        for m in ms.into_iter().take(MAX_STACK_MEMBERS) {
            member.entry(m.to_string()).or_insert_with(|| k.clone());
        }
    }
    let mut q = p.clone();
    q.remove("keys");
    q.remove("mode");
    let w = crate::query::artifact_where(&q, &st.catalog, crate::query::ALL);
    let from = if crate::query::refs(&w.sql(), "s") {
        crate::api::FROM
    } else {
        "artifacts a"
    };
    let shas: Vec<&String> = member.keys().collect();
    let mut sets: std::collections::HashMap<&str, std::collections::HashSet<i64>> =
        std::collections::HashMap::new();
    for chunk in shas.chunks(400) {
        let sql = format!(
            "SELECT DISTINCT am.media_sha256, a.id FROM {from} JOIN artifact_media am ON am.artifact_id = a.id \
             WHERE {} AND am.media_sha256 IN ({})",
            w.sql(),
            crate::query::placeholders(chunk.len())
        );
        let mut values = w.values.clone();
        values.extend(
            chunk
                .iter()
                .map(|s| rusqlite::types::Value::Text((*s).clone())),
        );
        let mut stmt = c.prepare(&sql)?;
        let mut rows = stmt.query(rusqlite::params_from_iter(values.iter()))?;
        while let Some(r) = rows.next()? {
            let sha: String = r.get(0)?;
            if let Some(k) = member.get(&sha) {
                sets.entry(k.as_str()).or_default().insert(r.get(1)?);
            }
        }
    }
    let counts: serde_json::Map<String, J> = keys
        .iter()
        .map(|k| {
            (
                k.clone(),
                json!(
                    counted
                        .get(k.as_str())
                        .and_then(|f| sets.get(f.as_str()))
                        .map_or(0, |s| s.len())
                ),
            )
        })
        .collect();
    Ok(json!({ "counts": counts }))
}

async fn stacks(
    State(st): State<AppRef>,
    axum::extract::Query(p): axum::extract::Query<crate::query::Params>,
) -> ApiResult<Json<J>> {
    let s2 = st.clone();
    with_conn(&st, move |c| Ok(Json(stack_counts_json(c, &s2, &p)?))).await
}

impl AppState {
    /// The index; asking for it lets a build waiting for a quiet moment start.
    pub fn similarity(&self) -> Option<Arc<Similarity>> {
        self.sim.wanted.store(true, Ordering::Relaxed);
        self.similarity_if_ready()
    }

    /// The index if built, without asking for it (decoration of list rows).
    pub fn similarity_if_ready(&self) -> Option<Arc<Similarity>> {
        self.sim
            .index
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Builds the index (anew) in the background.
    pub fn start_similarity(self: &Arc<Self>) {
        if self.sim.building.swap(true, Ordering::SeqCst) {
            return;
        }
        let weak = Arc::downgrade(self);
        let spawned = std::thread::Builder::new()
            .name("similarity".into())
            .spawn(move || {
                // Reads the whole perceptual table: only once the first requests are through.
                crate::activity::wait_quiet(std::time::Duration::from_secs(5), &|| {
                    weak.upgrade()
                        .is_none_or(|st| st.stopped() || st.sim.wanted.load(Ordering::Relaxed))
                });
                let Some(st) = weak.upgrade() else { return };
                // Shortly after opening the sidecar may still be locked (binding to the hash):
                // try up to three times.
                let mut loaded = Err(String::new());
                for attempt in 0..3 {
                    if st.stopped() {
                        break;
                    }
                    loaded =
                        st.pool.connect().map_err(|e| e.to_string()).and_then(|c| {
                            flown6_case::similarity::load(&c).map_err(|e| e.to_string())
                        });
                    if loaded.is_ok() {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(200 * (attempt + 1)));
                }
                let built = match loaded {
                    Ok(v) if !v.is_empty() => Some(Arc::new(Similarity::build(v))),
                    Ok(_) => None,
                    Err(e) => {
                        if !st.stopped() {
                            flown6_log::report_any!(e);
                            flown6_log::warn!(crate::diag::codes::SIMILARITY_FAILED);
                        }
                        None
                    }
                };
                *st.sim.index.write().unwrap_or_else(|e| e.into_inner()) = built;
                st.sim.building.store(false, Ordering::SeqCst);
                st.bump();
            });
        // Not started: release the flag, otherwise the status stays "running" for good.
        if spawned.is_err() {
            self.sim.building.store(false, Ordering::SeqCst);
        }
    }
}

/// Stacks of a media item for the gallery: `{strict: {key, size}, normal: {key, size}}` or `null`.
pub fn stack_json(sim: Option<&Similarity>, sha: &str) -> J {
    let Some(s) = sim else { return J::Null };
    let one = |l| {
        s.stack(sha, l)
            .map(|(k, n)| json!({ "key": k, "size": n }))
            .unwrap_or(J::Null)
    };
    let (a, b) = (one(Level::Strict), one(Level::Normal));
    if a.is_null() && b.is_null() {
        J::Null
    } else {
        json!({ "strict": a, "normal": b })
    }
}

fn status_json(c: &rusqlite::Connection, st: &AppState) -> ApiResult<J> {
    let images: i64 = c.query_row(
        "SELECT count(*) FROM media WHERE mime LIKE 'image/%'",
        [],
        |r| r.get(0),
    )?;
    // Flags before the index: a build that ends in between has already stored its index, so
    // "not running" never goes with the stale index from before.
    let computing = st.sim.computing.load(Ordering::SeqCst);
    let running = computing || st.sim.building.load(Ordering::SeqCst);
    let sim = st.similarity();
    let indexed = sim.as_ref().map_or(0, |s| s.len());
    // Indexed, but too uniform for PDQ: PDQ lists and similar images do not compare them.
    let too_uniform = sim.as_ref().map_or(0, |s| s.uniform_count());
    let in_case = flown6_case::schema_version(c).unwrap_or(0) >= flown6_case::PERCEPTUAL_SCHEMA;
    let failed: i64 = c
        .query_row("SELECT count(*) FROM notes.perceptual_failed", [], |r| {
            r.get(0)
        })
        .unwrap_or(0);
    // The viewer does not recompute HEIC/HEIF (external decoder); they do not count as open.
    let unsupported: i64 = if in_case {
        0
    } else {
        c.query_row(
            "SELECT count(*) FROM media WHERE mime IN ('image/heic', 'image/heif')",
            [],
            |r| r.get(0),
        )?
    };
    let state = if running {
        "running"
    } else if indexed == 0 {
        "missing"
    } else if !in_case && (indexed as i64 + failed + unsupported) < images {
        "partial"
    } else {
        "current"
    };
    Ok(json!({
        "state": state,
        "images": images,
        "indexed": indexed,
        "tooUniform": too_uniform,
        "failed": failed,
        "unsupported": unsupported,
        "inCaseFile": in_case,
        "canCompute": !in_case && (st.image.is_some() || st.has_store()),
        "progress": computing.then(|| json!({
            "done": st.sim.done.load(Ordering::SeqCst),
            "total": st.sim.total.load(Ordering::SeqCst),
        })),
    }))
}

async fn status(State(st): State<AppRef>) -> ApiResult<Json<J>> {
    let s2 = st.clone();
    with_conn(&st, move |c| Ok(Json(status_json(c, &s2)?))).await
}

/// Content of a media item: media store, otherwise image (own file or carved range).
pub(crate) fn media_bytes(st: &AppState, c: &rusqlite::Connection, sha: &str) -> Option<Vec<u8>> {
    if let Some(d) = st.media_file(sha).and_then(|l| l.read(MAX_BYTES)) {
        return Some(d);
    }
    let image = st.image.as_deref()?;
    let loc = crate::hooks::media_location(c, sha)?;
    crate::hooks::media_from_image(Some(image), &loc, sha, MAX_BYTES)
}

/// Recomputes the missing PDQ hashes of a case file before schema 7 into the sidecar.
async fn compute(State(st): State<AppRef>) -> ApiResult<StatusCode> {
    if st.sim.computing.swap(true, Ordering::SeqCst) {
        return Ok(StatusCode::ACCEPTED);
    }
    let s2 = st.clone();
    let spawned = std::thread::Builder::new()
        .name("similarity-compute".into())
        .spawn(move || {
            let st = s2;
            let run = || -> Result<(), String> {
                let c = st.pool.connect().map_err(|e| e.to_string())?;
                let mut todo: Vec<String> = c
                    .prepare(
                        "SELECT m.sha256 FROM media m WHERE m.mime LIKE 'image/%' AND m.mime NOT IN ('image/heic', 'image/heif') \
                         AND m.sha256 NOT IN (SELECT sha256 FROM notes.perceptual) \
                         AND m.sha256 NOT IN (SELECT sha256 FROM notes.perceptual_failed) ORDER BY m.sha256",
                    )
                    .and_then(|mut s| {
                        s.query_map([], |r| r.get::<_, String>(0))?
                            .collect::<rusqlite::Result<Vec<_>>>()
                    })
                    .map_err(|e| e.to_string())?;
                if let Some(sim) = st.similarity() {
                    todo.retain(|s| !sim.contains(s));
                }
                st.sim.total.store(todo.len() as u64, Ordering::SeqCst);
                st.sim.done.store(0, Ordering::SeqCst);
                for chunk in todo.chunks(200) {
                    if st.stopped() {
                        break;
                    }
                    let rows: Vec<(String, Option<flown6_case::pdq::Perceptual>)> = chunk
                        .iter()
                        .map(|sha| {
                            let p = media_bytes(&st, &c, sha)
                                .filter(|d| flown6_catalog::sha256_hex(d) == *sha)
                                .and_then(|d| flown6_case::thumb::make_preview(&d))
                                .and_then(|p| p.perceptual);
                            (sha.clone(), p)
                        })
                        .collect();
                    {
                        let g = st.notes.lock().unwrap_or_else(|e| e.into_inner());
                        g.put_perceptual(&rows).map_err(|e| e.to_string())?;
                    }
                    st.sim.done.fetch_add(chunk.len() as u64, Ordering::SeqCst);
                }
                Ok(())
            };
            if let Err(e) = run() {
                flown6_log::report_any!(e);
                flown6_log::warn!(crate::diag::codes::SIMILARITY_FAILED);
            }
            // The rebuild is marked as running before the recomputation ends: no moment in
            // between in which the status reports neither.
            st.start_similarity();
            st.sim.computing.store(false, Ordering::SeqCst);
        });
    if let Err(e) = spawned {
        st.sim.computing.store(false, Ordering::SeqCst);
        return Err(ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()));
    }
    Ok(StatusCode::ACCEPTED)
}

/// Copy list of a media item: locations of the same file (same SHA-256) and nearly identical or
/// similar images from the similarity index.
async fn copies(State(st): State<AppRef>, Path(sha): Path<String>) -> ApiResult<Json<J>> {
    if !crate::media::valid_sha(&sha) {
        return Err(ApiError::bad("Invalid SHA-256"));
    }
    let s2 = st.clone();
    with_conn(&st, move |c| {
        let locations = locations(c, &s2, &sha)?;
        let sim = s2.similarity();
        let mut near = vec![];
        let mut similar = vec![];
        if let Some(sim) = sim.as_ref() {
            for n in sim.neighbors(&sha, MAX_SIMILAR * 4) {
                let count: i64 = c.query_row(
                    "SELECT count(*) FROM artifact_media WHERE media_sha256 = ?1",
                    [&n.sha256],
                    |r| r.get(0),
                )?;
                // Plus MD5: a hash set with MD5 entries blocks here too (like `/media`).
                let (has_thumb, md5): (bool, Option<String>) = c
                    .query_row(
                        "SELECT thumb IS NOT NULL, NULLIF(md5, '') FROM media WHERE sha256 = ?1",
                        [&n.sha256],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .unwrap_or((false, None));
                let v = json!({
                    "sha256": n.sha256,
                    "distance": n.distance,
                    "colorDistance": n.color_distance,
                    "level": if n.strict { "strict" } else if n.normal { "normal" } else { "similar" },
                    "locations": count,
                    "hasThumb": has_thumb,
                    "blocked": s2.blocked(&n.sha256, md5.as_deref()),
                });
                if n.strict || n.normal {
                    near.push(v);
                } else if similar.len() < MAX_SIMILAR {
                    similar.push(v);
                }
            }
        }
        Ok(Json(json!({
            "sha256": sha,
            "locations": locations.0,
            "locationsTotal": locations.1,
            "nearlySame": near,
            "similar": similar,
            "indexed": sim.as_ref().is_some_and(|s| s.contains(&sha)),
            "tooUniform": sim.as_ref().is_some_and(|s| s.too_uniform(&sha)),
            "index": sim.as_ref().map_or(0, |s| s.len()),
        })))
    })
    .await
}

/// Locations: records that link the media item (field, source path, time, deleted).
fn locations(c: &rusqlite::Connection, st: &AppState, sha: &str) -> ApiResult<(Vec<J>, i64)> {
    let total: i64 = c.query_row(
        "SELECT count(*) FROM artifact_media WHERE media_sha256 = ?1",
        [sha],
        |r| r.get(0),
    )?;
    let mut stmt = c.prepare(
        "SELECT a.id, a.description_id, am.field, s.path, a.ts / 1000000, a.source_ref, a.record_key, a.source_file_id FROM artifact_media am \
         JOIN artifacts a ON a.id = am.artifact_id JOIN source_files s ON s.id = a.source_file_id \
         WHERE am.media_sha256 = ?1 ORDER BY s.path, a.id LIMIT ?2",
    )?;
    let mut rows: Vec<J> = stmt
        .query_map(rusqlite::params![sha, MAX_LOCATIONS], |r| {
            // Lossy: one damaged row must not fail the whole list.
            let did = text_lossy(r, 1).unwrap_or_default();
            let sref = text_lossy(r, 5).unwrap_or_default();
            Ok(json!({
                "id": cell(r, 0),
                "descriptionId": did,
                "title": st.catalog.get(&did).map(|d| d.title().to_string()),
                "field": cell(r, 2),
                "path": cell(r, 3),
                "ts": cell(r, 4),
                "deleted": flown6_case::is_deleted(&sref),
                "recordKey": text_lossy(r, 6),
                "sourceFileId": cell(r, 7),
            }))
        })?
        .collect::<rusqlite::Result<_>>()?;
    crate::api::fill_local_times(c, st, &mut rows)?;
    Ok((rows, total))
}
