//! Program "Create disk image" (ADR 0021): list storage media, create images (E01, AFF4,
//! raw) with automatic repair, hashes and verification, then optionally Processing and
//! FLOW Identify (pipeline). Thin layer over `flown6-acquire`, like `flowN6 image`.
//!
//! Runs as its own program and as an area in FLOW. Storage media are only read.

use crate::api::{ApiError, ApiResult};
use crate::launcher::{HubRef, blocking, internal, user_path};
use axum::extract::{Path, Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use flown6_acquire::browse::{Browser, Mode};
use flown6_acquire::logical::{LogicalOptions, Part, acquire_logical};
use flown6_acquire::{Compression, Event, Format, HashSet, Metadata, Options, Repair};
use serde::Deserialize;
use serde_json::{Value as J, json};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

const MAX_LOG_LINES: usize = 5_000;
/// At most this many ended acquisitions (with their logs) stay in the list of this process.
const MAX_FINISHED_JOBS: usize = 100;

#[derive(Default)]
pub struct Jobs {
    map: Mutex<BTreeMap<u64, Arc<Job>>>,
    last_id: AtomicU64,
}

pub struct Job {
    id: u64,
    cancel: AtomicBool,
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    status: &'static str,
    phase: String,
    label: String,
    progress: Option<J>,
    log: Vec<String>,
    dropped: usize,
    report: Option<J>,
    error: Option<String>,
    source: String,
    target: String,
    started_ms: i64,
    finished_ms: Option<i64>,
    pipeline: J,
    /// Identifier of the status file (ADR 0014), for cancellation from the dashboard (ADR 0034).
    run_id: Option<String>,
    /// `verify` for re-verifying an existing image (IMG-5); otherwise an acquisition.
    kind: &'static str,
    /// Result of a re-verification ([`flown6_acquire::reverify::Outcome`]).
    verify: Option<J>,
}

impl Jobs {
    /// Is an image creation running? (confirmation on close, [`crate::launcher::Hub::busy`])
    pub(crate) fn any_running(&self) -> bool {
        self.map
            .lock()
            .is_ok_and(|m| m.values().any(|j| j.with(|i| i.status == "running")))
    }
}

impl Job {
    fn with<R>(&self, f: impl FnOnce(&mut Inner) -> R) -> R {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut g)
    }

    fn log(&self, line: String) {
        self.with(|i| {
            i.log.push(line);
            if i.log.len() > MAX_LOG_LINES {
                let n = i.log.len() - MAX_LOG_LINES;
                i.log.drain(..n);
                i.dropped += n;
            }
        });
    }
}

