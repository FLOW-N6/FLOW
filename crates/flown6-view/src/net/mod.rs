//! Network mode (ADR 0034): FLOW and nodes in the LAN.
//!
//! Without network mode (default) nothing that touches the network is executed here: no socket
//! except the existing one on `127.0.0.1`, no outgoing connection.
//!
//! - Settings: `<config>/net/net.json` ([`flown6_net::NetConfig`]), identity:
//!   `<config>/net/identity.json`.
//! - A **node** is the same router as FLOW, reachable via mutual TLS on
//!   `0.0.0.0:<port>` ([`server`]), plus `/api/node/*` ([`node`]). Only paired orchestrators
//!   get through; window functions (starting programs, settings, UAC) are blocked.
//! - The **orchestrator** passes the requests of the areas on to a node
//!   (`/api/net/n/<node>/…`, [`orch`]); this way Processing, Imager and FLOW Identify run with the same
//!   UI on another machine.
//! - **Case nodes** alone maintain the case index and notes of a case and provide the viewer API
//!   ([`casenode`]).
//! - **Browser access** (ADR 0079): a case node serves its cases to browsers in the LAN, after
//!   sign-in against LDAP or Active Directory and with rights per case ([`browser`]).

#[cfg(feature = "flow")]
pub(crate) mod access;
#[cfg(feature = "flow")]
pub mod browser;
#[cfg(feature = "flow")]
pub mod casenode;
#[cfg(feature = "flow")]
pub mod node;
#[cfg(feature = "flow")]
pub mod orch;
#[cfg(feature = "flow")]
pub(crate) mod refusals;
#[cfg(feature = "viewer")]
pub mod remote;
#[cfg(feature = "flow")]
pub mod server;
#[cfg(feature = "flow")]
pub mod status;

use crate::ViewOptions;
use flown6_net::{Client, Identity, NetConfig};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

/// Headers between orchestrator and node.
pub const H_USER: &str = "x-flown6-user";
pub const H_ENGINE: &str = "x-flown6-engine";
pub const H_CATALOG: &str = "x-flown6-catalog";

pub struct NetState {
    /// `<config>/net`; without a configuration folder network mode stays off.
    dir: Option<PathBuf>,
    cfg: RwLock<NetConfig>,
    identity: OnceLock<Arc<Identity>>,
    client: OnceLock<Arc<Client>>,
    /// Time stamp of `net.json` as last read, and when it was last compared
    /// ([`NetState::config_fresh`]).
    stamp: std::sync::Mutex<(Option<std::time::SystemTime>, Option<std::time::Instant>)>,
    #[cfg(feature = "flow")]
    pub(crate) node: node::NodeRuntime,
}

/// The refusal of what a paired orchestrator may not change: names the computer where it can be done.
#[cfg(any(feature = "flow", feature = "processing"))]
pub(crate) fn only_at_the_node(h: &crate::launcher::HubRef) -> String {
    format!(
        "Settings and approvals of the node “{}” can only be changed at that computer, in FLOW or FLOW Explore there, not from an orchestrator",
        h.net.config().name
    )
}

/// How often [`NetState::config_fresh`] looks at the time stamp of `net.json`.
const STAMP_CHECK: std::time::Duration = std::time::Duration::from_secs(2);

fn config_stamp(dir: Option<&Path>) -> Option<std::time::SystemTime> {
    std::fs::metadata(flown6_net::config::config_path(dir?))
        .and_then(|m| m.modified())
        .ok()
}

/// Shares of this machine for [`crate::launcher::user_path`] (`share:<name>/…`), with the
/// configuration folder they come from.
static SHARES: RwLock<Option<(Option<PathBuf>, NetConfig)>> = RwLock::new(None);

/// `share:<name>/<relative>` → local path, if network mode is on and the share is known.
pub(crate) fn resolve_share(s: &str) -> Option<PathBuf> {
    SHARES
        .read()
        .ok()
        .and_then(|g| g.as_ref().and_then(|(_, c)| c.share_to_local(s)))
}

/// Local path → `share:<name>/…`, if network mode is on and the path lies on a share.
pub fn share_path(p: &Path) -> Option<String> {
    SHARES
        .read()
        .ok()
        .and_then(|g| g.as_ref().and_then(|(_, c)| c.local_to_share(p)))
}

