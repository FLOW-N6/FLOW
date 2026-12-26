//! Common foundation of the four programs (ADR 0009, 0014): status, file picker, "recently opened"
//! and, depending on [`App`], the routes of the viewer (open/close a case, requests to the open case),
//! of Processing ([`crate::processing`]), of the analysis ([`crate::analyse`]) or of FLOW
//! ([`crate::flow`]).
//!
//! What a program cannot do is not merely hidden: the routes are missing, and in the programs
//! of the desktop app (`desktop/`) the code too (Cargo features `viewer` for FLOW Explore, `processing`, `analyse`
//! for FLOW Identify, `flow`).
//!
//! The viewer's [`Hub`] answers everything under `/api/launcher/` itself and passes all other
//! requests on to the router of a case ([`crate::api`]): to the case its window has open, or,
//! for an address under `/c/<handle>/…`, to the case with that handle ([`crate::cases`]). Several
//! cases can be addressed that way at the same time, each with one state shared by everyone who
//! has it open. Without a case `/api/*` and `/media/*` answer with 409 `no_case`.

use crate::App;
use crate::api::{ApiError, ApiResult, AppRef};
use crate::{ViewError, ViewOptions, assets};
#[cfg(feature = "viewer")]
use crate::{api, state::AppState};
use axum::extract::{Query, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value as J, json};
use std::collections::BTreeMap;
use std::path::{Path as FsPath, PathBuf};
#[cfg(feature = "viewer")]
use std::sync::RwLock;
use std::sync::{Arc, Mutex, OnceLock};
#[cfg(feature = "viewer")]
use tower::ServiceExt;

/// At most this many entries per directory in the file picker.
const MAX_DIR_ENTRIES: usize = 5_000;
/// This many cases `recent.json` remembers (FLOW shows all); FLOW Explore shows the first [`RECENT_SHOWN`].
#[cfg(any(feature = "viewer", feature = "flow"))]
const MAX_RECENT: usize = 200;
const RECENT_SHOWN: usize = 12;

const IMAGE_SUFFIXES: &[&str] = &[
    ".e01", ".ex01", ".s01", ".l01", ".lx01", ".aff4", ".vmdk", ".vhd", ".vhdx", ".qcow2", ".dd",
    ".raw", ".img", ".001", ".tar", ".tgz", ".tar.gz", ".zip", ".ab", ".dmg", ".bin",
];

#[cfg(feature = "viewer")]
#[derive(Clone)]
struct OpenCase {
    /// State of the locally opened case; `None` if the case runs on its case node
    /// (ADR 0034).
    state: Option<AppRef>,
    router: Router,
    path: String,
    name: String,
    image: Option<String>,
}

#[cfg(feature = "viewer")]
impl OpenCase {
    fn local(state: AppRef) -> OpenCase {
        OpenCase {
            router: api::router(state.clone()),
            path: state.opened_path().display().to_string(),
            name: case_name(&state.opened_path()),
            image: state.image_path.as_ref().map(|p| p.display().to_string()),
            state: Some(state),
        }
    }
}

/// Principal of a request that comes over the network from a paired orchestrator
/// (ADR 0034); put into the request by [`crate::net`].
#[derive(Clone, Debug)]
pub struct RemoteUser {
    /// Name of the orchestrator (given at pairing).
    pub orchestrator: String,
    /// User at the orchestrator.
    pub user: String,
    pub fingerprint: String,
}

pub struct Hub {
    pub(crate) base: ViewOptions,
    #[cfg(feature = "viewer")]
    current: RwLock<Option<OpenCase>>,
    /// Case of the start (`flowN6 view <case>`) kept by another case node: opened there by
    /// [`open_pending_remote`] once the runtime runs.
    #[cfg(feature = "viewer")]
    pending_remote: Mutex<Option<PathBuf>>,
    /// Case index built in the background after opening ([`crate::index_build`]).
    #[cfg(feature = "viewer")]
    index_builds: crate::index_build::IndexBuilds,
    /// Cases addressable under `/c/<handle>/…`, next to the one of this window.
    #[cfg(feature = "viewer")]
    open_cases: crate::cases::OpenCases,
    /// The finished router, for requests under `/c/<handle>/…` that are run again without the
    /// prefix ([`scoped`]).
    #[cfg(feature = "viewer")]
    own_router: OnceLock<Router>,
    #[cfg(feature = "processing")]
    pub(crate) jobs: crate::processing::Jobs,
    #[cfg(feature = "flow")]
    pub(crate) cases: crate::flow::CaseCache,
    #[cfg(feature = "imager")]
    pub(crate) imaging: crate::imager::Jobs,
    /// Network mode (ADR 0034).
    #[cfg(feature = "net")]
    pub(crate) net: crate::net::NetState,
    /// Data folder of the desktop program (webview), only for display in FLOW.
    data_dir: OnceLock<PathBuf>,
    /// Allowed `Host` values (`127.0.0.1:<port>`, `localhost:<port>`), set after binding.
    /// Protects against DNS rebinding and cross-site requests from other web pages.
    hosts: OnceLock<Vec<String>>,
    /// Access token of the local listener (ADR 0086), set together with [`Hub::hosts`].
    token: OnceLock<LocalToken>,
}

/// Secret of a local listener (ADR 0086): other users of the machine can reach 127.0.0.1 too.
/// Handed out once in the URL (`?t=`), then kept by the browser as a cookie; scripts send it as
/// `Authorization: Bearer`.
struct LocalToken {
    value: String,
    /// `flow_t_<port>`: cookies are not separated by port, every program has its own.
    cookie: String,
    /// Open one-time codes ([`Hub::one_time_code`]).
    once: Mutex<Vec<String>>,
}

/// Environment variable with a fixed token for scripts and development (at least
/// [`MIN_TOKEN_LEN`] characters of `A-Z a-z 0-9 - _`); otherwise a random one per start.
pub const LOCAL_TOKEN_ENV: &str = "FLOWN6_LOCAL_TOKEN";
const MIN_TOKEN_LEN: usize = 32;

