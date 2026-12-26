//! Start other programs as their own process (ADR 0009, 0014): "Open in FLOW Explore" from
//! Processing and FLOW, plus Processing and FLOW Identify inside FLOW.
//!
//! First the desktop program next to this one is looked for (portable app: `FLOW-Explore.exe` etc.),
//! otherwise the command line (`flowN6 view --app …`). The started program keeps running even if
//! this one is closed.

use crate::api::{ApiError, ApiResult};
use crate::launcher::HubRef;
use axum::Json;
use axum::extract::State;
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// A program that can be started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Program {
    Viewer,
    Processing,
    Analyse,
}

impl Program {
    pub const ALL: [Program; 3] = [Program::Viewer, Program::Processing, Program::Analyse];

    pub fn id(self) -> &'static str {
        match self {
            Program::Viewer => "viewer",
            Program::Processing => "processing",
            Program::Analyse => "analyse",
        }
    }

    pub fn from_id(id: &str) -> Option<Program> {
        Program::ALL.into_iter().find(|p| p.id() == id)
    }

    pub fn title(self) -> &'static str {
        match self {
            Program::Viewer => "FLOW Explore",
            Program::Processing => "FLOW Process",
            Program::Analyse => "FLOW Identify",
        }
    }

    /// File names of the desktop programs: in the ZIP (ADR 0009) and from `cargo build`.
    fn stems(self) -> [&'static str; 2] {
        match self {
            Program::Viewer => ["FLOW-Explore", "flow-explore"],
            Program::Processing => ["FLOW-Process", "flow-process"],
            Program::Analyse => ["FLOW-Identify", "flow-identify"],
        }
    }

    /// Value for `flowN6 view --app …`.
    fn cli_app(self) -> &'static str {
        match self {
            Program::Viewer => "viewer",
            Program::Processing => "processing",
            Program::Analyse => "agent",
        }
    }
}

/// How a program is started: its own desktop program or `flowN6 view`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub path: PathBuf,
    pub cli: bool,
}

/// Desktop program next to `exe`, otherwise the CLI (`exe` itself if it is `flowN6`, or next to it).
pub fn find_in(exe: &Path, program: Program) -> Option<Launch> {
    let dir = exe.parent()?;
    let suffix = std::env::consts::EXE_SUFFIX;
    for stem in program.stems() {
        let p = dir.join(format!("{stem}{suffix}"));
        if p.is_file() {
            return Some(Launch {
                path: p,
                cli: false,
            });
        }
    }
    if exe
        .file_stem()
        .is_some_and(|s| s.eq_ignore_ascii_case("flowN6"))
    {
        return Some(Launch {
            path: exe.to_path_buf(),
            cli: true,
        });
    }
    let cli = dir.join(format!("flowN6{suffix}"));
    cli.is_file().then_some(Launch {
        path: cli,
        cli: true,
    })
}

pub fn find(program: Program) -> Option<Launch> {
    find_in(&std::env::current_exe().ok()?, program)
}

/// Arguments for the program. `flowN6 view` opens the browser only if this program may.
pub fn args(
    program: Program,
    cli: bool,
    case: Option<&Path>,
    image: Option<&Path>,
    catalog: Option<&Path>,
    no_open: bool,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![];
    if cli {
        args.push("view".into());
        if program != Program::Viewer {
            args.extend(["--app".into(), program.cli_app().into()]);
        }
    }
    // Never let paths be read as an option (`-x.db`): see `arg_path`.
    let path = |p: &Path| crate::launcher::arg_path(p).into_os_string();
    if let Some(c) = case {
        args.push(path(c));
    }
    if let Some(p) = image {
        args.extend(["--image".into(), path(p)]);
    }
    if let Some(p) = catalog {
        args.extend(["--catalog".into(), path(p)]);
    }
    if cli && no_open {
        args.push("--no-open".into());
    }
    args
}

/// Starts the program as its own process; a thread waits for its end (no zombie).
pub fn spawn(
    h: &HubRef,
    program: Program,
    case: Option<&Path>,
    image: Option<&Path>,
) -> ApiResult<()> {
    spawn_with(h, program, case, image, false, |_| {}).map(|_| ())
}

/// What a started program reports to [`spawn_with`].
#[derive(Debug, Clone, PartialEq, Eq)]
enum ChildEvent {
    /// The address (with access token) a started CLI (`flowN6 view --json`) reports.
    Url(String),
    /// The process ended. `error`: it failed before reporting an address (exit status not 0),
    /// with the last line it wrote to stderr (the reason, e.g. "file is not a database").
    Exit { error: Option<String> },
}

