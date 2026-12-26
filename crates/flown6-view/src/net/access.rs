//! Paths that paired orchestrators may name on a node (ADR 0034 addendum 2026-11-17).
//!
//! A remote caller may only list and name paths inside the node's shares (`net.json`,
//! [`flown6_net::Share`]). Every known path argument of the forwarded FLOW routes (query
//! parameter or JSON field) is mapped like the handler maps it ([`user_path`]), made absolute
//! with symlinks resolved (for a path that does not exist yet: its nearest existing ancestor) and
//! must then lie inside a canonical share root. `..` in a not yet existing remainder, relative
//! paths and symlinks pointing out of a share are refused. Local callers are not affected.
//!
//! In addition, FLOW Identify sessions started by an orchestrator can only be watched, answered
//! and cancelled by that same orchestrator.

use crate::launcher::{HubRef, user_path};
use axum::Json;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::{Value as J, json};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

/// Largest JSON body that is inspected (larger ones are refused for remote callers).
const MAX_BODY: usize = 4 << 20;
/// Sessions remembered per node (oldest are forgotten).
const MAX_SESSIONS: usize = 1024;

/// Path arguments of a route: query parameters and JSON fields (`a`, `a.b`, `a[].b`, `a[]`).
/// `unlock` lists are key specifications; only key files (`bek:`/`keyfile:`) are paths.
struct Rule {
    query: &'static [&'static str],
    json: &'static [&'static str],
}

fn rule(method: &Method, path: &str) -> Option<Rule> {
    let post = method == Method::POST;
    let r = |query, json| Some(Rule { query, json });
    match path {
        "/api/launcher/fs" => r(&["path"], &[]),
        "/api/launcher/mkdir" if post => r(&[], &["parent"]),
        "/api/launcher/detect" if post => r(&[], &["image", "unlock[]"]),
        "/api/launcher/run" if post => r(
            &[],
            &[
                "outDir",
                "keyFiles[].path",
                "unlock[]",
                "fall.dir",
                "portable.dir",
            ],
        ),
        "/api/launcher/run-batch" if post => r(
            &[],
            &[
                "exhibits[].image",
                "exhibits[].keyFiles[].path",
                "exhibits[].unlock[]",
                "fall.dir",
            ],
        ),
        "/api/launcher/image" if post => r(&[], &["target", "unlock[]", "pipeline.process.outDir"]),
        // Tells whether files exist under a name: only inside the shares, like the target.
        "/api/launcher/image/check-target" if post => r(&[], &["target"]),
        // Re-verifying an image (IMG-5): image and report inside the shares.
        "/api/launcher/image/verify" if post => r(&[], &["image", "report"]),
        "/api/launcher/image/scan"
        | "/api/launcher/image/browse"
        | "/api/launcher/image/versions"
            if post =>
        {
            r(&[], &["unlock[]"])
        }
        "/api/launcher/portable/info" => r(&["case"], &[]),
        "/api/launcher/portable/scan" if post => r(&[], &["image", "unlock[]"]),
        "/api/launcher/portable" if post => r(
            &[],
            &[
                "case",
                "outDir",
                "image",
                "unlock[]",
                "images[].image",
                "images[].unlock[]",
            ],
        ),
        "/api/launcher/open" if post => r(&[], &["case", "image"]),
        "/api/launcher/analyse" if post => r(&[], &["case", "image", "truth", "staging"]),
        "/api/launcher/analyse/share" if post => r(&[], &["fall"]),
        "/api/node/falls/adopt" | "/api/node/cases/open" if post => r(&[], &["path"]),
        // Further path checks: case folders, live acquisition targets, model
        // files, viewer start, recent cases and the file manager.
        "/api/launcher/fall/create" if post => r(&[], &["dir"]),
        "/api/launcher/fall/add" if post => r(&[], &["fall", "case", "image"]),
        "/api/launcher/fall/remove"
        | "/api/launcher/fall/index"
        | "/api/launcher/fall/content-index"
        | "/api/launcher/fall/fts-fold"
            if post =>
        {
            r(&[], &["fall"])
        }
        "/api/launcher/live/volatile" if post => r(&[], &["outDir"]),
        "/api/launcher/live/memory" if post => r(&[], &["target"]),
        "/api/ai/models/import" | "/api/ai/models/export" if post => r(&[], &["path"]),
        "/api/launcher/analyse/case" => r(&["path"], &[]),
        "/api/launcher/open-viewer" if post => r(&[], &["case", "image"]),
        "/api/launcher/start" if post => r(&[], &["image"]),
        "/api/launcher/cases" | "/api/launcher/cases/remove" | "/api/launcher/reveal" if post => {
            r(&[], &["path", "image"])
        }
        _ => None,
    }
}