/// `flowN6 node` without `--persist` (ADR 0034 addendum 2026-11-27): network mode, sharing and the
/// other settings given on the command line apply only while that process runs. They are laid
/// over `net.json` whenever this process reads it and are never written; other processes of the
/// machine (FLOW, `view --app flow`) see the file as it is. Keyed by the `net` folder (one per
/// process normally; several in tests).
#[cfg(feature = "flow")]
static TRANSIENT: RwLock<Vec<(PathBuf, NodeSetup)>> = RwLock::new(Vec::new());

/// Drops the run-only settings of the node with the `net` folder `dir`.
#[cfg(feature = "flow")]
fn end_transient(dir: &Path) {
    if let Ok(mut g) = TRANSIENT.write() {
        g.retain(|(d, _)| d != dir);
    }
}

/// Lays the settings of a running `flowN6 node` (without `--persist`) over `c` read from `dir`.
fn transient(dir: Option<&Path>, c: &mut NetConfig) {
    #[cfg(feature = "flow")]
    if let (Some(dir), Ok(g)) = (dir, TRANSIENT.read())
        && let Some((_, setup)) = g.iter().find(|(d, _)| d == dir)
    {
        setup.apply(c);
    }
    #[cfg(not(feature = "flow"))]
    let _ = (dir, c);
}

/// A process normally has one configuration folder. Only what came from the same folder is
/// switched off (several hubs in one process, e.g. in tests).
fn publish_shares(dir: Option<&Path>, cfg: &NetConfig) {
    if let Ok(mut g) = SHARES.write() {
        if cfg.enabled {
            *g = Some((dir.map(Path::to_path_buf), cfg.clone()));
        } else if g.as_ref().is_some_and(|(d, _)| d.as_deref() == dir) {
            *g = None;
        }
    }
}

impl NetState {
    pub fn load(base: &ViewOptions) -> NetState {
        let dir = crate::launcher::config_dir(base).map(|d| d.join("net"));
        let stamp = config_stamp(dir.as_deref());
        let mut cfg = dir.as_deref().map(NetConfig::load).unwrap_or_default();
        transient(dir.as_deref(), &mut cfg);
        publish_shares(dir.as_deref(), &cfg);
        NetState {
            dir,
            cfg: RwLock::new(cfg),
            identity: OnceLock::new(),
            client: OnceLock::new(),
            stamp: std::sync::Mutex::new((stamp, Some(std::time::Instant::now()))),
            #[cfg(feature = "flow")]
            node: Default::default(),
        }
    }

    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    pub fn config(&self) -> NetConfig {
        self.cfg.read().map(|c| c.clone()).unwrap_or_default()
    }

    /// Looks into the settings without copying them (shares, pairings and adopted cases):
    /// for checks made on every request.
    pub fn with_config<T>(&self, f: impl FnOnce(&NetConfig) -> T) -> T {
        match self.cfg.read() {
            Ok(c) => f(&c),
            Err(e) => f(&e.into_inner()),
        }
    }

    pub fn enabled(&self) -> bool {
        self.cfg.read().map(|c| c.enabled).unwrap_or(false)
    }

    /// Rereads `net.json` (another process may have changed it), applies `f`, checks
    /// and saves.
    pub fn update(&self, f: impl FnOnce(&mut NetConfig)) -> Result<NetConfig, String> {
        let dir = self
            .dir
            .as_deref()
            .ok_or("No configuration folder; network mode needs one.")?;
        let mut g = self.cfg.write().map_err(|_| "Internal lock error")?;
        // Read strictly: a read error must not turn into the default when writing back
        // (all pairings and shares would be gone).
        let mut c = NetConfig::load_strict(dir).map_err(|e| e.to_string())?;
        f(&mut c);
        c.validate()?;
        c.save(dir).map_err(|e| e.to_string())?;
        // What the file holds is saved; what a running `flowN6 node` set only for its run is
        // laid over it again.
        transient(Some(dir), &mut c);
        publish_shares(Some(dir), &c);
        *g = c.clone();
        Ok(c)
    }

