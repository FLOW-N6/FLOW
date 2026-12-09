//! FLOW: dashboard for admin and lab workstations (ADR 0014).
//!
//! Shows the programs next to it, the cases from `recent.json` with key figures from the case file and the
//! sidecar, and the status files of the runs ([`crate::runs`]). It starts the other programs only
//! as their own processes ([`crate::programs`]); run, viewer and agent are not included.
//!
//! Forensic rule: case file and sidecar are never written. Both are opened via an SQLite URI with
//! `mode=ro`, the case file additionally with `immutable=1` if no `-wal`/`-journal` lies
//! next to it (after the run it is only replaced by renaming, never modified). This way
//! no file is created next to the case either. "Remove from list" only changes `recent.json`.

use crate::api::{ApiError, ApiResult};
use crate::launcher::{HubRef, blocking, config_dir, user_path};
use crate::programs::{self, Program};
use crate::runs;
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{Value as J, json};
use std::collections::HashMap;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

/// At most this many entries per page.
const MAX_LIMIT: usize = 500;

pub fn routes(r: axum::Router<HubRef>) -> axum::Router<HubRef> {
    r.route("/api/launcher/programs", get(programs_info))
        .route("/api/launcher/cases", get(cases).post(add_case))
        .route("/api/launcher/cases/remove", post(remove_case))
        .route("/api/launcher/reveal", post(reveal))
        .route("/api/launcher/start", post(start_program))
        .route("/api/launcher/open-viewer", post(programs::open_viewer))
        .route("/api/launcher/runs", get(list_runs))
        .route("/api/launcher/runs/cleanup", post(cleanup_runs))
        .route("/api/launcher/runs/{id}", delete(remove_run))
}

// ------------------------------------------------------------------ Programme