/// Catalog fields of a route. A remote caller may name the node's own catalog (the form
/// shows it as the default) or a catalog inside the shares, never any other folder of the node.
fn catalog_fields(method: &Method, path: &str) -> &'static [&'static str] {
    if method != Method::POST {
        return &[];
    }
    match path {
        "/api/launcher/run" | "/api/launcher/run-batch" | "/api/launcher/analyse" => &["catalog"],
        "/api/launcher/image" => &["pipeline.process.catalog"],
        _ => &[],
    }
}

/// [`catalog_fields`]: empty, the node's catalog (`own`, canonical) or a path inside the shares.
fn check_catalogs(
    roots: &[(String, PathBuf)],
    own: Option<&Path>,
    body: &J,
    fields: &[&str],
) -> Result<(), String> {
    for f in fields {
        let mut found = vec![];
        values(body, f, &mut found);
        for s in found {
            if s.trim().is_empty() {
                continue;
            }
            let p = user_path(s);
            if own.is_some_and(|own| std::fs::canonicalize(&p).ok().as_deref() == Some(own)) {
                continue;
            }
            check_path(roots, s)?;
        }
    }
    Ok(())
}

/// Sources of the Imager: a drive of the node ([`is_device`]) or a path inside the shares.
/// Without this a folder or file anywhere on the node could be acquired into a share.
fn device_fields(method: &Method, path: &str) -> &'static [&'static str] {
    if method != Method::POST {
        return &[];
    }
    match path {
        "/api/launcher/image" => &["source", "select[].source"],
        "/api/launcher/image/scan"
        | "/api/launcher/image/browse"
        | "/api/launcher/image/versions" => &["source"],
        _ => &[],
    }
}

/// Windows name of a whole drive, volume or partition (`\\.\PhysicalDrive1`, `\\.\E:`,
/// `\\?\Volume{…}\`, `\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy3`,
/// `\\?\GLOBALROOT\Device\Harddisk1\Partition2`): only the device itself, no path below it.
fn windows_device(s: &str) -> bool {
    let s = s.trim().replace('/', "\\");
    let lower = s.to_ascii_lowercase();
    let parts = |rest: &str| -> Vec<String> {
        rest.split('\\')
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect()
    };
    if let Some(rest) = lower.strip_prefix("\\\\.\\") {
        return parts(rest).len() == 1 && !rest.ends_with('\\');
    }
    if let Some(rest) = lower.strip_prefix("\\\\?\\volume{") {
        return rest
            .find('}')
            .is_some_and(|i| matches!(&rest[i + 1..], "" | "\\"));
    }
    if let Some(rest) = lower.strip_prefix("\\\\?\\globalroot\\device\\") {
        let p = parts(rest);
        return !rest.ends_with('\\')
            && match p.as_slice() {
                [_] => true,
                [disk, part] => disk.starts_with("harddisk") && part.starts_with("partition"),
                _ => false,
            };
    }
    false
}

/// A drive of this machine (not a file or folder): on Windows by its device name, elsewhere
/// a block device (also behind a link such as `/dev/disk/by-id/…`) or a raw disk of macOS
/// (`/dev/rdiskN`, a character device).
fn is_device(raw: &str) -> bool {
    if cfg!(windows) {
        return windows_device(raw);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        let Ok(c) = user_path(raw).canonicalize() else {
            return false;
        };
        let Ok(t) = std::fs::metadata(&c).map(|m| m.file_type()) else {
            return false;
        };
        t.is_block_device() || (t.is_char_device() && c.to_string_lossy().starts_with("/dev/rdisk"))
    }
    #[cfg(not(unix))]
    false
}

/// Checks the sources of an acquisition: a drive or a path inside the shares.
fn check_sources(roots: &[(String, PathBuf)], body: &J, fields: &[&str]) -> Result<(), String> {
    for f in fields {
        let mut found = vec![];
        values(body, f, &mut found);
        for s in found {
            if !is_device(s) {
                check_path(roots, s)?;
            }
        }
    }
    Ok(())
}

/// A disk or volume of the node's own device listing (ADR 0034 addendum 2026-11-26).
#[derive(Debug, Clone)]
struct Drive {
    /// [`norm_dev`] of the device path.
    path: String,
    /// [`norm_dev`] of its mount points on the node.
    mounts: Vec<String>,
    /// On the disk the node runs from (system or boot disk) or a member of a compound volume
    /// that holds the system.
    system: bool,
}

/// Comparable form of a device or mount path: Windows case-insensitive without a trailing
/// separator; elsewhere with links resolved (`/dev/disk/by-id/…` → `/dev/sdb`).
fn norm_dev(raw: &str) -> String {
    if cfg!(windows) {
        let mut s = raw.trim().replace('/', "\\").to_ascii_lowercase();
        while s.len() > 1 && s.ends_with('\\') {
            s.pop();
        }
        return s;
    }
    let p = user_path(raw.trim());
    p.canonicalize().unwrap_or(p).display().to_string()
}