/// Longest stderr line kept as the reason of a failed start.
const MAX_REASON: usize = 2_000;

/// The reason a CLI gives on stderr, without its program prefix (`flowN6: …`) and the
/// `caused by:` lines, which only repeat the cause.
fn reason_of(lines: &[String]) -> Option<String> {
    let main = lines
        .iter()
        .rev()
        .find(|l| !l.trim().is_empty() && !l.trim_start().starts_with("caused by:"))
        .or_else(|| lines.iter().rev().find(|l| !l.trim().is_empty()))?;
    let t = main.trim();
    let t = t.strip_prefix("flowN6:").unwrap_or(t).trim();
    let t = t.strip_prefix("Error:").unwrap_or(t).trim();
    let mut t = t.to_string();
    if t.len() > MAX_REASON {
        let mut cut = MAX_REASON;
        while !t.is_char_boundary(cut) {
            cut -= 1;
        }
        t.truncate(cut);
        t.push('…');
    }
    Some(t)
}

/// Like [`spawn`]; `on_event` gets the address as soon as a started CLI (`flowN6 view --json`)
/// reports it, and the end of the process (with the reason if it failed before reporting an
/// address). Returns whether the CLI was started.
fn spawn_with(
    h: &HubRef,
    program: Program,
    case: Option<&Path>,
    image: Option<&Path>,
    rebuild_index: bool,
    on_event: impl Fn(ChildEvent) + Send + 'static,
) -> ApiResult<bool> {
    let Some(l) = find(program) else {
        return Err(ApiError::bad(&format!(
            "{} not found next to the program.",
            program.title()
        )));
    };
    let catalog = h.catalog_root(None);
    let mut cmd = Command::new(&l.path);
    // The user's confirmation (FLOW asked); the desktop program takes no such argument.
    if rebuild_index {
        cmd.env(crate::REBUILD_INDEX_ENV, "1");
    } else {
        cmd.env_remove(crate::REBUILD_INDEX_ENV);
    }
    // Every started program makes its own access token (ADR 0086), reported in its URL.
    cmd.env_remove(crate::launcher::LOCAL_TOKEN_ENV);
    // A configuration folder chosen at the start (`--config`) goes along: the started program
    // must see the same network mode (case nodes, ADR 0034) and settings.
    if h.base.config_dir.is_some()
        && let Some(dir) = crate::launcher::config_dir(&h.base)
    {
        cmd.env("FLOWN6_CONFIG_DIR", dir);
    }
    if l.cli {
        // One JSON line with the URL (with the program's access token, ADR 0086) on stdout:
        // this lets a running viewer be found and opened again.
        cmd.arg("--json");
    }
    cmd.args(args(
        program,
        l.cli,
        case,
        image,
        catalog.as_deref(),
        h.base.no_open,
    ))
    .stdin(Stdio::null())
    .stdout(if l.cli { Stdio::piped() } else { Stdio::null() })
    // The reason when the program cannot open the case (otherwise it would end silently).
    .stderr(if l.cli { Stdio::piped() } else { Stdio::null() });
    crate::launcher::no_console_window(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| ApiError::bad(&format!("{} could not be started: {e}", l.path.display())))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let _ = std::thread::Builder::new()
        .name("flown6-child".into())
        .spawn(move || {
            use std::io::BufRead;
            // stderr on its own thread, read to the end (a full pipe would block the program);
            // the last few lines are kept as the reason of a failed start.
            let err_reader = stderr.and_then(|err| {
                std::thread::Builder::new()
                    .name("flown6-child-err".into())
                    .spawn(move || {
                        let mut last: std::collections::VecDeque<String> = Default::default();
                        for line in std::io::BufReader::new(err).lines().map_while(Result::ok) {
                            if last.len() == 8 {
                                last.pop_front();
                            }
                            last.push_back(line);
                        }
                        Vec::from(last)
                    })
                    .ok()
            });
            let mut reported = false;
            if let Some(out) = stdout {
                // Read to the end so the CLI never hangs on a full pipe.
                for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
                    if let Some(url) = serde_json::from_str::<serde_json::Value>(&line)
                        .ok()
                        .and_then(|v| v.get("url").and_then(|u| u.as_str()).map(str::to_owned))
                    {
                        reported = true;
                        on_event(ChildEvent::Url(url));
                    }
                }
            }
            let status = child.wait();
            let lines = err_reader.and_then(|t| t.join().ok()).unwrap_or_default();
            let failed = !reported && !status.as_ref().is_ok_and(|s| s.success());
            let error = failed.then(|| {
                reason_of(&lines).unwrap_or_else(|| match &status {
                    Ok(s) => format!("The program ended unexpectedly ({s})."),
                    Err(e) => format!("The program ended unexpectedly ({e})."),
                })
            });
            on_event(ChildEvent::Exit { error });
        });
    Ok(l.cli)
}

