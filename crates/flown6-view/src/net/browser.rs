//! Browser access to the cases of a case node (ADR 0079).
//!
//! A second listener next to the one for orchestrators: HTTPS on `0.0.0.0:<port>` without a
//! client certificate, for browsers in the LAN. It serves exactly three things:
//! - sign-in (`/api/auth/*`) against LDAP or Active Directory, or as the local administrator of
//!   this node ([`flown6_net::browser`], [`flown6_net::ldap`]),
//! - the list of cases the signed-in person may open (`/api/cases`),
//! - FLOW Explore for one of these cases under `/c/<handle>/…`: the same UI and the same API as
//!   locally, on the state everyone shares who has the case open ([`crate::cases`]).
//!
//! Nothing else of this machine is reachable here: no file system, no settings, no jobs. Who
//! acts travels with each request ([`Actor`]); rights are checked on every request, so a
//! withdrawn grant ends the access at once. The directory is asked again about a signed-in person
//! at most every [`DIRECTORY_RECHECK`] (and when a case is opened after that): a removed or
//! disabled account, or one that lost a group, ends the session ([`confirmed`]).

use super::refusals::{self, Refusal, Repeats};
use super::server::ServerHandle;
use crate::api::{Actor, ApiError, ApiResult, NoLocalPaths};
use crate::launcher::{HubRef, blocking, case_name, user_path};
use axum::extract::{Path as AxPath, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use flown6_net::browser::{
    Access, BrowserConfig, Grant, LdapConfig, LocalAdmin, Person, normalize_login,
};
use flown6_net::ldap::AuthError;
use flown6_net::pairing::LoginThrottle;
use serde::Deserialize;
use serde_json::{Value as J, json};
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tower::ServiceExt;

/// Session cookie. The `__Host-` prefix makes browsers accept it only with `Secure`, `Path=/`
/// and without `Domain`: another host or an unencrypted page of the same name cannot set or
/// overwrite it. Browser access is served over HTTPS only.
const COOKIE: &str = "__Host-flow_session";
/// Sessions held at most; the ones ending first make room.
const MAX_SESSIONS: usize = 4096;
/// Sessions of one sign-in name held at most (several browsers and devices); the one ending
/// first makes room. Without it one account signing in again and again (a script) would push
/// everyone else out of [`MAX_SESSIONS`].
const MAX_SESSIONS_PER_LOGIN: usize = 32;
/// Connections of browsers served at the same time; further ones wait to be accepted. Every
/// connection is a task and a file handle, and the process also needs handles for the case files
/// of every open case.
const MAX_CONNECTIONS: usize = 2048;
/// Requests one browser connection may have open at the same time over HTTP/2 (each tab of a
/// browser shares one connection per server): tiles, list pages, map tiles and long-polls of the
/// agent search side by side. More than the six connections of HTTP/1.1 by far, still a bound
/// per connection; the queries themselves wait for their place in the admission of the case
/// ([`crate::pool::admission`]).
const MAX_STREAMS: u32 = 128;
/// A signed-in directory account is looked up again at most this often (seconds): a removed or
/// disabled account, or one that lost a group, ends its session within this time (ADR 0079
/// addendum 2026-11-27). A balance between the load on the directory server and how fast access
/// is withdrawn.
pub const DIRECTORY_RECHECK: u64 = 10 * 60;
/// The directory could not answer the look-up: the session stays and is asked about again after
/// this many seconds (a directory server that is down for a moment must not sign everyone out).
const DIRECTORY_RETRY: u64 = 60;
/// `browser.json` is checked for changes by another process at most this often; changes made
/// through this process apply at once ([`BrowserRuntime::forget_config`]).
const CONFIG_CHECK: Duration = Duration::from_secs(1);
pub const AUDIT_FILE: &str = "browser-audit.jsonl";
const SESSIONS_FILE: &str = "browser-sessions.json";
/// The audit log is renamed at this size; this many older files are kept
/// (`browser-audit.jsonl.1` is the newest of them).
const AUDIT_ROTATE_BYTES: u64 = 10 << 20;
const AUDIT_KEEP: u32 = 5;

/// Hash of an audit line: SHA-256 over its JSON without the `hash` field (key order as written).
pub fn audit_line_hash(line: &serde_json::Value) -> String {
    use sha2::{Digest, Sha256};
    let mut v = line.clone();
    if let Some(m) = v.as_object_mut() {
        m.remove("hash");
    }
    Sha256::digest(v.to_string().as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// `hash` of the last line of the node audit log (current file, else the newest rotated one);
/// empty for the first line.
fn last_audit_hash(dir: &Path) -> String {
    for name in [AUDIT_FILE.to_string(), format!("{AUDIT_FILE}.1")] {
        let Ok(text) = last_lines(&dir.join(&name)) else {
            continue;
        };
        if let Some(last) = text.lines().rev().find(|l| !l.trim().is_empty()) {
            return serde_json::from_str::<serde_json::Value>(last)
                .ok()
                .and_then(|v| v["hash"].as_str().map(str::to_string))
                .unwrap_or_default();
        }
    }
    String::new()
}

/// The end of a text file with at least its last line: every audit line needs the hash of the one
/// before, and reading a file of up to [`AUDIT_ROTATE_BYTES`] for it would slow down each one.
fn last_lines(file: &Path) -> std::io::Result<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(file)?;
    let len = f.metadata()?.len();
    let mut window = 64u64 << 10;
    loop {
        let start = len.saturating_sub(window);
        f.seek(SeekFrom::Start(start))?;
        let mut b = Vec::new();
        f.by_ref().take(len - start).read_to_end(&mut b)?;
        // Cut in the middle of a line: only what follows its end counts.
        let from = if start == 0 {
            Some(0)
        } else {
            b.iter().position(|c| *c == b'\n').map(|i| i + 1)
        };
        if let Some(from) = from
            && (start == 0 || !b[from..].trim_ascii().is_empty())
        {
            return Ok(String::from_utf8_lossy(&b[from..]).into_owned());
        }
        window = window.saturating_mul(8);
    }
}

/// Checks the chain of a node audit file: each line's `hash` matches its content and `prev`
/// is the `hash` of the line before. Returns the number of lines, or the 1-based line that
/// fails. Lines from before the chain (no `hash`) are counted and skipped.
pub fn verify_audit_file(text: &str, mut prev: String) -> Result<usize, usize> {
    let mut n = 0;
    for (i, l) in text.lines().enumerate() {
        if l.trim().is_empty() {
            continue;
        }
        n += 1;
        let v: serde_json::Value = serde_json::from_str(l).map_err(|_| i + 1)?;
        let Some(hash) = v["hash"].as_str() else {
            continue;
        };
        if v["prev"].as_str() != Some(prev.as_str()) || audit_line_hash(&v) != hash {
            return Err(i + 1);
        }
        prev = hash.to_string();
    }
    Ok(n)
}

/// Renames a full audit log out of the way.
fn rotate_audit(dir: &Path, limit: u64) {
    let file = dir.join(AUDIT_FILE);
    if std::fs::metadata(&file).map_or(true, |m| m.len() < limit) {
        return;
    }
    let numbered = |n: u32| dir.join(format!("{AUDIT_FILE}.{n}"));
    let _ = std::fs::remove_file(numbered(AUDIT_KEEP));
    for n in (1..AUDIT_KEEP).rev() {
        let _ = std::fs::rename(numbered(n), numbered(n + 1));
    }
    let _ = std::fs::rename(&file, numbered(1));
}

/// The newest `limit` lines of the audit log, newest first; also from rotated files.
pub fn audit_tail(dir: &Path, limit: usize) -> Vec<J> {
    let mut out = Vec::new();
    let files = std::iter::once(dir.join(AUDIT_FILE))
        .chain((1..=AUDIT_KEEP).map(|n| dir.join(format!("{AUDIT_FILE}.{n}"))));
    for f in files {
        if out.len() >= limit {
            break;
        }
        let Ok(text) = std::fs::read_to_string(&f) else {
            continue;
        };
        out.extend(
            text.lines()
                .rev()
                .filter_map(|l| serde_json::from_str::<J>(l).ok())
                .take(limit - out.len()),
        );
    }
    out
}

/// UTC time of an audit line, to the second (`2026-11-23T14:05:09Z`).
fn chrono_now() -> String {
    utc_text(unix_now())
}

/// Seconds since 1970 as [`chrono_now`].
fn utc_text(secs: u64) -> String {
    let secs = secs as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (
        doy - (153 * mp + 2) / 5 + 1,
        if mp < 10 { mp + 3 } else { mp - 9 },
    );
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Address of the browser (put into every request by the listener).
#[derive(Clone, Copy, Debug)]
pub struct ClientAddr(pub IpAddr);

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Session {
    person: Person,
    /// Signed in as the local administrator of this node.
    local_admin: bool,
    /// Local administrator: [`admin_tag`] of the password hash at sign-in.
    #[serde(default)]
    admin_tag: String,
    /// Seconds since 1970 (UTC).
    expires: u64,
    /// Directory account: when the directory last confirmed the account and its groups (seconds
    /// since 1970, UTC). Sessions stored by an earlier version have 0 and are looked up at once.
    #[serde(default)]
    checked: u64,
}

pub(super) fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Sessions are kept and stored under the hash of their token: whoever reads the file
/// cannot sign in with it.
fn token_key(token: &str) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// What the listener was started with; a change restarts it.
#[derive(Clone, PartialEq, Eq)]
struct Listening {
    port: u16,
    cert_file: String,
    key_file: String,
}

/// Settings as read from `browser.json`: the file's modification time, when it was last
/// compared, and the settings (shared, not copied per request).
type CachedConfig = (Option<std::time::SystemTime>, Instant, Arc<BrowserConfig>);

#[derive(Default)]
pub struct BrowserRuntime {
    /// Settings as read from `browser.json`: a change by another process
    /// (`flowN6 node browser …`) is taken over within [`CONFIG_CHECK`].
    cfg: RwLock<Option<CachedConfig>>,
    server: Mutex<Option<(ServerHandle, Listening)>>,
    error: Mutex<Option<String>>,
    /// Every request looks its session up here, so it is held only for map operations; the
    /// file is written outside of it ([`BrowserRuntime::persist`]).
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    /// Changes of `sessions`, counted; the number of the state last written to the file.
    changes: std::sync::atomic::AtomicU64,
    written: Mutex<u64>,
    /// Sign-in attempts per (address, sign-in name), plus a generous rate per address.
    throttle: Mutex<LoginThrottle>,
    /// Sessions (by token hash) whose look-up in the directory is under way: one at a time.
    checking: Mutex<HashSet<String>>,
    /// Session (token hash) and case handle whose opening is in the audit log already.
    opened: Mutex<HashSet<(String, String)>>,
}

/// Appends a line with time, `fields` and chain to the audit log in `dir`; whether it was written.
fn append_audit(dir: &Path, fields: J) -> bool {
    /// Serialises lines of the audit log.
    static WRITING: Mutex<()> = Mutex::new(());
    let _g = lock(&WRITING);
    rotate_audit(dir, AUDIT_ROTATE_BYTES);
    let mut line = json!({ "at": chrono_now() });
    if let (Some(l), J::Object(f)) = (line.as_object_mut(), fields) {
        l.extend(f);
    }
    line["prev"] = json!(last_audit_hash(dir));
    let hash = audit_line_hash(&line);
    line["hash"] = json!(hash);
    let mut o = std::fs::OpenOptions::new();
    o.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    let written = o.open(dir.join(AUDIT_FILE)).and_then(|mut f| {
        use std::io::Write;
        writeln!(f, "{line}")?;
        f.sync_data()
    });
    match written {
        Ok(()) => true,
        Err(e) => {
            flown6_log::report_any!(e);
            flown6_log::error!(crate::diag::codes::NODE_AUDIT_FAILED);
            false
        }
    }
}

/// A refused request, or with `n` the line for its repeats ([`refusals`]).
pub(super) fn write_refusal(r: &Refusal, n: Option<Repeats>) -> bool {
    let mut line = json!({
        "event": "change refused (view only)",
        "user": r.user,
        "address": r.ip.map(|i| i.to_string()),
        "case": r.case.display().to_string(),
        "request": r.request,
    });
    if let Some(n) = n {
        line["repeats"] = json!(n.count);
        line["first"] = json!(utc_text(n.first));
        line["last"] = json!(utc_text(n.last));
    }
    append_audit(&r.dir, line)
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl BrowserRuntime {
    /// The settings. Every request asks several times (session, rights, administrators), so
    /// the file's time stamp is compared at most every [`CONFIG_CHECK`] and the settings are
    /// shared instead of copied (grants of many cases, administrators, groups).
    fn config(&self, h: &HubRef) -> Arc<BrowserConfig> {
        let Some(dir) = h.net.dir() else {
            return Arc::default();
        };
        let cached = self.cfg.read().ok().and_then(|g| g.clone());
        if let Some((_, checked, c)) = &cached
            && checked.elapsed() < CONFIG_CHECK
        {
            return c.clone();
        }
        let stamp = std::fs::metadata(flown6_net::browser::config_path(dir))
            .and_then(|m| m.modified())
            .ok();
        if let Some((at, _, c)) = &cached
            && *at == stamp
        {
            if let Ok(mut g) = self.cfg.write() {
                *g = Some((stamp, Instant::now(), c.clone()));
            }
            return c.clone();
        }
        // Not readable right now: keep what was valid instead of switching the access off.
        let c = match BrowserConfig::load_strict(dir) {
            Ok(c) => Arc::new(c),
            Err(_) => return cached.map(|(_, _, c)| c).unwrap_or_default(),
        };
        if let Ok(mut g) = self.cfg.write() {
            *g = Some((stamp, Instant::now(), c.clone()));
        }
        c
    }

    /// The settings were changed by this process: read them again on the next request.
    fn forget_config(&self) {
        if let Ok(mut g) = self.cfg.write() {
            *g = None;
        }
    }

    /// One line in `<config>/net/browser-audit.jsonl`: who signed in from where, who opened
    /// which case, what was refused. Append-only; never contains passwords. Each line carries
    /// `prev` (the hash of the line before, also across rotated files) and `hash` =
    /// SHA-256(`prev` and the line without `hash`): the node audit log of ADR 0091 phase 0.2.
    /// Returns whether the line was written (a sign-in is refused otherwise).
    fn record(
        &self,
        h: &HubRef,
        event: &str,
        user: &str,
        ip: Option<IpAddr>,
        case: Option<&Path>,
    ) -> bool {
        let Some(dir) = h.net.dir() else { return true };
        append_audit(
            dir,
            json!({
                "event": event,
                "user": user,
                "address": ip.map(|i| i.to_string()),
                "case": case.map(|p| p.display().to_string()),
            }),
        )
    }

    /// [`BrowserRuntime::record`] off the async runtime: it waits for the disk (`sync_data`),
    /// and a slow one must not hold up the requests of everybody else.
    async fn record_async(
        h: &HubRef,
        event: &'static str,
        user: &str,
        ip: Option<IpAddr>,
        case: Option<&Path>,
    ) -> bool {
        let (h, user, case) = (h.clone(), user.to_string(), case.map(Path::to_path_buf));
        tokio::task::spawn_blocking(move || {
            h.net
                .node
                .browser
                .record(&h, event, &user, ip, case.as_deref())
        })
        .await
        .unwrap_or(false)
    }

    /// Whether this session has not used the case yet (its opening is still to be recorded).
    fn first_use(&self, session: &str, handle: &str) -> bool {
        let mut g = lock(&self.opened);
        if g.len() > 4096 {
            let live = lock(&self.sessions);
            g.retain(|(s, _)| live.contains_key(s));
        }
        g.insert((session.to_string(), handle.to_string()))
    }

    /// The opening could not be recorded: the next request tries again.
    fn not_opened(&self, session: &str, handle: &str) {
        lock(&self.opened).remove(&(session.to_string(), handle.to_string()));
    }

    fn session(&self, token: &str) -> Option<Arc<Session>> {
        let key = token_key(token);
        let mut g = lock(&self.sessions);
        match g.get(&key) {
            Some(s) if s.expires > unix_now() => Some(s.clone()),
            Some(_) => {
                g.remove(&key);
                None
            }
            None => None,
        }
    }

    /// Writes the sessions to `net/browser-sessions.json` (owner only), so that a restart
    /// of the node does not sign everyone out. Called after a change with the state as it was
    /// right after the change (`snapshot`, cheap: the sessions are shared) and its number;
    /// the file is written outside the lock every request takes, and a state older than the one
    /// already written is skipped, so concurrent sign-ins cannot overwrite a newer state.
    fn persist(&self, dir: Option<&Path>, change: u64, snapshot: Vec<(String, Arc<Session>)>) {
        let Some(dir) = dir else { return };
        let mut written = lock(&self.written);
        if *written >= change {
            return;
        }
        let map: HashMap<&str, &Session> =
            snapshot.iter().map(|(k, s)| (k.as_str(), &**s)).collect();
        let text = serde_json::to_vec(&map).unwrap_or_default();
        let file = dir.join(SESSIONS_FILE);
        let tmp = dir.join(format!("{SESSIONS_FILE}.tmp"));
        let mut o = std::fs::OpenOptions::new();
        o.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let saved = o
            .open(&tmp)
            .and_then(|mut f| {
                use std::io::Write;
                f.write_all(&text)
            })
            .and_then(|()| std::fs::rename(&tmp, &file));
        if saved.is_ok() {
            *written = change;
        }
    }

    /// Number and copy of the state after a change; caller holds `self.sessions`.
    fn changed(&self, g: &HashMap<String, Arc<Session>>) -> (u64, Vec<(String, Arc<Session>)>) {
        use std::sync::atomic::Ordering;
        let n = self.changes.fetch_add(1, Ordering::SeqCst) + 1;
        (n, g.iter().map(|(k, s)| (k.clone(), s.clone())).collect())
    }

    #[cfg(test)]
    fn save_sessions(&self, dir: Option<&Path>) {
        let (n, snap) = self.changed(&lock(&self.sessions));
        self.persist(dir, n, snap);
    }

    /// Takes over the sessions a previous run of the node left, without the expired ones.
    fn load_sessions(&self, dir: Option<&Path>) {
        let Some(dir) = dir else { return };
        let Ok(text) = std::fs::read(dir.join(SESSIONS_FILE)) else {
            return;
        };
        let Ok(stored) = serde_json::from_slice::<HashMap<String, Session>>(&text) else {
            return;
        };
        let now = unix_now();
        let mut g = lock(&self.sessions);
        for (k, s) in stored {
            if s.expires > now && g.len() < MAX_SESSIONS {
                g.entry(k).or_insert_with(|| Arc::new(s));
            }
        }
    }

    fn end_session(&self, dir: Option<&Path>, token: &str) -> Option<Arc<Session>> {
        self.end_session_key(dir, &token_key(token))
    }

    /// Ends the session stored under `key` (the hash of its token).
    fn end_session_key(&self, dir: Option<&Path>, key: &str) -> Option<Arc<Session>> {
        let mut g = lock(&self.sessions);
        let s = g.remove(key);
        if s.is_some() {
            let (n, snap) = self.changed(&g);
            drop(g);
            self.persist(dir, n, snap);
        }
        s
    }

    /// Replaces the session under `key` if it is still there (not signed out meanwhile).
    fn replace_session(&self, dir: Option<&Path>, key: &str, s: Arc<Session>) -> bool {
        let mut g = lock(&self.sessions);
        let Some(cur) = g.get_mut(key) else {
            return false;
        };
        *cur = s;
        let (n, snap) = self.changed(&g);
        drop(g);
        self.persist(dir, n, snap);
        true
    }

    fn start_session(&self, dir: Option<&Path>, s: Session) -> String {
        let token: String = flown6_net::random_bytes::<32>()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let mut g = lock(&self.sessions);
        let now = unix_now();
        g.retain(|_, s| s.expires > now);
        // The same person's sessions first, then everyone's: whoever ends first makes room.
        let login = s.person.login.clone();
        let mut own: Vec<(u64, String)> = g
            .iter()
            .filter(|(_, x)| x.person.login == login)
            .map(|(k, x)| (x.expires, k.clone()))
            .collect();
        if own.len() >= MAX_SESSIONS_PER_LOGIN {
            own.sort();
            for (_, k) in own.iter().take(own.len() + 1 - MAX_SESSIONS_PER_LOGIN) {
                g.remove(k);
            }
        }
        while g.len() >= MAX_SESSIONS {
            let Some(first) = g
                .iter()
                .min_by_key(|(_, s)| s.expires)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            g.remove(&first);
        }
        g.insert(token_key(&token), Arc::new(s));
        let (n, snap) = self.changed(&g);
        drop(g);
        self.persist(dir, n, snap);
        token
    }

    fn status_json(&self) -> J {
        let s = lock(&self.server);
        json!({
            "running": s.is_some(),
            "addr": s.as_ref().map(|(s, _)| s.addr.to_string()),
            "error": lock(&self.error).clone(),
        })
    }
}

// ------------------------------------------------------------------ Listener

/// Is browser access wanted on this machine right now?
fn wanted(h: &HubRef, b: &BrowserConfig) -> bool {
    // Asked on every request: look, do not copy.
    b.enabled
        && h.net
            .with_config(|c| c.enabled && c.serve && c.has_role(flown6_net::Role::Case))
}

/// Starts, restarts or stops the listener according to the settings.
pub fn apply(hub: &HubRef) {
    let rt = &hub.net.node.browser;
    let b = rt.config(hub);
    let want = wanted(hub, &b);
    let listening = Listening {
        port: b.port,
        cert_file: b.cert_file.clone(),
        key_file: b.key_file.clone(),
    };
    let mut g = lock(&rt.server);
    if g.as_ref().is_some_and(|(_, l)| !want || *l != listening)
        && let Some((s, _)) = g.take()
    {
        s.stop();
    }
    if !want && let Some(dir) = hub.net.dir() {
        refusals::flush_dir(dir);
    }
    if !want {
        // Switched off: everyone is signed out.
        let mut s = lock(&rt.sessions);
        let had = !s.is_empty();
        s.clear();
        // A write of an earlier state that is still under way must not bring them back.
        *lock(&rt.written) = rt.changes.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        if let Some(dir) = hub.net.dir()
            && (had || dir.join(SESSIONS_FILE).exists())
        {
            let _ = std::fs::remove_file(dir.join(SESSIONS_FILE));
        }
        drop(s);
        *lock(&rt.error) = None;
        return;
    }
    if g.is_none() {
        match start(hub, &b) {
            Ok(s) => {
                rt.load_sessions(hub.net.dir());
                flown6_log::info!(crate::diag::codes::BROWSER_ACCESS_LISTENING);
                flown6_log::say(&format!(
                    "FLOW browser access listening on https://{}",
                    s.addr
                ));
                *g = Some((s, listening));
                *lock(&rt.error) = None;
            }
            Err(e) => {
                flown6_log::error!(crate::diag::codes::BROWSER_ACCESS_FAILED);
                flown6_log::say(&format!("FLOW browser access: {e}"));
                *lock(&rt.error) = Some(e);
            }
        }
    }
}

/// Raises the soft limit of open files to the hard limit (Unix). Many systems start programs
/// with 1024, which a server reaches quickly: every browser connection is one, and every pooled
/// connection to a case holds the case file and its sidecar (with write-ahead log) open, for
/// every open case.
fn raise_open_files_limit() {
    #[cfg(unix)]
    {
        let mut lim = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: `getrlimit`/`setrlimit` only read or fill the passed structure.
        unsafe {
            if libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) == 0 && lim.rlim_cur < lim.rlim_max {
                // macOS refuses more than OPEN_MAX for the soft limit even with an unlimited hard
                // limit; 65536 is enough for this server and accepted everywhere.
                let want = lim.rlim_max.min(65_536).max(lim.rlim_cur);
                lim.rlim_cur = want;
                let _ = libc::setrlimit(libc::RLIMIT_NOFILE, &lim);
            }
        }
    }
}

/// Names of this machine for the browser certificate: host name (and the node's name, if it
/// is a valid host name), `localhost`, the loopback addresses and the address of the interface
/// that leads into the network. No packet is sent to find the latter (a UDP socket is only
/// connected, which picks the route).
fn browser_names(node_name: &str) -> Vec<String> {
    let dns = |s: &str| {
        !s.is_empty()
            && s.len() <= 253
            && s.split('.').all(|l| {
                !l.is_empty()
                    && l.len() <= 63
                    && !l.starts_with('-')
                    && !l.ends_with('-')
                    && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
    };
    let mut out = vec!["localhost".to_string(), "127.0.0.1".into(), "::1".into()];
    for n in [crate::runs::host_name(), node_name.trim().to_string()] {
        let n = n.to_ascii_lowercase();
        if dns(&n) {
            out.push(n);
        }
    }
    let primary = std::net::UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| s.connect("192.0.2.1:9").map(|_| s))
        .and_then(|s| s.local_addr());
    if let Ok(a) = primary
        && !a.ip().is_unspecified()
    {
        out.push(a.ip().to_string());
    }
    out
}

fn start(hub: &HubRef, b: &BrowserConfig) -> Result<ServerHandle, String> {
    let port = b.port;
    let listener = super::server::bind(port, || format!("Port {port} is in use"))?;
    serve_on(hub, listener)
}

/// Serves browser access on an already bound `listener` with the TLS settings of
/// `browser.json`. [`apply`] binds `0.0.0.0:<port>`; tests pass a listener on `127.0.0.1`.
#[doc(hidden)]
pub fn serve_on(hub: &HubRef, listener: std::net::TcpListener) -> Result<ServerHandle, String> {
    raise_open_files_limit();
    let b = hub.net.node.browser.config(hub);
    // Without a certificate of the organisation: a self-signed one that names this machine and
    // can be trusted on the clients ([`flown6_net::identity::browser_certificate`]); the node's
    // own identity (pinned by orchestrators) names no host and is valid for centuries.
    let identity = match (b.cert_file.trim().is_empty(), hub.net.dir()) {
        (true, Some(dir)) => {
            match flown6_net::identity::browser_certificate(
                dir,
                &browser_names(&hub.net.config().name),
                crate::time::now_ms(),
            ) {
                Ok(id) => std::sync::Arc::new(id),
                Err(e) => {
                    flown6_log::report_any!(e);
                    flown6_log::warn!(crate::diag::codes::BROWSER_CERT_FALLBACK);
                    flown6_log::say(&format!(
                        "FLOW browser access: own certificate not created ({e}); using the node certificate."
                    ));
                    hub.net.identity()?
                }
            }
        }
        _ => hub.net.identity()?,
    };
    let tls = flown6_net::tls::browser_server_config(&identity, &b.cert_file, &b.key_file)
        .map_err(|e| e.to_string())?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    // Many people: TLS handshakes and the encoding of answers run on the listener's threads (the
    // queries themselves on the blocking pool), so they grow with the machine.
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(4, 16);
    super::server::serve(
        "flown6-browser",
        super::server::Limits {
            connections: MAX_CONNECTIONS,
            workers,
            streams: MAX_STREAMS,
        },
        listener,
        tls,
        router(hub.clone()),
        |_, remote| Some(ClientAddr(remote.ip())),
    )
}

// ------------------------------------------------------------------ Router

/// Everything a browser can reach. Also used directly by the tests (without TLS).
pub fn router(hub: HubRef) -> Router {
    crate::assets::prewarm();
    Router::new()
        .route("/api/auth/login", post(login))
        .route("/api/auth/logout", post(logout))
        .route("/api/launcher/status", get(portal_status))
        .route("/api/launcher/settings", post(portal_settings))
        .route("/api/cases", get(cases))
        .route("/c/{handle}", get(case_root))
        .route("/c/{handle}/", any(case_index))
        .route("/c/{handle}/{*rest}", any(case_any))
        .fallback(crate::assets::static_asset)
        .layer(middleware::from_fn(super::server::body_deadline))
        .layer(middleware::from_fn(guard))
        // Only here, not in the case router: browsers of server mode sit across a network, where
        // a 3.5 MB meta answer shrinking 7× saves far more time than compressing costs. The local
        // viewer listens on 127.0.0.1 only; there compression would be pure CPU (measured: meta
        // +35 ms, map +15 ms per request). Covers the UI files and every case answer under
        // `/c/<handle>/`, which pass through this router.
        .layer(crate::assets::compression())
        .with_state(hub)
}

fn deny(status: StatusCode, msg: &str, code: &str) -> Response {
    (status, Json(json!({ "error": msg, "code": code }))).into_response()
}

fn login_required() -> Response {
    deny(StatusCode::UNAUTHORIZED, "Please sign in", "login")
}

/// Requests triggered by other web pages are refused, and every answer tells the browser to
/// keep the page to itself.
async fn guard(req: Request, next: Next) -> Response {
    let path = req.uri().path();
    let data = path.contains("/api/") || path.contains("/media/");
    let fetch_site = req
        .headers()
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok());
    if data && fetch_site.is_some_and(|s| s == "cross-site" || s == "same-site") {
        return deny(StatusCode::FORBIDDEN, "Foreign origin", "origin");
    }
    if req.method() != Method::GET && req.method() != Method::HEAD {
        let host = req
            .headers()
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let origin = req
            .headers()
            .get(header::ORIGIN)
            .and_then(|v| v.to_str().ok());
        // A browser always names the origin of a changing request; it must be this page.
        if origin.is_some_and(|o| o != format!("https://{host}")) {
            return deny(StatusCode::FORBIDDEN, "Foreign origin", "origin");
        }
    }
    let mut r = next.run(req).await;
    let h = r.headers_mut();
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    h.insert("x-frame-options", HeaderValue::from_static("SAMEORIGIN"));
    h.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    // Only HTTPS from here on. Browsers ignore it for a certificate they warn about and for
    // addresses given as IP, so the self-signed default is not locked out.
    h.insert(
        header::STRICT_TRANSPORT_SECURITY,
        HeaderValue::from_static("max-age=31536000"),
    );
    r
}

fn token_of(req_headers: &axum::http::HeaderMap) -> Option<String> {
    req_headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == COOKIE)
        .map(|(_, v)| v.to_string())
        .filter(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The session of the request and the key it is stored under, without asking the directory.
fn signed_in(h: &HubRef, headers: &axum::http::HeaderMap) -> Option<(String, Arc<Session>)> {
    // Switched off while the process keeps running (and in-process callers): nobody is in.
    let b = h.net.node.browser.config(h);
    if !wanted(h, &b) {
        return None;
    }
    let token = token_of(headers)?;
    let s = h
        .net
        .node
        .browser
        .session(&token)
        .filter(|s| still_valid(&b, s))?;
    Some((token_key(&token), s))
}

/// The session of the request, confirmed by the directory when its last look-up is older than
/// [`DIRECTORY_RECHECK`]. `wait`: look the person up before answering (opening a case);
/// otherwise the look-up runs beside the request and a session it ends is gone from the next
/// request on, so the directory does not slow down every click.
async fn confirmed(
    h: &HubRef,
    headers: &axum::http::HeaderMap,
    wait: bool,
) -> Option<Arc<Session>> {
    let (key, s) = signed_in(h, headers)?;
    if !recheck_due(h, &s) {
        return Some(s);
    }
    let rt = &h.net.node.browser;
    if wait {
        return recheck(h, &key, s).await;
    }
    if lock(&rt.checking).insert(key.clone()) {
        let (hub, s2) = (h.clone(), s.clone());
        tokio::spawn(async move {
            recheck(&hub, &key, s2).await;
            lock(&hub.net.node.browser.checking).remove(&key);
        });
    }
    Some(s)
}

/// Is a look-up of this session's person in the directory due (and possible)?
fn recheck_due(h: &HubRef, s: &Session) -> bool {
    if s.local_admin || unix_now() < s.checked.saturating_add(DIRECTORY_RECHECK) {
        return false;
    }
    // Without a service account the directory cannot be asked after the sign-in.
    h.net
        .node
        .browser
        .config(h)
        .ldap
        .as_ref()
        .is_some_and(flown6_net::ldap::can_recheck)
}

/// What a look-up in the directory means for a session.
#[derive(Debug, PartialEq)]
enum Verdict {
    /// The account is there with all its groups (perhaps more, or another display name).
    Keep(Person),
    /// The session ends; the reason goes into the audit log.
    End(&'static str),
}

fn judge(before: &Person, now: Option<Person>) -> Verdict {
    let Some(p) = now else {
        return Verdict::End("account removed or disabled");
    };
    let lost = before
        .groups
        .iter()
        .any(|g| !p.groups.iter().any(|x| x.eq_ignore_ascii_case(g)));
    if lost {
        // Rights follow the groups; signing in again shows what is left.
        return Verdict::End("group removed");
    }
    Verdict::Keep(p)
}

/// Looks the person of a session up in the directory and keeps, updates or ends the session.
async fn recheck(h: &HubRef, key: &str, s: Arc<Session>) -> Option<Arc<Session>> {
    let rt = &h.net.node.browser;
    let Some(ldap) = rt.config(h).ldap.clone() else {
        return Some(s);
    };
    let found = flown6_net::ldap::lookup(&ldap, &s.person.login).await;
    let now = unix_now();
    let (verdict, next) = match found {
        Ok(p) => (judge(&s.person, p), now),
        Err(e) => {
            // The reason is for whoever runs this node; the person keeps working meanwhile.
            flown6_log::report_any!(e);
            flown6_log::warn!(crate::diag::codes::DIRECTORY_RECHECK_FAILED);
            flown6_log::say(&format!(
                "FLOW browser access: looking up {} again: {e}",
                s.person.login
            ));
            (
                Verdict::Keep(s.person.clone()),
                now.saturating_sub(DIRECTORY_RECHECK) + DIRECTORY_RETRY,
            )
        }
    };
    match verdict {
        Verdict::Keep(person) => {
            let fresh = Arc::new(Session {
                person,
                checked: next,
                ..(*s).clone()
            });
            rt.replace_session(h.net.dir(), key, fresh.clone())
                .then_some(fresh)
        }
        Verdict::End(why) => {
            if rt.end_session_key(h.net.dir(), key).is_some() {
                refusals::flush_session(key);
                rt.record(
                    h,
                    &format!("session ended ({why})"),
                    &s.person.login,
                    None,
                    None,
                );
            }
            None
        }
    }
}

/// Test aid: makes the last directory look-up of every session `secs` seconds older, as if that
/// time had passed.
#[doc(hidden)]
pub fn age_directory_checks(h: &HubRef, secs: u64) {
    let rt = &h.net.node.browser;
    let mut g = lock(&rt.sessions);
    for s in g.values_mut() {
        let earlier = s.checked.saturating_sub(secs);
        Arc::make_mut(s).checked = earlier;
    }
}

/// Fingerprint of the administrator's stored password hash: a session of the local
/// administrator ends when the password is changed.
fn admin_tag(hash: &str) -> String {
    token_key(hash)[..16].to_string()
}

/// A session lasts only as long as the way it came in: the local administrator must still
/// exist with the same name and password, a directory account needs the directory server.
fn still_valid(b: &BrowserConfig, s: &Session) -> bool {
    if s.local_admin {
        b.admin.as_ref().is_some_and(|a| {
            normalize_login(&a.name) == s.person.login && admin_tag(&a.hash) == s.admin_tag
        })
    } else {
        b.ldap.is_some()
    }
}

fn user_json(h: &HubRef, s: &Session) -> J {
    let admin = s.local_admin || h.net.node.browser.config(h).is_admin(&s.person);
    json!({ "login": s.person.login, "name": s.person.name, "admin": admin })
}

fn cookie(token: &str, max_age: u64) -> HeaderValue {
    HeaderValue::from_str(&format!(
        "{COOKIE}={token}; Path=/; Max-Age={max_age}; HttpOnly; Secure; SameSite=Strict"
    ))
    .unwrap_or_else(|_| HeaderValue::from_static(""))
}

// ------------------------------------------------------------------ Sign-in

#[derive(Deserialize)]
struct LoginRequest {
    user: String,
    password: String,
}

/// Checks name and password: the local administrator first, then the directory.
async fn sign_in(b: &BrowserConfig, user: &str, password: &str) -> Result<Session, AuthError> {
    let expires = unix_now() + u64::from(b.session_hours) * 3600;
    let (cfg, u, p) = (b.clone(), user.to_string(), password.to_string());
    let local = tokio::task::spawn_blocking(move || cfg.check_admin(&u, &p))
        .await
        .unwrap_or(false);
    if local {
        let login = normalize_login(user);
        return Ok(Session {
            person: Person {
                name: login.clone(),
                login,
                dn: String::new(),
                groups: vec![],
            },
            local_admin: true,
            admin_tag: b
                .admin
                .as_ref()
                .map(|a| admin_tag(&a.hash))
                .unwrap_or_default(),
            expires,
            checked: unix_now(),
        });
    }
    let Some(ldap) = &b.ldap else {
        return Err(AuthError::Rejected);
    };
    // The administrator's name belongs to this node: a directory account of the same name
    // would otherwise act under it.
    if b.admin
        .as_ref()
        .is_some_and(|a| normalize_login(&a.name) == normalize_login(user))
    {
        return Err(AuthError::Rejected);
    }
    let person = flown6_net::ldap::authenticate(ldap, user, password).await?;
    Ok(Session {
        person,
        local_admin: false,
        admin_tag: String::new(),
        expires,
        checked: unix_now(),
    })
}

async fn login(
    State(h): State<HubRef>,
    ext: axum::http::Extensions,
    Json(r): Json<LoginRequest>,
) -> Response {
    let rt = &h.net.node.browser;
    let b = rt.config(&h);
    if !wanted(&h, &b) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let ip = ext
        .get::<ClientAddr>()
        .map(|c| c.0)
        .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    if let Err(wait) = lock(&rt.throttle).attempt(ip, &r.user, Instant::now()) {
        let n = wait.as_secs().max(1);
        let mut resp = deny(
            StatusCode::TOO_MANY_REQUESTS,
            &format!(
                "Too many sign-in attempts for this name from this address; please try again in {n} s"
            ),
            "rate_limited",
        );
        if let Ok(v) = HeaderValue::from_str(&n.to_string()) {
            resp.headers_mut().insert(header::RETRY_AFTER, v);
        }
        return resp;
    }
    match sign_in(&b, &r.user, &r.password).await {
        Ok(s) => {
            lock(&rt.throttle).success(ip, &r.user);
            // No sign-in that is not recorded (ADR 0090: records of access block).
            if !BrowserRuntime::record_async(&h, "sign-in", &s.person.login, Some(ip), None).await {
                return deny(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Sign-in is not possible: the audit log of this node cannot be written.",
                    "audit_unavailable",
                );
            }
            let user = user_json(&h, &s);
            let token = rt.start_session(h.net.dir(), s);
            let mut resp = Json(json!({ "user": user })).into_response();
            resp.headers_mut().insert(
                header::SET_COOKIE,
                cookie(&token, u64::from(b.session_hours) * 3600),
            );
            resp
        }
        Err(AuthError::Rejected) => {
            lock(&rt.throttle).wrong(ip, &r.user, Instant::now());
            let typed: String = normalize_login(&r.user).chars().take(64).collect();
            BrowserRuntime::record_async(&h, "sign-in refused", &typed, Some(ip), None).await;
            deny(
                StatusCode::UNAUTHORIZED,
                "Sign-in name or password is wrong",
                "login_failed",
            )
        }
        Err(AuthError::Unavailable(e)) => {
            // The reason is for whoever runs this node, not for the person at the browser.
            flown6_log::warn!(crate::diag::codes::DIRECTORY_UNAVAILABLE);
            flown6_log::say(&format!("FLOW browser access: {e}"));
            deny(
                StatusCode::SERVICE_UNAVAILABLE,
                "The directory server cannot be reached right now; please tell the administrator",
                "directory",
            )
        }
    }
}

async fn logout(State(h): State<HubRef>, headers: axum::http::HeaderMap) -> Response {
    if let Some(t) = token_of(&headers)
        && let Some(s) = h.net.node.browser.end_session(h.net.dir(), &t)
    {
        let key = token_key(&t);
        let _ = tokio::task::spawn_blocking(move || refusals::flush_session(&key)).await;
        BrowserRuntime::record_async(&h, "sign-out", &s.person.login, None, None).await;
    }
    let mut resp = StatusCode::NO_CONTENT.into_response();
    resp.headers_mut().insert(header::SET_COOKIE, cookie("", 0));
    resp
}

// ------------------------------------------------------------------ Entry page

fn settings_file(h: &HubRef, login: &str) -> Option<PathBuf> {
    // The sign-in name becomes a file name: only what cannot leave the folder. A name that had
    // to be changed gets a hash of the original, so "müller" and "möller" do not share a file.
    let safe: String = login
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut safe = safe.trim_matches('.').to_string();
    if !safe.is_empty() && safe != login {
        safe = format!("{safe}-{}", &token_key(login)[..12]);
    }
    (!safe.is_empty()).then(|| {
        h.net
            .dir()
            .map(|d| d.join("users").join(format!("{safe}.settings.json")))
    })?
}

fn settings_json(h: &HubRef, s: &Session) -> J {
    match settings_file(h, &s.person.login) {
        Some(f) => crate::launcher::personal_settings(&h.base, &f),
        None => json!({}),
    }
}

/// `/api/launcher/status` of the entry page: who is signed in. The UI shows the list of cases.
async fn portal_status(State(h): State<HubRef>, headers: axum::http::HeaderMap) -> Response {
    let Some(s) = confirmed(&h, &headers, false).await else {
        return login_required();
    };
    let hub = h.clone();
    let settings = blocking({
        let s = s.clone();
        move || Ok(settings_json(&hub, &s))
    })
    .await
    .unwrap_or_else(|_| json!({}));
    Json(json!({
        "app": "server",
        "settings": settings,
        "open": null,
        "recent": [],
        "running": [],
        "roots": [],
        "server": { "user": user_json(&h, &s), "name": h.net.config().name },
    }))
    .into_response()
}

async fn save_settings(h: HubRef, s: Arc<Session>, patch: J) -> Response {
    let r = blocking(move || match settings_file(&h, &s.person.login) {
        Some(f) => crate::launcher::save_personal_settings(&f, patch),
        None => Ok(()),
    })
    .await;
    match r {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => e.into_response(),
    }
}

async fn portal_settings(
    State(h): State<HubRef>,
    headers: axum::http::HeaderMap,
    Json(patch): Json<J>,
) -> Response {
    match confirmed(&h, &headers, false).await {
        Some(s) => save_settings(h, s, patch).await,
        None => login_required(),
    }
}

/// Paths of the cases this node offers: the cases it maintains and every case with a grant.
fn offered(h: &HubRef, b: &BrowserConfig) -> Vec<String> {
    let mut v = h.net.config().adopted;
    for g in &b.grants {
        if !v.contains(&g.case) {
            v.push(g.case.clone());
        }
    }
    v
}

/// Is `case` (path text as stored) one of [`offered`]? Without copying the settings.
fn is_offered(h: &HubRef, b: &BrowserConfig, case: &str) -> bool {
    b.grants.iter().any(|g| g.case == case)
        || h.net.with_config(|c| c.adopted.iter().any(|a| a == case))
}

fn access(b: &BrowserConfig, s: &Session, case: &str) -> Access {
    if s.local_admin {
        Access::Work
    } else {
        b.access(&s.person, case)
    }
}

fn may_open(b: &BrowserConfig, s: &Session, case: &str) -> bool {
    access(b, s, case) != Access::None
}

/// Requests of the case API that change nothing although they are not `GET`: queries whose
/// arguments do not fit into an address.
fn reads_only(method: &Method, rest: &str) -> bool {
    method == Method::GET
        || method == Method::HEAD
        || (method == Method::POST
            && matches!(
                rest,
                "api/relations"
                    | "api/relations/evidence"
                    | "api/relations/warm"
                    | "api/enrich/lookup"
                    // CSV of the selected rows: the row numbers do not fit into an address.
                    | "api/artifacts/export.csv"
            ))
        // Asking the agent changes nothing in the case: the model's calls only read, and a
        // conversation is the person's own note. What the agent may not do for a viewer
        // (tagging) is refused where it would happen.
        || (method == Method::POST && rest == "api/agent/sql")
        || (method == Method::POST
            && (rest == "api/agent/runs"
                || (rest.starts_with("api/agent/runs/") && rest.ends_with("/cancel"))))
        || rest.starts_with("api/agent/conversations/")
        // Blurring is a choice of the one looking at the screen and is stored per person in
        // the browser access (`unblur:<login>`), so it changes nothing anyone else sees.
        || (method == Method::POST && rest == "api/settings/unblur")
}

fn case_json(handle: &str, path: &Path) -> J {
    match flown6_case::fall::Fall::open(path) {
        Ok(f) => json!({
            "handle": handle,
            "name": f.manifest.name,
            "reference": f.manifest.reference,
            "exhibits": f.manifest.exhibits.len(),
            "url": format!("/c/{handle}/"),
        }),
        Err(_) => json!({
            "handle": handle,
            "name": case_name(path),
            "url": format!("/c/{handle}/"),
            "missing": !path.exists(),
        }),
    }
}

async fn cases(State(h): State<HubRef>, headers: axum::http::HeaderMap) -> Response {
    let Some(s) = confirmed(&h, &headers, false).await else {
        return login_required();
    };
    let r = blocking(move || {
        let b = h.net.node.browser.config(&h);
        let mut out: Vec<J> = offered(&h, &b)
            .into_iter()
            .filter(|c| may_open(&b, &s, c))
            .map(|c| {
                let p = PathBuf::from(&c);
                let handle = h.net.node.cases.register(&p);
                case_json(&handle, &p)
            })
            .collect();
        out.sort_by_key(|c| c["name"].as_str().unwrap_or("").to_lowercase());
        Ok(Json(json!({ "cases": out })))
    })
    .await;
    match r {
        Ok(j) => j.into_response(),
        Err(e) => e.into_response(),
    }
}

// ------------------------------------------------------------------ A case

fn valid_handle(handle: &str) -> bool {
    !handle.is_empty()
        && handle.len() <= 64
        && handle
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

async fn case_root(AxPath(handle): AxPath<String>) -> Response {
    if !valid_handle(&handle) {
        return StatusCode::NOT_FOUND.into_response();
    }
    axum::response::Redirect::permanent(&format!("/c/{handle}/")).into_response()
}

async fn case_index(
    State(h): State<HubRef>,
    AxPath(handle): AxPath<String>,
    req: Request,
) -> Response {
    in_case(h, handle, String::new(), req).await
}

async fn case_any(
    State(h): State<HubRef>,
    AxPath((handle, rest)): AxPath<(String, String)>,
    req: Request,
) -> Response {
    in_case(h, handle, rest, req).await
}

/// Parts of the case API that change this machine or reach out of it: the language model,
/// its keys and cloud consent, sharing with the catalog project, map sources, and the node-wide
/// identity of device verification (reviewer and its signing key, coverage snapshot, sync with
/// the central DB; ADR 0024 addendum 2026-11-27). Only administrators.
fn administrators_only(method: &Method, rest: &str) -> bool {
    if method == Method::GET || method == Method::HEAD {
        return false;
    }
    const PREFIXES: &[&str] = &[
        "api/agent/config",
        "api/agent/forget-key",
        "api/agent/reset",
        "api/agent/test",
        "api/agent/consent",
        "api/enrich/consent",
        "api/embed/consent",
        "api/contrib/",
        "api/map/config",
        "api/map/online",
        "api/verification/reviewer",
        "api/verification/coverage",
        "api/verification/sync",
    ];
    PREFIXES.iter().any(|p| rest.starts_with(p))
}

/// `/c/<handle>/<rest>`: FLOW Explore for one case.
async fn in_case(h: HubRef, handle: String, rest: String, req: Request) -> Response {
    // The page itself (scripts, styles, fonts) is the same for everyone and holds no data.
    if !(rest.starts_with("api/") || rest.starts_with("media/")) {
        let uri: Uri = format!("/{rest}").parse().unwrap_or_default();
        return crate::assets::static_asset_for(&uri, req.headers());
    }
    // Opening a case asks the directory first when its last answer is older than the interval.
    let opening = rest == "api/launcher/status";
    let Some(s) = confirmed(&h, req.headers(), opening).await else {
        return login_required();
    };
    let b = h.net.node.browser.config(&h);
    // An unknown case and a case of others answer the same: nothing about cases is revealed.
    // Also resolve handles that are not registered yet (e.g. a direct link or open tab after
    // a restart, before `/api/cases` was loaded).
    // Per request only lookups: the list of offered cases is built (and every case path
    // hashed) only for a handle that is not registered yet.
    let path = match h.net.node.cases.path(&handle) {
        Some(p) => Some(p),
        // Looks at every offered case folder, possibly on a slow share: off the async runtime.
        None => {
            let (h, b, handle) = (h.clone(), b.clone(), handle.clone());
            blocking(move || {
                Ok(offered(&h, &b).iter().map(PathBuf::from).find(|p| {
                    let found = crate::cases::handle_of(p) == handle;
                    if found {
                        h.net.node.cases.register(p);
                    }
                    found
                }))
            })
            .await
            .unwrap_or(None)
        }
    };
    let allowed = path.filter(|p| {
        let key = p.display().to_string();
        is_offered(&h, &b, &key) && may_open(&b, &s, &key)
    });
    let Some(path) = allowed else {
        return deny(StatusCode::NOT_FOUND, "Case not found", "no_case");
    };
    let level = access(&b, &s, &path.display().to_string());
    let ip = req.extensions().get::<ClientAddr>().map(|c| c.0);
    // The page asks for the status once when it opens: that is "opened the case". Whoever asks
    // for the data directly opens it just the same. Without the entry there is no access
    // (ADR 0090: records of access block).
    let session = token_of(req.headers())
        .map(|t| token_key(&t))
        .unwrap_or_default();
    let first = h.net.node.browser.first_use(&session, &handle);
    if (first || opening)
        && !BrowserRuntime::record_async(&h, "case opened", &s.person.login, ip, Some(&path)).await
    {
        h.net.node.browser.not_opened(&session, &handle);
        return deny(
            StatusCode::SERVICE_UNAVAILABLE,
            "The case cannot be opened: the audit log of this node cannot be written.",
            "audit_unavailable",
        );
    }
    match rest.as_str() {
        "api/launcher/status" => {
            // Also in the activity log of the case itself.
            {
                let (hub, handle, who) = (h.clone(), handle.clone(), s.person.login.clone());
                let detail = if level == Access::Read {
                    "view only"
                } else {
                    "browser"
                };
                let _ = blocking(move || {
                    let _router = super::casenode::state_for(&hub, &handle)?;
                    if let Some(st) = hub.net.node.cases.state(&handle) {
                        let n = st.notes.lock().unwrap_or_else(|e| e.into_inner());
                        // The node audit log has the opening already (and refuses to go on
                        // without it); a missing entry in the case is at least an event.
                        if let Err(e) = n.log(&who, "case.open", None, Some(detail)) {
                            flown6_log::report_any!(e);
                            flown6_log::error!(
                                crate::diag::codes::ACTIVITY_LOG_FAILED,
                                action = flown6_log::tech("case.open")
                            );
                        }
                    }
                    Ok(())
                })
                .await;
            }
            let hub = h.clone();
            let (s2, p2) = (s.clone(), path.clone());
            let (settings, name) = blocking(move || Ok((settings_json(&hub, &s2), case_name(&p2))))
                .await
                .unwrap_or_else(|_| (json!({}), String::new()));
            return Json(json!({
                "app": "viewer",
                "settings": settings,
                "open": { "path": name, "name": name, "image": null, "remote": false, "handle": handle },
                "indexBuild": null,
                "recent": [],
                "running": [],
                "roots": [],
                "server": { "user": user_json(&h, &s), "name": h.net.config().name, "readOnly": level == Access::Read },
            }))
            .into_response();
        }
        "api/launcher/settings" if req.method() == Method::POST => {
            let body = match axum::body::to_bytes(req.into_body(), 64 << 10).await {
                Ok(b) => b,
                Err(_) => return ApiError::bad("Invalid settings").into_response(),
            };
            return match serde_json::from_slice::<J>(&body) {
                Ok(patch) => save_settings(h, s, patch).await,
                Err(_) => ApiError::bad("Invalid settings").into_response(),
            };
        }
        // The case node keeps the case index up to date; nothing is built for a browser.
        "api/launcher/index-build" => return Json(J::Null).into_response(),
        // Leaving a case needs nothing from the server; the state stays for the others.
        "api/launcher/close" => return StatusCode::NO_CONTENT.into_response(),
        _ => {}
    }
    const NOT_HERE: &[&str] = &[
        "api/launcher/",
        "api/net/",
        "api/node/",
        "api/ai/",
        "api/auth/",
        "api/cases",
    ];
    if NOT_HERE.iter().any(|p| rest.starts_with(p)) {
        return deny(StatusCode::NOT_FOUND, "Unknown endpoint", "not_found");
    }
    if level == Access::Read && !reads_only(req.method(), &rest) {
        if let Some(dir) = h.net.dir() {
            let r = Refusal {
                dir: dir.to_path_buf(),
                session,
                user: s.person.login.clone(),
                ip,
                case: path.clone(),
                request: refusals::kind_of(req.method(), &rest),
            };
            // Off the async runtime: writing a line waits for the disk.
            let _ = tokio::task::spawn_blocking(move || refusals::refuse(r)).await;
        }
        return deny(
            StatusCode::FORBIDDEN,
            "This case is shared with you for viewing only",
            "read_only",
        );
    }
    let admin = s.local_admin || b.is_admin(&s.person);
    if !admin && administrators_only(req.method(), &rest) {
        return deny(
            StatusCode::FORBIDDEN,
            "Only administrators of this server can change this",
            "admin_only",
        );
    }
    let router = {
        let (hub, handle) = (h.clone(), handle.clone());
        match blocking(move || super::casenode::state_for(&hub, &handle)).await {
            Ok(r) => r,
            Err(e) => return e.into_response(),
        }
    };
    let (parts, body) = req.into_parts();
    let pq = match parts.uri.query() {
        Some(q) => format!("/{rest}?{q}"),
        None => format!("/{rest}"),
    };
    let Ok(uri) = pq.parse::<Uri>() else {
        return ApiError::bad("Invalid path").into_response();
    };
    // A fresh request: the path parameters this router matched (`handle`, `rest`) would
    // otherwise be counted again by the case's own routes (`/api/artifacts/{id}`).
    let mut inner = Request::new(body);
    *inner.method_mut() = parts.method;
    *inner.uri_mut() = uri;
    *inner.version_mut() = parts.version;
    *inner.headers_mut() = parts.headers;
    inner.extensions_mut().insert(Actor(s.person.login.clone()));
    inner.extensions_mut().insert(NoLocalPaths);
    inner.extensions_mut().insert(crate::api::Personal);
    if let Some(ip) = ip {
        inner.extensions_mut().insert(ClientAddr(ip));
    }
    let resp = match router.oneshot(inner).await {
        Ok(r) => r,
        Err(never) => match never {},
    };
    // Paths of this machine stay on it (ADR 0079): the case description, the verification
    // overview and error texts name the case by its name, not by where it lies.
    if resp.status().is_client_error()
        || resp.status().is_server_error()
        || rest == "api/meta"
        || rest.starts_with("api/verification")
    {
        let subs = {
            let (hub, case) = (h.clone(), path.clone());
            blocking(move || Ok(local_path_names(&hub, &case)))
                .await
                .unwrap_or_default()
        };
        return without_local_paths(resp, &subs).await;
    }
    resp
}

/// Paths of this machine a response for a browser may name, longest first, with what is shown
/// instead: the case's folder becomes its name, the shares `share:<name>`, the configuration
/// folder and the home folder a neutral mark.
fn local_path_names(h: &HubRef, case: &Path) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![];
    let mut add = |p: &Path, to: String| {
        let forms = [
            Some(p.display().to_string()),
            p.canonicalize().ok().map(|c| c.display().to_string()),
        ];
        for s in forms.into_iter().flatten() {
            if s.len() > 1 && !out.iter().any(|(x, _)| *x == s) {
                out.push((s, to.clone()));
            }
        }
    };
    let dir = if case.is_dir() {
        case.to_path_buf()
    } else {
        case.parent().map(Path::to_path_buf).unwrap_or_default()
    };
    if !dir.as_os_str().is_empty() {
        add(&dir, case_name(case));
    }
    for (name, root) in super::access::roots(h) {
        add(&root, format!("share:{name}"));
    }
    if let Some(c) = crate::launcher::config_dir(&h.base) {
        add(&c, "[configuration]".into());
    }
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        add(Path::new(&home), "~".into());
    }
    out.sort_by_key(|x| std::cmp::Reverse(x.0.len()));
    out
}

/// Replaces the paths of [`local_path_names`] in every text of a JSON response.
async fn without_local_paths(resp: Response, subs: &[(String, String)]) -> Response {
    let json = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|t| t.starts_with("application/json"));
    if !json || subs.is_empty() {
        return resp;
    }
    let (mut parts, body) = resp.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, 256 << 20).await else {
        return ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Response too large".into(),
        )
        .into_response();
    };
    let Ok(mut v) = serde_json::from_slice::<J>(&bytes) else {
        return Response::from_parts(parts, axum::body::Body::from(bytes));
    };
    fn walk(v: &mut J, subs: &[(String, String)]) {
        match v {
            J::String(s) => {
                if subs.iter().any(|(p, _)| s.contains(p.as_str())) {
                    let mut t = s.clone();
                    for (p, to) in subs {
                        t = t.replace(p.as_str(), to);
                    }
                    *s = t;
                }
            }
            J::Array(a) => a.iter_mut().for_each(|x| walk(x, subs)),
            J::Object(o) => o.values_mut().for_each(|x| walk(x, subs)),
            _ => {}
        }
    }
    walk(&mut v, subs);
    parts.headers.remove(header::CONTENT_LENGTH);
    parts.headers.remove(header::ETAG);
    Response::from_parts(parts, axum::body::Body::from(v.to_string()))
}

// ------------------------------------------------------------------ Settings (this machine only)

/// Routes for the settings page in FLOW (`/api/net/browser…`); never reachable for
/// orchestrators or browsers (everything under `/api/net/` is blocked for them).
pub fn settings_routes(r: Router<HubRef>) -> Router<HubRef> {
    r.route("/api/net/browser", get(get_settings).post(set_settings))
        .route("/api/net/browser/test", post(test_sign_in))
        .route("/api/net/browser/audit", get(audit))
}

fn settings_view(h: &HubRef) -> J {
    let rt = &h.net.node.browser;
    let b = rt.config(h);
    let cases: Vec<J> = offered(h, &b)
        .into_iter()
        .map(|c| {
            let p = PathBuf::from(&c);
            json!({
                "path": c,
                "name": case_name(&p),
                "maintained": h.net.config().adopted.contains(&c),
                "principals": b.grants.iter().find(|g| g.case == c).map(|g| g.principals.clone()).unwrap_or_default(),
                "readers": b.grants.iter().find(|g| g.case == c).map(|g| g.readers.clone()).unwrap_or_default(),
            })
        })
        .collect();
    json!({
        "config": b.redacted(),
        "cases": cases,
        "server": rt.status_json(),
        "active": wanted(h, &b),
        "sessions": lock(&rt.sessions).len(),
        "auditFile": h.net.dir().map(|d| d.join(AUDIT_FILE).display().to_string()),
    })
}

async fn get_settings(State(h): State<HubRef>) -> ApiResult<Json<J>> {
    blocking(move || Ok(Json(settings_view(&h)))).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LdapRequest {
    #[serde(flatten)]
    config: LdapConfig,
    /// Keep the stored password of the service account (the page never receives it).
    #[serde(default)]
    keep_bind_password: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdminRequest {
    name: String,
    /// Empty: keep the password.
    #[serde(default)]
    password: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SettingsRequest {
    enabled: Option<bool>,
    port: Option<u16>,
    cert_file: Option<String>,
    key_file: Option<String>,
    session_hours: Option<u32>,
    /// `null` removes the directory server.
    #[serde(default, deserialize_with = "present")]
    ldap: Option<Option<LdapRequest>>,
    /// `null` removes the local administrator.
    #[serde(default, deserialize_with = "present")]
    admin: Option<Option<AdminRequest>>,
    admins: Option<Vec<String>>,
    grants: Option<Vec<Grant>>,
    /// Resources of the node (read when it starts); `null` or 0: automatic.
    #[serde(rename = "memoryBudgetMiB", default, deserialize_with = "present")]
    memory_budget_mib: Option<Option<u64>>,
    #[serde(default, deserialize_with = "present")]
    max_open_cases: Option<Option<usize>>,
    #[serde(default, deserialize_with = "present")]
    vector_search_threads: Option<Option<usize>>,
}

/// Tells a missing field (`None`) apart from `null` (`Some(None)`).
fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

fn clean(v: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for p in v {
        let p = p.trim().to_string();
        if !p.is_empty() && !out.iter().any(|o| o.eq_ignore_ascii_case(&p)) {
            out.push(p);
        }
    }
    out
}

/// Path of a case as the grants store it: the same text the case node uses.
fn case_key(p: &str) -> String {
    let p = user_path(p);
    p.canonicalize().unwrap_or(p).display().to_string()
}

/// Case of a grant as stored ([`case_key`]). A new grant must name a case: a case file or a
/// case folder (`fall.json`); a folder with only `case.db` in it means that file. A typo or a
/// plain folder would otherwise be offered to people as a case that cannot be opened. Grants
/// already stored stay as they are (e.g. a case on a share that is offline right now).
fn grant_case(raw: &str, stored: &[String]) -> ApiResult<String> {
    let key = case_key(raw);
    if stored.contains(&key) {
        return Ok(key);
    }
    let p = user_path(raw);
    if flown6_case::fall::is_fall(&p) || p.is_file() {
        return Ok(key);
    }
    if p.join("case.db").is_file() {
        return Ok(case_key(&p.join("case.db").display().to_string()));
    }
    Err(ApiError::bad(&format!(
        "Not a FLOW case (no case file and no case folder with fall.json): {}",
        p.display()
    )))
}

/// Applies a change to `browser.json` in `dir` (`<config>/net`): reads strictly, checks and
/// saves. Used by the settings page and by `flowN6 node browser`; a running node takes the
/// file over by itself.
pub fn update_file(dir: &Path, patch: J) -> ApiResult<BrowserConfig> {
    let r: SettingsRequest =
        serde_json::from_value(patch).map_err(|e| ApiError::bad(&e.to_string()))?;
    let mut c = BrowserConfig::load_strict(dir).map_err(|e| ApiError::bad(&e.to_string()))?;
    if let Some(v) = r.enabled {
        c.enabled = v;
    }
    if let Some(v) = r.port {
        c.port = v;
    }
    if let Some(v) = r.cert_file {
        c.cert_file = v.trim().to_string();
    }
    if let Some(v) = r.key_file {
        c.key_file = v.trim().to_string();
    }
    if let Some(v) = r.session_hours {
        c.session_hours = v;
    }
    match r.ldap {
        Some(Some(l)) => {
            let mut new = l.config;
            if l.keep_bind_password {
                new.bind_password = c
                    .ldap
                    .as_ref()
                    .map(|o| o.bind_password.clone())
                    .unwrap_or_default();
            }
            c.ldap = Some(new);
        }
        Some(None) => c.ldap = None,
        None => {}
    }
    match r.admin {
        Some(Some(a)) => {
            let hash = if a.password.is_empty() {
                c.admin.as_ref().map(|o| o.hash.clone()).unwrap_or_default()
            } else if a.password.chars().count() < 12 {
                return Err(ApiError::bad(
                    "Local administrator: the password needs at least 12 characters",
                ));
            } else {
                flown6_net::browser::hash_password(&a.password)
            };
            c.admin = Some(LocalAdmin {
                name: a.name.trim().to_string(),
                hash,
            });
        }
        Some(None) => c.admin = None,
        None => {}
    }
    if let Some(v) = r.admins {
        c.admins = clean(v);
    }
    if let Some(v) = r.grants {
        let before: Vec<String> = c.grants.iter().map(|g| g.case.clone()).collect();
        c.grants = v
            .into_iter()
            .filter(|g| !g.case.trim().is_empty())
            .map(|g| {
                Ok(Grant {
                    case: grant_case(&g.case, &before)?,
                    principals: clean(g.principals),
                    readers: clean(g.readers),
                })
            })
            .collect::<ApiResult<Vec<Grant>>>()?;
    }
    // 0 counts as automatic, like an absent key.
    if let Some(v) = r.memory_budget_mib {
        c.memory_budget_mib = v.filter(|&x| x > 0);
    }
    if let Some(v) = r.max_open_cases {
        c.max_open_cases = v.filter(|&x| x > 0);
    }
    if let Some(v) = r.vector_search_threads {
        c.vector_search_threads = v.filter(|&x| x > 0);
    }
    c.validate().map_err(|e| ApiError::bad(&e))?;
    c.save(dir).map_err(|e| ApiError::bad(&e.to_string()))?;
    Ok(c)
}

async fn set_settings(State(h): State<HubRef>, Json(patch): Json<J>) -> ApiResult<Json<J>> {
    blocking(move || {
        let dir = h
            .net
            .dir()
            .ok_or_else(|| ApiError::bad("No configuration folder; network mode needs one."))?;
        if patch["enabled"] == json!(true) {
            // The certificate of this node is needed for the listener.
            h.net.identity().map_err(|e| ApiError::bad(&e))?;
        }
        update_file(dir, patch)?;
        h.net.node.browser.forget_config();
        apply(&h);
        Ok(Json(settings_view(&h)))
    })
    .await
}

/// What a sign-in with these settings gives: who the person is and which cases they would
/// see (`cases`: all cases on offer). Without a running node (`flowN6 node browser --test`).
pub async fn try_sign_in(b: &BrowserConfig, cases: &[String], user: &str, password: &str) -> J {
    match sign_in(b, user, password).await {
        Ok(s) => {
            let seen: Vec<J> = cases
                .iter()
                .filter(|c| may_open(b, &s, c))
                .map(|c| json!({ "case": c, "viewOnly": access(b, &s, c) == Access::Read }))
                .collect();
            json!({
                "ok": true,
                "login": s.person.login,
                "name": s.person.name,
                "dn": s.person.dn,
                "groups": s.person.groups,
                "localAdmin": s.local_admin,
                "admin": s.local_admin || b.is_admin(&s.person),
                "cases": seen,
            })
        }
        Err(e) => json!({ "ok": false, "error": e.to_string() }),
    }
}

/// Cases on offer according to the files in `dir`, without a running node.
pub fn offered_in(dir: &Path, b: &BrowserConfig) -> Vec<String> {
    let mut v = flown6_net::NetConfig::load(dir).adopted;
    for g in &b.grants {
        if !v.contains(&g.case) {
            v.push(g.case.clone());
        }
    }
    v
}

/// The newest lines of the audit log for the settings page.
async fn audit(State(h): State<HubRef>) -> ApiResult<Json<J>> {
    blocking(move || {
        let events = h.net.dir().map(|d| audit_tail(d, 200)).unwrap_or_default();
        Ok(Json(json!({ "events": events })))
    })
    .await
}

/// Tries a sign-in with the saved settings and shows what the directory says about the
/// person: the way to check filters and groups before people depend on them.
async fn test_sign_in(State(h): State<HubRef>, Json(r): Json<LoginRequest>) -> ApiResult<Json<J>> {
    let b = h.net.node.browser.config(&h);
    let cases = offered(&h, &b);
    Ok(Json(try_sign_in(&b, &cases, &r.user, &r.password).await))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn viewing_only_lets_queries_through_and_nothing_else() {
        assert!(reads_only(&Method::GET, "api/artifacts"));
        assert!(reads_only(&Method::HEAD, "media/00"));
        assert!(reads_only(&Method::POST, "api/relations"));
        assert!(reads_only(&Method::POST, "api/relations/evidence"));
        assert!(reads_only(&Method::POST, "api/agent/sql"));
        assert!(reads_only(&Method::POST, "api/agent/runs"));
        assert!(reads_only(&Method::DELETE, "api/agent/conversations/abc"));
        assert!(reads_only(&Method::POST, "api/relations/warm"));
        assert!(reads_only(&Method::POST, "api/settings/unblur"));
        for (m, rest) in [
            (Method::POST, "api/tags"),
            (Method::POST, "api/annotate/query"),
            (Method::POST, "api/annotate/query/1/start"),
            (Method::POST, "api/annotate/runs/1/undo"),
            (Method::POST, "api/notes"),
            (Method::POST, "api/relations/curation"),
            (Method::POST, "api/reports"),
            (Method::POST, "api/lists"),
            // Tagging all hits of a query (counting already prepares a write).
            (Method::POST, "api/annotate/query"),
            (Method::POST, "api/annotate/query/1/start"),
            (Method::POST, "api/annotate/query/1/cancel"),
            (Method::POST, "api/agent/config"),
            (Method::POST, "api/agent/consent"),
            (Method::DELETE, "api/tags/1"),
            (Method::PATCH, "api/tags/1"),
            (Method::PATCH, "api/lists/1"),
            (Method::PUT, "api/artifacts"),
            (Method::DELETE, "api/settings/unblur"),
            (Method::POST, "api/settings/unblur/x"),
        ] {
            assert!(!reads_only(&m, rest), "{m} {rest}");
        }
    }

    #[test]
    fn machine_settings_inside_the_case_api_are_for_administrators() {
        assert!(administrators_only(&Method::POST, "api/agent/config"));
        assert!(administrators_only(&Method::POST, "api/agent/reset"));
        assert!(administrators_only(&Method::POST, "api/agent/consent"));
        assert!(administrators_only(&Method::POST, "api/enrich/consent"));
        assert!(administrators_only(&Method::POST, "api/embed/consent"));
        assert!(administrators_only(&Method::POST, "api/agent/forget-key"));
        assert!(administrators_only(
            &Method::POST,
            "api/contrib/rounds/1/share"
        ));
        // Device verification: one reviewer identity for the node, set by its administrators.
        for rest in [
            "api/verification/reviewer",
            "api/verification/coverage",
            "api/verification/sync",
        ] {
            assert!(administrators_only(&Method::POST, rest), "{rest}");
        }
        // Checking a device stays with everyone who may work on the case.
        for rest in [
            "api/verification/start",
            "api/verification/1/answer",
            "api/verification/1/finish",
        ] {
            assert!(!administrators_only(&Method::POST, rest), "{rest}");
        }
        assert!(!administrators_only(&Method::GET, "api/verification"));
        assert!(!administrators_only(&Method::GET, "api/agent/config"));
        assert!(!administrators_only(&Method::POST, "api/tags"));
    }

    #[test]
    fn invalid_handles_are_rejected_without_panicking() {
        assert!(valid_handle("0123456789abcdef"));
        assert!(!valid_handle(""));
        assert!(!valid_handle("foo\r\nSet-Cookie: a=b"));
        assert!(!valid_handle("../etc"));
    }

    #[test]
    fn a_full_audit_log_is_rotated_and_still_read_newest_first() {
        let d = tempfile::tempdir().unwrap();
        let line = |n: u32| format!("{{\"event\":\"e{n}\"}}\n");
        std::fs::write(d.path().join(AUDIT_FILE), line(1) + &line(2)).unwrap();
        rotate_audit(d.path(), 1 << 20);
        assert!(
            !d.path().join(format!("{AUDIT_FILE}.1")).exists(),
            "small: stays"
        );
        rotate_audit(d.path(), 4);
        assert!(!d.path().join(AUDIT_FILE).exists());
        std::fs::write(d.path().join(AUDIT_FILE), line(3)).unwrap();
        let ev: Vec<String> = audit_tail(d.path(), 2)
            .iter()
            .map(|e| e["event"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(ev, ["e3", "e2"]);
        for _ in 0..10 {
            std::fs::write(d.path().join(AUDIT_FILE), line(9)).unwrap();
            rotate_audit(d.path(), 4);
        }
        let kept = std::fs::read_dir(d.path()).unwrap().count();
        assert_eq!(kept, AUDIT_KEEP as usize, "older files are dropped");
    }

    #[test]
    fn sessions_survive_a_restart_but_not_their_expiry_and_no_token_is_stored() {
        let d = tempfile::tempdir().unwrap();
        let session = |login: &str, expires: u64| Session {
            person: Person {
                login: login.into(),
                ..Default::default()
            },
            local_admin: false,
            admin_tag: String::new(),
            expires,
            checked: 0,
        };
        let a = BrowserRuntime::default();
        let token = a.start_session(Some(d.path()), session("anna", unix_now() + 3600));
        let old = a.start_session(Some(d.path()), session("old", unix_now() + 3600));
        std::sync::Arc::make_mut(lock(&a.sessions).get_mut(&token_key(&old)).unwrap()).expires = 1;
        a.save_sessions(Some(d.path()));
        let stored = std::fs::read_to_string(d.path().join(SESSIONS_FILE)).unwrap();
        assert!(
            !stored.contains(&token),
            "only the hash of the token is stored"
        );

        let b = BrowserRuntime::default();
        b.load_sessions(Some(d.path()));
        assert_eq!(
            b.session(&token).map(|s| s.person.login.clone()),
            Some("anna".into())
        );
        assert!(b.session(&old).is_none());
        assert!(b.end_session(Some(d.path()), &token).is_some());
        let c = BrowserRuntime::default();
        c.load_sessions(Some(d.path()));
        assert!(c.session(&token).is_none(), "signed out stays signed out");
    }

    #[test]
    fn sessions_end_with_the_way_they_came_in() {
        let hash = flown6_net::browser::hash_password("a long enough password");
        let mut b = BrowserConfig {
            admin: Some(LocalAdmin {
                name: "Admin".into(),
                hash: hash.clone(),
            }),
            ..Default::default()
        };
        let admin = Session {
            person: Person {
                login: "admin".into(),
                ..Default::default()
            },
            local_admin: true,
            admin_tag: admin_tag(&hash),
            expires: u64::MAX,
            checked: 0,
        };
        assert!(still_valid(&b, &admin));
        // Session stored by an earlier version (no tag): sign in again.
        let untagged = Session {
            admin_tag: String::new(),
            ..admin.clone()
        };
        assert!(!still_valid(&b, &untagged));
        // New password, renamed or removed administrator.
        b.admin.as_mut().unwrap().hash = flown6_net::browser::hash_password("another one");
        assert!(!still_valid(&b, &admin));
        b.admin.as_mut().unwrap().hash = hash;
        b.admin.as_mut().unwrap().name = "root".into();
        assert!(!still_valid(&b, &admin));
        b.admin = None;
        assert!(!still_valid(&b, &admin));
        // A directory account needs the directory server.
        let person = Session {
            local_admin: false,
            admin_tag: String::new(),
            ..admin
        };
        assert!(!still_valid(&b, &person));
        b.ldap = Some(LdapConfig::default());
        assert!(still_valid(&b, &person));
    }

    #[test]
    fn one_account_signing_in_again_and_again_does_not_push_others_out() {
        let d = tempfile::tempdir().unwrap();
        let session = |login: &str, expires: u64| Session {
            person: Person {
                login: login.into(),
                ..Default::default()
            },
            local_admin: false,
            admin_tag: String::new(),
            expires,
            checked: 0,
        };
        let rt = BrowserRuntime::default();
        let anna = rt.start_session(Some(d.path()), session("anna", unix_now() + 60));
        let mut last = String::new();
        for i in 0..(MAX_SESSIONS_PER_LOGIN as u64 * 3) {
            last = rt.start_session(Some(d.path()), session("script", unix_now() + 3600 + i));
        }
        let g = lock(&rt.sessions);
        let own = g.values().filter(|s| s.person.login == "script").count();
        assert_eq!(own, MAX_SESSIONS_PER_LOGIN);
        assert!(g.contains_key(&token_key(&last)), "the newest stays");
        drop(g);
        assert!(rt.session(&anna).is_some(), "others keep theirs");
        // The file holds the same as memory.
        let stored: HashMap<String, Session> =
            serde_json::from_slice(&std::fs::read(d.path().join(SESSIONS_FILE)).unwrap()).unwrap();
        assert_eq!(stored.len(), MAX_SESSIONS_PER_LOGIN + 1);
    }

    /// A look-up that finds the account with all its groups keeps the session (new groups and a
    /// new display name are taken over); a removed or disabled account or a lost group ends it.
    #[test]
    fn directory_changes_end_or_update_a_session() {
        let alice = |groups: &[&str]| Person {
            login: "alice".into(),
            name: "Alice".into(),
            dn: "uid=alice,dc=x".into(),
            groups: groups.iter().map(|g| g.to_string()).collect(),
        };
        let before = alice(&["cn=Forensics,dc=x", "cn=Case 17,dc=x"]);
        assert_eq!(
            judge(&before, None),
            Verdict::End("account removed or disabled")
        );
        assert_eq!(
            judge(&before, Some(alice(&["cn=Case 17,dc=x"]))),
            Verdict::End("group removed")
        );
        let more = Person {
            name: "Alice Example".into(),
            ..alice(&["CN=forensics,dc=x", "cn=Case 17,dc=x", "cn=New,dc=x"])
        };
        assert_eq!(judge(&before, Some(more.clone())), Verdict::Keep(more));
    }

    /// Sessions written by an earlier version carry no time of the last look-up: they are looked
    /// up at their next request.
    #[test]
    fn stored_sessions_without_a_look_up_time_are_due() {
        let s: Session = serde_json::from_value(json!({
            "person": { "login": "alice", "name": "Alice", "dn": "", "groups": [] },
            "localAdmin": false,
            "expires": u64::MAX,
        }))
        .unwrap();
        assert_eq!(s.checked, 0);
        assert!(unix_now() >= s.checked + DIRECTORY_RECHECK);
    }

    #[test]
    fn audit_time_is_utc_to_the_second() {
        let t = chrono_now();
        assert_eq!(t.len(), 20, "{t}");
        assert!(t.ends_with('Z') && t.as_bytes()[10] == b'T', "{t}");
        assert!(t.as_str() >= "2026-01-01T00:00:00Z", "{t}");
    }
}

#[cfg(test)]
mod audit_chain_tests {
    use super::*;

    #[test]
    fn chain_detects_a_changed_line() {
        let mut lines = Vec::new();
        let mut prev = String::new();
        for (i, who) in ["anna", "ben", "carla"].iter().enumerate() {
            let mut v = json!({"at": i, "event": "sign-in", "user": who, "prev": prev});
            let h = audit_line_hash(&v);
            v["hash"] = json!(h.clone());
            lines.push(v.to_string());
            prev = h;
        }
        let text = lines.join("\n");
        assert_eq!(verify_audit_file(&text, String::new()), Ok(3));
        let changed = text.replacen("\"ben\"", "\"eve\"", 1);
        assert_eq!(verify_audit_file(&changed, String::new()), Err(2));
    }
}