/// Disks, partitions, volumes and compound volumes of this node, flattened. Everything on a
/// system disk counts as system, and so do the members of a compound volume holding the
/// system (root on LVM or RAID across several disks).
#[cfg(feature = "imager")]
fn node_drives() -> Vec<Drive> {
    fn walk(i: &flown6_acquire::SourceInfo, system: bool, out: &mut Vec<Drive>) {
        out.push(Drive {
            path: norm_dev(&i.path),
            mounts: i.mounts.iter().map(|m| norm_dev(m)).collect(),
            system,
        });
        for c in &i.children {
            walk(c, system, out);
        }
    }
    let st = flown6_acquire::list_storage();
    let mut out = vec![];
    for d in st.devices.iter().chain(&st.groups) {
        walk(&d.info, d.system, &mut out);
        for p in &d.partitions {
            walk(p, d.system, &mut out);
        }
    }
    let members: Vec<String> = st
        .groups
        .iter()
        .filter(|g| g.system)
        .flat_map(|g| g.info.members.iter().map(|m| norm_dev(m)))
        .collect();
    if !members.is_empty() {
        // A member disk marks its partitions too: they lie on it.
        let disks: Vec<String> = st
            .devices
            .iter()
            .filter(|d| {
                let p = norm_dev(&d.info.path);
                members.contains(&p)
                    || d.partitions
                        .iter()
                        .any(|x| members.contains(&norm_dev(&x.path)))
            })
            .flat_map(|d| {
                std::iter::once(&d.info)
                    .chain(&d.partitions)
                    .map(|x| norm_dev(&x.path))
                    .collect::<Vec<_>>()
            })
            .collect();
        for d in &mut out {
            if disks.contains(&d.path) {
                d.system = true;
            }
        }
    }
    out
}

#[cfg(not(feature = "imager"))]
fn node_drives() -> Vec<Drive> {
    vec![]
}

/// Sources with their mount point in an Imager request: `source`/`mount` and
/// `select[].source`/`select[].mount`.
fn source_mounts(body: &J) -> Vec<(&str, Option<&str>)> {
    fn pair(v: &J) -> Option<(&str, Option<&str>)> {
        let s = v.get("source")?.as_str()?;
        let m = v
            .get("mount")
            .and_then(J::as_str)
            .filter(|m| !m.trim().is_empty());
        Some((s, m))
    }
    let mut out: Vec<_> = pair(body).into_iter().collect();
    if let Some(a) = body.get("select").and_then(J::as_array) {
        out.extend(a.iter().filter_map(pair));
    }
    out
}

/// Drives and mount points of an Imager request of a remote caller: a drive must be one of
/// the node's device listing and not its system disk (unless `allow_system`, node setting
/// `allowRemoteSystemDisk`); a mount point (host mode: the files are read through the node's
/// own file system) must be one the listing reports for that drive, otherwise inside the shares.
/// Without this, `{"source": <any disk>, "mount": "/"}` would browse and acquire the node's
/// whole file system. `drives` is only called when a drive or mount point is named.
fn check_drives(
    roots: &[(String, PathBuf)],
    body: &J,
    allow_system: bool,
    drives: impl FnOnce() -> Vec<Drive>,
) -> Result<(), String> {
    check_drives_with(roots, body, allow_system, is_device, drives)
}

fn check_drives_with(
    roots: &[(String, PathBuf)],
    body: &J,
    allow_system: bool,
    is_device: impl Fn(&str) -> bool,
    drives: impl FnOnce() -> Vec<Drive>,
) -> Result<(), String> {
    let pairs = source_mounts(body);
    let devices: Vec<bool> = pairs.iter().map(|(s, _)| is_device(s)).collect();
    if !devices.iter().any(|d| *d) && pairs.iter().all(|(_, m)| m.is_none()) {
        return Ok(());
    }
    let drives = drives();
    for ((source, mount), device) in pairs.iter().zip(devices) {
        let drive = device
            .then(|| norm_dev(source))
            .and_then(|p| drives.iter().find(|d| d.path == p));
        if device && !allow_system {
            match drive {
                None => {
                    return Err(format!(
                        "Drive not in the device list of this node: {source}"
                    ));
                }
                Some(d) if d.system => {
                    return Err(format!(
                        "{source} is on the disk this node runs from; imaging it remotely is off in the node's network settings"
                    ));
                }
                Some(_) => {}
            }
        }
        if let Some(m) = mount {
            let listed = drive.is_some_and(|d| d.mounts.contains(&norm_dev(m)));
            if !listed {
                check_path(roots, m)?;
            }
        }
    }
    Ok(())
}

/// Canonical roots of the node's shares.
pub(crate) fn roots(h: &HubRef) -> Vec<(String, PathBuf)> {
    h.net
        .config()
        .shares
        .iter()
        .filter(|s| !s.path.trim().is_empty())
        .filter_map(|s| {
            let p = user_path(&s.path);
            p.canonicalize().ok().map(|c| (s.name.clone(), c))
        })
        .collect()
}