    /// The settings, reread when `net.json` changed since it was last read (compared at most
    /// every [`STAMP_CHECK`]). For the requests of paired orchestrators: a pairing removed in
    /// another process of this machine (`flowN6 node peers --remove`, FLOW) applies within
    /// seconds, not only after a restart.
    pub fn config_fresh(&self) -> NetConfig {
        let due = {
            let mut g = self.stamp.lock().unwrap_or_else(|e| e.into_inner());
            if g.1.is_some_and(|t| t.elapsed() < STAMP_CHECK) {
                false
            } else {
                g.1 = Some(std::time::Instant::now());
                let now = config_stamp(self.dir.as_deref());
                let changed = now != g.0;
                g.0 = now;
                changed
            }
        };
        if due { self.reload() } else { self.config() }
    }

    /// Rereads `net.json` without writing (e.g. after pairing in another process).
    pub fn reload(&self) -> NetConfig {
        let Some(dir) = self.dir.as_deref() else {
            return self.config();
        };
        // Not readable right now (file briefly locked, drive gone): keep the previous state
        // instead of switching network mode off for a moment.
        let Ok(mut c) = NetConfig::load_strict(dir) else {
            return self.config();
        };
        transient(Some(dir), &mut c);
        publish_shares(Some(dir), &c);
        if let Ok(mut g) = self.cfg.write() {
            *g = c.clone();
        }
        c
    }

    /// Identity of this machine; created on first need.
    pub fn identity(&self) -> Result<Arc<Identity>, String> {
        if let Some(i) = self.identity.get() {
            return Ok(i.clone());
        }
        let dir = self.dir.as_deref().ok_or("No configuration folder")?;
        let id = Arc::new(Identity::load_or_create(dir).map_err(|e| e.to_string())?);
        Ok(self.identity.get_or_init(|| id).clone())
    }

    /// Identifier of this machine, if an identity already exists (creates none).
    pub fn self_id(&self) -> Option<String> {
        if let Some(i) = self.identity.get() {
            return Some(i.fingerprint.id());
        }
        let dir = self.dir.as_deref()?;
        flown6_net::identity::identity_path(dir)
            .is_file()
            .then(|| self.identity().ok().map(|i| i.fingerprint.id()))
            .flatten()
    }

    pub fn client(&self) -> Result<Arc<Client>, String> {
        if let Some(c) = self.client.get() {
            return Ok(c.clone());
        }
        let c = Arc::new(Client::new(self.identity()?));
        Ok(self.client.get_or_init(|| c).clone())
    }

    /// Local path → `share:` path (in network mode).
    pub fn to_share(&self, p: &Path) -> Option<String> {
        let c = self.cfg.read().ok()?;
        if !c.enabled {
            return None;
        }
        c.local_to_share(p)
    }
}

/// User of this machine (header to nodes, author on the case node).
pub fn local_user(base: &ViewOptions) -> String {
    base.author
        .clone()
        .or_else(|| std::env::var("USER").ok())
        .or_else(|| std::env::var("USERNAME").ok())
        .map(|s| clean_header(&s))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Examiner".into())
}

