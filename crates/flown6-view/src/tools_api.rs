//! ffmpeg in the UI (ADR 0074): status, download on request, choose a file, "later".
//!
//! - `GET /api/tools/ffmpeg`: which ffmpeg runs would use (or none), the download offer
//!   (Windows x64) or the install command (Linux/macOS), progress of a running download.
//! - `POST /api/tools/ffmpeg/download`, `…/cancel`: fetch the pinned build ([`tools::WINDOWS_OFFER`]).
//! - `POST /api/tools/ffmpeg/file` `{path}`: take an `ffmpeg(.exe)` or a build ZIP.
//! - `POST /api/tools/ffmpeg/decline` `{on}`: do not ask again at start.
//! - `POST /api/tools/ffmpeg/remove`: delete the one in the tools folder.

use crate::api::{ApiError, ApiResult};
use crate::launcher::{HubRef, blocking};
use crate::tools::{self, WINDOWS_OFFER};
use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use serde::Deserialize;
use serde_json::{Value as J, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

pub fn routes(r: Router<HubRef>) -> Router<HubRef> {
    r.route("/api/tools/ffmpeg", get(status))
        .route("/api/tools/ffmpeg/download", post(download))
        .route("/api/tools/ffmpeg/cancel", post(cancel))
        .route("/api/tools/ffmpeg/file", post(choose_file))
        .route("/api/tools/ffmpeg/decline", post(decline))
        .route("/api/tools/ffmpeg/remove", post(remove))
}

fn internal(e: impl ToString) -> ApiError {
    ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

#[derive(Default)]
struct Download {
    cancel: AtomicBool,
    state: Mutex<J>,
}

fn job() -> &'static Mutex<Option<Arc<Download>>> {
    static D: OnceLock<Mutex<Option<Arc<Download>>>> = OnceLock::new();
    D.get_or_init(Default::default)
}

fn offer_available() -> bool {
    cfg!(all(windows, target_arch = "x86_64"))
}

/// Install command for the platform, if there is no download.
fn install_hint() -> Option<&'static str> {
    if cfg!(target_os = "macos") {
        Some("brew install ffmpeg")
    } else if cfg!(target_os = "linux") {
        Some("sudo apt install ffmpeg   ·   sudo dnf install ffmpeg   ·   sudo pacman -S ffmpeg")
    } else if cfg!(windows) && !offer_available() {
        Some("winget install ffmpeg")
    } else {
        None
    }
}

async fn status(State(h): State<HubRef>) -> ApiResult<Json<J>> {
    blocking(move || {
        let found = tools::resolve(&h.base);
        let version = found.as_ref().and_then(|(p, _)| tools::ffmpeg_version(p));
        let dl = job()
            .lock()
            .ok()
            .and_then(|j| j.clone())
            .and_then(|d| d.state.lock().ok().map(|s| s.clone()));
        Ok(Json(json!({
            // Present and answering like ffmpeg.
            "found": version.is_some(),
            "path": found.as_ref().map(|(p, _)| p.display().to_string()),
            "source": found.as_ref().map(|(_, s)| *s),
            "version": version,
            "declined": tools::declined(&h.base),
            "toolsDir": tools::ffmpeg_dir(&h.base).map(|d| d.display().to_string()),
            "offer": offer_available().then(|| json!({
                "version": WINDOWS_OFFER.version,
                "url": WINDOWS_OFFER.url,
                "size": WINDOWS_OFFER.size,
                "sha256": WINDOWS_OFFER.sha256,
                "builder": WINDOWS_OFFER.builder,
                "page": WINDOWS_OFFER.page,
                "license": WINDOWS_OFFER.license,
            })),
            "installHint": install_hint(),
            "download": dl,
        })))
    })
    .await
}

fn set(d: &Download, f: impl FnOnce(&mut J)) {
    if let Ok(mut s) = d.state.lock() {
        f(&mut s);
    }
}

async fn download(State(h): State<HubRef>) -> ApiResult<StatusCode> {
    if !offer_available() {
        return Err(ApiError::bad("No download for this platform"));
    }
    let dir = tools::ffmpeg_dir(&h.base).ok_or_else(|| ApiError::bad("No configuration folder"))?;
    let d = {
        let mut j = job().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(x) = j.as_ref()
            && x.state.lock().is_ok_and(|s| s["status"] == "running")
        {
            return Ok(StatusCode::ACCEPTED);
        }
        let d = Arc::new(Download::default());
        set(
            &d,
            |s| *s = json!({ "status": "running", "done": 0, "total": WINDOWS_OFFER.size }),
        );
        *j = Some(d.clone());
        d
    };
    let base = h.base.clone();
    tokio::spawn(async move {
        let r = fetch(&dir, &d).await;
        let r = match r {
            Ok(zip) => {
                set(&d, |s| s["status"] = json!("installing"));
                tokio::task::spawn_blocking(move || {
                    let r = install_zip(&base, &zip);
                    let _ = std::fs::remove_file(&zip);
                    r
                })
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r)
            }
            Err(e) => Err(e),
        };
        set(&d, |s| match r {
            Ok(p) => {
                s["status"] = json!("done");
                flown6_log::info!(crate::diag::codes::FFMPEG_INSTALLED);
                flown6_log::say(&format!(
                    "ffmpeg {} installed: {}",
                    WINDOWS_OFFER.version,
                    p.display()
                ));
            }
            Err(_) if d.cancel.load(Ordering::Relaxed) => s["status"] = json!("cancelled"),
            Err(e) => {
                s["status"] = json!("failed");
                s["error"] = json!(e);
            }
        });
    });
    Ok(StatusCode::ACCEPTED)
}