/// Absolute path with symlinks resolved; for a path that does not exist (yet) the nearest
/// existing ancestor is resolved and the rest appended (only plain names, no `..`).
fn resolve(p: &Path) -> Option<PathBuf> {
    if !p.is_absolute() {
        return None;
    }
    let mut rest = vec![];
    let mut cur = p.to_path_buf();
    loop {
        if let Ok(c) = cur.canonicalize() {
            let mut out = c;
            for part in rest.iter().rev() {
                out.push(part);
            }
            return Some(out);
        }
        let name = match cur.components().next_back()? {
            Component::Normal(n) => n.to_os_string(),
            _ => return None,
        };
        rest.push(name);
        cur = cur.parent()?.to_path_buf();
    }
}

/// Inside one of the roots? Error text otherwise.
fn check_path(roots: &[(String, PathBuf)], raw: &str) -> Result<(), String> {
    if raw.trim().is_empty() {
        return Ok(());
    }
    let p = user_path(raw);
    let inside = resolve(&p).is_some_and(|r| roots.iter().any(|(_, root)| r.starts_with(root)));
    if inside {
        Ok(())
    } else {
        let path = p.display();
        Err(format!(
            "Path outside the shared folders of this node: {path}"
        ))
    }
}

/// Key specification (`[target=]kind:value`): the file of `bek:`/`keyfile:` keys.
fn key_file(spec: &str) -> Option<&str> {
    let rest = match spec.split_once('=') {
        Some((t, r)) if !t.contains(':') && !t.is_empty() => r,
        _ => spec,
    };
    let (kind, value) = rest.split_once(':')?;
    matches!(
        kind.trim().to_ascii_lowercase().as_str(),
        "bek" | "startup-key" | "keyfile" | "schluesseldatei"
    )
    .then_some(value)
}

/// All string values at a field path (`a`, `a.b`, `a[].b`, `a[]`).
fn values<'a>(v: &'a J, field: &str, out: &mut Vec<&'a str>) {
    let (head, tail) = match field.split_once('.') {
        Some((h, t)) => (h, Some(t)),
        None => (field, None),
    };
    let (name, array) = match head.strip_suffix("[]") {
        Some(n) => (n, true),
        None => (head, false),
    };
    let Some(x) = v.get(name) else { return };
    let items: Vec<&J> = if array {
        x.as_array().map(|a| a.iter().collect()).unwrap_or_default()
    } else {
        vec![x]
    };
    for i in items {
        match tail {
            Some(t) => values(i, t, out),
            None => {
                if let Some(s) = i.as_str() {
                    out.push(s);
                }
            }
        }
    }
}

/// Checks the path arguments of a JSON body.
fn check_json(roots: &[(String, PathBuf)], body: &J, fields: &[&str]) -> Result<(), String> {
    for f in fields {
        let mut found = vec![];
        values(body, f, &mut found);
        let keys = f.ends_with("unlock[]");
        for s in found {
            let path = if keys { key_file(s) } else { Some(s) };
            if let Some(p) = path {
                check_path(roots, p)?;
            }
        }
    }
    Ok(())
}

fn query_map(uri: &Uri) -> BTreeMap<String, String> {
    axum::extract::Query::<BTreeMap<String, String>>::try_from_uri(uri)
        .map(|q| q.0)
        .unwrap_or_default()
}

fn refuse(status: StatusCode, msg: &str, code: &str) -> Response {
    (status, Json(json!({ "error": msg, "code": code }))).into_response()
}