fn random_hex() -> String {
    let mut b = [0u8; 32];
    // Without system randomness a predictable token would be worse than not starting.
    if getrandom::fill(&mut b).is_err() {
        panic!("No system random number generator available");
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn new_local_token() -> String {
    if let Ok(t) = std::env::var(LOCAL_TOKEN_ENV) {
        let t = t.trim();
        if t.len() >= MIN_TOKEN_LEN
            && t.len() <= 256
            && t.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return t.to_string();
        }
        flown6_log::warn!(crate::diag::codes::WEAK_TOKEN);
        flown6_log::say(&format!(
            "Warning: {LOCAL_TOKEN_ENV} ignored (at least {MIN_TOKEN_LEN} characters A-Z a-z 0-9 - _); using a random token."
        ));
    }
    random_hex()
}

/// Compares without an early exit, so the response time reveals nothing about the token.
fn same_secret(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub type HubRef = Arc<Hub>;

impl Hub {
    /// Viewer: if `base.case` is set, the case is opened immediately (`flowN6 view case.db`),
    /// otherwise it starts with the case selection (`flowN6 view`).
    pub fn new(base: ViewOptions) -> Result<HubRef, ViewError> {
        // A case folder whose index must first be built opens at once; the index is built
        // in the background (started below, once the hub exists).
        #[cfg(feature = "viewer")]
        let mut background = None;
        #[cfg(feature = "net")]
        let net = crate::net::NetState::load(&base);
        // A case folder maintained by the case node of another machine (ADR 0034) is never
        // opened here: only the case node writes its notes and index. It is opened there once
        // the runtime runs ([`open_pending_remote`]); unreachable, it is refused.
        #[cfg(feature = "viewer")]
        let mut pending_remote = None;
        #[cfg(feature = "viewer")]
        if base.app == App::Viewer && !base.case.as_os_str().is_empty() {
            match crate::net::remote::remote_target(&net, &base.case) {
                Ok(Some(_)) => pending_remote = Some(base.case.clone()),
                Ok(None) => {}
                Err(e) => return Err(ViewError::Input(e)),
            }
        }
        #[cfg(feature = "viewer")]
        let current = if base.app != App::Viewer
            || base.case.as_os_str().is_empty()
            || pending_remote.is_some()
        {
            None
        } else {
            match crate::index_build::prepare(&base)? {
                crate::index_build::Opening::Now => {
                    let state = AppState::open_shared(&base)?;
                    remember(&base, &state);
                    Some(OpenCase::local(state))
                }
                crate::index_build::Opening::Background {
                    fall,
                    mode,
                    reason,
                    stale,
                } => {
                    let open = stale.map(|st| {
                        remember(&base, &st);
                        OpenCase::local(st)
                    });
                    background = Some((fall, mode, reason, open.is_some()));
                    open
                }
            }
        };
        let hub = Arc::new(Hub {
            base,
            #[cfg(feature = "viewer")]
            current: RwLock::new(current),
            #[cfg(feature = "viewer")]
            pending_remote: Mutex::new(pending_remote),
            #[cfg(feature = "viewer")]
            index_builds: Default::default(),
            #[cfg(feature = "viewer")]
            open_cases: Default::default(),
            #[cfg(feature = "viewer")]
            own_router: OnceLock::new(),
            #[cfg(feature = "processing")]
            jobs: Default::default(),
            #[cfg(feature = "flow")]
            cases: Default::default(),
            #[cfg(feature = "imager")]
            imaging: Default::default(),
            #[cfg(feature = "net")]
            net,
            data_dir: OnceLock::new(),
            hosts: OnceLock::new(),
            token: OnceLock::new(),
        });
        #[cfg(feature = "viewer")]
        if let Some((fall, mode, reason, stale)) = background {
            let opts = hub.base.clone();
            crate::index_build::start(&hub, opts, fall, mode, reason, stale);
        }
        // FLOW (and a node): apply network mode, requeue waiting jobs.
        #[cfg(feature = "flow")]
        if hub.base.app == App::Flow {
            crate::net::server::apply(&hub);
            crate::processing::restore_queue(&hub);
        }
        Ok(hub)
    }

    /// Executing machine for a Processing run (ADR 0034); empty without network mode.
    #[cfg(feature = "processing")]
    pub(crate) fn run_context(&self, image: &FsPath) -> crate::processing::RunContext {
        self.run_context_with(image, None)
    }

    /// [`Hub::run_context`] for a run with the catalog `catalog` (default: the node's own):
    /// `execution.catalog` names the catalog the run really uses.
    #[cfg(feature = "processing")]
    pub(crate) fn run_context_with(
        &self,
        image: &FsPath,
        catalog: Option<&FsPath>,
    ) -> crate::processing::RunContext {
        #[cfg(feature = "net")]
        if self.net.enabled() {
            let cfg = self.net.config();
            let id = self.net.self_id();
            // The node's own catalog is cached: submitting should not load it every time.
            #[cfg(feature = "flow")]
            let catalog = Some(match catalog {
                Some(root) => crate::net::status::catalog_version_of(self, root),
                None => crate::net::status::catalog_version(self),
            });
            #[cfg(not(feature = "flow"))]
            let catalog: Option<J> = None;
            return crate::processing::RunContext {
                execution: Some(json!({
                    "node": { "id": id, "name": cfg.name, "host": crate::runs::host_name() },
                    "program": env!("CARGO_PKG_VERSION"),
                    "engine": flown6_engine::ENGINE_VERSION,
                    "catalog": catalog,
                    "image": cfg.local_to_share(image),
                })),
                self_node: id.map(|i| (i, cfg.name.clone())),
                image_ref: cfg.local_to_share(image),
                config_dir: config_dir(&self.base),
            };
        }
        let _ = (image, catalog);
        crate::processing::RunContext {
            config_dir: config_dir(&self.base),
            ..Default::default()
        }
    }

    /// For the real local listener on `port`: only allows requests with
    /// `Host: 127.0.0.1[:<port>]` or `localhost[:<port>]` from now on, and only with the access
    /// token (ADR 0086), which is returned: hand it out once as `?t=<token>` in the URL.
    /// Without a port (HTTP/1.0 clients, scripts) is harmless: DNS rebinding always sends the
    /// attacker's host name.
    pub fn restrict_hosts(&self, port: u16) -> String {
        let _ = self.hosts.set(vec![
            format!("127.0.0.1:{port}"),
            format!("localhost:{port}"),
            "127.0.0.1".into(),
            "localhost".into(),
        ]);
        let t = self.token.get_or_init(|| LocalToken {
            value: new_local_token(),
            cookie: format!("flow_t_{port}"),
            once: Mutex::default(),
        });
        t.value.clone()
    }

    /// A code that signs in one browser once (`?once=<code>`), for addresses that go to another
    /// program as an argument: other users of the machine can read command lines (`ps`), and a
    /// browser keeps its own for as long as it runs. `None` without a token.
    pub fn one_time_code(&self) -> Option<String> {
        let t = self.token.get()?;
        let code = random_hex();
        let mut g = t.once.lock().unwrap_or_else(|e| e.into_inner());
        // Never fetched ones (no browser found) do not pile up.
        if g.len() >= 16 {
            g.remove(0);
        }
        g.push(code.clone());
        Some(code)
    }

    /// Access token of the local listener (ADR 0086); `None` in-process (desktop program, tests).
    pub fn local_token(&self) -> Option<&str> {
        self.token.get().map(|t| t.value.as_str())
    }

    /// Data folder of the desktop program (webview data), set by `desktop/`.
    pub fn set_data_dir(&self, dir: PathBuf) {
        let _ = self.data_dir.set(dir);
    }

    #[cfg(feature = "flow")]
    pub(crate) fn data_dir(&self) -> Option<&PathBuf> {
        self.data_dir.get()
    }

    /// What is currently running in this process (`processing`, `image`, `live`, `analyse`); empty if
    /// nothing runs. For the desktop program's confirmation when closing the window: these jobs
    /// end with the process.
    pub fn busy(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        #[cfg(feature = "processing")]
        if !self.jobs.running().is_empty() {
            out.push("processing");
        }
        #[cfg(feature = "imager")]
        {
            if self.imaging.any_running() {
                out.push("image");
            }
            if crate::live_api::any_running() {
                out.push("live");
            }
        }
        if crate::cli_session::any_running() {
            out.push("analyse");
        }
        #[cfg(feature = "viewer")]
        if self.index_builds.running() {
            out.push("index");
        }
        // An exhibit added or removed in FLOW's case list: the case index is updated in the
        // background; an interrupted in-place append makes the next open rebuild it.
        #[cfg(feature = "flow")]
        if crate::fall_api::fall_jobs_running() && !out.contains(&"index") {
            out.push("index");
        }
        out
    }

    /// Language of the UI (user, otherwise defaults file, otherwise English, ADR 0062), for texts
    /// of the desktop program outside the webview.
    pub fn ui_lang(&self) -> String {
        read_settings(&self.base)
            .lang
            .unwrap_or_else(|| "en".into())
    }

    /// The open case (for warnings at start).
    #[cfg(feature = "viewer")]
    pub fn current_state(&self) -> Option<AppRef> {
        self.current
            .read()
            .ok()
            .and_then(|g| g.as_ref().and_then(|c| c.state.clone()))
    }

    #[cfg(feature = "viewer")]
    pub(crate) fn index_builds(&self) -> &crate::index_build::IndexBuilds {
        &self.index_builds
    }

    /// Opens `st` as the case unless another one was opened meanwhile (end of a background
    /// index build without a previous index).
    #[cfg(feature = "viewer")]
    pub(crate) fn open_if_none(&self, st: AppRef) {
        if let Ok(mut cur) = self.current.write()
            && cur.is_none()
        {
            remember(&self.base, &st);
            *cur = Some(OpenCase::local(st));
        }
    }

    /// Path, name and image of the open case (also on a case node).
    #[cfg(feature = "viewer")]
    fn open_info(&self, scoped: Option<&crate::cases::CaseHandle>) -> Option<J> {
        // A case-scoped address (`/c/<handle>/…`) names its case itself.
        if let Some(crate::cases::CaseHandle(handle)) = scoped {
            return self.open_cases.path(handle).map(|p| {
                json!({ "path": p.display().to_string(), "name": case_name(&p), "image": null, "remote": false, "handle": handle })
            });
        }
        self.current.read().ok().and_then(|g| {
            g.as_ref().map(|c| {
                // The case of this window is addressable too, on the same state.
                let handle = c.state.as_ref().map(|st| self.open_cases.adopt(st, &c.router));
                json!({ "path": c.path, "name": c.name, "image": c.image, "remote": c.state.is_none(), "handle": handle })
            })
        })
    }

    #[cfg(not(feature = "viewer"))]
    fn open_info(&self, _scoped: Option<&crate::cases::CaseHandle>) -> Option<J> {
        None
    }

    #[cfg(not(feature = "viewer"))]
    pub fn current_state(&self) -> Option<AppRef> {
        None
    }

    /// Catalog: explicitly chosen, otherwise `--catalog`/`FLOWN6_CATALOG`, otherwise searched.
    /// Absolute so the UI shows an unambiguous path.
    pub(crate) fn catalog_root(&self, explicit: Option<&str>) -> Option<PathBuf> {
        let p = explicit
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(user_path)
            .or_else(|| self.base.catalog.clone())
            .or_else(detect_catalog)?;
        Some(shown_path(p))
    }
}

/// AI services (ADR 0071): settings, models, service for other machines.
#[cfg(feature = "ai")]
#[allow(dead_code)]
fn ai_routes(r: Router<HubRef>) -> Router<HubRef> {
    crate::ai_api::routes(r)
}
#[cfg(not(feature = "ai"))]
#[allow(dead_code)]
fn ai_routes(r: Router<HubRef>) -> Router<HubRef> {
    r
}

/// AI settings and models without the service (G14): FLOW Explore links to them from "By
/// meaning" when no embedding service is set up.
#[cfg(feature = "ai")]
#[allow(dead_code)]
fn ai_settings_routes(r: Router<HubRef>) -> Router<HubRef> {
    crate::ai_api::settings_routes(r)
}
#[cfg(not(feature = "ai"))]
#[allow(dead_code)]
fn ai_settings_routes(r: Router<HubRef>) -> Router<HubRef> {
    r
}

pub fn router(hub: HubRef) -> Router {
    // Fill the caches behind the status (catalog summary, recently opened cases) while the
    // window opens: the first page then does not wait for the catalog to be read.
    {
        let hub = hub.clone();
        let _ = std::thread::Builder::new()
            .name("flown6-prewarm".into())
            .spawn(move || {
                if let Some(root) = hub.catalog_root(None) {
                    catalog_info(&root);
                }
                recent_json(&hub.base);
            });
    }
    let r = Router::new()
        .route("/api/launcher/status", get(status))
        .route("/api/launcher/fs", get(fs_list))
        .route("/api/launcher/mkdir", post(fs_mkdir))
        .route("/api/launcher/settings", post(save_settings))
        .route("/api/launcher/settings/defaults", post(save_defaults))
        .route("/api/launcher/about", get(about))
        .route("/api/launcher/one-time-code", post(one_time_code))
        .route("/api/launcher/licenses", get(third_party_licenses))
        // Errors of the user interface for the diagnostic log (ADR 0090): class and location only.
        .route("/api/diag", post(crate::diag::frontend))
        .route("/api/diag/report", get(diag_report));
    let r = match hub.base.app {
        #[cfg(feature = "viewer")]
        App::Viewer => ai_settings_routes(r)
            .route("/api/launcher/open", post(open_case))
            .route("/api/launcher/index-build", get(index_build))
            .route("/api/launcher/index-build/cancel", post(cancel_index_build))
            .route("/api/launcher/close", post(close_case))
            .route("/api/cases", get(list_cases))
            .route("/api/cases/open", post(open_scoped))
            .route("/api/cases/{handle}/close", post(close_scoped))
            .route("/c/{handle}", get(scoped_root))
            .route("/c/{handle}/", axum::routing::any(scoped_index))
            .route("/c/{handle}/{*rest}", axum::routing::any(scoped))
            .fallback(forward),
        #[cfg(feature = "processing")]
        App::Processing => ai_routes(crate::tools_api::routes(crate::processing::routes(r)))
            .route(
                "/api/launcher/open-viewer",
                post(crate::programs::open_viewer),
            )
            .fallback(no_case),
        #[cfg(feature = "analyse")]
        App::Analyse => crate::analyse::routes(r).fallback(no_case),
        #[cfg(feature = "flow")]
        // Processing and FLOW Identify run inside FLOW (ADR 0020); network mode (ADR 0034).
        App::Flow => ai_routes(crate::tools_api::routes(crate::live_api::routes(
            crate::net::orch::routes(crate::imager::routes(crate::analyse::routes(
                crate::processing::routes(crate::fall_api::routes(crate::portable_api::routes(
                    crate::flow::routes(r),
                ))),
            ))),
        )))
        .fallback(no_case),
        #[cfg(feature = "imager")]
        App::Imager => crate::tools_api::routes(crate::live_api::routes(crate::imager::routes(
            crate::processing::routes(r),
        )))
        .route(
            "/api/launcher/open-viewer",
            post(crate::programs::open_viewer),
        )
        .fallback(no_case),
        #[allow(unreachable_patterns)]
        _ => r.fallback(no_case),
    };
    let r = r
        .layer(middleware::from_fn_with_state(hub.clone(), guard))
        .with_state(hub.clone());
    #[cfg(feature = "viewer")]
    let _ = hub.own_router.set(r.clone());
    r
}

/// For the program that started this one and opens the browser on it again
/// ([`Hub::one_time_code`]); asked with the access token.
async fn one_time_code(State(h): State<HubRef>) -> Json<J> {
    Json(json!({ "code": h.one_time_code() }))
}

async fn guard(State(h): State<HubRef>, req: Request, next: Next) -> Response {
    // Over TLS from a paired orchestrator (ADR 0034): already checked there.
    if req.extensions().get::<RemoteUser>().is_some() {
        return next.run(req).await;
    }
    if let Some(allowed) = h.hosts.get() {
        // A present but unreadable host counts like a foreign one (not like a missing one).
        let host = req.headers().get(header::HOST).map(|v| v.to_str().ok());
        if host.is_some_and(|host| !host.is_some_and(|host| allowed.iter().any(|a| a == host))) {
            return ApiError(StatusCode::FORBIDDEN, "Unexpected host".into()).into_response();
        }
        // Other users of the machine reach 127.0.0.1 too (ADR 0086): nothing without the token.
        if let Some(t) = h.token.get()
            && let Some(res) = check_token(t, &req)
        {
            return same_origin_only(res);
        }
        // What a foreign web page triggers in the browser, even without being able to read the response:
        // `<img src="…/media/<sha>">` would reveal whether a known image is in the case. The
        // browser marks such requests (`Sec-Fetch-Site`); the own UI sends `same-origin`, the
        // address bar `none`, scripts and older browsers nothing.
        let path = req.uri().path();
        if (path.starts_with("/api/") || path.starts_with("/media/"))
            && req
                .headers()
                .get("sec-fetch-site")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|s| s == "cross-site" || s == "same-site")
        {
            return ApiError(StatusCode::FORBIDDEN, "Foreign origin".into()).into_response();
        }
        if req.method() != Method::GET && req.method() != Method::HEAD {
            let origin = req
                .headers()
                .get(header::ORIGIN)
                .and_then(|v| v.to_str().ok());
            // Origin only with the actual port: a browser always sends the page's port
            // along, `http://localhost` without a port would be a different site (port 80). The desktop app
            // (`flown6://localhost`, `http://flown6.localhost`) calls the router in-process
            // and sets no host list, so it does not pass here.
            if origin.is_some_and(|o| {
                !allowed
                    .iter()
                    .filter(|a| a.contains(':'))
                    .any(|a| o == format!("http://{a}"))
            }) {
                return ApiError(StatusCode::FORBIDDEN, "Foreign origin".into()).into_response();
            }
        }
        // Browsers without `Sec-Fetch-Site` (older Safari) still let a foreign page embed
        // `<img src="…/media/<sha>">` and learn from `onload`/`onerror` whether a known
        // picture is in the case: CORP makes the browser refuse every cross-origin embedding.
        // Navigations (the UI opened from a link) are not affected.
        return same_origin_only(next.run(req).await);
    }
    next.run(req).await
}

fn same_origin_only(mut res: Response) -> Response {
    res.headers_mut()
        .entry(header::HeaderName::from_static(
            "cross-origin-resource-policy",
        ))
        .or_insert(HeaderValue::from_static("same-origin"));
    res
}

/// `Some(response)` if the request may not pass: no or a wrong token, or the one-time `?t=`
/// of a handed-out URL, answered with the cookie and a redirect to the same address without it
/// (so the token stays out of the history and of `Referer`).
fn check_token(t: &LocalToken, req: &Request) -> Option<Response> {
    let query = req.uri().query().unwrap_or("");
    let param = |name: &str| {
        query
            .split('&')
            .find_map(|kv| kv.strip_prefix(name)?.strip_prefix('='))
    };
    let given = param("t")
        .map(|v| {
            (req.method() == Method::GET || req.method() == Method::HEAD)
                && same_secret(v, &t.value)
        })
        .or_else(|| {
            // Used up by the request that brings it, so only `GET` counts.
            param("once").map(|v| {
                let mut g = t.once.lock().unwrap_or_else(|e| e.into_inner());
                let at = g.iter().position(|c| same_secret(v, c));
                req.method() == Method::GET && at.map(|i| g.remove(i)).is_some()
            })
        });
    if let Some(ok) = given {
        if !ok {
            return Some(token_refused(req.uri().path()));
        }
        let rest: Vec<&str> = query
            .split('&')
            .filter(|kv| !kv.is_empty() && !kv.starts_with("t=") && !kv.starts_with("once="))
            .collect();
        let path = req.uri().path();
        // Only an absolute path of this server (`//host` would be another one).
        let path = if path.starts_with("//") { "/" } else { path };
        let to = if rest.is_empty() {
            path.to_string()
        } else {
            format!("{path}?{}", rest.join("&"))
        };
        let mut res = StatusCode::SEE_OTHER.into_response();
        let h = res.headers_mut();
        if let Ok(v) = HeaderValue::from_str(&to) {
            h.insert(header::LOCATION, v);
        }
        if let Ok(v) = HeaderValue::from_str(&format!(
            "{}={}; HttpOnly; SameSite=Strict; Path=/",
            t.cookie, t.value
        )) {
            h.insert(header::SET_COOKIE, v);
        }
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        h.insert(
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        );
        return Some(res);
    }
    let bearer = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|v| same_secret(v.trim(), &t.value));
    let cookie = || {
        req.headers()
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(';'))
            .filter_map(|kv| kv.trim().split_once('='))
            .any(|(k, v)| k == t.cookie && same_secret(v, &t.value))
    };
    if bearer || cookie() {
        None
    } else {
        Some(token_refused(req.uri().path()))
    }
}