/// Viewers started from here per case file (canonical path), with URL as soon as known.
/// A second click on "Open" starts no further process that reads the same case again
/// (for large cases on slow drives several would otherwise slow each other down).
fn viewers() -> &'static Mutex<HashMap<PathBuf, ViewerEntry>> {
    static V: OnceLock<Mutex<HashMap<PathBuf, ViewerEntry>>> = OnceLock::new();
    V.get_or_init(Default::default)
}

struct ViewerEntry {
    /// Distinguishes starts of the same case: an old process ending does not delete a new entry.
    id: u64,
    url: Option<String>,
    cli: bool,
}

/// A viewer that ended before it reported its address: it could not open the case.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ViewerFailure {
    /// Start number, unique per FLOW process: the UI reports each failure once.
    pub id: u64,
    pub case: String,
    pub error: String,
    pub at_ms: i64,
}

/// Failed starts not yet reported with the answer of `open-viewer` (they failed after it):
/// FLOW's run list carries them (`viewerFailures`), the UI shows each once. Kept for a while
/// only.
fn failures() -> &'static Mutex<Vec<ViewerFailure>> {
    static F: OnceLock<Mutex<Vec<ViewerFailure>>> = OnceLock::new();
    F.get_or_init(Default::default)
}

#[cfg(any(test, feature = "flow"))]
const FAILURE_KEEP_MS: i64 = 10 * 60 * 1000;

/// Recent failed viewer starts (see [`failures`]); FLOW lists them with its runs.
#[cfg(any(test, feature = "flow"))]
pub(crate) fn recent_failures() -> Vec<ViewerFailure> {
    let now = crate::time::now_ms();
    let mut f = failures().lock().unwrap_or_else(|e| e.into_inner());
    f.retain(|x| now.saturating_sub(x.at_ms) < FAILURE_KEEP_MS);
    f.clone()
}

/// How long `open-viewer` waits for the started viewer: most cases report their address within
/// this time (then the answer says "running"), and a case that cannot be opened at all (no case
/// file, damaged beyond salvage) fails within it, so the click gets the reason at once instead
/// of a "starting" message for a window that never appears.
const START_WAIT: Duration = Duration::from_millis(2_500);

#[derive(Deserialize)]
pub(crate) struct OpenViewerRequest {
    case: String,
    #[serde(default)]
    image: Option<String>,
    /// The user confirmed rebuilding the case index (answer to the `409` below).
    #[serde(default, rename = "rebuildIndex")]
    rebuild_index: bool,
}

/// `Some(reason)` if the case folder has an index that opening would rebuild
/// ([`flown6_case::fall::Fall::rebuild_needs_confirmation`]).
pub(crate) fn pending_rebuild(case: &Path) -> Option<String> {
    if !flown6_case::fall::is_fall(case) {
        return None;
    }
    flown6_case::fall::Fall::open(case)
        .ok()?
        .rebuild_needs_confirmation()
}

pub(crate) async fn open_viewer(
    State(h): State<HubRef>,
    Json(req): Json<OpenViewerRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    // Everything on a worker thread: the path checks may wait on a sleeping or network drive,
    // the index check reads the case folder and starting the process blocks too; none of it
    // may hold up the runtime (and with it every other request of FLOW).
    crate::launcher::blocking(move || open_viewer_blocking(&h, req)).await
}