/// FLOW Identify session in the path (`/api/launcher/analyse/<id>[/…]`). Percent-decoded like
/// the router's path parameter: `%31` addresses session 1 there, so it must do so here too.
fn session_id(path: &str) -> Option<u64> {
    let seg = path
        .strip_prefix("/api/launcher/analyse/")?
        .split('/')
        .next()?;
    let raw = seg.as_bytes();
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        let hex = (raw[i] == b'%')
            .then(|| seg.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(b) => {
                out.push(b);
                i += 3;
            }
            None => {
                out.push(raw[i]);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()?.parse().ok()
}

/// Enforces the restrictions for a request of the paired orchestrator `fingerprint`.
pub(crate) async fn enforce(h: HubRef, fingerprint: String, req: Request, next: Next) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();

    if let Some(id) = session_id(&path) {
        let owner = h.net.node.session_owner(id);
        if owner.as_deref() != Some(fingerprint.as_str()) {
            return refuse(StatusCode::NOT_FOUND, "Unknown search", "not_found");
        }
        return next.run(req).await;
    }

    let status = path == "/api/launcher/status" && method == Method::GET;
    let session_start = method == Method::POST
        && (path == "/api/launcher/analyse" || path == "/api/launcher/analyse/share");
    // The catalog typed in a form: like the catalog of a run, never any other folder of the node.
    if status && let Some(c) = query_map(req.uri()).remove("catalog") {
        let hub = h.clone();
        let ok = tokio::task::spawn_blocking(move || {
            let own = hub
                .catalog_root(None)
                .and_then(|c| std::fs::canonicalize(c).ok());
            check_catalogs(
                &roots(&hub),
                own.as_deref(),
                &json!({ "catalog": c }),
                &["catalog"],
            )
        })
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
        if let Err(e) = ok {
            return refuse(StatusCode::FORBIDDEN, &e, "outside_shares");
        }
    }
    let Some(rule) = rule(&method, &path) else {
        let resp = next.run(req).await;
        if status {
            return remote_status(&h, resp).await;
        }
        return resp;
    };

    let roots = {
        let h = h.clone();
        tokio::task::spawn_blocking(move || roots(&h))
            .await
            .unwrap_or_default()
    };
    if roots.is_empty() {
        return refuse(
            StatusCode::FORBIDDEN,
            "No shared folders are configured on this node; paths are only allowed inside shares",
            "outside_shares",
        );
    }

    let (mut parts, body) = req.into_parts();
    // File picker without a folder: the first share instead of the home folder of the node.
    if path == "/api/launcher/fs" {
        let mut q = query_map(&parts.uri);
        if q.get("path").is_none_or(|p| p.trim().is_empty()) {
            if let Some((_, root)) = roots.first() {
                q.insert("path".into(), root.display().to_string());
            }
            let query = q
                .iter()
                .map(|(k, v)| format!("{}={}", enc(k), enc(v)))
                .collect::<Vec<_>>()
                .join("&");
            if let Ok(u) = format!("{path}?{query}").parse::<Uri>() {
                parts.uri = u;
            }
        }
    }
    let q = query_map(&parts.uri);
    let checked = {
        let roots = roots.clone();
        let raw: Vec<String> = rule
            .query
            .iter()
            .filter_map(|k| q.get(*k).cloned())
            .collect();
        tokio::task::spawn_blocking(move || raw.iter().try_for_each(|p| check_path(&roots, p)))
            .await
            .unwrap_or_else(|e| Err(e.to_string()))
    };
    if let Err(e) = checked {
        return refuse(StatusCode::FORBIDDEN, &e, "outside_shares");
    }

    let body = if rule.json.is_empty() {
        body
    } else {
        let Ok(bytes) = axum::body::to_bytes(body, MAX_BODY).await else {
            return refuse(StatusCode::PAYLOAD_TOO_LARGE, "Request too large", "bad");
        };
        // Not JSON: the handler refuses it anyway.
        if let Ok(v) = serde_json::from_slice::<J>(&bytes) {
            let roots = roots.clone();
            let fields = rule.json;
            let sources = device_fields(&method, &path);
            let run = path == "/api/launcher/run";
            let allow_system = h.net.config().allow_remote_system_disk;
            let catalogs = catalog_fields(&method, &path);
            let hub = h.clone();
            let checked = tokio::task::spawn_blocking(move || {
                if !catalogs.is_empty() {
                    let own = hub
                        .catalog_root(None)
                        .and_then(|c| std::fs::canonicalize(c).ok());
                    check_catalogs(&roots, own.as_deref(), &v, catalogs)?;
                }
                // The image of a run; with a quick preview (ADR 0061) it is only a label.
                let preview = v["preview"].as_array().is_some_and(|a| !a.is_empty());
                if run && !preview {
                    check_path(&roots, v["image"].as_str().unwrap_or(""))?;
                }
                check_sources(&roots, &v, sources)?;
                if !sources.is_empty() {
                    check_drives(&roots, &v, allow_system, node_drives)?;
                }
                check_json(&roots, &v, fields)
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
            if let Err(e) = checked {
                return refuse(StatusCode::FORBIDDEN, &e, "outside_shares");
            }
        }
        Body::from(bytes)
    };
    let resp = next.run(Request::from_parts(parts, body)).await;
    if session_start && resp.status().is_success() {
        return remember_session(&h, &fingerprint, resp).await;
    }
    resp
}

fn enc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

async fn json_of(resp: Response) -> Result<(axum::http::response::Parts, J), Box<Response>> {
    let (parts, body) = resp.into_parts();
    match axum::body::to_bytes(body, MAX_BODY).await {
        Ok(b) => match serde_json::from_slice::<J>(&b) {
            Ok(v) => Ok((parts, v)),
            Err(_) => Err(Box::new(Response::from_parts(parts, Body::from(b)))),
        },
        Err(_) => Err(Box::new(refuse(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Response too large",
            "internal_error",
        ))),
    }
}

/// Records the session started by `fingerprint` (response `{"id": …}`).
async fn remember_session(h: &HubRef, fingerprint: &str, resp: Response) -> Response {
    match json_of(resp).await {
        Ok((parts, v)) => {
            if let Some(id) = v["id"].as_u64() {
                h.net.node.set_session_owner(id, fingerprint, MAX_SESSIONS);
            }
            let mut r = Response::from_parts(parts, Body::from(v.to_string()));
            r.headers_mut().remove(axum::http::header::CONTENT_LENGTH);
            r
        }
        Err(r) => *r,
    }
}

/// The file picker of a remote caller starts at the shares, not at the node's drives.
async fn remote_status(h: &HubRef, resp: Response) -> Response {
    if !resp.status().is_success() {
        return resp;
    }
    match json_of(resp).await {
        Ok((parts, mut v)) => {
            let roots = {
                let h = h.clone();
                tokio::task::spawn_blocking(move || roots(&h))
                    .await
                    .unwrap_or_default()
            };
            let first = roots.first().map(|(_, p)| p.display().to_string());
            v["roots"] = J::Array(
                roots
                    .iter()
                    .map(|(n, p)| json!({ "label": n, "path": p.display().to_string() }))
                    .collect(),
            );
            v["home"] = first.clone().map(J::String).unwrap_or(J::Null);
            v["defaultCaseDir"] = first.map(J::String).unwrap_or(J::Null);
            let mut r = Response::from_parts(parts, Body::from(v.to_string()));
            r.headers_mut().remove(axum::http::header::CONTENT_LENGTH);
            r
        }
        Err(r) => *r,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn session_id_is_read_like_the_router_does() {
        assert_eq!(session_id("/api/launcher/analyse/12"), Some(12));
        assert_eq!(session_id("/api/launcher/analyse/12/answer"), Some(12));
        assert_eq!(session_id("/api/launcher/analyse/%31"), Some(1));
        assert_eq!(session_id("/api/launcher/analyse/%31%32/cancel"), Some(12));
        for other in ["case", "share", "%", "%3", "%zz", "%+1", "%c3%28", ""] {
            assert_eq!(
                session_id(&format!("/api/launcher/analyse/{other}")),
                None,
                "{other}"
            );
        }
        assert_eq!(session_id("/api/launcher/run"), None);
    }

    #[test]
    fn paths_must_stay_inside_the_shares() {
        let tmp = tempfile::tempdir().unwrap();
        let share = tmp.path().join("share");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(share.join("case")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let roots = vec![("faelle".to_string(), share.canonicalize().unwrap())];
        let s = |p: &Path| p.display().to_string();

        assert!(check_path(&roots, &s(&share)).is_ok());
        assert!(check_path(&roots, &s(&share.join("case"))).is_ok());
        // Not existing yet (destination folder).
        assert!(check_path(&roots, &s(&share.join("new/deeper"))).is_ok());
        assert!(check_path(&roots, &s(&outside)).is_err());
        assert!(check_path(&roots, &s(tmp.path())).is_err());
        assert!(check_path(&roots, "/").is_err());
        // Traversal, existing and not existing.
        assert!(check_path(&roots, &s(&share.join("../outside"))).is_err());
        assert!(check_path(&roots, &s(&share.join("new/../../outside"))).is_err());
        // Relative paths depend on the node's working folder.
        assert!(check_path(&roots, "share/case").is_err());
        // A prefix of the name is not inside.
        std::fs::create_dir_all(tmp.path().join("shareX")).unwrap();
        assert!(check_path(&roots, &s(&tmp.path().join("shareX"))).is_err());
        #[cfg(unix)]
        {
            // Symlink out of the share.
            std::os::unix::fs::symlink(&outside, share.join("escape")).unwrap();
            assert!(check_path(&roots, &s(&share.join("escape"))).is_err());
            assert!(check_path(&roots, &s(&share.join("escape/new"))).is_err());
        }
    }

    /// A run of an orchestrator may use the node's own catalog or one inside a share, not any
    /// folder of the node as catalog.
    #[test]
    fn catalog_of_a_remote_run_is_the_nodes_or_inside_a_share() {
        let tmp = tempfile::tempdir().unwrap();
        let share = tmp.path().join("share");
        let own = tmp.path().join("app/catalog");
        let other = tmp.path().join("elsewhere/catalog");
        for d in [&share.join("mycat"), &own, &other] {
            std::fs::create_dir_all(d).unwrap();
        }
        let roots = vec![("cases".to_string(), share.canonicalize().unwrap())];
        let own_c = own.canonicalize().unwrap();
        let s = |p: &Path| p.display().to_string();
        let run = catalog_fields(&Method::POST, "/api/launcher/run");
        let body = |c: String| json!({ "image": "x", "catalog": c });
        assert!(check_catalogs(&roots, Some(&own_c), &body(String::new()), run).is_ok());
        assert!(check_catalogs(&roots, Some(&own_c), &body(s(&own)), run).is_ok());
        assert!(check_catalogs(&roots, Some(&own_c), &body(s(&share.join("mycat"))), run).is_ok());
        assert!(check_catalogs(&roots, Some(&own_c), &body(s(&other)), run).is_err());
        assert!(check_catalogs(&roots, None, &body(s(&own)), run).is_err());
        let image = catalog_fields(&Method::POST, "/api/launcher/image");
        let pipeline = json!({ "pipeline": { "process": { "catalog": s(&other) } } });
        assert!(check_catalogs(&roots, Some(&own_c), &pipeline, image).is_err());
        assert!(catalog_fields(&Method::GET, "/api/launcher/run").is_empty());
    }

    #[test]
    fn case_folder_live_model_and_viewer_routes_are_restricted() {
        let tmp = tempfile::tempdir().unwrap();
        let share = tmp.path().join("share");
        std::fs::create_dir_all(&share).unwrap();
        let roots = vec![("s".to_string(), share.canonicalize().unwrap())];
        let inside = share.join("x").display().to_string();
        let outside = tmp.path().join("elsewhere").display().to_string();
        for (route, field) in [
            ("/api/launcher/fall/create", "dir"),
            ("/api/launcher/fall/add", "fall"),
            ("/api/launcher/fall/add", "case"),
            ("/api/launcher/fall/add", "image"),
            ("/api/launcher/fall/remove", "fall"),
            ("/api/launcher/fall/index", "fall"),
            ("/api/launcher/fall/content-index", "fall"),
            ("/api/launcher/fall/fts-fold", "fall"),
            ("/api/launcher/live/volatile", "outDir"),
            ("/api/launcher/live/memory", "target"),
            ("/api/ai/models/import", "path"),
            ("/api/ai/models/export", "path"),
            ("/api/launcher/open-viewer", "case"),
            ("/api/launcher/open-viewer", "image"),
            ("/api/launcher/start", "image"),
            ("/api/launcher/cases", "path"),
            ("/api/launcher/reveal", "path"),
        ] {
            let r = rule(&Method::POST, route).unwrap_or_else(|| panic!("{route}: no rule"));
            assert!(
                check_json(&roots, &json!({ field: inside }), r.json).is_ok(),
                "{route}"
            );
            assert!(
                check_json(&roots, &json!({ field: outside }), r.json).is_err(),
                "{route}.{field} outside the shares must be refused"
            );
        }
        let r = rule(&Method::GET, "/api/launcher/analyse/case").unwrap();
        assert_eq!(r.query, &["path"]);
        // GET on the list of recent cases has no path.
        assert!(rule(&Method::GET, "/api/launcher/cases").is_none());
    }

    #[test]
    fn json_fields_and_key_files_are_checked() {
        let tmp = tempfile::tempdir().unwrap();
        let share = tmp.path().join("share");
        std::fs::create_dir_all(&share).unwrap();
        let roots = vec![("s".to_string(), share.canonicalize().unwrap())];
        let inside = share.join("a.E01").display().to_string();
        let r = rule(&Method::POST, "/api/launcher/portable").unwrap();
        let ok = json!({
            "case": inside, "outDir": share.join("out").display().to_string(),
            "unlock": ["password:x:y", format!("p2=bek:{inside}")],
            "images": [{ "exhibit": "1", "image": inside, "unlock": ["recovery:1"] }],
        });
        assert!(check_json(&roots, &ok, r.json).is_ok());
        let mut bad = ok.clone();
        bad["images"][0]["image"] = json!("/etc/passwd");
        assert!(check_json(&roots, &bad, r.json).is_err());
        let mut bad = ok.clone();
        bad["unlock"] = json!(["keyfile:/etc/shadow"]);
        assert!(check_json(&roots, &bad, r.json).is_err());
        let mut bad = ok;
        bad["outDir"] = json!("/tmp");
        assert!(check_json(&roots, &bad, r.json).is_err());
        assert!(rule(&Method::GET, "/api/launcher/fs").is_some());
        assert!(rule(&Method::GET, "/api/launcher/runs").is_none());
        assert_eq!(session_id("/api/launcher/analyse/12/answer"), Some(12));
        assert_eq!(session_id("/api/launcher/analyse/share"), None);
        assert_eq!(enc("/a b/ü"), "/a%20b/%C3%BC");
    }

    #[test]
    fn imager_sources_are_drives_or_inside_the_shares() {
        let tmp = tempfile::tempdir().unwrap();
        let share = tmp.path().join("share");
        std::fs::create_dir_all(&share).unwrap();
        let outside = tmp.path().join("home");
        std::fs::create_dir_all(&outside).unwrap();
        let roots = vec![("s".to_string(), share.canonicalize().unwrap())];
        let inside = share.join("stick.E01").display().to_string();
        let outside = outside.display().to_string();
        for route in [
            "/api/launcher/image",
            "/api/launcher/image/scan",
            "/api/launcher/image/browse",
            "/api/launcher/image/versions",
        ] {
            let fields = device_fields(&Method::POST, route);
            assert!(rule(&Method::POST, route).is_some(), "{route}");
            assert!(check_sources(&roots, &json!({ "source": inside }), fields).is_ok());
            assert!(
                check_sources(&roots, &json!({ "source": outside }), fields).is_err(),
                "{route}: a folder of the node outside the shares"
            );
        }
        let fields = device_fields(&Method::POST, "/api/launcher/image");
        let bad = json!({ "source": inside, "select": [{ "source": outside, "paths": ["/"] }] });
        assert!(check_sources(&roots, &bad, fields).is_err());
        // The processing step after an acquisition writes into the shares only.
        let r = rule(&Method::POST, "/api/launcher/image").unwrap();
        let bad = json!({ "target": inside, "pipeline": { "process": { "outDir": outside } } });
        assert!(check_json(&roots, &bad, r.json).is_err());
        #[cfg(target_os = "linux")]
        {
            // A character device is no drive.
            assert!(!is_device("/dev/null"));
            assert!(check_sources(&roots, &json!({ "source": "/dev/null" }), fields).is_err());
        }
    }

    #[test]
    fn windows_device_names_name_only_the_device() {
        for d in [
            r"\\.\PhysicalDrive1",
            r"\\.\E:",
            "//./PhysicalDrive0",
            r"\\?\Volume{0a1b2c3d-0000-0000-0000-000000000000}\",
            r"\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy3",
            r"\\?\GLOBALROOT\Device\Harddisk1\Partition2",
        ] {
            assert!(windows_device(d), "{d}");
        }
        for p in [
            r"\\.\E:\Users",
            r"\\.\C:\Windows\System32\config\SAM",
            r"\\?\Volume{0a1b2c3d-0000-0000-0000-000000000000}\Users\x",
            r"\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy3\Users\x\secret.txt",
            r"\\?\C:\Users",
            r"\\server\share\image.E01",
            r"C:\Users",
        ] {
            assert!(!windows_device(p), "{p}");
        }
    }

    #[test]
    fn remote_drives_must_be_listed_and_not_the_system_disk() {
        let tmp = tempfile::tempdir().unwrap();
        let share = tmp.path().join("share");
        std::fs::create_dir_all(&share).unwrap();
        let roots = vec![("s".to_string(), share.canonicalize().unwrap())];
        let in_share = share.display().to_string();
        let dev = |s: &str| s.starts_with("/dev/");
        let drives = || {
            vec![
                Drive {
                    path: norm_dev("/dev/sda2"),
                    mounts: vec![norm_dev("/")],
                    system: true,
                },
                Drive {
                    path: norm_dev("/dev/sdb1"),
                    mounts: vec![norm_dev("/media/stick")],
                    system: false,
                },
            ]
        };
        let check = |body: J, allow: bool| check_drives_with(&roots, &body, allow, dev, drives);

        // A listed drive with its own mount point.
        assert!(
            check(
                json!({ "source": "/dev/sdb1", "mount": "/media/stick" }),
                false
            )
            .is_ok()
        );
        assert!(check(json!({ "source": "/dev/sdb1" }), false).is_ok());
        // A mount point that is not the drive's: the node's root through any disk.
        assert!(check(json!({ "source": "/dev/sdb1", "mount": "/" }), false).is_err());
        assert!(check(json!({ "source": "/dev/sdb1", "mount": "/etc" }), false).is_err());
        // … unless inside the shares.
        assert!(check(json!({ "source": "/dev/sdb1", "mount": in_share }), false).is_ok());
        // A folder source with a mount point outside the shares.
        assert!(check(json!({ "source": in_share, "mount": "/" }), false).is_err());
        assert!(check(json!({ "source": in_share }), false).is_ok());
        // The system disk only with the node setting.
        assert!(check(json!({ "source": "/dev/sda2" }), false).is_err());
        assert!(check(json!({ "source": "/dev/sda2", "mount": "/" }), false).is_err());
        assert!(check(json!({ "source": "/dev/sda2", "mount": "/" }), true).is_ok());
        // Drives the listing does not know (another name of the system volume).
        assert!(check(json!({ "source": "/dev/unknown" }), false).is_err());
        assert!(check(json!({ "source": "/dev/unknown" }), true).is_ok());
        // Logical acquisition: every selected part is checked.
        let sel = |m: &str| {
            json!({ "source": "/dev/sdb1", "select": [
                { "source": "/dev/sdb1", "mount": "/media/stick", "paths": ["a"] },
                { "source": "/dev/sdb1", "mount": m, "paths": ["/"] },
            ] })
        };
        assert!(check(sel("/media/stick"), false).is_ok());
        assert!(check(sel("/home"), false).is_err());
        let sys = json!({ "source": "x", "select": [{ "source": "/dev/sda2", "mount": "/", "paths": [""] }] });
        assert!(check(sys, false).is_err());
        // No drive and no mount point: the listing is not even read.
        assert!(
            check_drives_with(&roots, &json!({ "source": in_share }), false, dev, || {
                panic!("listing read")
            })
            .is_ok()
        );
    }
}