fn token_refused(path: &str) -> Response {
    const MSG: &str = "Access token missing or wrong. Open this program with the address it printed when it started (it contains ?t=…), or from FLOW.";
    if path.contains("/api/") || path.contains("/media/") {
        return ApiError(StatusCode::UNAUTHORIZED, MSG.into()).into_response();
    }
    (
        StatusCode::UNAUTHORIZED,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        format!("<!doctype html><meta charset=\"utf-8\"><title>FLOW</title><p>{MSG}</p>"),
    )
        .into_response()
}

// ------------------------------------------------------------------ Case-scoped addresses

/// Opens the state of an addressable case with this program's options (no image: raw data from
/// the image is a matter of the window that names one).
#[cfg(feature = "viewer")]
fn scoped_router(h: &HubRef, handle: &str) -> ApiResult<Router> {
    h.open_cases.router(handle, |path| {
        let mut opts = h.base.clone();
        opts.app = App::Viewer;
        opts.case = path;
        opts.image = None;
        opts.notes = None;
        opts.store = None;
        opts.hashset = None;
        if opts.catalog.is_none() {
            opts.catalog = h.catalog_root(None);
        }
        AppState::open_shared(&opts).map_err(|e| ApiError::bad(&e.to_string()))
    })
}

#[cfg(feature = "viewer")]
#[derive(Deserialize)]
struct ScopedOpen {
    case: String,
}

/// Makes a case addressable under `/c/<handle>/` without touching the case of this window.
#[cfg(feature = "viewer")]
async fn open_scoped(State(h): State<HubRef>, Json(req): Json<ScopedOpen>) -> ApiResult<Json<J>> {
    blocking(move || {
        let case = user_path(&req.case);
        if !case.is_file() && !flown6_case::fall::is_fall(&case) {
            return Err(ApiError::bad(&format!(
                "Case file not found: {}",
                case.display()
            )));
        }
        let handle = h.open_cases.register(&case);
        // Open now: an unreadable case is reported here, not on the first request of the UI.
        if let Err(e) = scoped_router(&h, &handle) {
            h.open_cases.close(&handle);
            return Err(e);
        }
        Ok(Json(json!({
            "handle": handle,
            "name": case_name(&case),
            "url": format!("/c/{handle}/"),
        })))
    })
    .await
}

#[cfg(feature = "viewer")]
async fn list_cases(State(h): State<HubRef>) -> ApiResult<Json<J>> {
    blocking(move || {
        let cases: Vec<J> = h
            .open_cases
            .list()
            .into_iter()
            .map(|(handle, p)| {
                json!({ "handle": handle, "name": case_name(&p), "path": p.display().to_string(), "url": format!("/c/{handle}/") })
            })
            .collect();
        Ok(Json(json!({ "cases": cases })))
    })
    .await
}

#[cfg(feature = "viewer")]
async fn close_scoped(
    State(h): State<HubRef>,
    axum::extract::Path(handle): axum::extract::Path<String>,
) -> StatusCode {
    h.open_cases.close(&handle);
    StatusCode::NO_CONTENT
}

/// `/c/<handle>` → `/c/<handle>/`, so relative addresses of the page resolve inside the case.
#[cfg(feature = "viewer")]
async fn scoped_root(axum::extract::Path(handle): axum::extract::Path<String>) -> Response {
    if handle.is_empty()
        || handle.len() > 64
        || !handle
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    axum::response::Redirect::permanent(&format!("/c/{handle}/")).into_response()
}

#[cfg(feature = "viewer")]
async fn scoped_index(
    State(h): State<HubRef>,
    axum::extract::Path(handle): axum::extract::Path<String>,
    req: Request,
) -> Response {
    run_scoped(h, handle, String::new(), req).await
}

/// `/c/<handle>/<rest>`: the same request without the prefix, meant for the case `<handle>`.
/// Everything this program answers works under the prefix; what goes to a case goes to that one.
#[cfg(feature = "viewer")]
async fn scoped(
    State(h): State<HubRef>,
    axum::extract::Path((handle, rest)): axum::extract::Path<(String, String)>,
    req: Request,
) -> Response {
    run_scoped(h, handle, rest, req).await
}