async fn programs_info(State(h): State<HubRef>) -> ApiResult<Json<J>> {
    blocking(move || {
        let list: Vec<J> = Program::ALL
            .into_iter()
            .map(|p| {
                let l = programs::find(p);
                json!({
                    "id": p.id(),
                    "title": p.title(),
                    "available": l.is_some(),
                    "via": l.as_ref().map(|l| if l.cli { "cli" } else { "desktop" }),
                    "path": l.as_ref().map(|l| l.path.display().to_string()),
                })
            })
            .collect();
        let config = config_dir(&h.base);
        let catalog = match h.catalog_root(None) {
            Some(root) => crate::launcher::catalog_info(&root),
            None => json!({ "path": null, "error": "No catalog found" }),
        };
        Ok(Json(json!({
            "programs": list,
            "self": std::env::current_exe().ok().map(|p| p.display().to_string()),
            "versions": {
                "program": env!("CARGO_PKG_VERSION"),
                "engine": flown6_engine::ENGINE_VERSION,
                "caseSchema": flown6_case::SCHEMA_VERSION,
                "descriptionSchema": flown6_catalog::SCHEMA_VERSION,
            },
            "catalog": catalog,
            "configDir": config.as_ref().map(|d| d.display().to_string()),
            "runsDir": config.as_ref().map(|d| runs::runs_dir(d).display().to_string()),
            "dataDir": h.data_dir().map(|d| d.display().to_string()),
            "portable": crate::launcher::portable_dir().is_some(),
        })))
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartRequest {
    program: String,
    #[serde(default)]
    image: Option<String>,
}

/// Starts Processing or FLOW Identify (with `--image`, e.g. the image of a case).
/// FLOW Explore starts via `/api/launcher/open-viewer` with a case.
async fn start_program(
    State(h): State<HubRef>,
    Json(req): Json<StartRequest>,
) -> ApiResult<StatusCode> {
    let program = match Program::from_id(&req.program) {
        Some(p @ (Program::Processing | Program::Analyse)) => p,
        _ => return Err(ApiError::bad("Program must be processing or analyse")),
    };
    blocking(move || {
        let image = req
            .image
            .filter(|s| !s.trim().is_empty())
            .map(|s| user_path(&s))
            .filter(|p| p.exists());
        programs::spawn(&h, program, None, image.as_deref())
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

// ------------------------------------------------------------------ Cases

/// Key figures from the case file, cached by size and modification time.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct CaseFacts {
    pub schema: Option<u32>,
    pub artifacts: Option<u64>,
    /// Description files with hits.
    pub descriptions: Option<u64>,
    pub engine_version: Option<String>,
    /// Git commit of the engine build (`meta.engine_build`); absent in older case files.
    pub engine_build: Option<String>,
    pub catalog_version: Option<String>,
    pub image_kind: Option<String>,
    pub created_at: Option<String>,
    /// From the run report of the case file (`run.json` or `<name>.run.json`).
    pub image: Option<String>,
    /// Read error (no case file, broken file); then the key figures are missing.
    pub error: Option<String>,
    pub too_new: bool,
    /// Without derived structures (schema < 5, ADR 0013): FLOW Explore computes live, opens more slowly.
    pub legacy: bool,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SidecarFacts {
    pub tags: u64,
    pub tagged: u64,
    pub notes: u64,
    pub bookmarks: u64,
    pub reports: u64,
    pub error: Option<String>,
}

pub(crate) type Stamp = (u64, u128);

/// A case with several exhibits as FLOW lists it, with what it was computed from.
struct FallEntry {
    /// `fall.json` and the case index (size, modification time).
    stamps: (Option<Stamp>, Option<Stamp>),
    at: std::time::Instant,
    json: J,
}

/// How long a listed case with several exhibits is reused while `fall.json` and its index are
/// unchanged. Checking every exhibit costs seconds on slow drives; FLOW asks every 15 seconds.
const FALL_TTL: std::time::Duration = std::time::Duration::from_secs(60);

/// File in the configuration folder that keeps the key figures across restarts.
const FACTS_FILE: &str = "case-facts.json";

#[derive(Serialize, Deserialize)]
struct SavedFacts {
    path: PathBuf,
    len: u64,
    /// Modification time in nanoseconds (as text: JSON numbers do not hold 128 bits).
    mtime: String,
    facts: CaseFacts,
}

#[derive(Default)]
pub struct CaseCache {
    cases: Mutex<HashMap<PathBuf, (Stamp, CaseFacts)>>,
    sidecars: Mutex<HashMap<PathBuf, (Stamp, SidecarFacts)>>,
    falls: Mutex<HashMap<PathBuf, FallEntry>>,
    restored: std::sync::atomic::AtomicBool,
    dirty: std::sync::atomic::AtomicBool,
}

/// `f` over all items on up to eight threads, results in the order of the items. For work that
/// waits on the drive (opening case files, reading their key figures).
pub(crate) fn par_map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let threads = items.len().min(8);
    if threads <= 1 {
        return items.iter().map(f).collect();
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut out: Vec<(usize, R)> = std::thread::scope(|s| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                s.spawn(|| {
                    let mut part = vec![];
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(x) = items.get(i) else { break };
                        part.push((i, f(x)));
                    }
                    part
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
            .collect()
    });
    out.sort_by_key(|(i, _)| *i);
    out.into_iter().map(|(_, r)| r).collect()
}

fn stamp(md: &std::fs::Metadata) -> Stamp {
    let m = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    (md.len(), m)
}

/// SQLite URI for read-only access (`mode=ro`, optionally `immutable=1`).
pub fn sqlite_uri(path: &FsPath, immutable: bool) -> String {
    flown6_case::fall::sqlite_uri(path, immutable)
}

/// Opens an SQLite file read-only without creating files next to it.
pub fn open_ro(path: &FsPath, immutable: bool) -> rusqlite::Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(sqlite_uri(path, immutable), flags)?;
    conn.busy_timeout(std::time::Duration::from_millis(200))?;
    conn.execute_batch("PRAGMA query_only = ON;")?;
    Ok(conn)
}

fn sibling(path: &FsPath, suffix: &str) -> PathBuf {
    PathBuf::from(format!("{}{suffix}", path.display()))
}

/// `immutable=1` only if no journal lies next to the case file (then it is not being written) and
/// no case index is being appended in place (`fall.index.db.appending`).
pub(crate) fn immutable_safe(case: &FsPath) -> bool {
    !sibling(case, "-wal").exists()
        && !sibling(case, "-journal").exists()
        && !sibling(case, ".appending").exists()
}

fn table_exists(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [name],
        |_| Ok(()),
    )
    .is_ok()
}

#[derive(Deserialize)]
struct RunJson {
    #[serde(default)]
    case: Option<RunJsonCase>,
    #[serde(default)]
    image: Option<RunJsonImage>,
    #[serde(default)]
    totals: Option<RunJsonTotals>,
}

#[derive(Deserialize)]
struct RunJsonCase {
    #[serde(default)]
    path: Option<String>,
}

#[derive(Deserialize)]
struct RunJsonImage {
    #[serde(default)]
    path: Option<String>,
}

#[derive(Deserialize)]
struct RunJsonTotals {
    #[serde(default)]
    descriptions_hit: Option<u64>,
}

/// Reads the key figures of a case file. No full table scans: schema 5 counts from
/// `description_stats` (≙ `artifact_collection_stats`, canonical-data-layer §3.4), older
/// schemas take `max(id)` (primary key, case files are written sequentially only once).
pub fn case_facts(case: &FsPath) -> CaseFacts {
    let mut f = CaseFacts::default();
    let conn = match open_ro(case, immutable_safe(case)) {
        Ok(c) => c,
        Err(e) => {
            f.error = Some(format!("not readable: {e}"));
            return f;
        }
    };
    let schema = match flown6_case::schema_version(&conn) {
        Ok(v) => v,
        Err(e) => {
            f.error = Some(e.to_string());
            return f;
        }
    };
    f.schema = Some(schema);
    f.too_new = schema > flown6_case::SCHEMA_VERSION;
    f.legacy = schema < flown6_case::DERIVED_SCHEMA;
    f.engine_version = flown6_case::meta(&conn, "engine_version");
    f.engine_build = flown6_case::meta(&conn, "engine_build");
    f.catalog_version = flown6_case::meta(&conn, "catalog_commit");
    f.image_kind = flown6_case::meta(&conn, "image_kind").filter(|s| !s.is_empty());
    f.created_at = flown6_case::meta(&conn, "created_at");
    let counts =
        if schema >= flown6_case::DERIVED_SCHEMA && table_exists(&conn, "description_stats") {
            conn.query_row(
                "SELECT coalesce(sum(n), 0), count(*) FROM description_stats WHERE n > 0",
                [],
                |r| Ok((r.get::<_, i64>(0)?, Some(r.get::<_, i64>(1)?))),
            )
        } else {
            conn.query_row("SELECT coalesce(max(id), 0) FROM artifacts", [], |r| {
                Ok((r.get::<_, i64>(0)?, None))
            })
        };
    match counts {
        Ok((n, d)) => {
            f.artifacts = u64::try_from(n).ok();
            f.descriptions = d.and_then(|d| u64::try_from(d).ok());
        }
        Err(e) => f.error = Some(format!("Counters not readable: {e}")),
    }
    // The report of this case file (`<name>.run.json`, or a `run.json` that names it).
    if let Some(r) = flown6_case::store::run_report_candidates(case)
        .into_iter()
        .find_map(|(p, legacy)| {
            let r = serde_json::from_slice::<RunJson>(&std::fs::read(p).ok()?).ok()?;
            let named = r.case.as_ref().and_then(|c| c.path.as_deref());
            flown6_case::store::report_matches(named, case, legacy).then_some(r)
        })
    {
        f.image = r.image.and_then(|i| i.path).filter(|p| !p.is_empty());
        if f.descriptions.is_none() {
            f.descriptions = r.totals.and_then(|t| t.descriptions_hit);
        }
    }
    f
}

/// Counters from the sidecar (`case.notes.db`), read-only; FLOW Explore may write at the same time.
pub fn sidecar_facts(notes: &FsPath) -> SidecarFacts {
    let mut f = SidecarFacts::default();
    let conn = match open_ro(notes, false) {
        Ok(c) => c,
        Err(e) => {
            f.error = Some(e.to_string());
            return f;
        }
    };
    let count = |table: &str| -> u64 {
        if !table_exists(&conn, table) {
            return 0;
        }
        conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| {
            r.get::<_, i64>(0)
        })
        .ok()
        .and_then(|n| u64::try_from(n).ok())
        .unwrap_or(0)
    };
    if !table_exists(&conn, "meta") {
        f.error = Some("not a FLOW sidecar".into());
        return f;
    }
    f.tags = count("tags");
    f.tagged = count("tag_links");
    f.notes = count("notes");
    // Bookmarks are the tag "Lesezeichen" (older sidecars: table `bookmarks`).
    f.bookmarks = count("bookmarks")
        + conn
            .query_row(
                "SELECT count(*) FROM tag_links l JOIN tags t ON t.id = l.tag_id WHERE t.name = 'Lesezeichen'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .ok()
            .and_then(|n| u64::try_from(n).ok())
            .unwrap_or(0);
    f.reports = count("reports");
    f
}

impl CaseCache {
    /// Reads the key figures saved by an earlier run, once per process. An entry counts only
    /// while size and modification time of the case file still match (as in memory).
    pub fn restore(&self, dir: &FsPath) {
        if self
            .restored
            .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        let Some(saved) = std::fs::read(dir.join(FACTS_FILE))
            .ok()
            .and_then(|b| serde_json::from_slice::<Vec<SavedFacts>>(&b).ok())
        else {
            return;
        };
        if let Ok(mut m) = self.cases.lock() {
            for e in saved {
                if let Ok(mtime) = e.mtime.parse::<u128>() {
                    m.entry(e.path).or_insert(((e.len, mtime), e.facts));
                }
            }
        }
    }

    /// Saves the key figures if new ones were read (atomically; read errors are not kept, they
    /// may be temporary).
    pub fn persist(&self, dir: &FsPath) {
        if !self.dirty.swap(false, std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let Ok(saved) = self.cases.lock().map(|m| {
            m.iter()
                .filter(|(_, (_, f))| f.error.is_none())
                .map(|(p, ((len, mtime), f))| SavedFacts {
                    path: p.clone(),
                    len: *len,
                    mtime: mtime.to_string(),
                    facts: f.clone(),
                })
                .collect::<Vec<_>>()
        }) else {
            return;
        };
        let Ok(bytes) = serde_json::to_vec(&saved) else {
            return;
        };
        if crate::launcher::write_atomic(&dir.join(FACTS_FILE), &bytes).is_err() {
            // Try again next time.
            self.dirty.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// A listed case with several exhibits, if computed less than [`FALL_TTL`] ago from the same
    /// `fall.json` and index.
    pub(crate) fn fall(&self, dir: &FsPath, stamps: (Option<Stamp>, Option<Stamp>)) -> Option<J> {
        let m = self.falls.lock().ok()?;
        let e = m.get(dir)?;
        (e.stamps == stamps && e.at.elapsed() < FALL_TTL).then(|| e.json.clone())
    }

    pub(crate) fn set_fall(&self, dir: &FsPath, stamps: (Option<Stamp>, Option<Stamp>), json: &J) {
        if let Ok(mut m) = self.falls.lock() {
            m.insert(
                dir.to_path_buf(),
                FallEntry {
                    stamps,
                    at: std::time::Instant::now(),
                    json: json.clone(),
                },
            );
        }
    }

    /// Size and modification time of a file, `None` if it is missing.
    pub(crate) fn stamp_of(path: &FsPath) -> Option<Stamp> {
        std::fs::metadata(path).ok().map(|m| stamp(&m))
    }

    /// Key figures of a case file, `None` if it is missing.
    pub fn facts(&self, path: &FsPath) -> Option<CaseFacts> {
        let md = std::fs::metadata(path).ok().filter(|m| m.is_file())?;
        Some(self.case(path, &md))
    }

    fn case(&self, path: &FsPath, md: &std::fs::Metadata) -> CaseFacts {
        let key = stamp(md);
        if let Some((s, f)) = self.cases.lock().ok().and_then(|m| m.get(path).cloned())
            && s == key
        {
            return f;
        }
        let f = case_facts(path);
        if let Ok(mut m) = self.cases.lock() {
            m.insert(path.to_path_buf(), (key, f.clone()));
        }
        self.dirty.store(true, std::sync::atomic::Ordering::Relaxed);
        f
    }

    fn sidecar(&self, path: &FsPath) -> Option<SidecarFacts> {
        let md = std::fs::metadata(path).ok().filter(|m| m.is_file())?;
        let key = stamp(&md);
        if let Some((s, f)) = self.sidecars.lock().ok().and_then(|m| m.get(path).cloned())
            && s == key
        {
            return Some(f);
        }
        let f = sidecar_facts(path);
        if let Ok(mut m) = self.sidecars.lock() {
            m.insert(path.to_path_buf(), (key, f.clone()));
        }
        Some(f)
    }
}

fn ms(t: std::io::Result<std::time::SystemTime>) -> Option<i64> {
    t.ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
}

/// A case of the list with everything FLOW shows.
pub fn case_entry(cache: &CaseCache, path: &str, image: Option<&str>, opened_ms: i64) -> J {
    let p = user_path(path);
    let name = crate::launcher::case_name(&p);
    let mut v = json!({
        "path": path,
        "name": name,
        "image": image,
        "openedMs": opened_ms,
    });
    // Case with several exhibits (ADR 0033): folder with `fall.json`.
    if flown6_case::fall::is_fall(&p) {
        match crate::fall_api::fall_json(cache, &p) {
            Some(f) => {
                v["state"] = json!("ok");
                v["facts"] = json!({ "artifacts": f["artifacts"] });
                v["fall"] = f;
            }
            None => v["state"] = json!("invalid"),
        }
        v["modifiedMs"] = json!(
            std::fs::metadata(p.join(flown6_case::fall::MANIFEST))
                .ok()
                .and_then(|m| ms(m.modified()))
        );
        v["sidecar"] = match cache.sidecar(&p.join(flown6_case::fall::NOTES)) {
            Some(s) => serde_json::to_value(&s).unwrap_or(J::Null),
            None => J::Null,
        };
        return v;
    }
    let md = std::fs::metadata(&p);
    let state = match &md {
        Ok(m) if m.is_file() => "ok",
        _ => {
            if let Some(d) = crate::launcher::unavailable_drive(&p) {
                v["drive"] = json!(d.to_string());
                "unavailable"
            } else {
                "missing"
            }
        }
    };
    v["state"] = json!(state);
    let Some(md) = md.ok().filter(|m| m.is_file()) else {
        return v;
    };
    v["size"] = json!(md.len());
    v["modifiedMs"] = json!(ms(md.modified()));
    let f = cache.case(&p, &md);
    if f.error.is_some() {
        v["state"] = json!("invalid");
    } else if f.too_new {
        v["state"] = json!("too_new");
    }
    if v["image"].is_null() {
        v["image"] = json!(f.image);
    }
    v["facts"] = serde_json::to_value(&f).unwrap_or(J::Null);
    v["mediaStore"] = json!(flown6_case::store::MediaStore::for_case(&p).available());
    v["sidecar"] = match cache.sidecar(&flown6_case::store::default_notes(&p)) {
        Some(s) => serde_json::to_value(&s).unwrap_or(J::Null),
        None => J::Null,
    };
    v
}

#[derive(Deserialize)]
struct CasesQuery {
    #[serde(default)]
    q: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    sort: String,
    #[serde(default)]
    order: String,
    #[serde(default)]
    offset: usize,
    #[serde(default)]
    limit: Option<usize>,
}

fn sort_key(v: &J, key: &str) -> (bool, J) {
    let x = match key {
        "name" => json!(v["name"].as_str().unwrap_or("").to_lowercase()),
        "size" => v["size"].clone(),
        "modified" => v["modifiedMs"].clone(),
        "artifacts" => v["facts"]["artifacts"].clone(),
        "created" => v["facts"]["createdAt"].clone(),
        "schema" => v["facts"]["schema"].clone(),
        _ => v["openedMs"].clone(),
    };
    (x.is_null(), x)
}

fn cmp_json(a: &J, b: &J) -> std::cmp::Ordering {
    match (a, b) {
        (J::Number(x), J::Number(y)) => x
            .as_f64()
            .unwrap_or(0.0)
            .total_cmp(&y.as_f64().unwrap_or(0.0)),
        (J::String(x), J::String(y)) => x.cmp(y),
        _ => std::cmp::Ordering::Equal,
    }
}

/// `GET /api/launcher/cases`: list as in canonical-data-layer §6 (`rows`, `total`, `offset`,
/// `limit`, `hasMore`). `q` searches in name, path, image and catalog version; empty values are
/// at the end in both sort directions.
async fn cases(State(h): State<HubRef>, Query(q): Query<CasesQuery>) -> ApiResult<Json<J>> {
    if !matches!(
        q.sort.as_str(),
        "" | "opened" | "name" | "size" | "modified" | "artifacts" | "created" | "schema"
    ) || !matches!(q.order.as_str(), "" | "asc" | "desc")
    {
        return Err(ApiError::bad("Unknown sort order"));
    }
    blocking(move || {
        let recent = crate::launcher::read_recent(&h.base);
        // Key figures survive a restart, and the cases are read side by side: a case on a slow
        // or sleeping drive does not hold up the others.
        let config = crate::launcher::config_dir(&h.base);
        if let Some(d) = &config {
            h.cases.restore(d);
        }
        let mut rows: Vec<J> = par_map(&recent, |r| {
            case_entry(&h.cases, &r.path, r.image.as_deref(), r.opened_ms)
        });
        if let Some(d) = &config {
            h.cases.persist(d);
        }
        let needle = q.q.trim().to_lowercase();
        if !needle.is_empty() {
            rows.retain(|v| {
                [
                    &v["name"],
                    &v["path"],
                    &v["image"],
                    &v["facts"]["catalogVersion"],
                ]
                .iter()
                .any(|x| x.as_str().is_some_and(|s| s.to_lowercase().contains(&needle)))
            });
        }
        if !q.state.is_empty() {
            rows.retain(|v| v["state"] == q.state.as_str());
        }
        let desc = q.order != "asc";
        let key = q.sort.as_str();
        rows.sort_by(|a, b| {
            let (na, ka) = sort_key(a, key);
            let (nb, kb) = sort_key(b, key);
            na.cmp(&nb).then_with(|| {
                let o = cmp_json(&ka, &kb);
                if desc { o.reverse() } else { o }
            })
        });
        let total = rows.len();
        let limit = q.limit.unwrap_or(100).min(MAX_LIMIT);
        let page: Vec<J> = rows.into_iter().skip(q.offset).take(limit).collect();
        Ok(Json(json!({
            "columns": ["name", "path", "image", "state", "size", "modifiedMs", "openedMs", "facts", "sidecar", "mediaStore"],
            "rows": page,
            "total": total,
            "offset": q.offset,
            "limit": limit,
            "hasMore": q.offset.saturating_add(limit) < total,
        })))
    })
    .await
}

#[derive(Deserialize)]
struct CaseRequest {
    path: String,
    #[serde(default)]
    image: Option<String>,
}

/// Adds an existing case (case.db or case folder) to the list. Checks read-only whether it
/// is a case file.
async fn add_case(State(h): State<HubRef>, Json(req): Json<CaseRequest>) -> ApiResult<Json<J>> {
    blocking(move || {
        let mut p = user_path(&req.path);
        if req.path.trim().is_empty() {
            return Err(ApiError::bad("Path missing"));
        }
        if p.file_name()
            .is_some_and(|n| n == flown6_case::fall::MANIFEST)
            && let Some(d) = p.parent()
        {
            p = d.to_path_buf();
        }
        // Case with several exhibits (ADR 0033).
        if flown6_case::fall::is_fall(&p) {
            flown6_case::fall::Fall::open(&p).map_err(|e| ApiError::bad(&e.to_string()))?;
            let path = crate::launcher::shown_path(p).display().to_string();
            return remember_case(&h, path, None);
        }
        if p.is_dir() {
            p = p.join("case.db");
        }
        if !p.is_file() {
            return Err(ApiError::bad(&format!(
                "Case file not found: {}",
                p.display()
            )));
        }
        let p = crate::launcher::shown_path(p);
        let f = case_facts(&p);
        if let Some(e) = f.error {
            return Err(ApiError::bad(&format!(
                "Not a FLOW case file: {} ({e})",
                p.display()
            )));
        }
        let image = req.image.filter(|s| !s.trim().is_empty());
        remember_case(&h, p.display().to_string(), image)
    })
    .await
}

/// Puts a case into `recent.json` and returns its list entry as stored there.
fn remember_case(h: &HubRef, path: String, image: Option<String>) -> ApiResult<Json<J>> {
    crate::launcher::push_recent(&h.base, path.clone(), image)
        .map_err(|e| ApiError::bad(&format!("The list could not be saved: {e}")))?;
    let r = crate::launcher::read_recent(&h.base);
    let e = r.iter().find(|r| r.path == path);
    Ok(Json(case_entry(
        &h.cases,
        &path,
        e.and_then(|e| e.image.as_deref()),
        e.map_or(0, |e| e.opened_ms),
    )))
}

/// Removes a case from `recent.json`. Nothing changes on the case itself.
async fn remove_case(State(h): State<HubRef>, Json(req): Json<CaseRequest>) -> ApiResult<Json<J>> {
    blocking(move || {
        let _lock = crate::launcher::recent_lock();
        let mut list = crate::launcher::read_recent(&h.base);
        let before = list.len();
        list.retain(|r| r.path != req.path);
        let removed = list.len() != before;
        if removed {
            crate::launcher::write_recent(&h.base, &list)
                .map_err(|e| ApiError::bad(&format!("The list could not be saved: {e}")))?;
        }
        Ok(Json(json!({ "removed": removed })))
    })
    .await
}

#[derive(Deserialize)]
struct RevealRequest {
    path: String,
}

/// Shows a file in the file manager (Windows: selected; otherwise the folder).
async fn reveal(Json(req): Json<RevealRequest>) -> ApiResult<StatusCode> {
    blocking(move || {
        let p = user_path(&req.path);
        if !p.exists() {
            return Err(ApiError::bad(&format!("Not found: {}", p.display())));
        }
        open_in_file_manager(&p).map_err(|e| ApiError::bad(&format!("File manager: {e}")))?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

fn open_in_file_manager(p: &FsPath) -> std::io::Result<()> {
    use std::process::{Command, Stdio};
    // Absolute: a relative path would otherwise have no folder (`case.db` → ``) or look like
    // an option to `open`/`xdg-open` (`-x`).
    #[cfg(not(windows))]
    let p = &p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    #[cfg(not(windows))]
    let dir = if p.is_dir() {
        p.to_path_buf()
    } else {
        p.parent().map(FsPath::to_path_buf).unwrap_or_default()
    };
    #[cfg(windows)]
    let mut cmd = {
        // explorer.exe parses its command line itself: pass `/select,"<path>"` raw.
        use std::os::windows::process::CommandExt;
        let mut c = Command::new("explorer.exe");
        c.raw_arg(format!("/select,\"{}\"", p.display()));
        c
    };
    #[cfg(not(windows))]
    let mut cmd = if cfg!(target_os = "macos") {
        let mut c = Command::new("open");
        c.arg("-R").arg(p);
        c
    } else if crate::is_wsl() {
        // WSL: Windows Explorer with the Windows path of the folder (also \\wsl.localhost\…).
        let out = Command::new("wslpath").arg("-w").arg(&dir).output()?;
        let win = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !out.status.success() || win.is_empty() {
            return Err(std::io::Error::other("wslpath returned no result"));
        }
        let mut c = Command::new("explorer.exe");
        c.arg(win);
        c
    } else {
        let mut c = Command::new("xdg-open");
        c.arg(&dir);
        c
    };
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    std::thread::spawn(move || {
        // Its output is discarded; the exit status goes to the diagnostic log (ADR 0091 phase 4).
        if !child.wait().is_ok_and(|s| s.success()) {
            flown6_log::warn!(
                crate::diag::codes::CHILD_FAILED,
                tool = flown6_log::tech("file_manager")
            );
        }
    });
    Ok(())
}

// ------------------------------------------------------------------ Runs

fn runs_dir_of(h: &HubRef) -> ApiResult<PathBuf> {
    config_dir(&h.base)
        .map(|d| runs::runs_dir(&d))
        .ok_or_else(|| ApiError::bad("No configuration folder"))
}

#[derive(Deserialize)]
struct RunsQuery {
    #[serde(default)]
    state: String,
    #[serde(default)]
    offset: usize,
    #[serde(default)]
    limit: Option<usize>,
}

/// `GET /api/launcher/runs`: status files, newest first; orphaned runs as `interrupted`.
async fn list_runs(State(h): State<HubRef>, Query(q): Query<RunsQuery>) -> ApiResult<Json<J>> {
    blocking(move || {
        let dir = runs_dir_of(&h)?;
        let mut all = runs::list(&dir);
        if !q.state.is_empty() {
            let wanted: Vec<&str> = q.state.split(',').collect();
            all.retain(|s| wanted.contains(&s.state.as_str()));
        }
        let total = all.len();
        let running = all.iter().filter(|s| s.state == "running").count();
        let limit = q.limit.unwrap_or(100).min(MAX_LIMIT);
        let rows: Vec<J> = all
            .into_iter()
            .skip(q.offset)
            .take(limit)
            .map(|s| {
                // Does the result still exist? (button "Open in FLOW Explore" only then, so only
                // for finished runs.)
                let exists = s
                    .output
                    .as_deref()
                    .filter(|_| s.state == "done")
                    .map(output_exists);
                let mut v = serde_json::to_value(s).unwrap_or(J::Null);
                v["outputExists"] = json!(exists);
                v
            })
            .collect();
        Ok(Json(json!({
            "rows": rows,
            "total": total,
            "running": running,
            "offset": q.offset,
            "limit": limit,
            "hasMore": q.offset.saturating_add(limit) < total,
            "now": crate::time::now_ms(),
            // FLOW Explore windows started from here that could not open their case after the
            // answer to the click (`open-viewer`) was given; the UI reports each once.
            "viewerFailures": crate::programs::recent_failures(),
        })))
    })
    .await
}

/// How long the answer of [`output_exists`] is reused: "exists" long (it changes only when a case
/// is deleted), "missing" briefly (a run that just finished must get its button at once).
const OUTPUT_TTL: std::time::Duration = std::time::Duration::from_secs(20);
const OUTPUT_MISSING_TTL: std::time::Duration = std::time::Duration::from_secs(2);
/// An answer slower than this (sleeping or vanished drive) is reused even on a local disk.
const OUTPUT_SLOW: std::time::Duration = std::time::Duration::from_millis(50);

/// Does the result of a run still exist (case file or case folder)?
///
/// FLOW polls the run list every second while a run is going, with up to 200 rows; results
/// usually lie on a network share. Checking every row per poll would mean hundreds of SMB
/// round trips per second per open window, for an answer that changes only when a case is
/// deleted. So results off this machine's disks, and answers that were slow (sleeping or vanished
/// drive), are cached per path ([`OUTPUT_TTL`]); on a local disk a fast check costs microseconds
/// and stays exact, so a deleted case loses its "Open in FLOW Explore" at once. Whether the
/// folder is local is decided once per path, as soon as the folder exists.
fn output_exists(output: &str) -> bool {
    /// Time, answer, local disk (once known), answer was slow.
    type Cache = Mutex<HashMap<String, (std::time::Instant, bool, Option<bool>, bool)>>;
    static CACHE: std::sync::OnceLock<Cache> = std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let known = cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(output)
        .copied();
    if let Some((t, v, local, slow)) = known
        && (local == Some(false) || slow)
        && t.elapsed() < if v { OUTPUT_TTL } else { OUTPUT_MISSING_TTL }
    {
        return v;
    }
    let p = crate::launcher::user_path(output);
    let started = std::time::Instant::now();
    let v = p.is_file() || flown6_case::fall::is_fall(&p);
    let slow = started.elapsed() >= OUTPUT_SLOW;
    // Decided once the folder exists; until then (a run that has not created it yet) every
    // poll checks afresh, so the finished run gets its button at once.
    let local = known.and_then(|k| k.2).or_else(|| {
        p.parent()
            .filter(|d| d.is_dir())
            .map(flown6_engine::resources::on_local_disk)
    });
    let mut g = cache.lock().unwrap_or_else(|e| e.into_inner());
    if g.len() > 4 * runs::PRUNE_KEEP {
        g.retain(|_, (t, _, _, _)| t.elapsed() < OUTPUT_TTL);
    }
    g.insert(
        output.to_string(),
        (std::time::Instant::now(), v, local, slow),
    );
    v
}

async fn remove_run(State(h): State<HubRef>, Path(id): Path<String>) -> ApiResult<StatusCode> {
    blocking(move || {
        let dir = runs_dir_of(&h)?;
        match runs::remove(&dir, &id) {
            Ok(true) => Ok(StatusCode::NO_CONTENT),
            Ok(false) => Err(ApiError(StatusCode::NOT_FOUND, "Unknown run".into())),
            Err(e) => Err(ApiError(StatusCode::CONFLICT, e)),
        }
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CleanupRequest {
    #[serde(default)]
    max_age_days: Option<u32>,
    #[serde(default)]
    keep: Option<usize>,
}

/// Removes finished entries (default: older than 30 days, more than 200); running ones stay.
async fn cleanup_runs(
    State(h): State<HubRef>,
    Json(req): Json<CleanupRequest>,
) -> ApiResult<Json<J>> {
    blocking(move || {
        let dir = runs_dir_of(&h)?;
        let age = req
            .max_age_days
            .map_or(runs::PRUNE_AGE_MS, |d| i64::from(d) * 24 * 3600 * 1000);
        let keep = req.keep.unwrap_or(runs::PRUNE_KEEP);
        let removed = runs::prune(&dir, crate::time::now_ms(), age, keep);
        Ok(Json(json!({ "removed": removed })))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uris_are_encoded() {
        assert_eq!(
            sqlite_uri(FsPath::new("/a b/Fälle#1/case.db"), true),
            "file:///a%20b/F%C3%A4lle%231/case.db?mode=ro&immutable=1"
        );
        assert_eq!(
            sqlite_uri(FsPath::new("C:\\x\\case.db"), false),
            "file:///C:/x/case.db?mode=ro"
        );
        assert_eq!(
            sqlite_uri(FsPath::new("fall/case.db"), false),
            "file:fall/case.db?mode=ro"
        );
        assert_eq!(
            sqlite_uri(FsPath::new(r"\\?\D:\Lupe\A1\case.db"), true),
            "file:///D:/Lupe/A1/case.db?mode=ro&immutable=1"
        );
        assert_eq!(
            sqlite_uri(FsPath::new(r"\\?\UNC\srv\share\case.db"), false),
            "file:////srv/share/case.db?mode=ro"
        );
        assert_eq!(
            sqlite_uri(FsPath::new(r"\\srv\share\case.db"), false),
            "file:////srv/share/case.db?mode=ro"
        );
    }
}
