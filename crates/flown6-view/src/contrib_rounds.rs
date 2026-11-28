//! Analysis rounds of FLOW Identify in the open case (ADR 0060).
//!
//! A round (`<fall>/contrib/<n>/round.json`) has a supplement source `<exhibit>-E<n>` in the case.
//! If it is `pending`, the UI starts the verification on the device for exactly this source on
//! opening. After completion the viewer writes the result to
//! `contrib/<n>/private/verification.json` (records confirmed on the device as ground truth – real
//! values, hence under `private/`) and lets `flowN6 round apply` do the rest. The viewer stays
//! free of network code and of any dependency on `flown6-contrib` (ADR 0006, 0007).

use crate::AppRef;
use crate::api::{Actor, ApiError, ApiResult};
use crate::state::AppState;
use crate::verification::SourceInfo;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use flown6_case::verification::format::{Check, Outcome};
use flown6_case::verification::store::Session;
use serde::Deserialize;
use serde_json::{Value as J, json};
use std::path::PathBuf;

pub fn routes() -> Router<AppRef> {
    Router::new()
        .route("/api/contrib/rounds", get(list))
        .route("/api/contrib/rounds/{n}/apply", post(apply))
        .route("/api/contrib/rounds/{n}/reject", post(reject))
        .route("/api/contrib/rounds/{n}/share", post(share))
        .route(
            "/api/contrib/session/{id}",
            get(crate::cli_session::session_status),
        )
        .route(
            "/api/contrib/session/{id}/answer",
            post(crate::cli_session::answer),
        )
        .route(
            "/api/contrib/session/{id}/cancel",
            post(crate::cli_session::cancel),
        )
}

fn bad(msg: impl ToString) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, msg.to_string())
}

/// Is the source a supplement source (ADR 0060)?
pub fn is_supplement(st: &AppState, src: &SourceInfo) -> bool {
    let id = src.prefix.trim_end_matches('/');
    st.fall.as_ref().is_some_and(|f| {
        f.manifest
            .exhibits
            .iter()
            .any(|e| e.id == id && e.supplement.is_some())
    })
}

fn rounds_dir(st: &AppState) -> Option<PathBuf> {
    st.fall.as_ref().map(|f| f.dir.join("contrib"))
}

/// All `round.json` of the case as JSON (the viewer knows the format read-only).
fn read_rounds(st: &AppState) -> Vec<J> {
    let Some(dir) = rounds_dir(st) else {
        return vec![];
    };
    let mut v: Vec<J> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| std::fs::read(e.path().join("round.json")).ok())
        .filter_map(|b| serde_json::from_slice::<J>(&b).ok())
        .filter(|r| r["format"] == "flown6-contrib-round/1")
        .collect();
    v.sort_by_key(|r| r["round"].as_u64().unwrap_or(0));
    v
}

fn round_dir(st: &AppState, n: u32) -> ApiResult<PathBuf> {
    let d = rounds_dir(st)
        .ok_or_else(|| bad("Analysis rounds exist only in a case folder"))?
        .join(n.to_string());
    if !d.join("round.json").is_file() {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            format!("Round {n} not found"),
        ));
    }
    Ok(d)
}

fn read_round(st: &AppState, n: u32) -> ApiResult<J> {
    let d = round_dir(st, n)?;
    let b = std::fs::read(d.join("round.json")).map_err(|e| bad(e.to_string()))?;
    serde_json::from_slice(&b).map_err(|e| bad(e.to_string()))
}

/// Name of the source (as in `meta.sources`) for the supplement `id`.
fn source_name(c: &rusqlite::Connection, st: &AppState, id: &str) -> Option<String> {
    crate::verification::sources(c, st)
        .into_iter()
        .find(|s| s.prefix.trim_end_matches('/') == id)
        .map(|s| s.source)
}

