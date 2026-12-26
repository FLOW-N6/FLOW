//! State of a node for dashboard and orchestrator: roles, versions, resources, shares,
//! queue, runs (status files, ADR 0014) and cases as case node.

use crate::launcher::{Hub, HubRef, config_dir};
use crate::runs;
use serde_json::{Value as J, json};
use std::path::Path;
use std::time::{Duration, Instant};

/// At most this many runs per node in the status.
const RUNS_SHOWN: usize = 40;
/// How long the computed catalog version is valid.
const CATALOG_TTL: Duration = Duration::from_secs(300);

/// Engine, catalog (content hash) and protocol: must match between orchestrator and node.
pub fn versions(h: &Hub) -> J {
    let catalog = catalog_version(h);
    json!({
        "program": env!("CARGO_PKG_VERSION"),
        "engine": flown6_engine::ENGINE_VERSION,
        "protocol": flown6_net::PROTOCOL,
        "catalog": catalog,
    })
}

/// Content hash of the catalog; cached because loading the catalog takes time (and asks `git`
/// for the version). Reused while the description files are unchanged (same stamp as the start
/// pages use), at most [`CATALOG_TTL`] for the git state no file stamp shows.
pub fn catalog_version(h: &Hub) -> J {
    catalog_version_cached(h, h.catalog_root(None))
}

/// Like [`catalog_version`], for the catalog a run actually uses (`root`). The node's own
/// catalog comes from the cache; another one (a run naming its catalog) is loaded.
pub fn catalog_version_of(h: &Hub, root: &std::path::Path) -> J {
    let default = h.catalog_root(None);
    let same = |a: &std::path::Path, b: &std::path::Path| {
        a == b || std::fs::canonicalize(a).ok() == std::fs::canonicalize(b).ok()
    };
    if default.as_deref().is_some_and(|d| same(d, root)) {
        return catalog_version_cached(h, default);
    }
    describe_catalog(Some(root))
}

fn describe_catalog(root: Option<&std::path::Path>) -> J {
    match root {
        Some(root) => match flown6_catalog::Catalog::load(root) {
            Ok(c) => json!({
                "hash": c.content_hash(),
                "version": c.version(),
                "descriptions": c.descriptions.len(),
            }),
            Err(e) => json!({ "hash": null, "error": e.to_string() }),
        },
        None => json!({ "hash": null, "error": "No catalog found" }),
    }
}

fn catalog_version_cached(h: &Hub, root: Option<std::path::PathBuf>) -> J {
    let stamp = root.as_deref().map_or(0, crate::launcher::catalog_stamp);
    let fresh = || {
        let g = h.net.node.catalog.lock().unwrap_or_else(|e| e.into_inner());
        g.as_ref()
            .filter(|(t, s, _)| *s == stamp && t.elapsed() < CATALOG_TTL)
            .map(|(_, _, v)| v.clone())
    };
    if let Some(v) = fresh() {
        return v;
    }
    // One load at a time: when the cached hash expires, every dashboard poll and every relayed
    // request of every orchestrator arrives here at once and would load the whole catalog in
    // parallel. The others wait and take the result.
    let _one = h
        .net
        .node
        .catalog_loading
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(v) = fresh() {
        return v;
    }
    let v = describe_catalog(root.as_deref());
    *h.net.node.catalog.lock().unwrap_or_else(|e| e.into_inner()) =
        Some((Instant::now(), stamp, v.clone()));
    v
}

/// Differences that block a node for jobs; empty = fits.
pub fn incompatibility(local: &J, remote: &J) -> Option<String> {
    if local["protocol"] != remote["protocol"] {
        return Some(format!(
            "protocol {} instead of {}",
            remote["protocol"], local["protocol"]
        ));
    }
    if local["engine"] != remote["engine"] {
        return Some(format!(
            "engine {} instead of {}",
            remote["engine"].as_str().unwrap_or("?"),
            local["engine"].as_str().unwrap_or("?")
        ));
    }
    let (a, b) = (&local["catalog"]["hash"], &remote["catalog"]["hash"]);
    if a.is_null() || b.is_null() || a != b {
        return Some(format!(
            "catalog {} instead of {}",
            short(b.as_str()),
            short(a.as_str())
        ));
    }
    None
}