fn open_viewer_blocking(h: &HubRef, req: OpenViewerRequest) -> ApiResult<Json<serde_json::Value>> {
    let case = crate::launcher::user_path(&req.case);
    if !case.is_file() && !flown6_case::fall::is_fall(&case) {
        return Err(ApiError::bad(&format!(
            "Case file not found: {}",
            case.display()
        )));
    }
    let key = std::fs::canonicalize(&case).unwrap_or_else(|_| case.clone());
    let running = {
        let map = viewers().lock().unwrap_or_else(|e| e.into_inner());
        map.get(&key).map(|e| (e.url.clone(), e.cli))
    };
    if let Some((url, cli)) = running {
        // Already running: point the browser at the running viewer again (desktop windows cannot
        // be brought to the front from outside; then the notice remains).
        if let Some(u) = &url
            && !h.base.no_open
        {
            crate::open_browser(&once_url(u));
        }
        let state = if url.is_some() || !cli {
            "running"
        } else {
            "starting"
        };
        // The access token stays here: the UI (possibly an orchestrator over the network)
        // only learns that an address exists.
        let url = url.map(|u| without_token(&u));
        return Ok(Json(json!({ "reused": true, "state": state, "url": url })));
    }
    // A rebuild replaces the index and takes hours for large cases: only when confirmed.
    // `409` with code `conflict`; the UI asks and sends the request again with `rebuildIndex`.
    // Maintained by the case node of another machine (ADR 0034): the started viewer opens it
    // there (the same network configuration, see `spawn_with`), its index is none of ours;
    // a case node out of reach is refused here rather than the case opened locally.
    #[cfg(feature = "viewer")]
    let remote = crate::net::remote::remote_target(&h.net, &case)
        .map_err(|e| ApiError(axum::http::StatusCode::CONFLICT, e))?
        .is_some();
    #[cfg(not(feature = "viewer"))]
    let remote = false;
    if !req.rebuild_index
        && !remote
        && let Some(why) = pending_rebuild(&case)
    {
        return Err(ApiError(
            axum::http::StatusCode::CONFLICT,
            format!("The case index must be rebuilt ({why})."),
        ));
    }
    let mut map = viewers().lock().unwrap_or_else(|e| e.into_inner());
    if map.contains_key(&key) {
        return Ok(Json(
            json!({ "reused": true, "state": "starting", "url": null }),
        ));
    }
    // If the image is gone by now, the case opens without it (raw data in the source panel is then missing).
    let image = req
        .image
        .filter(|s| !s.trim().is_empty())
        .map(|s| crate::launcher::user_path(&s))
        .filter(|p| p.exists());
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let k = key.clone();
    let shown = key.display().to_string();
    let cli = spawn_with(
        h,
        Program::Viewer,
        Some(&case),
        image.as_deref(),
        req.rebuild_index,
        move |ev| record_event(&k, id, &shown, ev),
    )?;
    // Entry before releasing the lock: the child thread waits for it.
    map.insert(key.clone(), ViewerEntry { id, url: None, cli });
    drop(map);
    // FLOW knows the case: it goes into the case list right away, unless it cannot be opened
    // (the viewer remembers it too, but only once it has opened it, which takes a while for
    // large cases). The same path the viewer remembers; not critical if the list cannot be written.
    let remember = || {
        #[cfg(feature = "flow")]
        let _ = crate::launcher::push_recent(
            &h.base,
            case.display().to_string(),
            image.as_ref().map(|p| p.display().to_string()),
        );
    };
    // Only a started CLI reports its address and the reason of a failure; a desktop program shows
    // its own window and messages.
    if !cli {
        remember();
        return Ok(Json(
            json!({ "reused": false, "state": "started", "url": null }),
        ));
    }
    match wait_for_start(&key, id, START_WAIT) {
        StartOutcome::Running(url) => {
            remember();
            Ok(Json(
                json!({ "reused": false, "state": "running", "url": without_token(&url) }),
            ))
        }
        StartOutcome::Failed(error) => Err(ApiError::bad(&format!(
            "FLOW Explore could not open {}: {error}",
            case.display()
        ))),
        StartOutcome::Ended | StartOutcome::Starting => {
            remember();
            Ok(Json(
                json!({ "reused": false, "state": "started", "url": null }),
            ))
        }
    }
}

/// What a started viewer reported: its address goes into its entry; its end removes the entry
/// and, if it failed before reporting an address, is kept as a [`ViewerFailure`].
fn record_event(key: &Path, id: u64, case: &str, ev: ChildEvent) {
    let mut map = viewers().lock().unwrap_or_else(|e| e.into_inner());
    match ev {
        ChildEvent::Url(u) => {
            if let Some(e) = map.get_mut(key).filter(|e| e.id == id) {
                e.url = Some(u);
            }
        }
        ChildEvent::Exit { error } => {
            if map.get(key).is_some_and(|e| e.id == id) {
                map.remove(key);
            }
            if let Some(error) = error {
                // Under the lock of the entries: `wait_for_start` sees the entry gone and the
                // failure listed at the same time.
                let mut f = failures().lock().unwrap_or_else(|e| e.into_inner());
                f.push(ViewerFailure {
                    id,
                    case: case.to_string(),
                    error,
                    at_ms: crate::time::now_ms(),
                });
                let over = f.len().saturating_sub(50);
                f.drain(..over);
            }
        }
    }
}