#[cfg(feature = "viewer")]
async fn run_scoped(h: HubRef, handle: String, rest: String, req: Request) -> Response {
    // An unknown handle answers like any unknown address: nothing about cases is revealed.
    if h.open_cases.path(&handle).is_none() || rest.starts_with("c/") {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(router) = h.own_router.get().cloned() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let remote = req.extensions().get::<RemoteUser>().cloned();
    let (parts, body) = req.into_parts();
    let pq = match parts.uri.query() {
        Some(q) => format!("/{rest}?{q}"),
        None => format!("/{rest}"),
    };
    let Ok(uri) = pq.parse::<axum::http::Uri>() else {
        return ApiError::bad("Invalid path").into_response();
    };
    // Fresh request so outer path parameters (`handle`, `rest`) are not counted by inner routes.
    let mut inner = Request::new(body);
    *inner.method_mut() = parts.method;
    *inner.uri_mut() = uri;
    *inner.version_mut() = parts.version;
    *inner.headers_mut() = parts.headers;
    if let Some(r) = remote {
        inner.extensions_mut().insert(r);
    }
    inner
        .extensions_mut()
        .insert(crate::cases::CaseHandle(handle));
    match router.oneshot(inner).await {
        Ok(r) => r,
        Err(never) => match never {},
    }
}

#[cfg(feature = "viewer")]
async fn forward(State(h): State<HubRef>, req: Request) -> Response {
    if let Some(crate::cases::CaseHandle(handle)) =
        req.extensions().get::<crate::cases::CaseHandle>().cloned()
    {
        let hub = h.clone();
        return match blocking(move || scoped_router(&hub, &handle)).await {
            Ok(r) => match r.oneshot(req).await {
                Ok(resp) => resp,
                Err(never) => match never {},
            },
            Err(e) => e.into_response(),
        };
    }
    let open = h
        .current
        .read()
        .ok()
        .and_then(|g| g.as_ref().map(|c| c.router.clone()));
    match open {
        Some(r) => match r.oneshot(req).await {
            Ok(resp) => resp,
            Err(never) => match never {},
        },
        None => no_case(req).await,
    }
}

/// No case open (or a program without cases): reject API requests, otherwise the UI.
async fn no_case(req: Request) -> Response {
    let path = req.uri().path();
    if path.starts_with("/api/") || path.starts_with("/media/") {
        (
            StatusCode::CONFLICT,
            Json(json!({ "error": "No case open", "code": "no_case" })),
        )
            .into_response()
    } else {
        assets::static_asset_for(req.uri(), req.headers())
    }
}

pub(crate) fn internal(e: impl ToString) -> ApiError {
    ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

pub(crate) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> ApiResult<T> + Send + 'static,
) -> ApiResult<T> {
    tokio::task::spawn_blocking(f).await.map_err(internal)?
}

// ------------------------------------------------------------------ Status

#[derive(Deserialize, Default)]
struct StatusQuery {
    /// Catalog directory typed in the form: its platforms instead of the default catalog's.
    catalog: Option<String>,
    /// `light=1`: only what every page needs on loading (program, open case, index build,
    /// settings, running runs); without catalog, recently opened cases and drives, which take
    /// time (catalog summary, case files and drives on slow media).
    #[serde(default)]
    light: Option<String>,
}

async fn status(
    State(h): State<HubRef>,
    ext: axum::http::Extensions,
    Query(q): Query<StatusQuery>,
) -> ApiResult<Json<J>> {
    let open = h.open_info(ext.get::<crate::cases::CaseHandle>());
    #[cfg(feature = "processing")]
    let running = h.jobs.running();
    #[cfg(not(feature = "processing"))]
    let running: Vec<u64> = vec![];
    if q.light.as_deref().is_some_and(|v| v != "0" && v != "false") {
        let hub = h.clone();
        let settings = blocking(move || Ok(read_settings(&hub.base))).await?;
        return Ok(Json(json!({
            "app": h.base.app.as_str(),
            "settings": settings,
            "open": open,
            "indexBuild": index_build_json(&h),
            "running": running,
            "startImage": h.base.image.as_ref().map(|p| p.display().to_string()),
            "light": true,
        })));
    }
    let hub = h.clone();
    // Settings and drives also in the background: a drive letter without a medium or
    // a hanging network drive would otherwise block the runtime (and with it every other request).
    let (catalog, recent, settings, roots) = blocking(move || {
        let catalog = match hub.catalog_root(q.catalog.as_deref()) {
            Some(root) => catalog_info(&root),
            None => json!({ "path": null, "error": "No catalog found – please choose the catalog directory." }),
        };
        Ok((
            catalog,
            recent_json(&hub.base),
            read_settings(&hub.base),
            roots(),
        ))
    })
    .await?;
    let home = home_dir();
    Ok(Json(json!({
        "app": h.base.app.as_str(),
        "settings": settings,
        "open": open,
        "indexBuild": index_build_json(&h),
        "catalog": catalog,
        "recent": recent,
        "running": running,
        // Image the program was started with (`--image`), e.g. FLOW Identify from FLOW.
        "startImage": h.base.image.as_ref().map(|p| p.display().to_string()),
        "home": home.display().to_string(),
        "defaultCaseDir": home.join("FLOW").display().to_string(),
        "sep": std::path::MAIN_SEPARATOR.to_string(),
        "roots": roots,
    })))
}

#[cfg(feature = "viewer")]
fn index_build_json(h: &Hub) -> J {
    json!(h.index_builds.get())
}

#[cfg(not(feature = "viewer"))]
fn index_build_json(_: &Hub) -> J {
    J::Null
}

/// How long a cached catalog summary is used while no description file changed: its version
/// also follows the git state of the catalog (commit, uncommitted changes), which no file
/// stamp shows.
const CATALOG_INFO_TTL: std::time::Duration = std::time::Duration::from_secs(300);

type CatalogInfoCache =
    std::sync::Mutex<std::collections::HashMap<PathBuf, (u64, std::time::Instant, J)>>;

/// Summary of a catalog for the start pages. Loading it parses every description file and asks
/// `git` for the version (hundreds of milliseconds up to seconds, and every program area asks on
/// opening), so it is cached per folder while names, sizes and modification times of the
/// description files stay the same.
pub(crate) fn catalog_info(root: &FsPath) -> J {
    static CACHE: OnceLock<CatalogInfoCache> = OnceLock::new();
    // One computation at a time: the start page asks for status and programs at once.
    static COMPUTING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let cache = CACHE.get_or_init(Default::default);
    let lookup = |stamp: u64| {
        let c = cache.lock().unwrap_or_else(|e| e.into_inner());
        c.get(root)
            .filter(|(s, at, _)| *s == stamp && at.elapsed() < CATALOG_INFO_TTL)
            .map(|(_, _, v)| v.clone())
    };
    let stamp = catalog_stamp(root);
    if let Some(v) = lookup(stamp) {
        return v;
    }
    let _one = COMPUTING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(v) = lookup(stamp) {
        return v;
    }
    let v = load_catalog_info(root);
    cache.lock().unwrap_or_else(|e| e.into_inner()).insert(
        root.to_path_buf(),
        (stamp, std::time::Instant::now(), v.clone()),
    );
    v
}

/// Names, sizes and modification times of everything below `descriptions/` as one number.
pub(crate) fn catalog_stamp(root: &FsPath) -> u64 {
    use std::hash::{Hash, Hasher};
    fn walk(dir: &FsPath, h: &mut std::collections::hash_map::DefaultHasher) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<_> = rd.filter_map(Result::ok).collect();
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for e in entries {
            let Ok(md) = e.metadata() else { continue };
            e.file_name().hash(h);
            if md.is_dir() {
                walk(&e.path(), h);
            } else {
                md.len().hash(h);
                md.modified().ok().hash(h);
            }
        }
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    // Packed catalog (ADR 0093): the state of the one file.
    if flown6_catalog::pack::is_pack(root) {
        flown6_catalog::pack::stamp(root).hash(&mut h);
        return h.finish();
    }
    walk(&root.join("descriptions"), &mut h);
    h.finish()
}

fn load_catalog_info(root: &FsPath) -> J {
    match flown6_catalog::Catalog::load(root) {
        Ok(c) => {
            let mut platforms: BTreeMap<String, usize> = BTreeMap::new();
            for d in &c.descriptions {
                *platforms
                    .entry(platform_of(&d.desc.id).to_string())
                    .or_default() += 1;
            }
            json!({
                "path": root.display().to_string(),
                "descriptions": c.descriptions.len(),
                "version": c.version(),
                "platforms": platforms.into_iter().map(|(id, count)| json!({ "id": id, "count": count })).collect::<Vec<_>>(),
            })
        }
        Err(e) => json!({ "path": root.display().to_string(), "error": e.to_string() }),
    }
}

pub(crate) fn platform_of(id: &str) -> &str {
    id.split('/').next().unwrap_or(id)
}

/// Catalog without specification: `./catalog`, next to the binary (a folder `catalog` first, then a
/// packed `catalog.zip`, ADR 0093), in the repo (`target/<profile>/` → `../../catalog`)
/// or under `share/flown6/catalog` of an installation.
fn detect_catalog() -> Option<PathBuf> {
    let mut candidates = vec![];
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("catalog"));
        candidates.push(cwd.join(flown6_catalog::pack::PACK_NAME));
    }
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(FsPath::to_path_buf))
    {
        for d in program_dirs_of(&dir) {
            candidates.push(d.join("catalog"));
            candidates.push(d.join(flown6_catalog::pack::PACK_NAME));
        }
        candidates.push(dir.join("../../catalog"));
        candidates.push(dir.join("../share/flown6/catalog"));
    }
    candidates
        .into_iter()
        .find(|c| flown6_catalog::pack::is_catalog(c))
        .and_then(|c| c.canonicalize().ok())
}

pub(crate) fn case_name(p: &FsPath) -> String {
    // Case folder (ADR 0033): name from `fall.json`.
    if flown6_case::fall::is_fall(p)
        && let Ok(f) = flown6_case::fall::Fall::open(p)
    {
        return f.manifest.name;
    }
    // `…/<fall>/case.db` is named after the folder, otherwise after the file.
    let file = p
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    if file == "case"
        && let Some(dir) = p.parent().and_then(|d| d.file_name())
    {
        return dir.to_string_lossy().into_owned();
    }
    file
}

// ------------------------------------------------------------------ Recently opened

#[derive(serde::Serialize, Deserialize, Clone)]
pub(crate) struct Recent {
    pub(crate) path: String,
    #[serde(default)]
    pub(crate) image: Option<String>,
    pub(crate) opened_ms: i64,
}

/// Folders with files shipped next to the program (catalog, agent): the program's own folder and,
/// inside a macOS app bundle (`FLOW.app/Contents/MacOS/`), `Contents/Resources/`.
pub fn program_dirs() -> Vec<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(program_dirs_of))
        .unwrap_or_default()
}

pub(crate) fn program_dirs_of(dir: &FsPath) -> Vec<PathBuf> {
    let mut out = vec![dir.to_path_buf()];
    if dir.file_name().is_some_and(|n| n == "MacOS")
        && let Some(contents) = dir.parent()
        && contents.file_name().is_some_and(|n| n == "Contents")
    {
        out.push(contents.join("Resources"));
    }
    out
}

/// Portable mode: if `portable.txt` lies next to the program, settings and
/// "recently opened" stay in the folder `flown6-data/` next to it (USB stick, network drive) instead of in the
/// user profile.
pub fn portable_dir() -> Option<PathBuf> {
    flown6_keys::portable_dir()
}

/// Name of the defaults file next to the program (ADR 0062).
pub const DEFAULTS_FILE: &str = "flown6-defaults.json";