fn short(s: Option<&str>) -> String {
    s.map(|s| s.chars().take(12).collect())
        .unwrap_or_else(|| "–".into())
}

/// Memory (total, available) in bytes.
fn memory() -> (Option<u64>, Option<u64>) {
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
        let field = |name: &str| {
            text.lines()
                .find(|l| l.starts_with(name))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|n| n.parse::<u64>().ok())
                .map(|kb| kb * 1024)
        };
        (field("MemTotal:"), field("MemAvailable:"))
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        // SAFETY: `m` is a valid, initialized buffer with the length set.
        if unsafe { GlobalMemoryStatusEx(&mut m) } != 0 {
            (Some(m.ullTotalPhys), Some(m.ullAvailPhys))
        } else {
            (None, None)
        }
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        (None, None)
    }
}

fn load1() -> Option<f64> {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/loadavg")
            .ok()?
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Free and total space of the file system under `p`.
pub fn disk_space(p: &Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
        let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: `c` is a null-terminated path, `s` a valid buffer.
        if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
            return None;
        }
        let frsize = s.f_frsize as u64;
        Some((s.f_bavail as u64 * frsize, s.f_blocks as u64 * frsize))
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let w: Vec<u16> = p.as_os_str().encode_wide().chain(Some(0)).collect();
        let (mut free, mut total, mut _all) = (0u64, 0u64, 0u64);
        // SAFETY: `w` is null-terminated, the outputs are valid pointers.
        if unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut free, &mut total, &mut _all) } == 0 {
            return None;
        }
        Some((free, total))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = p;
        None
    }
}

/// Checks a share: present, readable, writable (create and delete a probe file).
pub fn check_share(path: &str) -> J {
    let p = crate::launcher::user_path(path);
    if path.trim().is_empty() {
        return json!({ "ok": false, "error": "Path missing" });
    }
    if !p.is_dir() {
        return json!({ "ok": false, "error": format!("Folder not found: {}", p.display()) });
    }
    if let Err(e) = std::fs::read_dir(&p) {
        return json!({ "ok": false, "error": format!("Not readable: {e}") });
    }
    let probe = p.join(format!(
        ".flown6-probe-{}-{}",
        std::process::id(),
        crate::time::now_ms()
    ));
    let write = std::fs::write(&probe, b"flown6").and_then(|_| std::fs::remove_file(&probe));
    let space = disk_space(&p);
    match write {
        Ok(()) => json!({
            "ok": true,
            "free": space.map(|s| s.0),
            "total": space.map(|s| s.1),
        }),
        Err(e) => {
            json!({ "ok": false, "error": format!("Not writable: {e}"), "free": space.map(|s| s.0) })
        }
    }
}

/// How long the check of a share is valid for the status.
const SHARE_TTL: Duration = Duration::from_secs(30);

/// [`check_share`] for the status, cached: the dashboard polls every node every 2 s,
/// and every check creates a probe file on the share and deletes it again. Without a cache
/// that would mean constant write access on every shared storage, per open dashboard.
/// "Check shares" in the settings still checks immediately.
fn check_share_cached(path: &str) -> J {
    type Cache = std::sync::Mutex<std::collections::HashMap<String, (Instant, J)>>;
    static CACHE: std::sync::OnceLock<Cache> = std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some((t, v)) = cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(path)
        // An error (share not there right now) holds only briefly: after fixing it should go away quickly.
        && t.elapsed()
            < if v["ok"] == json!(true) {
                SHARE_TTL
            } else {
                Duration::from_secs(4)
            }
    {
        return v.clone();
    }
    let v = check_share(path);
    let mut g = cache.lock().unwrap_or_else(|e| e.into_inner());
    g.retain(|_, (t, _)| t.elapsed() < SHARE_TTL);
    g.insert(path.to_string(), (Instant::now(), v.clone()));
    v
}

/// How long the run list and the cases in the node status are reused.
///
/// Every open dashboard of every orchestrator polls every node (every 2 s on the dashboard,
/// every 5 s in FLOW). Each status reads all status files of the runs and opens every adopted
/// case (`fall.json` and the pending exhibits, often on a network share). Within this interval
/// the answer is shared instead of computed again per poll.
const SHARED_TTL: Duration = Duration::from_millis(1500);

