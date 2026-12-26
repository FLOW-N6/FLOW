//! FLOW Explore, the viewer (section 7 of the implementation guide), plus Processing, FLOW Identify and the
//! FLOW dashboard (ADR 0009, 0014).
//!
//! - [`serve`]: axum server on `127.0.0.1:<free port>` (never any other address) with the frontend
//!   from `web/dist` embedded via rust-embed. The case file is opened read-only;
//!   tags, notes, bookmarks, reports and the overlay setting live in the sidecar
//!   `case.notes.db`. No outgoing connections.
//! - [`export_html`]: static viewer with sql.js (`flowN6 export --format html`), see [`export`].
//!
//! The frontend talks to the data only through an adapter (`web/src/adapter/`): HTTP against
//! this server or sql.js against the exported `case.db` – same signature, no view knows SQL.

pub mod activity;
/// Agent search (ADR 0045): only in the FLOW Explore program (needs `net`).
#[cfg(feature = "viewer")]
pub mod agent;
#[cfg(feature = "viewer")]
pub mod agent_run;
#[cfg(feature = "ai")]
pub mod ai_api;
#[cfg(feature = "analyse")]
pub mod analyse;
pub mod anchors;
pub mod api;
pub mod api_errors;
pub mod assets;
pub mod audit;
/// Memory budget of the process, shared by all open cases.
pub mod budget;
pub mod cache;
pub mod cases;
pub(crate) mod cli_session;
pub mod compress;
pub mod contrib_rounds;
pub mod diag;
pub mod embed_api;
pub mod enrich_api;
pub mod export;
#[cfg(feature = "flow")]
pub mod fall_api;
pub mod files;
#[cfg(feature = "flow")]
pub mod flow;
pub mod folders;
// Query layer (ADR 0081): own crate, under its old module names so that `crate::query::…` stays.
pub use flown6_query::{carved, catalog, content_hits, derived, query, time};
pub mod full_sort;
pub mod hooks;
#[cfg(feature = "imager")]
pub mod imager;
#[cfg(feature = "viewer")]
pub mod index_build;
pub mod inproc;
/// Processing in the supervised child process (ADR 0065).
#[cfg(feature = "processing")]
pub mod isolate;
pub mod launcher;
pub mod lists_api;
#[cfg(feature = "imager")]
pub mod live_api;
pub mod map;
pub mod media;
pub mod model_access;
#[cfg(feature = "net")]
pub mod net;
pub mod pmtiles;
pub mod pool;
pub mod portable;
#[cfg(feature = "flow")]
pub mod portable_api;
#[cfg(feature = "processing")]
pub mod processing;
#[cfg(any(feature = "processing", feature = "flow", feature = "imager"))]
pub mod programs;
pub mod relations;
pub mod report;
pub mod runs;
pub mod similarity_api;
pub mod state;
pub mod store;
/// ffmpeg fetched on request (ADR 0074).
pub mod tools;
#[cfg(feature = "processing")]
pub mod tools_api;
pub mod verification;
pub mod verify_jobs;

pub use export::{DEFAULT_MAX_MEDIA_BYTES, HtmlExportOptions, HtmlExportReport, export_html};
pub use portable::{
    PortableOptions, PortableReport, ViewerSource, export_portable, export_portable_fall,
    finalize_in_place,
};

use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum ViewError {
    #[error("{0}")]
    Case(#[from] flown6_case::CaseError),
    #[error("SQLite: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("Image: {0}")]
    Image(String),
    #[error("{0}")]
    Input(String),
    #[error("{0}")]
    Other(String),
}

impl ViewError {
    /// Error in the input (exit code 1) instead of an internal error (exit code 4).
    pub fn is_input_error(&self) -> bool {
        matches!(
            self,
            ViewError::Case(_) | ViewError::Image(_) | ViewError::Input(_)
        )
    }
}

/// Which of the five programs is running (ADR 0009, 0014). Determines routes and start page.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum App {
    /// FLOW Explore: open and view cases, reports.
    #[default]
    Viewer,
    /// Run the catalog over an image, new case.
    Processing,
    /// FLOW Identify: agentic artifact search (`flowN6 contribute` as a child process).
    Analyse,
    /// FLOW: three or four areas; Processing, FLOW Identify and image creation run inside it (ADR 0020, 0021).
    Flow,
    /// Create a disk image (E01, AFF4, raw) with repair, hashes, verification and pipeline (ADR 0021).
    Imager,
}