/// Text for a header: only printable characters, at most 64.
pub fn clean_header(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Headers do not encode non-ASCII characters reliably: send the user percent-encoded.
pub fn encode_header(s: &str) -> String {
    let mut out = String::new();
    for b in clean_header(s).bytes() {
        if b.is_ascii_alphanumeric() || b"-_.@ ".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn decode_header(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Some(v) = s
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    clean_header(&String::from_utf8_lossy(&out))
}

/// Passes a request on to a node (`pq`: path and query there) and streams the response.
pub async fn relay(
    client: &Client,
    n: &flown6_net::NodeEntry,
    pq: String,
    req: axum::extract::Request,
    headers: Vec<(&'static str, String)>,
    timeout: std::time::Duration,
) -> crate::api::ApiResult<axum::response::Response> {
    use crate::api::ApiError;
    use axum::http::{HeaderValue, StatusCode, header};
    /// Largest request that is passed on.
    const MAX_BODY: usize = 64 << 20;
    let fp = flown6_net::Fingerprint::parse(&n.fingerprint)
        .ok_or_else(|| ApiError::bad("Invalid fingerprint"))?;
    let (parts, body) = req.into_parts();
    let body = axum::body::to_bytes(body, MAX_BODY)
        .await
        .map_err(|_| ApiError::bad("Request too large"))?;
    let mut b = http::Request::builder()
        .method(parts.method.clone())
        .uri(pq);
    for k in [
        header::CONTENT_TYPE,
        header::RANGE,
        header::ACCEPT,
        header::IF_NONE_MATCH,
        header::IF_MODIFIED_SINCE,
    ] {
        if let Some(v) = parts.headers.get(&k) {
            b = b.header(k, v);
        }
    }
    for (k, v) in headers {
        b = b.header(k, v);
    }
    let out = b
        .body(http_body_util::Full::new(body))
        .map_err(|e| ApiError::bad(&e.to_string()))?;
    let reply = client
        .send(&n.addr, Some(fp), out, timeout)
        .await
        .map_err(|e| {
            ApiError(
                StatusCode::BAD_GATEWAY,
                format!("Node “{}” not reachable: {e}", n.name),
            )
        })?;
    let (rp, rb) = reply.response.into_parts();
    let mut resp = axum::response::Response::new(axum::body::Body::new(rb));
    *resp.status_mut() = rp.status;
    for k in [
        header::CONTENT_TYPE,
        header::CONTENT_LENGTH,
        header::CONTENT_RANGE,
        header::ACCEPT_RANGES,
        header::CONTENT_DISPOSITION,
        header::ETAG,
        header::CACHE_CONTROL,
        header::LAST_MODIFIED,
        header::CONTENT_SECURITY_POLICY,
    ] {
        if let Some(v) = rp.headers.get(&k) {
            resp.headers_mut().insert(k, v.clone());
        }
    }
    harden_relayed(resp.headers_mut());
    if let Ok(v) = HeaderValue::from_str(&n.id) {
        resp.headers_mut().insert("x-flown6-node", v);
    }
    Ok(resp)
}

/// What a node answers is served from this machine's own origin: media from the evidence
/// (HTML, SVG) must not run there. The node's content security policy travels along; a page
/// without one (a node of an older version, or a node that does not keep to it) gets the
/// sandbox of the media route, and nothing is sniffed into a script.
fn harden_relayed(h: &mut axum::http::HeaderMap) {
    use axum::http::{HeaderValue, header};
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if h.contains_key(header::CONTENT_SECURITY_POLICY) {
        return;
    }
    let ct = h
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let active = ["html", "xml", "svg", "javascript", "ecmascript"]
        .iter()
        .any(|k| ct.contains(k));
    if active || ct.is_empty() {
        h.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; sandbox"),
        );
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn relayed_pages_cannot_run_on_this_origin() {
        use axum::http::{HeaderMap, HeaderValue, header};
        let csp = |ct: Option<&'static str>, own: Option<&'static str>| {
            let mut h = HeaderMap::new();
            if let Some(ct) = ct {
                h.insert(header::CONTENT_TYPE, HeaderValue::from_static(ct));
            }
            if let Some(own) = own {
                h.insert(
                    header::CONTENT_SECURITY_POLICY,
                    HeaderValue::from_static(own),
                );
            }
            super::harden_relayed(&mut h);
            assert_eq!(h[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
            h.get(header::CONTENT_SECURITY_POLICY)
                .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
        };
        for ct in [
            Some("text/html; charset=utf-8"),
            Some("image/svg+xml"),
            Some("application/xhtml+xml"),
            None,
        ] {
            assert!(
                csp(ct, None).is_some_and(|c| c.contains("sandbox")),
                "{ct:?}"
            );
        }
        assert_eq!(csp(Some("application/json"), None), None);
        assert_eq!(csp(Some("application/pdf"), None), None);
        // The node's own policy stays.
        assert_eq!(
            csp(Some("text/html"), Some("default-src 'self'")).as_deref(),
            Some("default-src 'self'")
        );
    }

    #[test]
    fn user_header_roundtrip() {
        for s in ["müller", "a b", "x%y", "Ünïcødé@LAB-1"] {
            assert_eq!(super::decode_header(&super::encode_header(s)), s);
        }
        assert!(super::encode_header("müller").is_ascii());
        assert_eq!(super::clean_header("a\nb"), "ab");
    }
}

/// Settings for `flowN6 node` or `FLOW.exe --node`; empty fields leave `net.json` as
/// it is.
#[cfg(feature = "flow")]
#[derive(Debug, Default, Clone)]
pub struct NodeSetup {
    pub name: Option<String>,
    pub port: Option<u16>,
    pub roles: Option<Vec<flown6_net::Role>>,
    /// Shares that are set or replaced (same name).
    pub shares: Vec<flown6_net::Share>,
    /// Processing slots; 0 = automatic ([`flown6_net::config::AUTO_SLOTS`]).
    pub slots: Option<u32>,
    /// Write network mode, sharing and these settings to `net.json`, so that FLOW and
    /// `view --app flow` keep listening in the LAN after this run (`flowN6 node --persist`).
    /// Without it they apply only while the node runs (ADR 0034 addendum 2026-11-27).
    pub persist: bool,
}

#[cfg(feature = "flow")]
impl NodeSetup {
    /// Network mode and sharing on, plus the settings given.
    fn apply(&self, c: &mut NetConfig) {
        c.enabled = true;
        c.serve = true;
        if let Some(n) = &self.name {
            c.name = n.trim().to_string();
        }
        if let Some(p) = self.port {
            c.port = p;
        }
        if let Some(r) = &self.roles {
            let mut r = r.clone();
            r.sort();
            r.dedup();
            c.roles = r;
        }
        if let Some(s) = self.slots {
            c.process_slots = flown6_net::config::clamp_slots(s);
        }
        for s in &self.shares {
            c.shares.retain(|x| !x.name.eq_ignore_ascii_case(&s.name));
            c.shares.push(s.clone());
        }
    }
}

/// `flowN6 node` reports the start of its server itself: the server does not print its own
/// "listening on" or error line as well.
#[cfg(feature = "flow")]
pub(crate) static NODE_REPORTS_START: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// What FLOW (`view --app flow`) with the settings of `opts` shares in the LAN, from `net.json`
/// and `browser.json` as saved: `None` when it listens on `127.0.0.1` only. Shown as a notice
/// when FLOW starts, since a node set up once keeps listening at every start (ADR 0034
/// addendum 2026-11-27).
#[cfg(feature = "flow")]
pub fn lan_sharing(opts: &ViewOptions) -> Option<serde_json::Value> {
    let dir = crate::launcher::config_dir(opts)?.join("net");
    let c = NetConfig::load(&dir);
    if !(c.enabled && c.serve) {
        return None;
    }
    let b = flown6_net::browser::BrowserConfig::load(&dir);
    let browser = (b.enabled && c.has_role(flown6_net::Role::Case)).then_some(b.port);
    Some(serde_json::json!({
        "nodePort": c.port,
        "browserPort": browser,
    }))
}

/// Undoes what [`run_node`] set up when the node does not start: the transient settings are
/// dropped and, with `--persist`, `net.json` gets its previous content back.
#[cfg(feature = "flow")]
struct NodeStart {
    dir: PathBuf,
    /// `Some(previous bytes or None when there was no file)` when `net.json` was written.
    written: Option<Option<Vec<u8>>>,
    started: bool,
}

#[cfg(feature = "flow")]
impl Drop for NodeStart {
    fn drop(&mut self) {
        if self.started {
            return;
        }
        end_transient(&self.dir);
        if let Some(before) = self.written.take() {
            let path = flown6_net::config::config_path(&self.dir);
            let r = match before {
                Some(bytes) => std::fs::write(&path, bytes),
                None => std::fs::remove_file(&path),
            };
            if let Err(e) = r {
                flown6_log::report_any!(e);
                flown6_log::warn!(crate::diag::codes::RESTORE_FAILED);
                flown6_log::say(&format!(
                    "FLOW Node: could not restore {}: {e}",
                    path.display()
                ));
            }
        }
    }
}

/// A node started by [`start_node`].
#[cfg(feature = "flow")]
pub struct RunningNode {
    pub hub: crate::launcher::HubRef,
    /// Name, identifier, fingerprint (short), address, roles, shares, slots, pairing code.
    pub info: serde_json::Value,
}

#[cfg(feature = "flow")]
impl RunningNode {
    /// Stops the server; what the run switched on for itself ends with it.
    pub fn stop(self) {
        if let Some(s) = self
            .hub
            .net
            .node
            .server
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            s.stop();
        }
        refusals::flush_all();
        if let Some(dir) = self.hub.net.dir() {
            // The code file marks a running node (`flowN6 node code`, `node browser`).
            let _ = std::fs::remove_file(dir.join(node::CODE_FILE));
            end_transient(dir);
        }
    }
}

/// Starts a node without a window: switches on network mode and sharing (for this run only, or
/// in `net.json` with [`NodeSetup::persist`]) and starts the server. When the server does not
/// start, nothing of the setup is left behind.
#[cfg(feature = "flow")]
pub fn start_node(
    mut opts: ViewOptions,
    setup: NodeSetup,
) -> Result<RunningNode, crate::ViewError> {
    use crate::ViewError;
    opts.app = crate::App::Flow;
    opts.no_open = true;
    let dir = crate::launcher::config_dir(&opts)
        .ok_or_else(|| ViewError::Input("No configuration folder".into()))?
        .join("net");
    let mut c = NetConfig::load_strict(&dir).map_err(|e| ViewError::Input(e.to_string()))?;
    setup.apply(&mut c);
    c.validate().map_err(ViewError::Input)?;
    let mut start = NodeStart {
        dir: dir.clone(),
        written: None,
        started: false,
    };
    let persist = setup.persist;
    if persist {
        let before = std::fs::read(flown6_net::config::config_path(&dir)).ok();
        c.save(&dir).map_err(|e| ViewError::Other(e.to_string()))?;
        start.written = Some(before);
    } else if let Ok(mut g) = TRANSIENT.write() {
        g.retain(|(d, _)| d != &dir);
        g.push((dir.clone(), setup));
    }
    NODE_REPORTS_START.store(true, std::sync::atomic::Ordering::SeqCst);
    // Memory budget of the cases this node serves: browser access settings first, then the
    // organisation's defaults file, then the machine. A node also processes, so it keeps a share
    // for runs.
    crate::budget::configure(
        crate::budget::browser_config(&opts),
        crate::budget::defaults_file_config(&opts),
        true,
    );
    let hub = crate::launcher::Hub::new(opts)?;
    let server = hub.net.node.server_json();
    if server["running"] != serde_json::json!(true) {
        return Err(ViewError::Input(
            server["error"]
                .as_str()
                .unwrap_or("Node server does not start")
                .to_string(),
        ));
    }
    let id = hub.net.identity().map_err(ViewError::Other)?;
    start.started = true;
    let code = hub
        .net
        .node
        .code
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let cfg = hub.net.config();
    let info = serde_json::json!({
        "name": cfg.name,
        "id": id.fingerprint.id(),
        "fingerprint": id.fingerprint.short(),
        "addr": server["addr"],
        "roles": cfg.roles,
        "shares": cfg.shares,
        "slots": crate::processing::node_slots(&hub),
        "slotsAuto": cfg.process_slots == flown6_net::config::AUTO_SLOTS,
        "pairingCode": code,
        "codeFile": dir.join(node::CODE_FILE).display().to_string(),
        // Network mode and sharing kept in `net.json` after this run (`--persist`).
        "persisted": persist,
    });
    Ok(RunningNode { hub, info })
}

/// Node without a window ([`start_node`]) that blocks until Ctrl+C. `on_ready` gets
/// [`RunningNode::info`].
#[cfg(feature = "flow")]
pub fn run_node(
    opts: ViewOptions,
    setup: NodeSetup,
    on_ready: impl FnOnce(&serde_json::Value),
) -> Result<(), crate::ViewError> {
    let node = start_node(opts, setup)?;
    on_ready(&node.info);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(crate::shutdown_signal());
    node.stop();
    // Cases served to browsers and orchestrators: sidecars back to one plain file.
    #[cfg(feature = "viewer")]
    crate::state::settle_for_exit(std::time::Duration::from_secs(5));
    Ok(())
}