async fn list(State(st): State<AppRef>) -> ApiResult<Json<J>> {
    // Asked on every case open (ContribPrompt). Most cases have no rounds: answer without
    // a database connection, so the call never queues behind slow queries of a large case
    // (it used to run into the 120 s query limit → 503 while the case was loading).
    let st3 = st.clone();
    let rounds = tokio::task::spawn_blocking(move || read_rounds(&st3))
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let fall_dir = st.fall.as_ref().map(|f| f.dir.display().to_string());
    if rounds.is_empty() {
        return Ok(Json(json!({ "fall": fall_dir, "rounds": [] })));
    }
    let st2 = st.clone();
    crate::api::with_conn(&st, move |c| {
        let sessions = st2
            .notes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .verification_sessions()
            .unwrap_or_default();
        let in_fall = |id: &str| {
            st2.fall
                .as_ref()
                .is_some_and(|f| f.manifest.exhibits.iter().any(|e| e.id == id))
        };
        let out: Vec<J> = rounds
            .into_iter()
            .map(|mut r| {
                let sup = r["supplement"].as_str().unwrap_or_default().to_string();
                let attached = !sup.is_empty() && in_fall(&sup);
                let source = if attached {
                    source_name(c, &st2, &sup)
                } else {
                    None
                };
                let sess = source.as_ref().and_then(|s| {
                    sessions
                        .iter()
                        .filter(|x| &x.source == s)
                        .max_by_key(|x| x.created_at)
                });
                let status = r["status"].as_str().unwrap_or_default().to_string();
                r["attached"] = json!(attached);
                r["source"] = json!(source);
                r["session"] = json!(sess.map(|x| json!({ "id": x.id, "status": x.status })));
                // Waiting for verification: attached, `pending`, no completed session.
                r["needsVerification"] = json!(
                    attached
                        && status == "pending"
                        && sess.is_none_or(
                            |x| x.status == flown6_case::verification::store::Status::Open
                        )
                );
                // Ground truth and paths stay in the case; the UI does not need them.
                if let Some(o) = r.as_object_mut() {
                    o.remove("log");
                }
                r
            })
            .collect();
        Ok(Json(json!({
            "fall": st2.fall.as_ref().map(|f| f.dir.display().to_string()),
            "rounds": out,
        })))
    })
    .await
}

