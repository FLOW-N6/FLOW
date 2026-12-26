//! FLOW: "Create portable case" (ADR 0032) – thin layer over [`crate::portable`], like
//! `flowN6 portable`. The job runs in the Processing list: status, log and cancel via
//! `/api/launcher/jobs/{id}`. The working case is only read; writes go to the destination folder.

use crate::api::{ApiError, ApiResult};
use crate::launcher::{HubRef, blocking, internal, user_path};
use crate::portable::{self, PortableOptions, ViewerSource};
use axum::extract::{Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value as J, json};
use std::sync::atomic::Ordering;

pub fn routes(r: Router<HubRef>) -> Router<HubRef> {
    r.route("/api/launcher/portable/info", get(info))
        .route("/api/launcher/portable/scan", post(scan))
        .route("/api/launcher/portable", post(start))
}

#[derive(Deserialize)]
struct InfoQuery {
    case: String,
}

async fn info(Query(q): Query<InfoQuery>) -> ApiResult<Json<J>> {
    blocking(move || {
        let case = user_path(&q.case);
        if q.case.trim().is_empty() || !(case.is_file() || flown6_case::fall::is_fall(&case)) {
            return Err(ApiError::bad(&format!(
                "Case file not found: {}",
                case.display()
            )));
        }
        let i = portable::info(&case, &ViewerSource::Auto)
            .map_err(|e| ApiError::bad(&e.to_string()))?;
        Ok(Json(serde_json::to_value(i).map_err(internal)?))
    })
    .await
}

#[derive(Deserialize)]
struct ScanRequest {
    image: String,
    /// Keys for checking; they are not stored.
    #[serde(default)]
    unlock: Vec<String>,
}

/// Encrypted volumes of the image (ADR 0023) with unlock status. Reads only the headers of the
/// volumes; folders, archives and backups have none.
async fn scan(Json(req): Json<ScanRequest>) -> ApiResult<Json<J>> {
    blocking(move || {
        let keys = crate::processing::parse_keys(&req.unlock)?;
        let path = user_path(&req.image);
        if req.image.trim().is_empty() || !path.exists() {
            return Err(ApiError::bad(&format!(
                "Image not found: {}",
                path.display()
            )));
        }
        let volumes = flown6_image::crypt::scan_image(&path, &keys)
            .map_err(|e| ApiError::bad(&format!("Image not readable: {e}")))?;
        Ok(Json(json!({ "volumes": volumes })))
    })
    .await
}

/// Image of an exhibit (case with exhibits, ADR 0033).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExhibitImage {
    exhibit: String,
    image: String,
    #[serde(default)]
    unlock: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PortableRequest {
    /// Case file or case folder.
    case: String,
    out_dir: String,
    /// Image for media that are not in the media store; empty = media store only.
    #[serde(default)]
    image: Option<String>,
    /// Largest media file in MB; if missing or `0`, all media are included.
    #[serde(default)]
    max_media_mb: Option<u64>,
    #[serde(default = "yes")]
    notes: bool,
    /// With the sidecar, also include the entries of the imported lists.
    #[serde(default = "yes")]
    list_entries: bool,
    #[serde(default = "yes")]
    viewer: bool,
    #[serde(default)]
    webview2: bool,
    /// Media as uncompressed `case.media.zip` (ADR 0036); `false` = folder `case.media/`.
    #[serde(default = "yes")]
    media_zip: bool,
    /// Map extract around the locations from the detail map of the settings (ADR 0070).
    #[serde(default = "yes")]
    map: bool,
    /// Keys for an encrypted image; used only for opening.
    #[serde(default)]
    unlock: Vec<String>,
    /// For a case: image per exhibit; `image`/`unlock` do not apply then.
    #[serde(default)]
    images: Vec<ExhibitImage>,
}

fn yes() -> bool {
    true
}

async fn start(State(h): State<HubRef>, Json(req): Json<PortableRequest>) -> ApiResult<Json<J>> {
    // Looks at the case, the destination and the images, possibly on slow network shares.
    crate::launcher::blocking(move || start_checked(h, req)).await
}