/// Downloads the ZIP next to the tools folder and checks its SHA-256.
async fn fetch(dir: &std::path::Path, d: &Arc<Download>) -> Result<PathBuf, String> {
    let parent = dir.parent().ok_or("No tools folder")?;
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let zip = parent.join("ffmpeg-download.zip");
    let mut file = std::fs::File::create(&zip).map_err(|e| e.to_string())?;
    let d2 = d.clone();
    let mut progress = move |done: u64, total: Option<u64>| {
        set(&d2, |s| {
            s["done"] = json!(done);
            if let Some(t) = total {
                s["total"] = json!(t);
            }
        });
    };
    let r = flown6_net::download::download_to(
        WINDOWS_OFFER.url,
        &mut file,
        0,
        &mut progress,
        &d.cancel,
        std::time::Duration::from_secs(60),
    )
    .await;
    drop(file);
    if let Err(e) = r {
        let _ = std::fs::remove_file(&zip);
        return Err(e.to_string());
    }
    let zip2 = zip.clone();
    let sha = tokio::task::spawn_blocking(move || sha256_file(&zip2))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    if sha != WINDOWS_OFFER.sha256 {
        let _ = std::fs::remove_file(&zip);
        return Err(format!(
            "SHA-256 of the download is {sha}, expected {expected} – not installed",
            expected = WINDOWS_OFFER.sha256
        ));
    }
    Ok(zip)
}

fn sha256_file(p: &std::path::Path) -> std::io::Result<String> {
    use sha2::Digest;
    use std::io::Read;
    let mut f = std::fs::File::open(p)?;
    let mut h = sha2::Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn install_zip(base: &crate::ViewOptions, zip: &std::path::Path) -> Result<PathBuf, String> {
    let (bin, extra) = tools::from_zip(zip, Some(WINDOWS_OFFER.root)).map_err(|e| e.to_string())?;
    let source = format!(
        "FFmpeg {v}, build by {b} ({page}), licence {l}.\nDownloaded by FLOW on request from\n{url}\nSHA-256 of the archive: {sha}\nOnly bin/ffmpeg.exe, LICENSE and README.txt of the archive are kept here.\n",
        v = WINDOWS_OFFER.version,
        b = WINDOWS_OFFER.builder,
        page = WINDOWS_OFFER.page,
        l = WINDOWS_OFFER.license,
        url = WINDOWS_OFFER.url,
        sha = WINDOWS_OFFER.sha256,
    );
    tools::install(base, &bin, &extra, &source).map_err(|e| e.to_string())
}

async fn cancel() -> ApiResult<StatusCode> {
    if let Some(d) = job().lock().ok().and_then(|j| j.clone()) {
        d.cancel.store(true, Ordering::Relaxed);
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct FileReq {
    path: String,
}

/// An ffmpeg program or a build ZIP chosen by the user.
async fn choose_file(
    State(h): State<HubRef>,
    crate::api::LocalPaths(local): crate::api::LocalPaths,
    Json(b): Json<FileReq>,
) -> ApiResult<Json<J>> {
    // A path names a file on this machine: not from someone at the browser access (ADR 0079).
    if !local {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "A path on the server cannot be named from the browser".into(),
        ));
    }
    blocking(move || {
        let p = PathBuf::from(b.path.trim());
        if !p.is_file() {
            return Err(ApiError::bad(&format!(
                "Not a file: {path}",
                path = p.display()
            )));
        }
        let is_zip = p.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip"));
        let (bin, extra) = if is_zip {
            tools::from_zip(&p, None).map_err(|e| ApiError::bad(&e.to_string()))?
        } else {
            (std::fs::read(&p).map_err(internal)?, vec![])
        };
        let source = format!("Chosen by the user in FLOW: {path}\n", path = p.display());
        let path = tools::install(&h.base, &bin, &extra, &source)
            .map_err(|e| ApiError::bad(&e.to_string()))?;
        Ok(Json(json!({
            "path": path.display().to_string(),
            "version": tools::ffmpeg_version(&path),
        })))
    })
    .await
}

#[derive(Deserialize)]
struct DeclineReq {
    on: bool,
}

async fn decline(State(h): State<HubRef>, Json(b): Json<DeclineReq>) -> ApiResult<StatusCode> {
    blocking(move || {
        tools::set_declined(&h.base, b.on).map_err(internal)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn remove(State(h): State<HubRef>) -> ApiResult<StatusCode> {
    blocking(move || {
        tools::remove(&h.base).map_err(internal)?;
        // The finished download belongs to the removed copy; a running one keeps its state.
        let mut j = job().lock().unwrap_or_else(|e| e.into_inner());
        if j.as_ref().is_some_and(|d| {
            d.state
                .lock()
                .is_ok_and(|s| s["status"] != "running" && s["status"] != "installing")
        }) {
            *j = None;
        }
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}