/// Ground truth row from a record confirmed on the device: text fields as `match`, time fields
/// as `expect` (tolerance 60 s – the device shows minutes).
fn truth_entry(c: &rusqlite::Connection, st: &AppState, artifact_id: i64) -> Option<J> {
    let (did, data): (String, String) = c
        .query_row(
            "SELECT description_id, data FROM artifacts WHERE id = ?1",
            [artifact_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok()?;
    let d = st.catalog.get(&did)?.parsed.as_ref()?;
    let data: J = serde_json::from_str(&data).ok()?;
    let mut matcher = serde_json::Map::new();
    let mut expect = serde_json::Map::new();
    for (name, f) in &d.fields {
        let v = &data[name];
        if v.is_null() {
            continue;
        }
        match f.ty {
            flown6_catalog::FieldType::Datetime => {
                expect.insert(name.clone(), v.clone());
            }
            flown6_catalog::FieldType::String if v.as_str().is_some_and(|s| !s.is_empty()) => {
                matcher.insert(name.clone(), v.clone());
            }
            _ => {}
        }
    }
    if matcher.is_empty() {
        return None;
    }
    Some(json!({
        "artifact": did, "match": matcher, "expect": expect, "tolerance_s": 60, "origin": "device",
    }))
}

/// Result of a completed session for `round apply` (without values except `truth`).
fn verification_input(c: &rusqlite::Connection, st: &AppState, s: &Session) -> J {
    use flown6_case::verification::store::Status;
    if s.status == Status::NotPossible {
        return json!({ "outcome": "not_possible", "session": s.uuid, "reason": s.reason });
    }
    let (mut ok, mut dev, mut nc) = (0u32, 0u32, 0u32);
    let mut deviations = vec![];
    let mut truth = vec![];
    for p in &s.plan {
        let Some(r) = s.result(&p.id) else { continue };
        match r.outcome {
            Outcome::Ok => {
                ok += 1;
                if matches!(p.check, Check::Record | Check::Message)
                    && let Some(id) = p.artifact_id
                    && let Some(t) = truth_entry(c, st, id)
                {
                    truth.push(t);
                }
            }
            Outcome::Deviation => {
                dev += 1;
                deviations.push(json!({
                    "descriptionId": p.description_id, "check": p.check.as_str(),
                    "deviation": r.deviation.map(|d| d.as_str()),
                }));
            }
            Outcome::NotCheckable => nc += 1,
        }
    }
    // Verified: no deviation and at least three confirmed records – or all planned ones.
    let planned = s
        .plan
        .iter()
        .filter(|p| matches!(p.check, Check::Record | Check::Message))
        .count();
    let outcome = if dev > 0 {
        "deviation"
    } else if !truth.is_empty() && (truth.len() >= 3 || truth.len() == planned) {
        "verified"
    } else {
        "not_possible"
    };
    let reason = (outcome == "not_possible")
        .then(|| format!("too few confirmed records ({} of at least 3)", truth.len()));
    json!({
        "outcome": outcome, "session": s.uuid, "ok": ok, "deviation": dev, "notCheckable": nc,
        "deviations": deviations, "reason": reason, "truth": truth, "planned": planned,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApplyReq {
    session_id: i64,
}

fn run_cli(args: &[std::ffi::OsString]) -> ApiResult<J> {
    let cli = crate::cli_session::cli_path()
        .ok_or_else(|| bad("Command-line tool `flowN6` not found"))?;
    let mut cmd = std::process::Command::new(&cli);
    cmd.arg("--json")
        .args(args)
        .stdin(std::process::Stdio::null());
    crate::launcher::no_console_window(&mut cmd);
    let out = cmd
        .output()
        .map_err(|e| bad(format!("{} could not be started: {e}", cli.display())))?;
    let text = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(bad(err
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("flowN6 round failed")
            .to_string()));
    }
    Ok(serde_json::from_str(text.trim()).unwrap_or(json!({ "output": text })))
}

async fn apply(
    State(st): State<AppRef>,
    Actor(actor): Actor,
    Path(n): Path<u32>,
    Json(req): Json<ApplyReq>,
) -> ApiResult<Json<J>> {
    let dir = round_dir(&st, n)?;
    let round = read_round(&st, n)?;
    let sup = round["supplement"].as_str().unwrap_or_default().to_string();
    let st2 = st.clone();
    let sup2 = sup.clone();
    let input = crate::api::with_conn(&st, move |c| {
        let sess = st2
            .notes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .verification_session(req.session_id)
            .map_err(|e| bad(e.to_string()))?
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Session not found".into()))?;
        if source_name(c, &st2, &sup2).as_deref() != Some(sess.source.as_str()) {
            return Err(bad("The session does not belong to this round"));
        }
        if sess.status == flown6_case::verification::store::Status::Open {
            return Err(bad("The verification is not finished yet"));
        }
        Ok(verification_input(c, &st2, &sess))
    })
    .await?;
    let private = dir.join("private");
    std::fs::create_dir_all(&private).map_err(|e| bad(e.to_string()))?;
    std::fs::write(
        private.join("verification.json"),
        serde_json::to_vec_pretty(&input).map_err(|e| bad(e.to_string()))?,
    )
    .map_err(|e| bad(e.to_string()))?;
    let fall = st
        .fall
        .as_ref()
        .map(|f| f.dir.clone())
        .ok_or_else(|| bad("not a case"))?;
    let mut args: Vec<std::ffi::OsString> = vec!["round".into(), "apply".into(), "--case".into()];
    args.push(crate::launcher::arg_path(&fall).into());
    args.extend(["--round".into(), n.to_string().into()]);
    if let Some(c) = &st.config_dir {
        args.push("--config-dir".into());
        args.push(crate::launcher::arg_path(c).into());
    }
    let r = tokio::task::spawn_blocking(move || run_cli(&args))
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    if let Ok(n2) = st.notes.lock() {
        let _ = n2.log(
            &actor,
            "contrib.verification.apply",
            Some(&sup),
            Some(input["outcome"].as_str().unwrap_or_default()),
        );
    }
    let round = read_round(&st, n)?;
    Ok(Json(json!({
        "outcome": input["outcome"], "reason": input["reason"],
        "ok": input["ok"], "deviation": input["deviation"], "notCheckable": input["notCheckable"],
        "status": round["status"], "passed": r["passed"], "groundTruth": r["groundTruth"],
        "staging": dir.display().to_string(),
    })))
}

#[derive(Deserialize, Default)]
struct RejectReq {
    #[serde(default)]
    reason: Option<String>,
}

async fn reject(
    State(st): State<AppRef>,
    Path(n): Path<u32>,
    body: Option<Json<RejectReq>>,
) -> ApiResult<Json<J>> {
    round_dir(&st, n)?;
    let reason = body
        .and_then(|b| b.0.reason)
        .filter(|r| !r.trim().is_empty())
        .unwrap_or_else(|| "cancelled".into());
    let fall = st
        .fall
        .as_ref()
        .map(|f| f.dir.clone())
        .ok_or_else(|| bad("not a case"))?;
    let mut args: Vec<std::ffi::OsString> = vec!["round".into(), "reject".into(), "--case".into()];
    args.push(crate::launcher::arg_path(&fall).into());
    // Reason as `--reason=<text>`: a text starting with `-` ("- device not available")
    // would be an option as a separate argument and make the call fail.
    args.extend([
        "--round".into(),
        n.to_string().into(),
        format!("--reason={reason}").into(),
    ]);
    if let Some(c) = &st.config_dir {
        args.push("--config-dir".into());
        args.push(crate::launcher::arg_path(c).into());
    }
    tokio::task::spawn_blocking(move || run_cli(&args))
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    // The case index has changed: the UI reopens the case.
    Ok(Json(json!({ "status": "rejected", "reopen": true })))
}

#[derive(Deserialize, Default)]
struct ShareReq {
    /// As an issue (draft) instead of a pull request.
    #[serde(default)]
    issue: bool,
}

/// "Share on GitHub" directly from the viewer (ADR 0060): starts `flowN6 pr --ui json` for the
/// round as a session with JSON dialog. A pull request only after a passed verification; otherwise
/// only as an issue (draft). The literal `yes` is typed by the user in the dialog (rule 5); whatever
/// goes onto the network is done by the CLI.
async fn share(
    State(st): State<AppRef>,
    Path(n): Path<u32>,
    body: Option<Json<ShareReq>>,
) -> ApiResult<Json<J>> {
    let issue = body.map(|b| b.0.issue).unwrap_or_default();
    let dir = round_dir(&st, n)?;
    let round = read_round(&st, n)?;
    let status = round["status"].as_str().unwrap_or_default();
    match (status, issue) {
        ("verified", _) | ("not_possible" | "deviation" | "failed", true) => {}
        ("shared", _) => return Err(bad("This round has already been shared.")),
        (_, false) => {
            return Err(bad(
                "A pull request requires a passed verification on the device.",
            ));
        }
        (s, true) => {
            return Err(bad(format!(
                "A round in the status “{s}” cannot be shared."
            )));
        }
    }
    let cli = crate::cli_session::cli_path()
        .ok_or_else(|| bad("Command-line tool `flowN6` not found"))?;
    let mut cmd = std::process::Command::new(&cli);
    cmd.arg("pr")
        .args(["--ui", "json", "--staging"])
        .arg(crate::launcher::arg_path(&dir));
    if issue {
        cmd.arg("--issue");
    }
    if let Some(c) = &st.catalog_root {
        cmd.arg("--catalog").arg(crate::launcher::arg_path(c));
    }
    let label = dir.display().to_string();
    crate::cli_session::spawn(
        st.config_dir.as_deref(),
        cmd,
        &cli,
        &label,
        Some(&label),
        "share",
    )
}

/// Status of a local description in this machine's local catalog (`pending`, `verified`,
/// `shared` …); `local` if it is not (or no longer) listed there, e.g. on another machine.
pub fn local_status(config_dir: &Option<PathBuf>, id: &str, sha256: &str) -> String {
    // Own importers (ADR 0089) are not in `catalog-local.json`.
    if id
        .split('/')
        .nth(1)
        .is_some_and(|p| p.starts_with(flown6_catalog::importers::PACKAGE_PREFIX))
    {
        return flown6_catalog::importers::STATUS.to_string();
    }
    config_dir
        .as_deref()
        .and_then(|c| flown6_catalog::local::LocalCatalog::load(c).ok())
        .and_then(|l| {
            l.entries
                .into_iter()
                .find(|e| e.id == id && (e.sha256.is_empty() || e.sha256 == sha256))
        })
        .map_or_else(|| "local".to_string(), |e| e.status)
}

/// Catalog root (staging folder) of a local description on this machine.
pub fn local_root(config_dir: &Option<PathBuf>, id: &str) -> Option<PathBuf> {
    let l = flown6_catalog::local::LocalCatalog::load(config_dir.as_deref()?).ok()?;
    l.get(id).map(|e| e.root.clone())
}