impl App {
    /// Name for window titles and output; [`App::as_str`] is the internal identifier.
    pub fn title(self) -> &'static str {
        match self {
            App::Viewer => "FLOW Explore",
            App::Processing => "FLOW Process",
            App::Analyse => "FLOW Identify",
            App::Flow => "FLOW",
            App::Imager => "FLOW Acquire",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            App::Viewer => "viewer",
            App::Processing => "processing",
            App::Analyse => "analyse",
            App::Flow => "flow",
            App::Imager => "imager",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ViewOptions {
    /// Which program is running; the other fields except `catalog` and `config_dir` apply to the viewer.
    pub app: App,
    /// The case file (`case.db`); never written. Empty: start with the case selection ([`launcher`]).
    pub case: PathBuf,
    /// Fixed port; otherwise the system picks a free one.
    pub port: Option<u16>,
    /// Do not open the browser.
    pub no_open: bool,
    /// Image for raw data in the source panel and as second media source.
    pub image: Option<PathBuf>,
    /// Key for an encrypted image (`--unlock`); without a matching key the viewer opens the
    /// case without the image and reports that.
    pub keys: flown6_image::crypt::Keys,
    /// Catalog directory (only needed for raw data from `binary` sources: `.ksy` files).
    pub catalog: Option<PathBuf>,
    /// Hash set (one SHA-256/MD5 per line); `<case>.hashset.txt` applies additionally, if present.
    pub hashset: Option<PathBuf>,
    /// Sidecar (default `case.notes.db` next to the case file).
    pub notes: Option<PathBuf>,
    /// Media store (default `case.media/` next to the case file).
    pub store: Option<PathBuf>,
    /// Author for tags/notes (default: the system's user name).
    pub author: Option<String>,
    /// Storage for "recently opened" (default: the system's configuration folder, `flown6/`).
    pub config_dir: Option<PathBuf>,
    /// Defaults for the settings (default: `flown6-defaults.json` next to the program,
    /// [`launcher::defaults_file`]).
    pub defaults_file: Option<PathBuf>,
    /// Do not use derived structures (schema 5), compute everything live. For comparisons
    /// (both ways must give the same answers) and measurements.
    pub live: bool,
    /// A case folder whose index exists but must be rebuilt (other version, changed exhibit)
    /// is rebuilt on opening. Without it the viewer refuses: for large cases a rebuild takes
    /// hours and replaces the index (also set by [`REBUILD_INDEX_ENV`]).
    pub rebuild_index: bool,
    /// Case folder: open the existing case index as it is, even if it no longer matches the
    /// exhibits (no update, no rebuild). The hub does so while it builds the new index in the
    /// background ([`launcher::Hub`]); the viewer then shows the previous state.
    pub stale_index: bool,
    /// Memory budget, open cases and vector search threads (`flowN6 view --memory-budget-mib`
    /// …); unset values come from the defaults file or the hardware ([`budget`]).
    pub memory: budget::Config,
}

/// Environment variable (`1`) with which FLOW passes the user's confirmation of an index
/// rebuild to the viewer process it starts ([`ViewOptions::rebuild_index`]).
pub const REBUILD_INDEX_ENV: &str = "FLOWN6_REBUILD_INDEX";

impl ViewOptions {
    pub fn new(case: impl Into<PathBuf>) -> ViewOptions {
        ViewOptions {
            case: case.into(),
            ..Default::default()
        }
    }
}

pub type AppRef = api::AppRef;

/// Opens case file, sidecar, image and hash set.
pub fn prepare(opts: &ViewOptions) -> Result<AppRef, ViewError> {
    state::AppState::open_shared(opts)
}

pub fn router(state: AppRef) -> axum::Router {
    api::router(state)
}

/// Error of [`bind_localhost`] in words the user can act on: a busy fixed port is named.
pub fn bind_error(port: Option<u16>, e: std::io::Error) -> ViewError {
    match (port, e.kind()) {
        (Some(p), std::io::ErrorKind::AddrInUse) => ViewError::Input(format!(
            "Port {p} is already in use (another program, or FLOW is already running on it). Choose another port with --port or leave it out."
        )),
        (Some(p), std::io::ErrorKind::PermissionDenied) => ViewError::Input(format!(
            "Port {p} may not be used by this user (ports below 1024 need administrator rights) – choose another one with --port"
        )),
        _ => ViewError::Io(e),
    }
}

/// Binds exclusively to the loopback address `127.0.0.1` (rule 2); port 0 = pick a free one.
pub fn bind_localhost(port: Option<u16>) -> std::io::Result<TcpListener> {
    let l = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port.unwrap_or(0))))?;
    l.set_nonblocking(true)?;
    Ok(l)
}