/// Running image creations with a status file: cancellation from the dashboard (ADR 0034).
#[cfg(feature = "flow")]
pub(crate) fn run_controls(h: &HubRef) -> Vec<J> {
    h.imaging
        .map
        .lock()
        .map(|m| {
            m.values()
                .filter_map(|j| {
                    j.with(|i| {
                        (i.status == "running")
                            .then(|| json!({ "runId": i.run_id, "kind": "image", "id": j.id }))
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn routes(r: Router<HubRef>) -> Router<HubRef> {
    r.route("/api/launcher/image/devices", get(devices))
        .route("/api/launcher/image", get(list).post(start))
        .route("/api/launcher/image/{id}", get(status))
        .route("/api/launcher/image/{id}/cancel", post(cancel))
        .route("/api/launcher/image/elevate", post(elevate))
        .route("/api/launcher/image/scan", post(scan))
        .route("/api/launcher/image/browse", post(browse))
        .route("/api/launcher/image/versions", post(versions))
        .route("/api/launcher/image/check-target", post(check_target))
        .route("/api/launcher/image/verify", post(verify_start))
        .route(
            "/api/launcher/image/writeblock",
            get(writeblock_status).post(writeblock_set),
        )
}

/// Protection for newly connected storage media (ADR 0035).
async fn writeblock_status() -> ApiResult<Json<J>> {
    blocking(|| Ok(Json(json!(flown6_acquire::writeblock::policy_status())))).await
}

#[derive(Deserialize)]
struct WriteblockRequest {
    active: bool,
}

async fn writeblock_set(Json(req): Json<WriteblockRequest>) -> ApiResult<Json<J>> {
    blocking(move || {
        flown6_acquire::writeblock::set_policy(req.active)
            .map(|s| Json(json!(s)))
            .map_err(|e| ApiError::bad(&e.to_string()))
    })
    .await
}

#[derive(Deserialize, Default)]
struct DevicesQuery {
    /// "Search again": also discard the opened volumes (storage medium changed).
    #[serde(default)]
    refresh: Option<String>,
}

async fn devices(Query(q): Query<DevicesQuery>) -> ApiResult<Json<J>> {
    if q.refresh.is_some() {
        browsers().lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
    blocking(|| {
        let st = flown6_acquire::list_storage();
        Ok(Json(json!({
            "devices": st.devices,
            "groups": st.groups,
            "hints": st.hints,
            "windows": cfg!(windows),
            "wsl": flown6_acquire::is_wsl(),
            "elevated": flown6_acquire::live::LiveInfo::collect(false, Vec::new(), None).elevated,
        })))
    })
    .await
}

// ------------------------------------------------------------------ Browsing (ADR 0061)

/// Opened volumes for browsing: reading a file system (e.g. the MFT of a large
/// NTFS) takes time; every expansion of a folder afterwards should answer immediately.
type BrowserCache = Mutex<Vec<(String, Arc<Browser>, std::time::Instant)>>;

fn browsers() -> &'static BrowserCache {
    static CACHE: std::sync::OnceLock<BrowserCache> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

/// At most this many volumes stay open.
const MAX_BROWSERS: usize = 4;

/// The keys belong to it: a volume opened without them (locked) or with other ones is a different
/// view. Only a hash of them, the cache outlives the request.
fn browser_key(
    source: &str,
    mount: Option<&str>,
    mode: Option<Mode>,
    keys: &flown6_image::crypt::Keys,
) -> String {
    use flown6_image::crypt::Credential as C;
    use sha2::{Digest, Sha256};
    let mut each: Vec<Vec<u8>> = keys
        .0
        .iter()
        .map(|k| {
            let secret = match &k.cred {
                C::Password(s) | C::Recovery(s) => s.as_bytes(),
                C::KeyFile(b) | C::VolumeKey(b) => b.as_slice(),
            };
            let mut h = Sha256::new();
            for part in [
                k.target.as_deref().unwrap_or("").as_bytes(),
                k.cred.kind().as_bytes(),
                secret,
            ] {
                h.update((part.len() as u64).to_le_bytes());
                h.update(part);
            }
            h.finalize().to_vec()
        })
        .collect();
    each.sort();
    each.dedup();
    let keys: String = each.concat().iter().map(|b| format!("{b:02x}")).collect();
    format!("{source}\0{}\0{mode:?}\0{keys}", mount.unwrap_or(""))
}

/// Opens a volume for browsing or returns the already opened one (also for the
/// quick preview in Processing).
pub(crate) fn open_browser(
    source: &str,
    mount: Option<&str>,
    mode: Option<Mode>,
    keys: &flown6_image::crypt::Keys,
    fresh: bool,
) -> Result<Arc<Browser>, String> {
    let key = browser_key(source, mount, mode, keys);
    if !fresh {
        let mut c = browsers().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = c.iter_mut().find(|e| e.0 == key) {
            e.2 = std::time::Instant::now();
            return Ok(e.1.clone());
        }
    }
    let b = Browser::open(
        &user_path(source),
        mount.map(user_path).as_deref(),
        mode,
        keys,
    )
    .map_err(|e| e.to_string())?;
    let b = Arc::new(b);
    let mut c = browsers().lock().unwrap_or_else(|e| e.into_inner());
    c.retain(|e| e.0 != key);
    c.push((key, b.clone(), std::time::Instant::now()));
    if c.len() > MAX_BROWSERS {
        c.sort_by_key(|e| std::cmp::Reverse(e.2));
        c.truncate(MAX_BROWSERS);
    }
    Ok(b)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BrowseRequest {
    source: String,
    #[serde(default)]
    dir: String,
    #[serde(default)]
    mount: Option<String>,
    /// `raw` or `host`; empty = automatic.
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    unlock: Vec<String>,
    /// Read again (discard the cache).
    #[serde(default)]
    refresh: bool,
}

/// Folder contents of a volume, image or folder.
async fn browse(Json(req): Json<BrowseRequest>) -> ApiResult<Json<J>> {
    blocking(move || {
        let keys = crate::processing::parse_keys(&req.unlock)?;
        let mode = req.mode.as_deref().and_then(Mode::parse);
        let mount = req.mount.as_deref().filter(|m| !m.trim().is_empty());
        let b = open_browser(req.source.trim(), mount, mode, &keys, req.refresh)
            .map_err(|e| ApiError::bad(&e))?;
        // Read shadow copies in the background (ADR 0064); the tree polls the state and reloads
        // when they are there.
        let st = b.snapshot_status();
        if st.total > 0 && !st.loading && !st.loaded {
            let bg = b.clone();
            std::thread::spawn(move || bg.load_snapshots());
        }
        let nodes = b
            .list(&req.dir)
            .map_err(|e| ApiError::bad(&e.to_string()))?;
        Ok(Json(json!({
            "mode": b.mode,
            "kind": b.kind,
            "warnings": b.warnings,
            "nodes": nodes,
            "snapshots": b.snapshot_status(),
        })))
    })
    .await
}

/// All versions of a file (current, shadow copies, deleted; ADR 0064).
async fn versions(Json(req): Json<BrowseRequest>) -> ApiResult<Json<J>> {
    blocking(move || {
        let keys = crate::processing::parse_keys(&req.unlock)?;
        let mode = req.mode.as_deref().and_then(Mode::parse);
        let mount = req.mount.as_deref().filter(|m| !m.trim().is_empty());
        let b = open_browser(req.source.trim(), mount, mode, &keys, false)
            .map_err(|e| ApiError::bad(&e))?;
        Ok(Json(json!({ "versions": b.versions(&req.dir) })))
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProcessStep {
    out_dir: String,
    #[serde(default)]
    catalog: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Pipeline {
    #[serde(default)]
    process: Option<ProcessStep>,
    #[serde(default)]
    agent: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CheckTargetRequest {
    target: String,
    /// `e01`, `aff4`, `raw`; logical `aff4l` or `zip`.
    format: String,
    #[serde(default)]
    segment_size: Option<u64>,
    #[serde(default)]
    logical: bool,
    #[serde(default)]
    decrypt: Option<String>,
}

/// Whether a target name is free (no image, segment, report or hash list of that name), and the
/// first free name `<target>-2`, `-3`, … otherwise: the form warns while the name is typed
/// instead of after "Create".
async fn check_target(Json(req): Json<CheckTargetRequest>) -> ApiResult<Json<J>> {
    blocking(move || {
        let target = user_path(&req.target);
        if req.target.trim().is_empty() {
            return Ok(Json(json!({ "conflicts": [], "suggestion": null })));
        }
        let conflicts = |t: &std::path::Path| -> Vec<std::path::PathBuf> {
            if req.logical {
                flown6_acquire::logical::Container::parse(&req.format)
                    .map(|c| flown6_acquire::logical::target_conflicts(t, c))
                    .unwrap_or_default()
            } else if let Some(f) = Format::parse(&req.format) {
                let mut o = Options::new(Default::default(), t.to_path_buf(), f);
                o.segment_size = req.segment_size;
                if let Some(d) = req
                    .decrypt
                    .as_deref()
                    .and_then(flown6_acquire::Decrypt::parse)
                {
                    o.decrypt = d;
                }
                flown6_acquire::job::target_conflicts(&o, None)
            } else {
                Vec::new()
            }
        };
        let found = conflicts(&target);
        let suggestion = (!found.is_empty())
            .then(|| {
                let typed = req.target.trim();
                (2..100)
                    .map(|n| format!("{typed}-{n}"))
                    .find(|t| conflicts(&user_path(t)).is_empty())
            })
            .flatten();
        let names: Vec<String> = found.iter().map(|p| p.display().to_string()).collect();
        Ok(Json(
            json!({ "conflicts": names, "suggestion": suggestion }),
        ))
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartRequest {
    source: String,
    target: String,
    format: String,
    #[serde(default)]
    compression: Option<String>,
    #[serde(default = "yes")]
    md5: bool,
    #[serde(default = "yes")]
    sha1: bool,
    #[serde(default)]
    segment_size: Option<u64>,
    #[serde(default)]
    repair: Option<String>,
    #[serde(default)]
    retries: Option<u32>,
    /// Give up after this many seconds without success (default 3600 or `FLOWN6_GIVE_UP_SECS`).
    #[serde(default)]
    give_up_secs: Option<u64>,
    #[serde(default = "yes")]
    verify: bool,
    #[serde(default)]
    verify_source: bool,
    #[serde(default)]
    resume: bool,
    #[serde(default)]
    keep_rescue_image: bool,
    #[serde(default)]
    metadata: Metadata,
    #[serde(default)]
    pipeline: Pipeline,
    /// Keys for encrypted volumes; only in memory, never in status or report.
    #[serde(default)]
    unlock: Vec<String>,
    /// `none`, `only`, `both` (ADR 0023).
    #[serde(default)]
    decrypt: Option<String>,
    /// Software write block during acquisition (ADR 0035), off by default.
    #[serde(default)]
    write_block: bool,
    /// Windows: read from a shadow copy (ADR 0061).
    #[serde(default)]
    snapshot: bool,
    /// Logical acquisition (ADR 0061): selected files and folders per volume; then `source` is
    /// only the label and the format AFF4-L.
    #[serde(default)]
    select: Vec<SelectPart>,
    /// Logical acquisition: folders and files with all versions (ADR 0064); `false` = only
    /// the current state.
    #[serde(default = "yes")]
    versions: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SelectPart {
    source: String,
    #[serde(default)]
    mount: Option<String>,
    #[serde(default)]
    mode: Option<String>,
    paths: Vec<String>,
}

#[derive(Deserialize)]
struct ScanRequest {
    source: String,
    #[serde(default)]
    unlock: Vec<String>,
}

/// Detect encrypted volumes of a source and – with keys – check whether they can be
/// unlocked.
async fn scan(Json(req): Json<ScanRequest>) -> ApiResult<Json<J>> {
    blocking(move || {
        let keys = crate::processing::parse_keys(&req.unlock)?;
        let src = flown6_acquire::open_source(&user_path(&req.source))
            .map_err(|e| ApiError::bad(&e.to_string()))?;
        let (_, found) = flown6_acquire::crypt::scan_source(src, &keys)
            .map_err(|e| ApiError::bad(&e.to_string()))?;
        Ok(Json(
            json!({ "volumes": flown6_acquire::crypt::volumes(&found) }),
        ))
    })
    .await
}

fn yes() -> bool {
    true
}

async fn list(State(h): State<HubRef>) -> ApiResult<Json<J>> {
    let rows: Vec<J> = h
        .imaging
        .map
        .lock()
        .map(|m| {
            m.values()
                .map(|j| j.with(|i| json!({ "id": j.id, "status": i.status, "source": i.source, "target": i.target })))
                .collect()
        })
        .unwrap_or_default();
    Ok(Json(json!({ "rows": rows })))
}

async fn start(State(h): State<HubRef>, Json(req): Json<StartRequest>) -> ApiResult<Json<J>> {
    // The checks resolve and open paths (source device, destination drive): not on the runtime.
    blocking(move || start_blocking(h, req)).await
}

fn start_blocking(h: HubRef, req: StartRequest) -> ApiResult<Json<J>> {
    if req.source.trim().is_empty() {
        return Err(ApiError::bad("Source missing"));
    }
    if req.target.trim().is_empty() {
        return Err(ApiError::bad("Destination missing"));
    }
    let logical = !req.select.is_empty();
    // Check before registering the job: an error afterwards would leave it on "running" forever
    // and block source and destination for every further acquisition.
    let container = if logical {
        Some(
            flown6_acquire::logical::Container::parse(&req.format)
                .ok_or_else(|| ApiError::bad("Logical acquisition: format aff4l or zip"))?,
        )
    } else {
        None
    };
    let format = if logical {
        Format::Aff4
    } else {
        Format::parse(&req.format).ok_or_else(|| ApiError::bad("Format: e01, aff4 or raw"))?
    };
    let source = user_path(&req.source);
    // Destination = source (file chosen as source and the same path as destination): the destination would be
    // overwritten on creation, the source would be destroyed.
    if let (Ok(a), Ok(b)) = (
        std::fs::canonicalize(&source),
        std::fs::canonicalize(user_path(&req.target)),
    ) && a == b
    {
        return Err(ApiError::bad("Destination and source are the same file"));
    }
    let mut o = Options::new(source.clone(), user_path(&req.target), format);
    if let Some(c) = req.compression.as_deref().filter(|c| !c.is_empty()) {
        o.compression =
            Compression::parse(c).ok_or_else(|| ApiError::bad("unknown compression"))?;
    }
    o.hashes = HashSet {
        md5: req.md5,
        sha1: req.sha1,
    };
    // `None` = default (E01 1.5 GiB, raw one file), `0` = without segmentation.
    o.segment_size = req.segment_size;
    o.write_block = req.write_block;
    o.snapshot = req.snapshot;
    if let Some(r) = req.repair.as_deref() {
        o.repair = Repair::parse(r).ok_or_else(|| ApiError::bad("unknown repair mode"))?;
    }
    o.retries = req.retries;
    o.give_up_secs = req.give_up_secs;
    o.verify = req.verify;
    o.verify_source = req.verify_source;
    o.resume = req.resume;
    o.keep_rescue_image = req.keep_rescue_image;
    o.metadata = req.metadata;
    o.keys = crate::processing::parse_keys(&req.unlock)?;
    if let Some(d) = req.decrypt.as_deref().filter(|d| !d.is_empty()) {
        o.decrypt = flown6_acquire::Decrypt::parse(d)
            .ok_or_else(|| ApiError::bad("Decrypt: none, only or both"))?;
    }
    // Relative paths would depend on the folder the program was started from; the report
    // records full paths.
    let relative = |p: &std::path::Path| !p.is_absolute();
    if relative(&o.target) {
        return Err(ApiError::bad("The destination must be a full path"));
    }
    if (!logical && relative(&o.source))
        || req
            .select
            .iter()
            .any(|p| relative(&user_path(p.source.trim())))
    {
        return Err(ApiError::bad("The source must be a full path"));
    }
    // Refused before the job exists (the user stays on the form): an existing image or report
    // under this name, a compression the format does not have.
    let conflicts = match container {
        Some(c) => flown6_acquire::logical::target_conflicts(&o.target, c),
        None if !o.resume => flown6_acquire::job::target_conflicts(&o, None),
        None => Vec::new(),
    };
    if !conflicts.is_empty() {
        return Err(ApiError::bad(
            &flown6_acquire::job::conflict_error(&conflicts).to_string(),
        ));
    }
    if !logical {
        flown6_acquire::job::effective_compression(o.format, o.compression)
            .map_err(|e| ApiError::bad(&e))?;
    }
    // Check and register under the same lock (like Processing): two concurrent starts
    // from the same source or to the same destination must not both get through.
    let mut jobs = h.imaging.map.lock().unwrap_or_else(|e| e.into_inner());
    let busy = jobs.values().any(|j| {
        j.with(|i| {
            i.status == "running"
                && (i.source == req.source.trim() || i.target == req.target.trim())
        })
    });
    if busy {
        return Err(ApiError::bad(
            "An acquisition from this source or to this destination is already running.",
        ));
    }
    // A long-running program would otherwise keep every acquisition with its log forever.
    let ended: Vec<u64> = jobs
        .iter()
        .filter(|(_, j)| j.with(|i| i.status != "running"))
        .map(|(k, _)| *k)
        .collect();
    for k in ended
        .iter()
        .take(ended.len().saturating_sub(MAX_FINISHED_JOBS))
    {
        jobs.remove(k);
    }
    let id = h.imaging.last_id.fetch_add(1, Ordering::Relaxed) + 1;
    let job = Arc::new(Job {
        id,
        cancel: AtomicBool::new(false),
        inner: Mutex::new(Inner {
            status: "running",
            phase: "open".into(),
            label: "Opening the source".into(),
            source: req.source.trim().to_string(),
            target: req.target.trim().to_string(),
            started_ms: crate::time::now_ms(),
            pipeline: json!({ "agent": req.pipeline.agent, "process": req.pipeline.process.as_ref().map(|p| p.out_dir.clone()) }),
            ..Inner::default()
        }),
    });
    jobs.insert(id, job.clone());
    drop(jobs);
    let tracker = crate::runs::Tracker::start(
        crate::launcher::config_dir(&h.base).as_deref(),
        "image",
        &source.display().to_string(),
        Some(&req.target),
    );
    job.with(|i| i.run_id = tracker.id());
    let hub = h.clone();
    let pipeline = req.pipeline;
    let work: Work = if logical {
        let parts: Vec<Part> = req
            .select
            .iter()
            .map(|p| Part {
                source: user_path(p.source.trim()),
                mount: p
                    .mount
                    .as_deref()
                    .filter(|m| !m.trim().is_empty())
                    .map(user_path),
                paths: p
                    .paths
                    .iter()
                    .map(|x| x.trim_matches('/').to_string())
                    .collect(),
                mode: p.mode.as_deref().and_then(Mode::parse),
            })
            .collect();
        // Key of the browser requests: as when browsing (same cache).
        let keys_for: Vec<(String, Option<String>, Option<Mode>)> = req
            .select
            .iter()
            .map(|p| {
                (
                    p.source.trim().to_string(),
                    p.mount.clone().filter(|m| !m.trim().is_empty()),
                    p.mode.as_deref().and_then(Mode::parse),
                )
            })
            .collect();
        let mut lo = LogicalOptions::new(parts, o.target.clone());
        if let Some(c) = container {
            lo.container = c;
        }
        lo.hashes = o.hashes;
        lo.verify = o.verify;
        lo.metadata = o.metadata.clone();
        lo.snapshot = o.snapshot;
        lo.keys = o.keys.clone();
        lo.versions = req.versions;
        Box::new(move |on, cancel| {
            let keys = lo.keys.clone();
            acquire_logical(
                &lo,
                &mut |part| {
                    let k = keys_for
                        .iter()
                        .find(|k| user_path(&k.0) == part.source)
                        .cloned()
                        .unwrap_or((part.source.display().to_string(), None, part.mode));
                    open_browser(&k.0, k.1.as_deref(), k.2, &keys, false)
                        .map_err(std::io::Error::other)
                },
                on,
                cancel,
            )
        })
    } else {
        Box::new(move |on, cancel| flown6_acquire::acquire(&o, on, cancel))
    };
    let entry = job.clone();
    if let Err(e) = std::thread::Builder::new()
        .name(format!("flown6-image-{id}"))
        .spawn(move || run_job(&hub, &job, work, &tracker, pipeline))
    {
        // No thread: the job must not stay on "running".
        entry.with(|i| {
            i.status = "failed";
            i.error = Some(e.to_string());
            i.finished_ms = Some(crate::time::now_ms());
        });
        return Err(internal(e));
    }
    Ok(Json(json!({ "id": id })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VerifyRequest {
    /// First file of the image (E01, AFF4, raw, `.001`) or the logical container (AFF4-L, ZIP).
    image: String,
    /// Acquisition report with the expected hashes; empty: the one next to the image.
    #[serde(default)]
    report: Option<String>,
}

/// `POST /api/launcher/image/verify` (IMG-5): re-verifies an existing image or logical
/// container as `flowN6 image verify` does, as a job of the acquisition list (progress, log,
/// cancel). The result (`verify`) names what was compared and what did not match; block images
/// also damage, logical containers missing, extra and differing files.
async fn verify_start(
    State(h): State<HubRef>,
    Json(req): Json<VerifyRequest>,
) -> ApiResult<Json<J>> {
    blocking(move || {
        let image = user_path(req.image.trim());
        if req.image.trim().is_empty() {
            return Err(ApiError::bad("Image missing"));
        }
        if !image.is_absolute() {
            return Err(ApiError::bad("The image must be a full path"));
        }
        if !image.is_file() {
            return Err(ApiError::bad("Image not found"));
        }
        let report = req
            .report
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .map(user_path);
        if report.as_ref().is_some_and(|r| !r.is_file()) {
            return Err(ApiError::bad("Acquisition report not found"));
        }
        let mut jobs = h.imaging.map.lock().unwrap_or_else(|e| e.into_inner());
        if jobs
            .values()
            .any(|j| j.with(|i| i.status == "running" && i.source == req.image.trim()))
        {
            return Err(ApiError::bad("This image is already being read."));
        }
        let id = h.imaging.last_id.fetch_add(1, Ordering::Relaxed) + 1;
        let job = Arc::new(Job {
            id,
            cancel: AtomicBool::new(false),
            inner: Mutex::new(Inner {
                status: "running",
                phase: "verify".into(),
                label: "Verifying the image".into(),
                source: req.image.trim().to_string(),
                target: report
                    .as_ref()
                    .map(|r| r.display().to_string())
                    .unwrap_or_default(),
                started_ms: crate::time::now_ms(),
                kind: "verify",
                ..Inner::default()
            }),
        });
        jobs.insert(id, job.clone());
        drop(jobs);
        let entry = job.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("flown6-verify-{id}"))
            .spawn(move || run_verify(&job, &image, report.as_deref()));
        if let Err(e) = spawned {
            entry.with(|i| {
                i.status = "failed";
                i.error = Some(e.to_string());
                i.finished_ms = Some(crate::time::now_ms());
            });
            return Err(internal(e));
        }
        Ok(Json(json!({ "id": id })))
    })
    .await
}

fn run_verify(job: &Arc<Job>, image: &std::path::Path, report: Option<&std::path::Path>) {
    job.log(format!("== Verifying {path}", path = image.display()));
    let result = flown6_acquire::reverify::verify_existing(
        image,
        report,
        &flown6_acquire::reverify::Given::default(),
        &mut |e| match &e {
            Event::Phase { phase, label } => {
                job.with(|i| {
                    i.phase = phase.clone();
                    i.label = label.clone();
                });
                job.log(format!("== {label}"));
            }
            Event::Log { message } => job.log(message.clone()),
            Event::Progress { .. } => {
                if let Ok(v) = serde_json::to_value(&e) {
                    job.with(|i| i.progress = Some(v));
                }
            }
        },
        &job.cancel,
    );
    match result {
        Ok(out) => {
            if let Some(r) = &out.report {
                job.log(format!("Acquisition report: {path}", path = r));
            }
            for c in &out.compared {
                if out.mismatches.contains(c) {
                    job.log(format!("Mismatch: {what}", what = c));
                } else {
                    job.log(format!("Match: {what}", what = c));
                }
            }
            if let Some(c) = &out.logical {
                // At most 200 per kind in the log; the result lists them all.
                for f in c.missing.iter().take(200) {
                    job.log(format!("Missing in the container: {path}", path = f));
                }
                for f in c.unlisted.iter().take(200) {
                    job.log(format!(
                        "In the container but not in the hash list: {path}",
                        path = f
                    ));
                }
                for f in c.mismatched.iter().take(200) {
                    job.log(format!(
                        "Content differs from the hash list: {path}",
                        path = f
                    ));
                }
                for f in c.stored_mismatched.iter().take(200) {
                    job.log(format!(
                        "Content differs from the hash stored in the container: {path}",
                        path = f
                    ));
                }
                for f in c.unreadable.iter().take(200) {
                    job.log(format!("Unreadable: {path}", path = f));
                }
            }
            if out.compared.is_empty() {
                job.log("Nothing to compare: no acquisition report, no stored hashes".into());
            }
            job.log(if out.ok {
                "Verified".into()
            } else {
                "NOT verified".into()
            });
            let v = serde_json::to_value(&out).ok();
            job.with(|i| {
                i.status = "done";
                i.verify = v;
                i.finished_ms = Some(crate::time::now_ms());
            });
        }
        Err(flown6_acquire::AcquireError::Cancelled) => job.with(|i| {
            i.status = "cancelled";
            i.finished_ms = Some(crate::time::now_ms());
        }),
        Err(e) => {
            job.log(format!("Error: {e}"));
            job.with(|i| {
                i.status = "failed";
                i.error = Some(e.to_string());
                i.finished_ms = Some(crate::time::now_ms());
            });
        }
    }
}

/// The actual acquisition (disk image or logical acquisition).
type Work = Box<
    dyn FnOnce(&mut dyn FnMut(Event), &AtomicBool) -> flown6_acquire::Result<flown6_acquire::Report>
        + Send,
>;

fn run_job(
    h: &HubRef,
    job: &Arc<Job>,
    work: Work,
    tracker: &crate::runs::Tracker,
    pipeline: Pipeline,
) {
    let result = work(
        &mut |e| match &e {
            Event::Phase { phase, label } => {
                job.with(|i| {
                    i.phase = phase.clone();
                    i.label = label.clone();
                });
                job.log(format!("== {label}"));
            }
            Event::Log { message } => job.log(message.clone()),
            Event::Progress {
                phase, done, total, ..
            } => {
                let pct = (*total > 0).then(|| *done as f64 * 100.0 / *total as f64);
                tracker.progress(phase, pct, None);
                if let Ok(v) = serde_json::to_value(&e) {
                    job.with(|i| i.progress = Some(v));
                }
            }
        },
        &job.cancel,
    );
    let report = match result {
        Ok(r) => r,
        Err(e) => {
            tracker.finish("failed", None, Some(1), Some(e.to_string()));
            job.log(format!("Error: {e}"));
            job.with(|i| {
                i.status = "failed";
                i.error = Some(e.to_string());
                i.finished_ms = Some(crate::time::now_ms());
            });
            return;
        }
    };
    // Compact error log of the acquisition (unreadable ranges, cancel reason, source damage).
    if let Some(f) = &report.errors_file
        && let Ok(s) = flown6_guard::problems::read_summary(std::path::Path::new(f))
        && s.total > 0
    {
        job.log(format!("Error log: {f} ({} entries)", s.total));
        for l in s.lines(5) {
            job.log(format!("  {l}"));
        }
    }
    let state: &'static str = match report.state.as_str() {
        "done" => "done",
        "cancelled" => "cancelled",
        _ => "failed",
    };
    // Verification cancelled: the image is complete (job `done`, the view shows "verification
    // cancelled" from `report.verification.cancelled`), but the run is not a success and the
    // pipeline does not start – as `flowN6 image create` (exit 5).
    let verify_cancelled = state == "done" && report.verification.cancelled;
    if verify_cancelled {
        job.log("Verification cancelled – the image is complete but not verified".into());
        tracker.finish(
            "cancelled",
            None,
            Some(5),
            Some("verification cancelled".into()),
        );
    } else {
        tracker.finish(
            state,
            None,
            Some(if state == "done" { 0 } else { 1 }),
            report.error.clone(),
        );
    }
    // Further processing preferably on the decrypted image (needs no key any more).
    let image = report
        .related
        .iter()
        .find(|r| r.role == "decrypted" && r.state == "done")
        .and_then(|r| r.files.first().map(std::path::PathBuf::from))
        .or_else(|| report.image());
    let mut pipe = job.with(|i| i.pipeline.clone());
    if state == "done"
        && !verify_cancelled
        && let Some(image) = image
    {
        if let Some(step) = pipeline.process {
            job.log("== Pipeline: Processing".into());
            match start_processing(h, &image, &step) {
                Ok(id) => {
                    job.log(format!("Processing started (run {id}) → {}", step.out_dir));
                    pipe["processingJob"] = json!(id);
                }
                Err(e) => {
                    job.log(format!("Processing not started: {e}"));
                    pipe["processingError"] = json!(e);
                }
            }
        }
        if pipeline.agent {
            pipe["image"] = json!(image.display().to_string());
            // As its own program: start FLOW Identify with the image. In FLOW the UI opens
            // the area "Find new artefacts" itself.
            if h.base.app == crate::App::Imager {
                match crate::programs::spawn(
                    h,
                    crate::programs::Program::Analyse,
                    None,
                    Some(&image),
                ) {
                    Ok(_) => job.log("FLOW Identify started".into()),
                    Err(e) => job.log(format!("FLOW Identify not started: {}", e.1)),
                }
            }
        }
    }
    let report_json = serde_json::to_value(&report).ok();
    job.with(|i| {
        i.status = state;
        i.error = report.error.clone();
        i.report = report_json;
        i.pipeline = pipe;
        i.finished_ms = Some(crate::time::now_ms());
    });
}

/// Starts a Processing run on the new image (platforms after detection, otherwise all).
fn start_processing(
    h: &HubRef,
    image: &std::path::Path,
    step: &ProcessStep,
) -> Result<u64, String> {
    let platforms: Vec<String> = flown6_image::open_image(image)
        .map(|img| {
            flown6_engine::systems::detect_systems(img.as_ref())
                .into_iter()
                .map(|s| s.platform)
                .collect()
        })
        .unwrap_or_default();
    let req = json!({
        "image": image.display().to_string(),
        "outDir": step.out_dir,
        "catalog": step.catalog,
        "platforms": platforms,
        "extractMedia": true,
    });
    // Identifier and error text from the response itself (not from the list of running runs: a
    // very short run would already be gone there, a concurrently started foreign one would be added).
    let v = crate::processing::submit(
        h,
        req,
        crate::processing::NORMAL,
        Some(crate::processing::submitter(h, None)),
        None,
    )
    .map_err(|(status, v)| {
        v["error"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| format!("Processing refused the job ({status})"))
    })?;
    v["id"].as_u64().ok_or_else(|| "Run not found".to_string())
}

#[derive(Deserialize)]
struct SinceQuery {
    #[serde(default)]
    since: usize,
}

async fn status(
    State(h): State<HubRef>,
    Path(id): Path<u64>,
    Query(q): Query<SinceQuery>,
) -> ApiResult<Json<J>> {
    let job = h
        .imaging
        .map
        .lock()
        .ok()
        .and_then(|m| m.get(&id).cloned())
        .ok_or_else(|| {
            ApiError(
                axum::http::StatusCode::NOT_FOUND,
                "Acquisition not found".into(),
            )
        })?;
    Ok(Json(job.with(|i| {
        let start = q.since.saturating_sub(i.dropped).min(i.log.len());
        json!({
            "id": id,
            "status": i.status,
            "phase": i.phase,
            "label": i.label,
            "progress": i.progress,
            "log": i.log[start..],
            "next": i.dropped + i.log.len(),
            "report": i.report,
            "error": i.error,
            "source": i.source,
            "target": i.target,
            "startedMs": i.started_ms,
            "finishedMs": i.finished_ms,
            "pipeline": i.pipeline,
            "kind": if i.kind.is_empty() { "image" } else { i.kind },
            "verify": i.verify,
        })
    })))
}

async fn cancel(State(h): State<HubRef>, Path(id): Path<u64>) -> ApiResult<axum::http::StatusCode> {
    if let Some(j) = h.imaging.map.lock().ok().and_then(|m| m.get(&id).cloned()) {
        j.cancel.store(true, Ordering::Relaxed);
    }
    Ok(axum::http::StatusCode::NO_CONTENT)
}

/// Windows: restart this program as administrator (disk access) and exit.
async fn elevate() -> ApiResult<axum::http::StatusCode> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let exe = std::env::current_exe().map_err(internal)?;
        let wide = |s: &std::ffi::OsStr| s.encode_wide().chain(Some(0)).collect::<Vec<u16>>();
        let verb = wide(std::ffi::OsStr::new("runas"));
        let file = wide(exe.as_os_str());
        // Quote every argument individually: paths with spaces (`--catalog C:\Users\A B\…`)
        // would otherwise arrive split in the new process.
        let args: Vec<String> = std::env::args_os()
            .skip(1)
            .map(|a| quote_windows_arg(&a.to_string_lossy()))
            .collect();
        let params = wide(std::ffi::OsStr::new(&args.join(" ")));
        // SAFETY: all pointers are null-terminated UTF-16 buffers that live across the call.
        let r = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                file.as_ptr(),
                params.as_ptr(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if (r as isize) <= 32 {
            return Err(ApiError::bad(
                "Restarting as administrator was declined or failed.",
            ));
        }
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(500));
            std::process::exit(0);
        });
        Ok(axum::http::StatusCode::NO_CONTENT)
    }
    #[cfg(not(windows))]
    {
        Err(ApiError::bad(
            "Windows only. On Linux, start with sudo or add the user to the group `disk`.",
        ))
    }
}

/// An argument for a Windows command line such that `CommandLineToArgvW` returns it unchanged
/// (quotes around whitespace, backslashes before `"` doubled).
#[cfg(any(windows, test))]
fn quote_windows_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0usize;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            c => {
                out.push_str(&"\\".repeat(backslashes));
                out.push(c);
                backslashes = 0;
            }
        }
    }
    out.push_str(&"\\".repeat(backslashes * 2));
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::{browser_key, quote_windows_arg};

    /// After unlocking, the tree must not get the locked view from the cache; the key itself does
    /// not appear in it.
    #[test]
    fn opened_volumes_are_kept_per_key() {
        let keys = |s: &[&str]| flown6_image::crypt::Keys::parse_all(s).expect("test");
        let k = |s: &[&str]| browser_key("/dev/sda2", None, None, &keys(s));
        assert_ne!(k(&[]), k(&["password:geheim"]));
        assert_ne!(k(&["password:geheim"]), k(&["password:falsch"]));
        assert_ne!(k(&["password:geheim"]), k(&["p2=password:geheim"]));
        assert_eq!(
            k(&["password:a", "password:b"]),
            k(&["password:b", "password:a", "password:a"])
        );
        assert!(!k(&["password:geheim"]).contains("geheim"));
    }

    #[test]
    fn windows_arguments_survive_the_restart() {
        assert_eq!(quote_windows_arg("--catalog"), "--catalog");
        assert_eq!(quote_windows_arg(r"C:\x\catalog"), r"C:\x\catalog");
        assert_eq!(
            quote_windows_arg(r"C:\Users\A B\catalog"),
            r#""C:\Users\A B\catalog""#
        );
        // A trailing backslash must not escape the closing quote.
        assert_eq!(quote_windows_arg(r"C:\A B\"), r#""C:\A B\\""#);
        assert_eq!(quote_windows_arg(r#"a"b"#), r#""a\"b""#);
        assert_eq!(quote_windows_arg(""), r#""""#);
    }
}