/// Defaults given to the program (e.g. language German for everyone in the organization): `defaults_file`
/// of the options, `FLOWN6_DEFAULTS`, otherwise `flown6-defaults.json` next to the program file. They apply
/// as long as the user does not change the value; the file is never written.
pub fn defaults_file(base: &ViewOptions) -> Option<PathBuf> {
    base.defaults_file
        .clone()
        .or_else(|| {
            std::env::var_os("FLOWN6_DEFAULTS")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| Some(std::env::current_exe().ok()?.parent()?.join(DEFAULTS_FILE)))
}

/// Configuration folder: `config_dir` of the options, `FLOWN6_CONFIG_DIR`, portable mode, otherwise
/// the system's (`%APPDATA%\flown6`, `~/.config/flown6`, `~/Library/Application Support/flown6`).
pub fn config_dir(base: &ViewOptions) -> Option<PathBuf> {
    if let Some(d) = base
        .config_dir
        .clone()
        .or_else(|| {
            std::env::var_os("FLOWN6_CONFIG_DIR")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
        .or_else(portable_dir)
    {
        return Some(d);
    }
    system_config_dir()
}

/// The user's own configuration folder of the system, whatever options and environment say.
pub fn system_config_dir() -> Option<PathBuf> {
    flown6_keys::system_config_dir()
}

pub(crate) fn read_recent(base: &ViewOptions) -> Vec<Recent> {
    config_dir(base)
        .and_then(|d| std::fs::read(d.join("recent.json")).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

#[cfg(any(feature = "viewer", feature = "flow"))]
/// Writes "recently opened" atomically (two programs may write at the same time).
pub(crate) fn write_recent(base: &ViewOptions, list: &[Recent]) -> std::io::Result<()> {
    let Some(dir) = config_dir(base) else {
        return Err(std::io::Error::other("No configuration folder"));
    };
    let b = serde_json::to_vec_pretty(list).map_err(std::io::Error::other)?;
    write_atomic(&dir.join("recent.json"), &b)
}

/// Held while `recent.json` is read, changed and written back: concurrent requests of this
/// process (open, remember, remove) would otherwise lose each other's entries.
#[cfg(any(feature = "viewer", feature = "flow"))]
pub(crate) fn recent_lock() -> std::sync::MutexGuard<'static, ()> {
    static L: std::sync::Mutex<()> = std::sync::Mutex::new(());
    L.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(any(feature = "viewer", feature = "flow"))]
/// Puts a case at the start of "recently opened".
pub(crate) fn push_recent(
    base: &ViewOptions,
    path: String,
    image: Option<String>,
) -> std::io::Result<()> {
    // Always absolute: the list is shared by every program and outlives the current folder
    // (`flowN6 view ./case.db` would otherwise be remembered as `./case.db`, missing anywhere
    // else and a duplicate of the same case opened by its full path).
    let path = absolute_text(path);
    let image = image.map(absolute_text);
    let _lock = recent_lock();
    let mut list = read_recent(base);
    // Older entries may still carry `\\?\`: the same case, not a second one.
    let same = |r: &Recent| r.path == path || absolute_text(r.path.clone()) == path;
    let image = image.or_else(|| list.iter().find(|r| same(r)).and_then(|r| r.image.clone()));
    list.retain(|r| !same(r));
    list.insert(
        0,
        Recent {
            path,
            image,
            opened_ms: crate::time::now_ms(),
        },
    );
    list.truncate(MAX_RECENT);
    write_recent(base, &list)
}

/// `p` as an absolute path (relative to the current folder; symlinks are kept as they are),
/// without the Windows `\\?\` prefix.
#[cfg(any(feature = "viewer", feature = "flow"))]
fn absolute_text(p: String) -> String {
    match std::path::absolute(&p) {
        Ok(a) if !p.trim().is_empty() => strip_verbatim(a).display().to_string(),
        _ => p,
    }
}

/// `p` the way the user knows it, for showing: absolute, `.` and `..` removed. On Windows
/// drives are not resolved: `canonicalize` would turn a `subst` drive into its target
/// (`X:\a` → `C:\long\a`), a network drive into its share (`Z:\a` → `\\?\UNC\server\share\a`)
/// and add the `\\?\` prefix. Elsewhere symlinks are resolved, as before.
pub(crate) fn shown_path(p: PathBuf) -> PathBuf {
    if cfg!(windows) {
        strip_verbatim(std::path::absolute(&p).unwrap_or(p))
    } else {
        p.canonicalize().unwrap_or(p)
    }
}

/// Drops the Windows `\\?\` prefix: `\\?\C:\x` → `C:\x`, `\\?\UNC\s\x` → `\\s\x`. Other
/// verbatim forms (`\\?\Volume{…}`) have no shorter spelling and stay as they are.
pub(crate) fn strip_verbatim(p: PathBuf) -> PathBuf {
    let Some(s) = p.to_str() else {
        return p;
    };
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = s.strip_prefix(r"\\?\")
        && rest.as_bytes().get(1) == Some(&b':')
    {
        return PathBuf::from(rest);
    }
    p
}

#[cfg(feature = "viewer")]
/// Remembers an opened case. Errors on writing are not critical and are ignored.
/// Makes a case opened on its case node (ADR 0034) the case of this window.
#[cfg(feature = "viewer")]
async fn set_remote_current(
    h: &HubRef,
    case: &FsPath,
    router: Router,
    name: String,
) -> Result<(), String> {
    let path = case.display().to_string();
    let (base, p) = (h.base.clone(), path.clone());
    let _ = blocking(move || Ok(push_recent(&base, p, None))).await;
    let mut cur = h.current.write().map_err(|_| "Internal lock error")?;
    *cur = Some(OpenCase {
        state: None,
        router,
        path,
        name,
        image: None,
    });
    Ok(())
}

/// The case of the start (`flowN6 view <case>`) is maintained by another case node: opens it
/// there (ADR 0034). Called once the runtime runs, before the first request; without such a
/// case it does nothing.
#[cfg(feature = "viewer")]
pub async fn open_pending_remote(h: &HubRef) -> Result<(), ViewError> {
    let pending = h
        .pending_remote
        .lock()
        .map(|mut g| g.take())
        .unwrap_or_default();
    let Some(case) = pending else { return Ok(()) };
    match crate::net::remote::open_remote(h, &case).await {
        Ok(Some((router, name))) => set_remote_current(h, &case, router, name)
            .await
            .map_err(ViewError::Other),
        // Changed within the last moments (e.g. this machine became the case node): nothing
        // is open; the case selection offers it again.
        Ok(None) => Err(ViewError::Input(format!(
            "The case node of {} changed while opening; please open the case again.",
            case.display()
        ))),
        Err(e) => Err(ViewError::Input(e)),
    }
}

#[cfg(feature = "viewer")]
fn remember(base: &ViewOptions, st: &AppState) {
    let _ = push_recent(
        base,
        st.opened_path().display().to_string(),
        st.image_path.as_ref().map(|p| p.display().to_string()),
    );
}

/// The few fields of `run.json` the case selection shows; everything else (the file holds the
/// statistics of every description and reaches tens of megabytes) is skipped while reading.
#[derive(Deserialize, Default)]
#[serde(default)]
struct RunSummary {
    totals: RunSummaryTotals,
    image: RunSummaryImage,
    meta: RunSummaryMeta,
    case: RunSummaryCase,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RunSummaryCase {
    path: J,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RunSummaryTotals {
    artifacts: J,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RunSummaryImage {
    path: J,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RunSummaryMeta {
    created_at: J,
}

/// Summary of `run.json`, cached by size and modification time: every page of every program
/// asks for the status on loading, and reading a large `run.json` takes seconds.
pub(crate) fn run_summary(run: &FsPath) -> Option<J> {
    type Cache = std::sync::Mutex<
        std::collections::HashMap<PathBuf, ((u64, Option<std::time::SystemTime>), Option<J>)>,
    >;
    static CACHE: OnceLock<Cache> = OnceLock::new();
    let md = std::fs::metadata(run).ok()?;
    let stamp = (md.len(), md.modified().ok());
    let cache = CACHE.get_or_init(Default::default);
    if let Some((s, v)) = cache.lock().ok().and_then(|c| c.get(run).cloned())
        && s == stamp
    {
        return v;
    }
    let v = std::fs::File::open(run)
        .ok()
        .and_then(|f| serde_json::from_reader::<_, RunSummary>(std::io::BufReader::new(f)).ok())
        .map(|r| {
            json!({
                "artifacts": r.totals.artifacts,
                "image": r.image.path,
                "createdAt": r.meta.created_at,
                "case": r.case.path,
            })
        });
    if let Ok(mut c) = cache.lock() {
        if c.len() > 1024 {
            c.clear();
        }
        c.insert(run.to_path_buf(), (stamp, v.clone()));
    }
    v
}

/// Summary of the run report of the case file `case` ([`run_summary`]): `<name>.run.json` (or
/// `run.json` for `case.db`), else a `run.json` in the same folder, each only if it names this
/// case file. Several case files in one folder thus never show each other's report.
pub(crate) fn case_run_summary(case: &FsPath) -> Option<J> {
    flown6_case::store::run_report_candidates(case)
        .into_iter()
        .find_map(|(p, legacy)| {
            run_summary(&p)
                .filter(|s| flown6_case::store::report_matches(s["case"].as_str(), case, legacy))
        })
}

/// Image path named in the run report of the case file `case`, via the cached summary
/// ([`case_run_summary`]): the report of a real case is tens of MB, of which only this field is
/// needed.
#[cfg(any(feature = "flow", feature = "analyse"))]
pub(crate) fn run_image(case: &FsPath) -> Option<String> {
    case_run_summary(case)?["image"]
        .as_str()
        .map(str::to_string)
}

fn recent_json(base: &ViewOptions) -> Vec<J> {
    let list: Vec<Recent> = read_recent(base).into_iter().take(RECENT_SHOWN).collect();
    // Side by side: a case on a slow or sleeping drive does not hold up the others.
    std::thread::scope(|s| {
        let workers: Vec<_> = list
            .iter()
            .map(|r| s.spawn(move || recent_entry(r)))
            .collect();
        workers
            .into_iter()
            .zip(&list)
            .map(|(w, r)| {
                w.join()
                    .unwrap_or_else(|_| json!({ "path": r.path, "exists": false }))
            })
            .collect()
    })
}

fn recent_entry(r: &Recent) -> J {
    let p = PathBuf::from(&r.path);
    let fall = flown6_case::fall::is_fall(&p);
    let (summary, name) = if fall {
        match flown6_case::fall::Fall::open(&p) {
            Ok(f) => (
                Some(json!({ "exhibits": f.manifest.exhibits.len() })),
                f.manifest.name,
            ),
            Err(_) => (None, case_name(&p)),
        }
    } else {
        (case_run_summary(&p), case_name(&p))
    };
    json!({
        "path": r.path,
        "name": name,
        "image": r.image,
        "openedMs": r.opened_ms,
        "exists": fall || p.is_file(),
        "fall": fall,
        "summary": summary,
    })
}

/// Writes `bytes` to `path`: first into a temporary file next to it, then rename.
pub fn write_atomic(path: &FsPath, bytes: &[u8]) -> std::io::Result<()> {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = path.parent().unwrap_or(FsPath::new("."));
    std::fs::create_dir_all(dir)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = dir.join(format!(
        ".{name}.{}-{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    if let Err(e) = std::fs::write(&tmp, bytes) {
        // Disk full or similar: do not leave a half temporary file behind.
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    // Windows: a reader may keep the file open briefly; then try again.
    let mut last = None;
    for _ in 0..5 {
        match std::fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    }
    let _ = std::fs::remove_file(&tmp);
    Err(last.unwrap_or_else(|| std::io::Error::other("Renaming failed")))
}

// ------------------------------------------------------------------ Shared settings

/// Language and design, shared by all programs: each has its own webview folder
/// (ADR 0009), hence its own `localStorage`. Effective per value: user
/// (`settings.json` in the configuration folder), otherwise default ([`defaults_file`]), otherwise that of the
/// UI (language English).
#[derive(serde::Serialize, Deserialize, Default, Clone, PartialEq, Debug)]
struct Settings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lang: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    theme: Option<String>,
    /// Design (palette) of the viewer, independent of the color mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    design: Option<String>,
    /// Density: comfortable, compact, dense.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    density: Option<String>,
    /// View of FLOW: apps (areas) or dashboard (ADR 0034).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    view: Option<String>,
    /// Highlight style: profesh (plain) or nice (colours of the logo); works with every design and color mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    style: Option<String>,
    /// Mark of descriptions with catalog status "seed" in the viewer: show (default) or hide.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seeds: Option<String>,
    /// Display time zone of all programs (IANA name, e.g. `Europe/Zurich`; default UTC). The UI
    /// checks the name against the zones it knows; here only its form ([`zone_name`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    zone: Option<String>,
}

/// Form of an IANA time zone name (`UTC`, `Europe/Zurich`, `America/Argentina/Buenos_Aires`,
/// `Etc/GMT+5`): at most 64 characters, parts of letters, digits, `_`, `+`, `-` separated by `/`.
fn zone_name(v: &str) -> bool {
    v.len() <= 64
        && v.split('/').all(|p| {
            !p.is_empty()
                && p.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '-'))
        })
        && v.starts_with(|c: char| c.is_ascii_alphabetic())
}

/// UI languages; same list as `LANGS` in `web/src/i18n/index.ts`.
pub const LANGS: &[&str] = &[
    "en", "de", "fr", "it", "es", "pt", "nl", "pl", "tr", "id", "vi", "ru", "uk", "ar", "fa", "ur",
    "hi", "mr", "bn", "te", "ta", "zh-Hans", "zh-Hant", "ja", "ko",
];

impl Settings {
    /// Only known values; unknown ones (typos in the defaults file) are dropped.
    fn valid(self) -> Settings {
        fn keep(v: Option<String>, ok: &[&str]) -> Option<String> {
            v.filter(|v| ok.contains(&v.as_str()))
        }
        Settings {
            lang: keep(self.lang, LANGS),
            theme: keep(self.theme, &["system", "light", "dark"]),
            design: keep(self.design, DESIGNS),
            density: keep(self.density, &["comfortable", "compact", "dense"]),
            view: keep(self.view, &["apps", "dashboard"]),
            style: keep(self.style, &["profesh", "nice"]),
            seeds: keep(self.seeds, &["show", "hide"]),
            zone: self.zone.filter(|z| zone_name(z)),
        }
    }

    /// Per value `self`, otherwise `other`.
    fn or(self, other: Settings) -> Settings {
        Settings {
            lang: self.lang.or(other.lang),
            theme: self.theme.or(other.theme),
            design: self.design.or(other.design),
            density: self.density.or(other.density),
            view: self.view.or(other.view),
            style: self.style.or(other.style),
            seeds: self.seeds.or(other.seeds),
            zone: self.zone.or(other.zone),
        }
    }
}

/// Designs of the viewer (order of the selection); same list in `web/src/designs.ts`.
pub const DESIGNS: &[&str] = &[
    "workbench",
    "graphit",
    "precision",
    "standard",
    "standard-kontrast",
    "forensic",
    "slate",
    "carbon",
    "obsidian",
];

fn read_json_settings(path: Option<PathBuf>) -> Settings {
    path.and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice::<Settings>(&b).ok())
        .unwrap_or_default()
        .valid()
}

/// Values chosen by the user (`settings.json`).
fn read_user_settings(base: &ViewOptions) -> Settings {
    read_json_settings(config_dir(base).map(|d| d.join("settings.json")))
}

/// Effective settings: user, otherwise defaults file.
fn read_settings(base: &ViewOptions) -> Settings {
    read_user_settings(base).or(read_json_settings(defaults_file(base)))
}

/// Settings of one person who works through the browser (ADR 0079): their file, otherwise the
/// defaults of this installation.
#[cfg(feature = "flow")]
pub(crate) fn personal_settings(base: &ViewOptions, file: &FsPath) -> J {
    let s = read_json_settings(Some(file.to_path_buf())).or(read_settings(base));
    serde_json::to_value(s).unwrap_or_default()
}

/// Takes the given values over into the file of one person.
#[cfg(feature = "flow")]
pub(crate) fn save_personal_settings(file: &FsPath, patch: J) -> ApiResult<()> {
    let new: Settings =
        serde_json::from_value(patch).map_err(|_| ApiError::bad("Unknown setting"))?;
    if new.clone().valid() != new {
        return Err(ApiError::bad("Unknown setting"));
    }
    let cur = new.or(read_json_settings(Some(file.to_path_buf())));
    let b = serde_json::to_vec_pretty(&cur).map_err(internal)?;
    write_atomic(file, &b).map_err(internal)
}

/// Takes over the given values. Errors on writing are not critical (as with "recently
/// opened"); the setting then applies only to this program. Only the user's file is
/// written, the defaults stay untouched.
async fn save_settings(
    State(h): State<HubRef>,
    Json(new): Json<Settings>,
) -> ApiResult<StatusCode> {
    if new.clone().valid() != new {
        return Err(ApiError::bad("Unknown setting"));
    }
    blocking(move || {
        let cur = new.or(read_user_settings(&h.base));
        if let Some(dir) = config_dir(&h.base)
            && let Ok(b) = serde_json::to_vec_pretty(&cur)
        {
            let _ = write_atomic(&dir.join("settings.json"), &b);
        }
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

/// "Overwrite default settings": the given (currently visible) values, supplemented by
/// the other effective ones, become the defaults in [`defaults_file`]. Next to an installed
/// program file (Program Files folder) this needs write permission; otherwise an understandable message.
async fn save_defaults(State(h): State<HubRef>, Json(new): Json<Settings>) -> ApiResult<Json<J>> {
    if new.clone().valid() != new {
        return Err(ApiError::bad("Unknown setting"));
    }
    blocking(move || {
        let Some(path) = defaults_file(&h.base) else {
            return Err(ApiError::bad("No location found for the default settings"));
        };
        let cur = new.or(read_settings(&h.base));
        // Other keys of the file stay (e.g. `parallelRuns`, set by an administrator by hand).
        let mut out: J = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .filter(J::is_object)
            .unwrap_or_else(|| json!({}));
        if let (Some(o), J::Object(m)) = (
            out.as_object_mut(),
            serde_json::to_value(&cur).map_err(|e| ApiError::bad(&e.to_string()))?,
        ) {
            o.extend(m);
        }
        // The limit of concurrent Processing runs chosen here becomes the default as well.
        #[cfg(feature = "processing")]
        if let Some(n) = crate::processing::user_parallel_runs(&h.base) {
            out["parallelRuns"] = crate::processing::parallel_runs_json(n);
        }
        let b = serde_json::to_vec_pretty(&out).map_err(|e| ApiError::bad(&e.to_string()))?;
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        write_atomic(&path, &b).map_err(|e| {
            ApiError::bad(&format!(
                "The default settings could not be saved ({}): {e}",
                path.display()
            ))
        })?;
        Ok(Json(
            json!({ "path": path.display().to_string(), "settings": cur }),
        ))
    })
    .await
}

// ------------------------------------------------------------------ Dateiauswahl

pub(crate) fn home_dir() -> PathBuf {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Path from a UI input. Under WSL, Windows paths (`E:\Cases`,
/// `e:/x`) are mapped to `/mnt/e/…` because the viewer runs there as a Linux process.
pub fn user_path(input: &str) -> PathBuf {
    let s = input.trim();
    // `share:<name>/…` from a job of an orchestrator (ADR 0034).
    #[cfg(feature = "net")]
    if s.starts_with(flown6_net::config::SHARE_PREFIX)
        && let Some(p) = crate::net::resolve_share(s)
    {
        return p;
    }
    if !cfg!(windows)
        && crate::is_wsl()
        && let Some(p) = windows_to_wsl(s)
    {
        return p;
    }
    PathBuf::from(s)
}

fn windows_to_wsl(s: &str) -> Option<PathBuf> {
    let b = s.as_bytes();
    if b.len() < 2 || !b[0].is_ascii_alphabetic() || b[1] != b':' {
        return None;
    }
    let rest = &s[2..];
    if !(rest.is_empty() || rest.starts_with('\\') || rest.starts_with('/')) {
        return None;
    }
    let mut p = PathBuf::from(format!("/mnt/{}", (b[0] as char).to_ascii_lowercase()));
    for part in rest.split(['\\', '/']).filter(|x| !x.is_empty()) {
        p.push(part);
    }
    Some(p)
}

/// Drive of a path that is currently unavailable: under WSL an unmounted
/// `/mnt/<x>`, under Windows a missing drive letter.
#[cfg(feature = "flow")]
pub(crate) fn unavailable_drive(path: &FsPath) -> Option<char> {
    if cfg!(windows) {
        let s = path.to_str()?;
        let b = s.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            let root = format!("{}:\\", b[0] as char);
            return (!FsPath::new(&root).is_dir()).then(|| (b[0] as char).to_ascii_uppercase());
        }
        return None;
    }
    let s = path.to_str()?;
    let rest = s.strip_prefix("/mnt/")?;
    let drive = rest.split('/').next()?;
    unmounted_wsl_drive(&FsPath::new("/mnt").join(drive)).map(|c| c.to_ascii_uppercase())
}

/// WSL: `/mnt/<x>` exists, but the drive is not mounted (empty folder).
fn unmounted_wsl_drive(dir: &FsPath) -> Option<char> {
    if cfg!(windows) || !crate::is_wsl() {
        return None;
    }
    let s = dir.to_str()?;
    let d = s.strip_prefix("/mnt/")?.trim_end_matches('/');
    let c = d.chars().next()?;
    if d.len() != 1 || !c.is_ascii_lowercase() {
        return None;
    }
    let mounts = std::fs::read_to_string("/proc/mounts").ok()?;
    let target = format!("/mnt/{c}");
    (!mounts
        .lines()
        .any(|l| l.split_whitespace().nth(1) == Some(target.as_str())))
    .then_some(c)
}

pub(crate) fn roots() -> Vec<J> {
    let mut v = vec![json!({ "label": "Home folder", "path": home_dir().display().to_string() })];
    if cfg!(windows) {
        for letter in b'A'..=b'Z' {
            let p = format!("{}:\\", letter as char);
            if FsPath::new(&p).is_dir() {
                v.push(json!({ "label": format!("Drive {}:", letter as char), "path": p }));
            }
        }
    } else {
        v.push(json!({ "label": "File system /", "path": "/" }));
        // WSL: Windows drives under /mnt/<letter>.
        if let Ok(rd) = std::fs::read_dir("/mnt") {
            let mut drives: Vec<String> = rd
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.len() == 1 && n.chars().all(|c| c.is_ascii_lowercase()))
                .collect();
            drives.sort();
            let mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
            for d in drives {
                let path = format!("/mnt/{d}");
                // Drives plugged in after WSL started are only an empty folder.
                let mounted = mounts
                    .lines()
                    .any(|l| l.split_whitespace().nth(1) == Some(&path));
                v.push(json!({ "label": format!("Drive {}: (Windows)", d.to_uppercase()), "path": path, "mounted": mounted }));
            }
        }
    }
    v
}

// ------------------------------------------------------------------ About (licence notices)

/// Licence of FLOW (code and catalog), see `LICENSE` in the repository.
const LICENSE_ID: &str = "AGPL-3.0-or-later";

/// Licences of everything FLOW contains or is derived from (generated by
/// `tools/third_party_licenses.py`); embedded so every program can show them (GPLv3 §5(d):
/// appropriate legal notices in an interactive interface), also without the file next to it.
const THIRD_PARTY: &str = include_str!("../../../THIRD_PARTY_LICENSES");

/// "About FLOW": versions (program, engine, schemas, catalog) and the licence.
/// The diagnostic report of this computer (ADR 0090 §7): technical events of every FLOW program,
/// PII-checked; shown to the user, never sent.
async fn diag_report(State(h): State<HubRef>) -> ApiResult<Json<flown6_log::report::DiagReport>> {
    let dir = config_dir(&h.base).map(|d| d.join("logs"));
    let label = match h.base.app {
        App::Flow => "FLOW (dashboard)",
        App::Imager => "FLOW Acquire",
        App::Processing => "FLOW Process",
        App::Viewer => "FLOW Explore",
        App::Analyse => "FLOW Identify",
    };
    blocking(move || Ok(Json(flown6_log::report::build(dir.as_deref(), label)))).await
}

async fn about(State(h): State<HubRef>) -> ApiResult<Json<J>> {
    blocking(move || {
        let catalog = h.catalog_root(None).map(|root| catalog_info(&root));
        Ok(Json(json!({
            "versions": {
                "program": env!("CARGO_PKG_VERSION"),
                "engine": flown6_engine::ENGINE_VERSION,
                "caseSchema": flown6_case::SCHEMA_VERSION,
                "descriptionSchema": flown6_catalog::SCHEMA_VERSION,
            },
            "catalog": catalog,
            "license": LICENSE_ID,
        })))
    })
    .await
}

/// The third-party licence texts (about 170 KiB; the UI loads them only when shown).
async fn third_party_licenses() -> Json<J> {
    Json(json!({ "text": THIRD_PARTY }))
}

#[derive(Deserialize)]
struct FsQuery {
    #[serde(default)]
    path: String,
    #[serde(default)]
    hidden: bool,
}

/// Kind of an entry for the picker: `image` (known extension), `backup` (iTunes/Finder backup
/// folder), `case` (case file), `keystore`/`keychain` (key file) or nothing.
fn entry_kind(path: &FsPath, is_dir: bool) -> Option<&'static str> {
    if is_dir {
        if path.join("Manifest.db").is_file() || path.join("Manifest.plist").is_file() {
            return Some("backup");
        }
        // Case with several exhibits (ADR 0033).
        if path.join(flown6_case::fall::MANIFEST).is_file() {
            return Some("fall");
        }
        if path.join("case.db").is_file() {
            return Some("casedir");
        }
        return None;
    }
    let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
    if name.ends_with(".db")
        && (name == "case.db"
            || flown6_case::store::run_report_candidates(path)
                .iter()
                .any(|(p, _)| p.is_file()))
    {
        return Some("case");
    }
    if name.contains("keystore") {
        return Some("keystore");
    }
    if name.contains("keychain") {
        return Some("keychain");
    }
    IMAGE_SUFFIXES
        .iter()
        .any(|s| name.ends_with(s))
        .then_some("image")
}

async fn fs_list(
    State(h): State<HubRef>,
    remote: Option<axum::Extension<RemoteUser>>,
    Query(q): Query<FsQuery>,
) -> ApiResult<Json<J>> {
    // A paired orchestrator only sees the shares (ADR 0034): no "up" above a share's root,
    // where every request would be refused.
    #[cfg(feature = "flow")]
    let tops: Vec<PathBuf> = if remote.is_some() {
        let h = h.clone();
        blocking(move || {
            Ok(crate::net::access::roots(&h)
                .into_iter()
                .map(|(_, p)| p)
                .collect())
        })
        .await?
    } else {
        vec![]
    };
    #[cfg(not(feature = "flow"))]
    let tops: Vec<PathBuf> = {
        let _ = (&h, &remote);
        vec![]
    };
    blocking(move || {
        let asked = if q.path.trim().is_empty() {
            home_dir()
        } else {
            user_path(&q.path)
        };
        if let Some(c) = unmounted_wsl_drive(&asked) {
            let up = c.to_ascii_uppercase();
            return Err(ApiError::bad(&format!(
                "Drive {up}: is not mounted in WSL. Run in WSL: sudo mount -t drvfs {up}: /mnt/{c}"
            )));
        }
        // A file path (typed or pasted into the path line) lists its folder with the file
        // selected, instead of failing as "folder not readable".
        let (dir, selected) = match std::fs::metadata(&asked) {
            Ok(md) if !md.is_dir() => match (asked.parent(), asked.file_name()) {
                (Some(p), Some(n)) if !p.as_os_str().is_empty() => {
                    (p.to_path_buf(), Some(n.to_os_string()))
                }
                _ => (asked, None),
            },
            _ => (asked, None),
        };
        let listing = list_dir(&dir, q.hidden, selected.as_deref(), MAX_DIR_ENTRIES)
            .map_err(|e| ApiError::bad(&format!("Folder not readable: {} ({e})", dir.display())))?;
        // The share roots are canonical; what is shown keeps the drive the user chose.
        let at_top = !tops.is_empty() && dir.canonicalize().is_ok_and(|c| tops.contains(&c));
        let dir = shown_path(dir);
        let selected = selected.map(|n| dir.join(n).display().to_string());
        Ok(Json(json!({
            "path": dir.display().to_string(),
            "parent": dir
                .parent()
                .filter(|_| !at_top)
                .map(|p| p.display().to_string()),
            "entries": listing.entries,
            "truncated": listing.truncated,
            "selected": selected,
        })))
    })
    .await
}

struct DirListing {
    entries: Vec<J>,
    truncated: bool,
}

/// Entries of `dir` for the file picker: folders first, then files, each by name (case
/// insensitive); at most `max`. All names are read and sorted first (cheap: the file type comes
/// with the directory entry on most systems), only the shown ones are inspected further. That
/// way "the first `max` entries" really are the first ones in the order shown, not an arbitrary
/// subset. `selected` (a file name in `dir`) is always included, also when hidden or cut off.
fn list_dir(
    dir: &FsPath,
    hidden: bool,
    selected: Option<&std::ffi::OsStr>,
    max: usize,
) -> std::io::Result<DirListing> {
    let mut names: Vec<(bool, String, std::ffi::OsString)> = Vec::new();
    for e in std::fs::read_dir(dir)?.filter_map(|e| e.ok()) {
        let os = e.file_name();
        let name = os.to_string_lossy().into_owned();
        let is_selected = selected == Some(os.as_os_str());
        if !hidden && !is_selected && name.starts_with('.') {
            continue;
        }
        let is_dir = match e.file_type() {
            // Follow symlinks (drives, shares); skip broken links.
            Ok(t) if t.is_symlink() => match std::fs::metadata(e.path()) {
                Ok(md) => md.is_dir(),
                Err(_) => continue,
            },
            Ok(t) => t.is_dir(),
            Err(_) => continue,
        };
        names.push((!is_dir, name.to_lowercase(), os));
    }
    names.sort_by(|a, b| (a.0, &a.1, &a.2).cmp(&(b.0, &b.1, &b.2)));
    let truncated = names.len() > max;
    let mut shown: Vec<&std::ffi::OsString> = names.iter().take(max).map(|n| &n.2).collect();
    if truncated
        && let Some(sel) = selected
        && let Some(n) = names.iter().skip(max).find(|n| n.2 == sel)
    {
        shown.push(&n.2);
    }
    let mut entries = Vec::with_capacity(shown.len());
    for os in shown {
        let path = dir.join(os);
        let Ok(md) = std::fs::metadata(&path) else {
            continue;
        };
        let is_dir = md.is_dir();
        entries.push(json!({
            "name": os.to_string_lossy(),
            "path": path.display().to_string(),
            "dir": is_dir,
            "size": if is_dir { J::Null } else { json!(md.len()) },
            "kind": entry_kind(&path, is_dir),
        }));
    }
    Ok(DirListing { entries, truncated })
}

#[derive(Deserialize)]
struct MkdirRequest {
    parent: String,
    name: String,
}

/// Create a new folder in the currently shown folder (file picker). Only a single
/// name part, no paths; an existing folder is not overwritten.
async fn fs_mkdir(Json(req): Json<MkdirRequest>) -> ApiResult<Json<J>> {
    blocking(move || {
        let name = req.name.trim();
        if name.is_empty()
            || name == "."
            || name == ".."
            || name.contains(['/', '\\', '\0'])
            || (cfg!(windows) && name.contains([':', '*', '?', '"', '<', '>', '|']))
        {
            return Err(ApiError::bad(&format!("Invalid folder name: {name}")));
        }
        let parent = user_path(&req.parent);
        if !parent.is_dir() {
            return Err(ApiError::bad(&format!(
                "Folder not found: {}",
                parent.display()
            )));
        }
        let dir = parent.join(name);
        std::fs::create_dir(&dir).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                ApiError::bad(&format!("Already exists: {}", dir.display()))
            } else {
                ApiError::bad(&format!("Folder not created: {} ({e})", dir.display()))
            }
        })?;
        let dir = shown_path(dir);
        Ok(Json(json!({ "path": dir.display().to_string() })))
    })
    .await
}

// ------------------------------------------------------------------ Open / close

#[cfg(feature = "viewer")]
#[derive(Deserialize)]
struct OpenRequest {
    case: String,
    #[serde(default)]
    image: Option<String>,
    /// The user confirmed rebuilding the case index (answer to the `409` below).
    #[serde(default, rename = "rebuildIndex")]
    rebuild_index: bool,
}

#[cfg(feature = "viewer")]
async fn open_case(State(h): State<HubRef>, Json(req): Json<OpenRequest>) -> ApiResult<Json<J>> {
    // Path checks on a worker thread: a sleeping or network drive must not hold up the runtime.
    let base = h.base.clone();
    let (opts, warning) = blocking(move || {
        let case = user_path(&req.case);
        if !case.is_file() && !flown6_case::fall::is_fall(&case) {
            return Err(ApiError::bad(&format!(
                "Case file not found: {}",
                case.display()
            )));
        }
        // A rebuild replaces the index and takes hours for large cases: only when confirmed.
        // `409`; the UI asks and sends the request again with `rebuildIndex` (as in FLOW).
        if !req.rebuild_index
            && !base.rebuild_index
            && flown6_case::fall::is_fall(&case)
            && let Some(why) = flown6_case::fall::Fall::open(&case)
                .ok()
                .and_then(|f| f.rebuild_needs_confirmation())
        {
            return Err(ApiError(
                StatusCode::CONFLICT,
                format!("The case index must be rebuilt ({why})."),
            ));
        }
        let mut opts = base;
        opts.case = case;
        opts.rebuild_index |= req.rebuild_index;
        // The image is only needed for raw data in the source panel; if it is gone by now, the case opens without it.
        let mut warning = None;
        opts.image = req
            .image
            .filter(|s| !s.trim().is_empty())
            .map(|s| user_path(&s))
            .filter(|p| {
                let ok = p.exists();
                if !ok {
                    warning = Some(format!(
                        "Image {} not found; raw data in the source panel is not available.",
                        p.display()
                    ));
                }
                ok
            });
        if opts.catalog.is_none() {
            opts.catalog = detect_catalog();
        }
        Ok((opts, warning))
    })
    .await?;
    // Case with a case node on another machine (ADR 0034): open it there.
    match crate::net::remote::open_remote(&h, &opts.case).await {
        Ok(Some((router, name))) => {
            set_remote_current(&h, &opts.case, router, name.clone())
                .await
                .map_err(|e| internal(&e))?;
            return Ok(Json(
                json!({ "name": name, "warning": warning, "remote": true }),
            ));
        }
        Ok(None) => {}
        Err(e) => return Err(ApiError::bad(&e)),
    }
    let o = opts.clone();
    let opening = blocking(move || {
        crate::index_build::prepare(&o).map_err(|e| ApiError::bad(&e.to_string()))
    })
    .await?;
    if let crate::index_build::Opening::Background {
        fall,
        mode,
        reason,
        stale,
    } = opening
    {
        // One background build at a time: two would read the same drives against each other.
        // The previous index (if any) is prepared first: between the check below and the start
        // of the build there must be no waiting, or two opening requests could both get through.
        let open = match stale {
            Some(st) => Some(blocking(move || Ok(OpenCase::local(st))).await?),
            None => None,
        };
        // Check and start in one step (no `.await` below while it is held): two requests at
        // the same time would otherwise both see no build running and start two.
        static STARTING: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _starting = STARTING.lock().unwrap_or_else(|e| e.into_inner());
        if h.index_builds.running() {
            return Err(ApiError::bad(
                "Another case index is still being built in the background; open this case when it is finished.",
            ));
        }
        h.index_builds.clear_finished();
        let name = fall.manifest.name.clone();
        if let Some(st) = open.as_ref().and_then(|o| o.state.clone()) {
            let base = h.base.clone();
            tokio::task::spawn_blocking(move || remember(&base, &st));
        }
        let has_stale = open.is_some();
        *h.current
            .write()
            .map_err(|_| internal("Internal lock error"))? = open;
        crate::index_build::start(&h, opts, fall, mode, reason, has_stale);
        return Ok(Json(
            json!({ "name": name, "warning": warning, "indexBuild": h.index_builds.get() }),
        ));
    }
    let hub = h.clone();
    let (st, name) = blocking(move || {
        let st = AppState::open_shared(&opts).map_err(|e| ApiError::bad(&e.to_string()))?;
        remember(&hub.base, &st);
        let name = case_name(&st.opened_path());
        Ok((st, name))
    })
    .await?;
    // The background build of this or another case no longer concerns the open case.
    h.index_builds.clear_finished();
    let mut cur = h
        .current
        .write()
        .map_err(|_| internal("Internal lock error"))?;
    *cur = Some(OpenCase::local(st));
    Ok(Json(json!({ "name": name, "warning": warning })))
}

/// Progress of the case index built in the background (`null` if none).
#[cfg(feature = "viewer")]
async fn index_build(State(h): State<HubRef>) -> Json<J> {
    Json(json!(h.index_builds.get()))
}

/// Cancels the background build of the case index ("Cancel" on the progress page or banner); its
/// state turns `cancelled` once the build has stopped.
#[cfg(feature = "viewer")]
async fn cancel_index_build(State(h): State<HubRef>) -> ApiResult<Json<J>> {
    if !h.index_builds.cancel() {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "No case index is being built".into(),
        ));
    }
    Ok(Json(json!(h.index_builds.get())))
}

#[cfg(feature = "viewer")]
async fn close_case(State(h): State<HubRef>) -> ApiResult<StatusCode> {
    *h.current
        .write()
        .map_err(|_| internal("Internal lock error"))? = None;
    Ok(StatusCode::NO_CONTENT)
}

/// Path as an argument of a child process: a relative path starting with `-` would get the
/// meaning of an option there (`flowN6 view --live`); with `./` in front it stays a path.
pub(crate) fn arg_path(p: &FsPath) -> PathBuf {
    if p.is_relative() && p.as_os_str().to_string_lossy().starts_with('-') {
        FsPath::new(".").join(p)
    } else {
        p.to_path_buf()
    }
}

/// Child processes of the window programs open no console on Windows.
pub(crate) fn no_console_window(cmd: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{
        catalog_stamp, list_dir, program_dirs_of, run_summary, shown_path, strip_verbatim,
        windows_to_wsl,
    };
    use std::path::{Path, PathBuf};

    /// The `\\?\` prefix is dropped where a shorter spelling exists.
    #[test]
    fn verbatim_prefix_is_dropped() {
        let s = |p: &str| strip_verbatim(PathBuf::from(p)).display().to_string();
        assert_eq!(s(r"\\?\C:\Faelle\x"), r"C:\Faelle\x");
        assert_eq!(s(r"\\?\UNC\server\share\x"), r"\\server\share\x");
        assert_eq!(s(r"\\?\Volume{0000}\x"), r"\\?\Volume{0000}\x");
        assert_eq!(s(r"C:\x"), r"C:\x");
        assert_eq!(s("/home/x"), "/home/x");
    }

    /// Shown paths are absolute, without `..` and (Windows) without `\\?\`.
    #[test]
    fn shown_path_is_absolute_and_plain() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("a")).unwrap();
        let p = shown_path(d.path().join("a").join("..").join("a"));
        assert!(p.is_absolute());
        assert!(!p.display().to_string().starts_with(r"\\?\"));
        assert!(!p.components().any(|c| c == std::path::Component::ParentDir));
        assert_eq!(p.file_name().unwrap(), "a");
    }

    /// Only the shown fields of `run.json` are read; a changed file is read again.
    #[test]
    fn run_summary_reads_fields_and_follows_changes() {
        let dir = tempfile::tempdir().unwrap();
        let run = dir.path().join("run.json");
        std::fs::write(
            &run,
            r#"{"stats":[1,2,3],"totals":{"artifacts":5},"image":{"path":"/x.E01"},"meta":{"created_at":"2026-01-01"}}"#,
        )
        .unwrap();
        let v = run_summary(&run).unwrap();
        assert_eq!(v["artifacts"], 5);
        assert_eq!(v["image"], "/x.E01");
        assert_eq!(v["createdAt"], "2026-01-01");
        std::fs::write(&run, r#"{"totals":{"artifacts":12345}}"#).unwrap();
        assert_eq!(run_summary(&run).unwrap()["artifacts"], 12345);
        assert!(run_summary(&dir.path().join("missing.json")).is_none());
    }

    /// "Recently opened" never keeps a path relative to the folder the program was started in.
    #[test]
    fn recent_paths_are_absolute() {
        let dir = tempfile::tempdir().unwrap();
        let base = crate::ViewOptions {
            config_dir: Some(dir.path().to_path_buf()),
            ..Default::default()
        };
        super::push_recent(&base, "./x/case.db".into(), Some("img.E01".into())).unwrap();
        let r = super::read_recent(&base);
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(Path::new(&r[0].path), cwd.join("x/case.db"));
        assert_eq!(
            r[0].image.as_deref().map(Path::new),
            Some(cwd.join("img.E01").as_path())
        );
        // The same case by its full path is the same entry.
        super::push_recent(&base, cwd.join("x/case.db").display().to_string(), None).unwrap();
        assert_eq!(super::read_recent(&base).len(), 1);
    }

    /// A cut-off listing holds the first entries in the order shown (folders first, then by
    /// name), not an arbitrary subset; a selected file is always part of it.
    #[test]
    fn dir_listing_cuts_after_sorting() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..30 {
            std::fs::write(dir.path().join(format!("f{i:02}.txt")), b"x").unwrap();
        }
        std::fs::create_dir(dir.path().join("zz_case")).unwrap();
        std::fs::write(dir.path().join(".hidden"), b"x").unwrap();
        let l = list_dir(dir.path(), false, None, 10).unwrap();
        assert!(l.truncated);
        let names: Vec<&str> = l
            .entries
            .iter()
            .map(|e| e["name"].as_str().unwrap())
            .collect();
        assert_eq!(names[0], "zz_case");
        assert_eq!(
            &names[1..],
            &[
                "f00.txt", "f01.txt", "f02.txt", "f03.txt", "f04.txt", "f05.txt", "f06.txt",
                "f07.txt", "f08.txt"
            ]
        );
        let sel = std::ffi::OsStr::new("f29.txt");
        let l = list_dir(dir.path(), false, Some(sel), 10).unwrap();
        assert_eq!(l.entries.len(), 11);
        assert_eq!(l.entries[10]["name"], "f29.txt");
        let l = list_dir(
            dir.path(),
            false,
            Some(std::ffi::OsStr::new(".hidden")),
            100,
        )
        .unwrap();
        assert!(!l.truncated);
        assert_eq!(l.entries.len(), 32);
        assert_eq!(
            list_dir(dir.path(), false, None, 100)
                .unwrap()
                .entries
                .len(),
            31
        );
    }

    #[test]
    fn catalog_stamp_changes_with_descriptions() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().join("descriptions/ios");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a.yaml"), "id: a").unwrap();
        let a = catalog_stamp(dir.path());
        assert_eq!(a, catalog_stamp(dir.path()));
        std::fs::write(d.join("b.yaml"), "id: b").unwrap();
        assert_ne!(a, catalog_stamp(dir.path()));
    }

    #[test]
    fn program_dirs_include_bundle_resources() {
        assert_eq!(
            program_dirs_of(Path::new("/opt/FLOW")),
            vec![PathBuf::from("/opt/FLOW")]
        );
        assert_eq!(
            program_dirs_of(Path::new("/Applications/FLOW.app/Contents/MacOS")),
            vec![
                PathBuf::from("/Applications/FLOW.app/Contents/MacOS"),
                PathBuf::from("/Applications/FLOW.app/Contents/Resources"),
            ]
        );
        // A folder that is only called MacOS is not a bundle.
        assert_eq!(program_dirs_of(Path::new("/x/MacOS")).len(), 1);
    }

    #[test]
    fn windows_paths_map_to_wsl_mounts() {
        assert_eq!(windows_to_wsl("E:\\"), Some(PathBuf::from("/mnt/e")));
        assert_eq!(windows_to_wsl("E:"), Some(PathBuf::from("/mnt/e")));
        assert_eq!(
            windows_to_wsl("e:/Fälle/x"),
            Some(PathBuf::from("/mnt/e/Fälle/x"))
        );
        assert_eq!(
            windows_to_wsl("C:\\Users\\a b\\case.db"),
            Some(PathBuf::from("/mnt/c/Users/a b/case.db"))
        );
        assert_eq!(windows_to_wsl("/home/x"), None);
        assert_eq!(windows_to_wsl("E:foo"), None);
        assert_eq!(windows_to_wsl("fall/case.db"), None);
    }
}