pub(crate) fn is_wsl() -> bool {
    static WSL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *WSL.get_or_init(|| {
        std::fs::read_to_string("/proc/sys/kernel/osrelease")
            .is_ok_and(|s| s.to_ascii_lowercase().contains("microsoft"))
    })
}

/// Opens the default browser on `url`. With a code for one use, never the access token itself.
pub(crate) fn open_browser(url: &str) {
    let cmd: Option<(&str, Vec<&str>)> = if cfg!(target_os = "windows") {
        Some(("cmd", vec!["/C", "start", "", url]))
    } else if cfg!(target_os = "macos") {
        Some(("open", vec![url]))
    } else if cfg!(unix) && is_wsl() {
        // WSL: Windows default browser; WSL2 forwards 127.0.0.1 to Windows.
        Some(("explorer.exe", vec![url]))
    } else if cfg!(unix) {
        Some(("xdg-open", vec![url]))
    } else {
        None
    };
    if let Some((prog, args)) = cmd {
        let spawned = std::process::Command::new(prog)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        if spawned.is_err() {
            flown6_log::warn!(crate::diag::codes::BROWSER_OPEN_FAILED);
            flown6_log::say(&format!(
                "Could not open the browser; please open {url} manually."
            ));
        }
    }
}

/// Router of the selected program ([`ViewOptions::app`]); in the viewer all requests except
/// `/api/launcher/*` go to the open case ([`router`]).
pub fn hub_router(hub: launcher::HubRef) -> axum::Router {
    let r = launcher::router(hub)
        .layer(axum::middleware::from_fn(api::catch_panic))
        .layer(axum::middleware::from_fn(api_errors::json_errors))
        .layer(axum::middleware::from_fn(default_security_headers));
    if timing_enabled() {
        r.layer(axum::middleware::from_fn(log_timing))
    } else {
        r
    }
}

/// Content security policy of every response that does not set its own (API JSON, CSV, report
/// files, map tiles, errors): nothing in it may run or load anything. Pages of the UI
/// ([`assets`]) and media ([`media`]) set their own. Defence in depth: should evidence content
/// ever be answered with an executable type, a browser that navigates to it (link, new tab)
/// would otherwise run it in the origin of the API.
pub const DEFAULT_CSP: &str = "default-src 'none'; frame-ancestors 'none'; sandbox";

async fn default_security_headers(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::http::{HeaderValue, header};
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    if !h.contains_key(header::CONTENT_SECURITY_POLICY) {
        h.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(DEFAULT_CSP),
        );
    }
    h.entry(header::X_CONTENT_TYPE_OPTIONS)
        .or_insert(HeaderValue::from_static("nosniff"));
    res
}

/// `FLOWN6_TIMING=1` (or a threshold in ms, e.g. `FLOWN6_TIMING=200`): duration of each request
/// above the threshold on stderr, for measurements on large cases (docs/performance.md).
fn timing_threshold_ms() -> Option<u128> {
    let v = std::env::var("FLOWN6_TIMING").ok()?;
    match v.trim() {
        "" | "0" => None,
        "1" => Some(0),
        n => n.parse().ok(),
    }
}