enum StartOutcome {
    Running(String),
    Failed(String),
    /// Ended without an address and without an error.
    Ended,
    /// Still opening after the wait.
    Starting,
}

/// Waits up to `wait` until the viewer `id` of `key` reports its address or ends. A failure
/// reported here is taken out of [`failures`]: the answer carries it.
fn wait_for_start(key: &Path, id: u64, wait: Duration) -> StartOutcome {
    let until = Instant::now() + wait;
    loop {
        {
            let map = viewers().lock().unwrap_or_else(|e| e.into_inner());
            match map.get(key).filter(|e| e.id == id) {
                Some(e) => {
                    if let Some(u) = &e.url {
                        return StartOutcome::Running(u.clone());
                    }
                }
                None => {
                    let mut f = failures().lock().unwrap_or_else(|e| e.into_inner());
                    return match f.iter().position(|x| x.id == id) {
                        Some(i) => StartOutcome::Failed(f.remove(i).error),
                        None => StartOutcome::Ended,
                    };
                }
            }
        }
        if Instant::now() >= until {
            return StartOutcome::Starting;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// The address of a running program for the browser: with a code for one use from that program
/// instead of its access token, which would be readable in the browser's command line
/// ([`crate::launcher::Hub::one_time_code`]). An older program without codes: as it is.
fn once_url(url: &str) -> String {
    fn ask(url: &str) -> Option<String> {
        use std::io::{Read, Write};
        let (base, token) = url.split_once("/?t=")?;
        let host = base.strip_prefix("http://")?;
        let limit = Duration::from_secs(3);
        let mut s = std::net::TcpStream::connect_timeout(&host.parse().ok()?, limit).ok()?;
        s.set_read_timeout(Some(limit)).ok()?;
        s.set_write_timeout(Some(limit)).ok()?;
        write!(
            s,
            "POST /api/launcher/one-time-code HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .ok()?;
        let mut answer = String::new();
        s.take(64 << 10).read_to_string(&mut answer).ok()?;
        if !answer.starts_with("HTTP/1.1 200") {
            return None;
        }
        let code = answer.split_once("\"code\":\"")?.1.split_once('"')?.0;
        code.bytes()
            .all(|b| b.is_ascii_hexdigit())
            .then(|| format!("{base}/?once={code}"))
    }
    ask(url).unwrap_or_else(|| url.to_string())
}

/// `http://127.0.0.1:<port>/?t=<token>` → `http://127.0.0.1:<port>/`.
fn without_token(url: &str) -> String {
    url.split_once("?t=")
        .map(|(u, _)| u.to_string())
        .unwrap_or_else(|| url.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A viewer that ends with an error before its address is a failure of this start (reported
    /// once, with the answer); one that reported its address and ends is just closed.
    #[test]
    fn start_outcome_follows_the_child() {
        let key = PathBuf::from("/x/start-outcome-test/case.db");
        let insert = |id| {
            viewers().lock().unwrap_or_else(|e| e.into_inner()).insert(
                key.clone(),
                ViewerEntry {
                    id,
                    url: None,
                    cli: true,
                },
            );
        };
        // Still opening after the wait.
        insert(900_001);
        assert!(matches!(
            wait_for_start(&key, 900_001, Duration::from_millis(30)),
            StartOutcome::Starting
        ));
        // Reports its address.
        record_event(
            &key,
            900_001,
            "c",
            ChildEvent::Url("http://127.0.0.1:1/?t=x".into()),
        );
        assert!(matches!(
            wait_for_start(&key, 900_001, Duration::ZERO),
            StartOutcome::Running(u) if u.ends_with("?t=x")
        ));
        record_event(&key, 900_001, "c", ChildEvent::Exit { error: None });
        assert!(matches!(
            wait_for_start(&key, 900_001, Duration::ZERO),
            StartOutcome::Ended
        ));
        // Fails: the answer carries the reason, and only once.
        insert(900_002);
        record_event(
            &key,
            900_002,
            "c",
            ChildEvent::Exit {
                error: Some("file is not a database".into()),
            },
        );
        assert!(matches!(
            wait_for_start(&key, 900_002, Duration::ZERO),
            StartOutcome::Failed(e) if e == "file is not a database"
        ));
        assert!(!recent_failures().iter().any(|f| f.id == 900_002));
        // Fails after the answer: listed for the UI.
        insert(900_003);
        assert!(matches!(
            wait_for_start(&key, 900_003, Duration::ZERO),
            StartOutcome::Starting
        ));
        record_event(
            &key,
            900_003,
            "c",
            ChildEvent::Exit {
                error: Some("late".into()),
            },
        );
        assert!(
            recent_failures()
                .iter()
                .any(|f| f.id == 900_003 && f.error == "late")
        );
    }

    #[test]
    fn reason_is_the_main_error_line() {
        let l = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            reason_of(&l(&[
                "flowN6: SQLite: file is not a database",
                "  caused by: file is not a database"
            ])),
            Some("SQLite: file is not a database".into())
        );
        assert_eq!(
            reason_of(&l(&["Warning: x", "flowN6: Port 7 is in use", ""])),
            Some("Port 7 is in use".into())
        );
        assert_eq!(reason_of(&l(&["", "  "])), None);
        assert_eq!(reason_of(&[]), None);
    }

    #[test]
    fn token_stays_out_of_answers() {
        assert_eq!(
            without_token("http://127.0.0.1:7777/?t=abc"),
            "http://127.0.0.1:7777/"
        );
        assert_eq!(
            without_token("http://127.0.0.1:7777/"),
            "http://127.0.0.1:7777/"
        );
    }

    fn text(v: Vec<OsString>) -> String {
        v.iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn viewer_arguments() {
        let case = Path::new("fall/case.db");
        let image = Path::new("a.E01");
        let catalog = Path::new("catalog");
        let v = Program::Viewer;
        assert_eq!(
            text(args(v, false, Some(case), Some(image), Some(catalog), true)),
            "fall/case.db --image a.E01 --catalog catalog"
        );
        assert_eq!(
            text(args(v, true, Some(case), None, None, true)),
            "view fall/case.db --no-open"
        );
        assert_eq!(
            text(args(v, true, Some(case), None, None, false)),
            "view fall/case.db"
        );
    }

    /// A file name starting with `-` must not become an option in the started program.
    #[test]
    fn paths_never_look_like_options() {
        let v = Program::Viewer;
        assert_eq!(
            text(args(
                v,
                true,
                Some(Path::new("--live")),
                Some(Path::new("-a.E01")),
                Some(Path::new("-k")),
                false
            )),
            format!(
                "view {} --image {} --catalog {}",
                Path::new(".").join("--live").display(),
                Path::new(".").join("-a.E01").display(),
                Path::new(".").join("-k").display()
            )
        );
        assert_eq!(
            text(args(
                v,
                false,
                Some(Path::new("/x/-y.db")),
                None,
                None,
                false
            )),
            "/x/-y.db"
        );
    }

    #[test]
    fn other_programs_arguments() {
        let image = Path::new("a.E01");
        assert_eq!(
            text(args(Program::Processing, true, None, None, None, true)),
            "view --app processing --no-open"
        );
        assert_eq!(
            text(args(Program::Analyse, true, None, Some(image), None, false)),
            "view --app agent --image a.E01"
        );
        assert_eq!(
            text(args(Program::Analyse, false, None, Some(image), None, true)),
            "--image a.E01"
        );
    }

    #[test]
    fn desktop_program_before_cli() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let suffix = std::env::consts::EXE_SUFFIX;
        let hex = dir.path().join(format!("FLOW{suffix}"));
        let touch = |n: &str| std::fs::write(dir.path().join(format!("{n}{suffix}")), b"").ok();
        assert_eq!(find_in(&hex, Program::Viewer), None);
        touch("flowN6");
        let l = find_in(&hex, Program::Viewer).unwrap_or_else(|| panic!("CLI"));
        assert!(l.cli);
        touch("FLOW-Explore");
        let l = find_in(&hex, Program::Viewer).unwrap_or_else(|| panic!("FLOW Explore"));
        assert!(!l.cli);
        assert!(l.path.ends_with(format!("FLOW-Explore{suffix}")));
        // The CLI itself starts every program via `flowN6 view`.
        let cli = dir.path().join(format!("flowN6{suffix}"));
        assert!(find_in(&cli, Program::Processing).is_some_and(|l| l.cli));
    }
}