/// `f()` from a cache valid for [`SHARED_TTL`], per configuration folder and part.
fn shared(key: String, f: impl FnOnce() -> J) -> J {
    type Cache = std::sync::Mutex<std::collections::HashMap<String, (Instant, J)>>;
    static CACHE: std::sync::OnceLock<Cache> = std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some((t, v)) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&key)
        && t.elapsed() < SHARED_TTL
    {
        return v.clone();
    }
    let v = f();
    let mut g = cache.lock().unwrap_or_else(|e| e.into_inner());
    g.retain(|_, (t, _)| t.elapsed() < SHARED_TTL);
    g.insert(key, (Instant::now(), v.clone()));
    v
}

/// State of this machine as a node (also without network mode: then as the only machine).
pub fn status_json(h: &HubRef) -> J {
    let cfg = h.net.config();
    let identity = h.net.self_id();
    let (mem_total, mem_avail) = memory();
    let shares: Vec<J> = if cfg.enabled {
        cfg.shares
            .iter()
            .map(|s| {
                let mut v = check_share_cached(&s.path);
                v["name"] = json!(s.name);
                v["path"] = json!(s.path);
                v
            })
            .collect()
    } else {
        vec![]
    };
    let config = config_dir(&h.base);
    let scope = config
        .as_ref()
        .map(|d| d.display().to_string())
        .unwrap_or_default();
    let runs = shared(format!("runs\0{scope}"), || {
        J::Array(
            config
                .as_ref()
                .map(|d| runs::list(&runs::runs_dir(d)))
                .unwrap_or_default()
                .into_iter()
                .take(RUNS_SHOWN)
                .map(|s| serde_json::to_value(s).unwrap_or(J::Null))
                .collect(),
        )
    });
    let falls = shared(format!("falls\0{scope}"), || {
        J::Array(super::casenode::falls_json(h))
    });
    let mut controls = crate::imager::run_controls(h);
    controls.extend(crate::analyse::run_controls());
    controls.extend(crate::live_api::run_controls());
    // Enrichment of runs on this machine: the start form asks for consent to *these* cloud hosts,
    // not to those of the computer it is shown on (ADR 0071).
    #[cfg(feature = "ai")]
    let enrich = shared(format!("enrich\0{scope}"), || {
        let s = flown6_ai::settings::AiSettings::read(config.as_deref());
        json!({ "active": s.active(), "after": s.after_processing, "cloudHosts": s.enrich_cloud_hosts() })
    });
    #[cfg(not(feature = "ai"))]
    let enrich = J::Null;
    #[cfg(feature = "ai")]
    let embed = shared(format!("embed\0{scope}"), || {
        let s = flown6_ai::settings::AiSettings::read(config.as_deref());
        json!({ "active": s.embeddings_active(), "after": s.embeddings.after_processing, "cloudHosts": s.embeddings_cloud_hosts() })
    });
    #[cfg(not(feature = "ai"))]
    let embed = J::Null;
    // At most this many waiting jobs, plus their number (`queueWaiting`): the UI shows the rest
    // as "+ n more".
    let (queue, waiting) = h.jobs.queue_json(crate::processing::QUEUE_SHOWN);
    json!({
        "id": identity,
        "name": cfg.name,
        "host": runs::host_name(),
        "enabled": cfg.enabled,
        "serve": cfg.enabled && cfg.serve,
        "roles": if cfg.enabled && cfg.serve { json!(cfg.roles) } else { json!([]) },
        "versions": versions(h),
        "resources": {
            "cpus": std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1),
            "memTotal": mem_total,
            "memAvailable": mem_avail,
            "load1": load1(),
        },
        "shares": shares,
        // Effective number; `slotsAuto`: decided by this machine's cores and free memory.
        "slots": crate::processing::node_slots(h),
        "slotsAuto": h.jobs.slots.load(std::sync::atomic::Ordering::SeqCst)
            == crate::processing::NODE_AUTO,
        "queue": queue,
        "queueWaiting": waiting,
        "runs": runs,
        "controls": controls,
        "enrich": enrich,
        "embed": embed,
        "falls": falls,
        "server": h.net.node.server_json(),
        "now": crate::time::now_ms(),
    })
}