fn start_checked(h: HubRef, req: PortableRequest) -> ApiResult<Json<J>> {
    let case = user_path(&req.case);
    let is_fall = flown6_case::fall::is_fall(&case);
    if req.case.trim().is_empty() || !(case.is_file() || is_fall) {
        return Err(ApiError::bad(&format!(
            "Case file not found: {}",
            case.display()
        )));
    }
    if req.out_dir.trim().is_empty() {
        return Err(ApiError::bad("Destination folder missing"));
    }
    let out = user_path(&req.out_dir);
    if out.is_dir() && std::fs::read_dir(&out).map_err(internal)?.next().is_some() {
        return Err(ApiError::bad(&format!(
            "The destination folder is not empty: {} – please choose a new or empty folder.",
            out.display()
        )));
    }
    let image = req
        .image
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(user_path);
    if let Some(p) = image.as_ref().filter(|p| !p.exists()) {
        return Err(ApiError::bad(&format!("Image not found: {}", p.display())));
    }
    let keys = crate::processing::parse_keys(&req.unlock)?;
    // Case: image per exhibit (empty paths = without image).
    let mut exhibit_images = vec![];
    if is_fall {
        let f = flown6_case::fall::Fall::open(&case).map_err(|e| ApiError::bad(&e.to_string()))?;
        for x in &req.images {
            if x.image.trim().is_empty() {
                continue;
            }
            if f.exhibit(&x.exhibit).is_none() {
                return Err(ApiError::bad(&format!(
                    "No exhibit {} in the case",
                    x.exhibit
                )));
            }
            let p = user_path(&x.image);
            if !p.exists() {
                return Err(ApiError::bad(&format!(
                    "Exhibit {}: image not found: {}",
                    x.exhibit,
                    p.display()
                )));
            }
            exhibit_images.push((
                x.exhibit.clone(),
                p,
                crate::processing::parse_keys(&x.unlock)?,
            ));
        }
    }
    let opts = portable_options(&h, &req);
    let job = crate::processing::new_job(&h, out.clone(), image.clone().unwrap_or_default());
    let id = job.id();
    let entry = job.clone();
    std::thread::Builder::new()
        .name(format!("flown6-portable-{id}"))
        .spawn(move || {
            let result = (|| -> Result<J, String> {
                let open = |p: &std::path::Path, keys: &flown6_image::crypt::Keys| {
                    job.log(&format!("Opening image: {}", p.display()));
                    let o = flown6_image::OpenOptions {
                        keys: keys.clone(),
                        carve: None,
                        cancel: Some(job.cancel.clone()),
                        ..Default::default()
                    };
                    flown6_image::open_image_opts(p, &o, &mut |m| job.log(m))
                        .map_err(|e| format!("Image not readable: {e}"))
                };
                let r = if is_fall {
                    let mut opened = vec![];
                    for (id, p, k) in &exhibit_images {
                        opened.push((id.clone(), open(p, k)?));
                    }
                    let images: portable::Images = opened
                        .iter()
                        .map(|(id, i)| (id.clone(), i.as_ref()))
                        .collect();
                    portable::export_portable_fall(
                        &case,
                        &out,
                        &images,
                        &opts,
                        Some(&job.cancel),
                        &mut |m| job.log(m),
                    )
                } else {
                    let opened = match &image {
                        Some(p) => Some(open(p, &keys)?),
                        None => None,
                    };
                    portable::export_portable(
                        &case,
                        &out,
                        opened.as_deref(),
                        &opts,
                        Some(&job.cancel),
                        &mut |m| job.log(m),
                    )
                }
                .map_err(|e| e.to_string())?;
                for w in &r.warnings {
                    job.log(&format!("Warning: {w}"));
                }
                serde_json::to_value(&r).map_err(|e| e.to_string())
            })();
            finish_job(&job, result);
        })
        .map_err(|e| {
            // No thread: the job must not stay on "running".
            entry.finish("failed", None, Some(e.to_string()));
            internal(e)
        })?;
    Ok(Json(json!({ "id": id })))
}

/// Completes a "Create portable case" job (status, log).
fn finish_job(job: &crate::processing::Job, result: Result<J, String>) {
    match result {
        Ok(summary) => {
            job.log("Done.");
            job.finish("done", Some(summary), None);
        }
        Err(_) if job.cancel.load(Ordering::Relaxed) => {
            job.log("Cancelled; the destination folder has been emptied again.");
            job.finish("cancelled", None, None);
        }
        Err(e) => {
            job.log(&format!("Error: {e}"));
            job.finish("failed", None, Some(e));
        }
    }
}

fn portable_options(h: &HubRef, req: &PortableRequest) -> PortableOptions {
    PortableOptions {
        max_media_bytes: req
            .max_media_mb
            .filter(|mb| *mb > 0)
            .map(|mb| mb.saturating_mul(1 << 20)),
        include_notes: req.notes,
        include_list_entries: req.list_entries,
        media_zip: req.media_zip,
        viewer: if req.viewer {
            ViewerSource::Auto
        } else {
            ViewerSource::None
        },
        webview2: req.webview2,
        catalog_root: h.catalog_root(None),
        map: if req.map {
            crate::map::read_settings(crate::launcher::config_dir(&h.base).as_deref())
                .pmtiles
                .map(std::path::PathBuf::from)
                .filter(|p| p.is_file())
        } else {
            None
        },
        ..Default::default()
    }
}