pub(crate) fn timing_enabled() -> bool {
    timing_threshold_ms().is_some()
}

async fn log_timing(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let started = std::time::Instant::now();
    let what = format!(
        "{} {}",
        req.method(),
        req.uri().path_and_query().map(|p| p.as_str()).unwrap_or("")
    );
    let res = next.run(req).await;
    let ms = started.elapsed().as_millis();
    if ms >= timing_threshold_ms().unwrap_or(0) {
        // Developer timing (FLOWN6_TIMING): the request line may name records, terminal only.
        flown6_log::say(&format!(
            "[timing] {ms:>6} ms {} {what}",
            res.status().as_u16()
        ));
    }
    res
}

/// `flowN6 view [case.db]`: starts the server and blocks until Ctrl+C.
/// Started as Processing child process (ADR 0065)? Then run the job and return the exit code.
/// Every program calls this first in `main`.
pub fn maybe_run_worker() -> Option<i32> {
    #[cfg(feature = "processing")]
    {
        isolate::maybe_run_worker()
    }
    #[cfg(not(feature = "processing"))]
    {
        None
    }
}

pub fn serve(opts: ViewOptions) -> Result<(), ViewError> {
    serve_with(opts, |url| {
        flown6_log::say(&format!("FLOW Explore: {url}  (quit with Ctrl+C)"))
    })
}

/// Like [`serve`], but reports the URL to `on_ready` (e.g. for the CLI's `--json` output).
/// The URL contains the access token of this start (`?t=…`, ADR 0086): it is the key to the
/// server, only for the user who started it.
pub fn serve_with(opts: ViewOptions, on_ready: impl FnOnce(&str)) -> Result<(), ViewError> {
    // Before the first case opens: its caches and connections are sized by the budget.
    budget::configure_from(&opts);
    // Bind first: a busy port must fail before a large case is opened (which can take minutes)
    // and before the case is added to "recently opened".
    let listener = bind_localhost(opts.port).map_err(|e| bind_error(opts.port, e))?;
    let hub = launcher::Hub::new(opts.clone())?;
    if let Some(state) = hub.current_state() {
        // The sidecar warning is only settled once the case file's hash is computed.
        std::thread::spawn(move || {
            if let Some(w) = state.notes_warning() {
                flown6_log::warn!(crate::diag::codes::SIDECAR_WARNING);
                flown6_log::say(&format!("Warning: {w}"));
            }
        });
    }
    let addr = listener.local_addr()?;
    // The URL carries the access token once (ADR 0086); the server swaps it for a cookie.
    let token = hub.restrict_hosts(addr.port());
    let url = format!("http://{addr}/?t={token}");
    // The browser gets a code for one use instead: its command line is visible to other users.
    let browser_url = match hub.one_time_code() {
        Some(c) => format!("http://{addr}/?once={c}"),
        None => url.clone(),
    };
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(async move {
        // A case kept by the case node of another machine opens there (ADR 0034).
        #[cfg(feature = "viewer")]
        launcher::open_pending_remote(&hub).await?;
        let listener = tokio::net::TcpListener::from_std(listener)?;
        on_ready(&url);
        if !opts.no_open {
            open_browser(&browser_url);
        }
        axum::serve(listener, hub_router(hub))
            .with_graceful_shutdown(shutdown_signal())
            .await?;
        let _ = tokio::task::spawn_blocking(finish_logs).await;
        // The sidecars back to one plain file (no tags left in `*-wal` only).
        let _ = tokio::task::spawn_blocking(|| {
            state::settle_for_exit(std::time::Duration::from_secs(5))
        })
        .await;
        Ok::<(), ViewError>(())
    })
}

/// Before the program ends in an orderly way: writes what is only counted so far into the logs
/// (repeated refusals in the audit log of a node).
pub fn finish_logs() {
    #[cfg(feature = "flow")]
    net::refusals::flush_all();
}

/// Ctrl+C, or SIGTERM (service stop, `kill`, logout) on Unix: both end the program in an orderly
/// way, so open cases are closed properly ([`state::settle_for_exit`]).
pub(crate) async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
