//! Verification on the device (ADR 0024): plan a sample, record answers in the sidecar,
//! put a signed submission into the outbox.
//!
//! The viewer stays free of network code (rule 2). Matching with the central DB is done by the CLI
//! (`flowN6 verification sync`), which is started here as a child process only at the push of a button.

use crate::api::{
    Actor, ApiError, ApiResult, AppRef, meta_value, thread_messages_json, threads_page,
};
use crate::catalog::DescEntry;
use crate::query::Params;
use crate::state::AppState;
use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use flown6_case::notes::Notes;
use flown6_case::verification::format::{Coverage, Identity, Tool, check_os_version, os_major};
use flown6_case::verification::reviewer;
use flown6_case::verification::store::{NewSession, PlannedCheck, Session, Status, random_seed};
use flown6_case::verification::{Check, Deviation, Outcome};
use rusqlite::{Connection, OptionalExtension, params_from_iter};
use serde::Deserialize;
use serde_json::{Value as J, json};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

/// Maximum number of descriptions and checks of a session (about a quarter of an hour).
pub const MAX_DESCRIPTIONS: usize = 5;
pub const MAX_CHECKS: usize = 16;
/// Up to this size a conversation can be counted on the device.
pub const COUNTABLE: i64 = 30;
/// Largest coverage snapshot that can be imported.
const MAX_COVERAGE_BYTES: usize = 64 << 20;

pub fn routes() -> Router<AppRef> {
    Router::new()
        .route("/api/verification", get(overview))
        .route("/api/verification/start", post(start))
        .route("/api/verification/not-possible", post(not_possible))
        .route("/api/verification/reviewer", post(set_reviewer))
        // Snapshots may be larger than the 2 MiB axum otherwise allows per request.
        .route(
            "/api/verification/coverage",
            post(import_coverage).layer(DefaultBodyLimit::max(MAX_COVERAGE_BYTES)),
        )
        .route("/api/verification/sync", post(sync))
        .route("/api/verification/{id}", get(one).delete(discard))
        .route("/api/verification/{id}/answer", post(answer))
        .route("/api/verification/{id}/missing-apps", post(missing_apps))
        .route("/api/verification/{id}/app-version", post(app_version))
        .route("/api/verification/{id}/preview", get(preview))
        .route("/api/verification/{id}/finish", post(finish))
        .route("/api/verification/{id}/reopen", post(reopen))
        .route(
            "/api/verification/{id}/submission.json",
            get(submission_file),
        )
}

fn bad(msg: impl ToString) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, msg.to_string())
}

fn case_err(e: flown6_case::CaseError) -> ApiError {
    match e {
        flown6_case::CaseError::Input(m) => bad(m),
        other => ApiError::from(other),
    }
}

/// Folder of the verification in the configuration folder.
fn vdir(st: &AppState) -> ApiResult<PathBuf> {
    st.config_dir
        .as_deref()
        .map(reviewer::dir)
        .ok_or_else(|| bad("No configuration folder: set FLOWN6_CONFIG_DIR"))
}

/// Writes only if the sidecar is persistent; otherwise the record would be gone after quitting.
fn writable(st: &AppState) -> ApiResult<()> {
    if !st.notes_state.persistent {
        return Err(bad(
            "Sidecar not persistent: the verification needs a writable case directory",
        ));
    }
    Ok(())
}

async fn notes<T: Send + 'static>(
    st: &AppRef,
    write: bool,
    f: impl FnOnce(&Notes, &AppState) -> ApiResult<T> + Send + 'static,
) -> ApiResult<T> {
    let st2 = st.clone();
    let r = tokio::task::spawn_blocking(move || {
        let g = st2.notes.lock().unwrap_or_else(|e| e.into_inner());
        f(&g, &st2)
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if write {
        st.bump_annotations();
    }
    r
}

// ------------------------------------------------------------------ Sources and suggestions

/// A source of the case: `""` for an image, otherwise the name in the merged case.
#[derive(Debug, Clone)]
pub struct SourceInfo {
    pub source: String,
    pub label: String,
    /// Path prefix (`<name>/`) or empty.
    pub prefix: String,
    pub systems: Vec<(String, Option<String>)>,
}

fn systems_of(v: Option<&J>) -> Vec<(String, Option<String>)> {
    let parsed: Option<J> = match v {
        Some(J::String(s)) => serde_json::from_str(s).ok(),
        Some(v) => Some(v.clone()),
        None => None,
    };
    parsed
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|s| {
            Some((
                s["platform"].as_str()?.to_string(),
                s["name"].as_str().map(str::to_string),
            ))
        })
        .collect()
}

pub fn sources(c: &Connection, st: &AppState) -> Vec<SourceInfo> {
    let merged: Vec<J> = meta_value(c, "sources")
        .and_then(|v| serde_json::from_str::<Vec<J>>(&v).ok())
        .unwrap_or_default();
    if merged.is_empty() {
        let systems = systems_of(meta_value(c, "systems").map(J::String).as_ref());
        let label = st
            .case_path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "Case".into());
        return vec![SourceInfo {
            source: String::new(),
            label,
            prefix: String::new(),
            systems,
        }];
    }
    merged
        .iter()
        .filter_map(|s| {
            let name = s["name"].as_str()?.to_string();
            let prefix = s["prefix"].as_str().unwrap_or(&name).to_string();
            Some(SourceInfo {
                source: name.clone(),
                label: name,
                prefix: format!("{prefix}/"),
                systems: systems_of(s.get("systems")),
            })
        })
        .collect()
}

/// Version from a detected system name (`iOS 17.4` → `17.4`, `Android 14 (Pixel)` → `14`).
pub fn version_from_name(name: &str) -> Option<String> {
    name.split_whitespace()
        .find(|w| w.starts_with(|c: char| c.is_ascii_digit()))
        .map(|w| {
            w.trim_end_matches(|c: char| !c.is_ascii_alphanumeric())
                .to_string()
        })
        .filter(|v| check_os_version(v).is_ok())
}

/// Number of non-deleted records per description in a source.
fn counts(c: &Connection, st: &AppState, src: &SourceInfo) -> ApiResult<HashMap<String, i64>> {
    if src.prefix.is_empty()
        && let Some(d) = &st.derived
        && d.stats.iter().all(|s| s.deleted.is_some())
    {
        return Ok(d
            .stats
            .iter()
            // Values from the case file: do not overflow if there is nonsense in it.
            .map(|s| {
                (
                    s.description_id.clone(),
                    s.n.saturating_sub(s.deleted.unwrap_or(0)),
                )
            })
            .filter(|(_, n)| *n > 0)
            .collect());
    }
    let (sql, values) = if src.prefix.is_empty() {
        (
            format!(
                "SELECT a.description_id, count(*) FROM artifacts a WHERE NOT {} GROUP BY 1",
                crate::query::DELETED
            ),
            vec![],
        )
    } else {
        (
            format!(
                "SELECT a.description_id, count(*) FROM {} WHERE NOT {} AND substr(s.path, 1, ?1) = ?2 GROUP BY 1",
                crate::api::FROM,
                crate::query::DELETED
            ),
            vec![
                rusqlite::types::Value::Integer(src.prefix.chars().count() as i64),
                rusqlite::types::Value::Text(src.prefix.clone()),
            ],
        )
    };
    let mut q = c.prepare(&sql)?;
    let rows = q.query_map(params_from_iter(values.iter()), |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
    })?;
    Ok(rows
        .collect::<Result<HashMap<_, _>, _>>()?
        .into_iter()
        .filter(|(_, n)| *n > 0)
        .collect())
}

/// Platform with the most records, if the run did not detect one.
fn guess_platform(st: &AppState, counts: &HashMap<String, i64>) -> Option<String> {
    let mut by: BTreeMap<String, i64> = BTreeMap::new();
    for (id, n) in counts {
        if let Some(p) = st.catalog.get(id).and_then(|d| d.parsed.as_ref()) {
            let e = by.entry(p.platform.as_str().to_string()).or_default();
            *e = e.saturating_add(*n);
        }
    }
    by.into_iter().max_by_key(|(_, n)| *n).map(|(p, _)| p)
}

/// Variant that matched most often for the description in this source (ADR 0011).
fn variant(c: &Connection, desc: &str, src: &SourceInfo) -> Option<String> {
    let sql = if src.prefix.is_empty() {
        "SELECT df.variant FROM description_files df WHERE df.description_id = ?1 AND df.variant IS NOT NULL \
         GROUP BY 1 ORDER BY count(*) DESC, 1 LIMIT 1"
    } else {
        "SELECT df.variant FROM description_files df JOIN source_files s ON s.id = df.source_file_id \
         WHERE df.description_id = ?1 AND df.variant IS NOT NULL AND substr(s.path, 1, length(?2)) = ?2 \
         GROUP BY 1 ORDER BY count(*) DESC, 1 LIMIT 1"
    };
    let r = if src.prefix.is_empty() {
        c.query_row(sql, [desc], |r| r.get::<_, String>(0))
    } else {
        c.query_row(sql, [desc, src.prefix.as_str()], |r| r.get::<_, String>(0))
    };
    r.optional().ok().flatten()
}

// ------------------------------------------------------------------ Stichprobe

/// splitmix64: reproducible from the session's seed.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: i64) -> Rng {
        Rng(seed as u64 ^ 0x9e37_79b9_7f4a_7c15)
    }
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    /// Gleichverteilt in `0..n` (n > 0).
    pub fn below(&mut self, n: u64) -> u64 {
        if n == 0 { 0 } else { self.next_u64() % n }
    }
}

/// Descriptions that can be checked on the device: with data, read, not the file system.
fn checkable(d: &DescEntry, platform: &str) -> bool {
    let Some(p) = d.parsed.as_ref() else {
        return false;
    };
    p.platform.as_str() == platform
        && !d.id.contains("/filesystem/")
        && p.app.package != "filesystem"
        && d.parse_error.is_none()
}

fn app_of(d: &DescEntry) -> (Option<String>, Option<String>) {
    match d.parsed.as_ref() {
        Some(p) => (
            Some(p.app.package.clone()),
            p.app.name.clone().or_else(|| Some(p.app.package.clone())),
        ),
        None => (None, None),
    }
}

/// A description with priority.
#[derive(Debug, Clone)]
struct Candidate {
    id: String,
    count: i64,
    chat: bool,
    communication: bool,
    reviewers: u32,
    pending: u32,
    variant: Option<String>,
}

/// Plans the checks of a session (ADR 0024, "sample and priority"); `contribute`: the source
/// is a supplement from FLOW Identify (ADR 0060).
#[allow(clippy::too_many_arguments)]
pub fn build_plan(
    c: &Connection,
    st: &AppState,
    src: &SourceInfo,
    platform: &str,
    os_version: &str,
    seed: i64,
    coverage: Option<&Coverage>,
    contribute: bool,
) -> ApiResult<Vec<PlannedCheck>> {
    let counts = counts(c, st, src)?;
    let index = coverage.map(Coverage::index).unwrap_or_default();
    let major = os_major(os_version);
    let mut cands: Vec<Candidate> = st
        .catalog
        .descs
        .iter()
        .filter(|d| checkable(d, platform))
        .filter_map(|d| {
            let count = *counts.get(&d.id)?;
            let variant = variant(c, &d.id, src);
            let key = (
                d.sha256.clone(),
                variant.clone(),
                platform.to_string(),
                major.clone(),
            );
            let cov = index.get(&key);
            Some(Candidate {
                id: d.id.clone(),
                count,
                chat: d.chat().is_some(),
                communication: d.category() == "communication" || d.group() == "communication",
                reviewers: cov.map(|e| e.reviewers).unwrap_or(0),
                pending: cov.map(|e| e.pending_reviewers).unwrap_or(0),
                variant,
            })
        })
        .collect();
    cands.sort_by(|a, b| {
        (
            a.reviewers,
            a.pending,
            !a.communication,
            !a.chat,
            -a.count,
            &a.id,
        )
            .cmp(&(
                b.reviewers,
                b.pending,
                !b.communication,
                !b.chat,
                -b.count,
                &b.id,
            ))
    });

    let mut rng = Rng::new(seed);
    let mut plan: Vec<PlannedCheck> = vec![];
    let mut n = 0usize;
    let mut next_id = || {
        n += 1;
        format!("c{n}")
    };

    // Device → viewer: are all chat apps decoded?
    let mut apps: BTreeMap<String, (String, i64)> = BTreeMap::new();
    for d in st.catalog.descs.iter().filter(|d| checkable(d, platform)) {
        let Some(count) = counts.get(&d.id) else {
            continue;
        };
        if d.chat().is_none() && !matches!(d.category(), "messaging" | "social" | "email") {
            continue;
        }
        if let (Some(pkg), Some(name)) = app_of(d) {
            let e = apps.entry(pkg).or_insert((name, 0));
            e.1 = e.1.saturating_add(*count);
        }
    }
    // Supplement source (ADR 0060): only the new descriptions, without completeness of the apps.
    if !contribute {
        plan.push(PlannedCheck {
        id: next_id(),
        check: Check::AppsComplete,
        description_id: None,
        description_version: None,
        description_sha256: None,
        variant: None,
        app: None,
        app_label: None,
        target: None,
        artifact_id: None,
        thread: None,
        hint: json!({
            "apps": apps.iter().map(|(pkg, (name, count))| json!({ "package": pkg, "name": name, "count": count })).collect::<Vec<_>>()
        }),
    });
    }

    let mut used = 0usize;
    // Supplement: no limit on descriptions, at least three records per description.
    let max_desc = if contribute {
        usize::MAX
    } else {
        MAX_DESCRIPTIONS
    };
    let per_record = if contribute { 3 } else { 2 };
    for cand in &cands {
        if used >= max_desc || plan.len() >= MAX_CHECKS {
            break;
        }
        let Some(d) = st.catalog.get(&cand.id) else {
            continue;
        };
        let (app, app_label) = app_of(d);
        let base = PlannedCheck {
            id: String::new(),
            check: Check::Record,
            description_id: Some(d.id.clone()),
            description_version: Some(d.version),
            description_sha256: Some(d.sha256.clone()),
            variant: cand.variant.clone(),
            app,
            app_label,
            target: None,
            artifact_id: None,
            thread: None,
            hint: json!({ "reviewers": cand.reviewers, "pendingReviewers": cand.pending }),
        };
        let checks = if cand.chat {
            chat_checks(c, st, src, d, &base, &mut rng)?
        } else {
            record_checks(c, st, src, d, &base, &mut rng, per_record)?
        };
        if checks.is_empty() || plan.len() + checks.len() > MAX_CHECKS {
            continue;
        }
        for mut ch in checks {
            ch.id = next_id();
            plan.push(ch);
        }
        used += 1;
    }
    Ok(plan)
}

fn source_params(src: &SourceInfo) -> Params {
    let mut p = Params::new();
    // The source filter expects the path prefix (identifier of the exhibit), not the display name:
    // in the case exhibits are often named differently from their identifier.
    if !src.source.is_empty() {
        p.insert(
            "sources".into(),
            src.prefix.trim_end_matches('/').to_string(),
        );
    }
    p
}

fn chat_checks(
    c: &Connection,
    st: &AppState,
    src: &SourceInfo,
    d: &DescEntry,
    base: &PlannedCheck,
    rng: &mut Rng,
) -> ApiResult<Vec<PlannedCheck>> {
    let mut p = source_params(src);
    p.insert("description".into(), d.id.clone());
    p.insert("limit".into(), "500".into());
    p.insert("includeTotal".into(), "false".into());
    let page = threads_page(c, st, &p)?;
    let threads: Vec<&J> = page["rows"]
        .as_array()
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    let n = |t: &J| t["messageCount"].as_i64().unwrap_or(0);
    // Easy to check: at least 3, at most 200 messages; otherwise any with at least 2.
    let mut pool: Vec<&J> = threads
        .iter()
        .copied()
        .filter(|t| (3..=200).contains(&n(t)))
        .collect();
    if pool.is_empty() {
        pool = threads.iter().copied().filter(|t| n(t) >= 2).collect();
    }
    if pool.is_empty() {
        return Ok(vec![]);
    }
    let t = pool[rng.below(pool.len() as u64) as usize];
    let key = t["key"].as_str().unwrap_or_default().to_string();
    let thread = t["thread"].as_str().unwrap_or_default().to_string();
    let total = n(t);
    let target = Some(format!("t:{key}"));
    let mut out = vec![PlannedCheck {
        check: Check::ThreadPresent,
        target: target.clone(),
        thread: Some(key.clone()),
        ..base.clone()
    }];
    out.push(PlannedCheck {
        check: if total <= COUNTABLE {
            Check::ThreadCount
        } else {
            Check::ThreadBounds
        },
        target: target.clone(),
        thread: Some(key.clone()),
        ..base.clone()
    });
    // Two messages, not deleted, different.
    let mut picked: Vec<i64> = vec![];
    for _ in 0..12 {
        if picked.len() >= 2 {
            break;
        }
        let offset = rng.below(total.max(1) as u64);
        let mut mp = Params::new();
        mp.insert("offset".into(), offset.to_string());
        mp.insert("limit".into(), "1".into());
        let page = thread_messages_json(c, st, &d.id, &thread, &mp)?;
        let Some(m) = page["messages"].as_array().and_then(|a| a.first()) else {
            continue;
        };
        let id = m["id"].as_i64().unwrap_or(-1);
        if m["deleted"].as_bool() == Some(true) || picked.contains(&id) {
            continue;
        }
        picked.push(id);
        out.push(PlannedCheck {
            check: Check::Message,
            target: m["recordKey"].as_str().map(|k| format!("r:{k}")),
            artifact_id: Some(id),
            thread: Some(key.clone()),
            // Position in the conversation (newest first) so the viewer shows the surroundings.
            hint: json!({ "offset": offset, "reviewers": cand_hint(base, "reviewers"), "pendingReviewers": cand_hint(base, "pendingReviewers") }),
            ..base.clone()
        });
    }
    out.push(PlannedCheck {
        check: Check::MessageLookup,
        ..base.clone()
    });
    Ok(out)
}

fn cand_hint(base: &PlannedCheck, k: &str) -> J {
    base.hint.get(k).cloned().unwrap_or(J::Null)
}

fn record_checks(
    c: &Connection,
    st: &AppState,
    src: &SourceInfo,
    d: &DescEntry,
    base: &PlannedCheck,
    rng: &mut Rng,
    want: usize,
) -> ApiResult<Vec<PlannedCheck>> {
    // In a case with several exhibits only the IDs of this one: a draw outside them would find no
    // record (after the range) or always the first (before it).
    let (first, last) = crate::query::source_id_ranges(&source_params(src), &st.catalog)
        .and_then(|r| Some((r.iter().map(|x| x.0).min()?, r.iter().map(|x| x.1).max()?)))
        .unwrap_or((i64::MIN, i64::MAX));
    let (lo, hi): (Option<i64>, Option<i64>) = c.query_row(
        "SELECT (SELECT min(id) FROM artifacts WHERE description_id = ?1 AND id BETWEEN ?2 AND ?3), \
         (SELECT max(id) FROM artifacts WHERE description_id = ?1 AND id BETWEEN ?2 AND ?3)",
        rusqlite::params![d.id, first, last],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let (Some(lo), Some(hi)) = (lo, hi) else {
        return Ok(vec![]);
    };
    let sql = format!(
        "SELECT a.id, a.record_key FROM {} WHERE a.description_id = ?1 AND a.id >= ?2 AND NOT {} \
         AND substr(s.path, 1, ?3) = ?4 ORDER BY a.id LIMIT 1",
        crate::api::FROM,
        crate::query::DELETED
    );
    let plen = src.prefix.chars().count() as i64;
    let mut out = vec![];
    let mut seen: Vec<i64> = vec![];
    for _ in 0..(6 * want) {
        if out.len() >= want {
            break;
        }
        // `min(id)`/`max(id)` come from the case file; the span must not overflow.
        let span = hi.saturating_sub(lo).saturating_add(1).max(1);
        let from = lo.saturating_add(rng.below(span as u64) as i64);
        let row: Option<(i64, String)> = c
            .query_row(&sql, rusqlite::params![d.id, from, plen, src.prefix], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        let Some((id, key)) = row else { continue };
        if seen.contains(&id) {
            continue;
        }
        seen.push(id);
        out.push(PlannedCheck {
            check: Check::Record,
            target: Some(format!("r:{key}")),
            artifact_id: Some(id),
            ..base.clone()
        });
    }
    Ok(out)
}

// ------------------------------------------------------------------ JSON

#[derive(Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Summary {
    checks: usize,
    answered: usize,
    ok: usize,
    deviations: usize,
    not_checkable: usize,
    missing_apps: usize,
}

fn summary(s: &Session) -> Summary {
    let mut m = Summary {
        checks: s.plan.len(),
        ..Default::default()
    };
    for r in &s.results {
        if r.check_id.starts_with("missing:") {
            m.missing_apps += 1;
            continue;
        }
        m.answered += 1;
        match r.outcome {
            Outcome::Ok => m.ok += 1,
            Outcome::Deviation => m.deviations += 1,
            Outcome::NotCheckable => m.not_checkable += 1,
        }
    }
    m
}

fn session_json(s: &Session, st: &AppState) -> J {
    let mut v = json!(s);
    v["summary"] = json!(summary(s));
    v["submissionState"] = json!(
        vdir(st)
            .ok()
            .and_then(|d| reviewer::submission_state(&d, &s.uuid))
    );
    v
}

fn overview_json(c: &Connection, n: &Notes, st: &AppState) -> ApiResult<J> {
    let sessions = n.verification_sessions().map_err(case_err)?;
    let srcs = sources(c, st);
    let mut out = vec![];
    for src in &srcs {
        // Last session of this source (open before finished).
        let mine: Vec<&Session> = sessions.iter().filter(|s| s.source == src.source).collect();
        let current = mine
            .iter()
            .rev()
            .find(|s| s.status == Status::Open)
            .or_else(|| mine.last())
            .copied();
        let platform = src.systems.first().map(|(p, _)| p.clone()).or_else(|| {
            counts(c, st, src)
                .ok()
                .and_then(|cs| guess_platform(st, &cs))
        });
        let os_version = src
            .systems
            .iter()
            .find(|(p, _)| Some(p) == platform.as_ref())
            .and_then(|(_, name)| name.as_deref().and_then(version_from_name));
        out.push(json!({
            "source": src.source,
            "label": src.label,
            "platform": platform,
            "osVersion": os_version,
            "status": current.map(|s| match s.status {
                Status::Open => "open",
                Status::Done => "done",
                Status::NotPossible => "not_possible",
            }).unwrap_or("none"),
            "session": current.map(|s| session_json(s, st)),
        }));
    }
    let dir = vdir(st).ok();
    let reviewer = dir
        .as_deref()
        .and_then(|d| reviewer::load_reviewer(d).ok().flatten())
        .map(|r| {
            json!({
                "alias": r.alias,
                "name": r.identity.name,
                "organisation": r.identity.organisation,
                "contact": r.identity.contact,
                "publicKey": r.public_key(),
            })
        });
    let coverage = dir.as_deref().and_then(reviewer::load_coverage);
    let outbox = dir
        .as_deref()
        .map(|d| reviewer::outbox(d).0.len())
        .unwrap_or(0);
    Ok(json!({
        "available": st.notes_state.persistent && st.config_dir.is_some(),
        "reason": if !st.notes_state.persistent {
            Some("Sidecar not persistent (case directory is write-protected)")
        } else if st.config_dir.is_none() {
            Some("No configuration folder")
        } else { None },
        "sources": out,
        "reviewer": reviewer,
        "coverage": coverage.map(|c| json!({ "generatedAt": c.generated_at, "entries": c.entries.len() })),
        "outbox": outbox,
        "server": server_url(),
        "cli": crate::cli_session::cli_path().is_some(),
        "folder": dir.map(|d| d.display().to_string()),
    }))
}

async fn overview(State(st): State<AppRef>) -> ApiResult<Json<J>> {
    let st2 = st.clone();
    crate::api::with_conn(&st, move |c| {
        flown6_case::notes::read_shared(&st2.notes, |g| Ok(Json(overview_json(c, g, &st2)?)))
    })
    .await
}

async fn one(State(st): State<AppRef>, Path(id): Path<i64>) -> ApiResult<Json<J>> {
    notes(&st, false, move |n, s| {
        let sess = n
            .verification_session(id)
            .map_err(case_err)?
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Session not found".into()))?;
        Ok(Json(session_json(&sess, s)))
    })
    .await
}

// ------------------------------------------------------------------ Schreiben

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartReq {
    #[serde(default)]
    source: String,
    platform: String,
    os_version: String,
    timezone: String,
}

async fn start(
    State(st): State<AppRef>,
    Actor(actor): Actor,
    Json(req): Json<StartReq>,
) -> ApiResult<Json<J>> {
    writable(&st)?;
    check_os_version(req.os_version.trim()).map_err(bad)?;
    let st2 = st.clone();
    let seed = random_seed();
    let (src, plan) = crate::api::with_conn(&st, move |c| {
        let src = sources(c, &st2)
            .into_iter()
            .find(|s| s.source == req.source)
            .ok_or_else(|| bad("Unknown source"))?;
        let coverage = vdir(&st2).ok().and_then(|d| reviewer::load_coverage(&d));
        let plan = build_plan(
            c,
            &st2,
            &src,
            &req.platform,
            req.os_version.trim(),
            seed,
            coverage.as_ref(),
            crate::contrib_rounds::is_supplement(&st2, &src),
        )?;
        Ok((src, (plan, req)))
    })
    .await?;
    let (plan, req) = plan;
    notes(&st, true, move |n, s| {
        let sess = n
            .start_verification(&NewSession {
                source: &src.source,
                author: &actor,
                platform: &req.platform,
                os_version: req.os_version.trim(),
                timezone: &req.timezone,
                seed,
                plan: &plan,
            })
            .map_err(case_err)?;
        Ok(Json(session_json(&sess, s)))
    })
    .await
}

#[derive(Deserialize)]
struct NotPossibleReq {
    #[serde(default)]
    source: String,
    reason: String,
}

async fn not_possible(
    State(st): State<AppRef>,
    Actor(actor): Actor,
    Json(req): Json<NotPossibleReq>,
) -> ApiResult<Json<J>> {
    writable(&st)?;
    notes(&st, true, move |n, s| {
        let sess = n
            .verification_not_possible(&req.source, &req.reason, &actor)
            .map_err(case_err)?;
        Ok(Json(session_json(&sess, s)))
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AnswerReq {
    check_id: String,
    /// `null` withdraws the answer.
    outcome: Option<String>,
    #[serde(default)]
    deviation: Option<String>,
    #[serde(default)]
    note: Option<String>,
}

async fn answer(
    State(st): State<AppRef>,
    Actor(actor): Actor,
    Path(id): Path<i64>,
    Json(req): Json<AnswerReq>,
) -> ApiResult<Json<J>> {
    writable(&st)?;
    let outcome = match req.outcome.as_deref() {
        None => None,
        Some(o) => {
            Some(Outcome::parse(o).ok_or_else(|| bad("outcome: ok, deviation, not_checkable"))?)
        }
    };
    let deviation = match req.deviation.as_deref() {
        None | Some("") => None,
        Some(d) => Some(Deviation::parse(d).ok_or_else(|| bad("unknown deviation"))?),
    };
    notes(&st, true, move |n, s| {
        n.answer_verification(
            id,
            &req.check_id,
            outcome.map(|o| (o, deviation, req.note.as_deref())),
            &actor,
        )
        .map_err(case_err)?;
        one_json(n, s, id)
    })
    .await
}

fn one_json(n: &Notes, s: &AppState, id: i64) -> ApiResult<Json<J>> {
    let sess = n
        .verification_session(id)
        .map_err(case_err)?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Session not found".into()))?;
    Ok(Json(session_json(&sess, s)))
}

#[derive(Deserialize)]
struct AppsReq {
    apps: Vec<String>,
}

async fn missing_apps(
    State(st): State<AppRef>,
    Actor(actor): Actor,
    Path(id): Path<i64>,
    Json(req): Json<AppsReq>,
) -> ApiResult<Json<J>> {
    writable(&st)?;
    notes(&st, true, move |n, s| {
        n.set_missing_apps(id, &req.apps, &actor)
            .map_err(case_err)?;
        one_json(n, s, id)
    })
    .await
}

#[derive(Deserialize)]
struct AppVersionReq {
    app: String,
    version: String,
}

async fn app_version(
    State(st): State<AppRef>,
    Path(id): Path<i64>,
    Json(req): Json<AppVersionReq>,
) -> ApiResult<Json<J>> {
    writable(&st)?;
    notes(&st, true, move |n, s| {
        n.set_app_version(id, &req.app, &req.version)
            .map_err(case_err)?;
        one_json(n, s, id)
    })
    .await
}

async fn discard(State(st): State<AppRef>, Path(id): Path<i64>) -> ApiResult<Json<J>> {
    writable(&st)?;
    notes(&st, true, move |n, _| {
        n.discard_verification(id).map_err(case_err)?;
        Ok(Json(json!({ "ok": true })))
    })
    .await
}

async fn reopen(State(st): State<AppRef>, Path(id): Path<i64>) -> ApiResult<Json<J>> {
    writable(&st)?;
    notes(&st, true, move |n, _| {
        n.reopen_verification(id).map_err(case_err)?;
        Ok(Json(json!({ "ok": true })))
    })
    .await
}

fn tool(c: &Connection) -> Tool {
    Tool {
        version: meta_value(c, "engine_version").unwrap_or_else(|| "unknown".into()),
        catalog_commit: meta_value(c, "catalog_commit").unwrap_or_default(),
        catalog_content_hash: meta_value(c, "catalog_content_hash").unwrap_or_default(),
    }
}

async fn finish(
    State(st): State<AppRef>,
    Actor(actor): Actor,
    Path(id): Path<i64>,
) -> ApiResult<Json<J>> {
    writable(&st)?;
    let tool = crate::api::with_conn(&st, |c| Ok(tool(c))).await?;
    notes(&st, true, move |n, s| {
        let dir = vdir(s)?;
        let rk = reviewer::load_reviewer(&dir)
            .map_err(bad)?
            .ok_or_else(|| bad("Reviewer missing: enter alias and name"))?;
        let (sess, sub) = n
            .finish_verification(id, tool, &rk, &actor)
            .map_err(case_err)?;
        let path = reviewer::put_outbox(&dir, &sub).map_err(bad)?;
        n.log(
            &actor,
            "verification.export",
            None,
            Some(&format!("Outbox {}", path.display())),
        )
        .map_err(case_err)?;
        let mut v = session_json(&sess, s);
        v["outboxPath"] = json!(path.display().to_string());
        Ok(Json(v))
    })
    .await
}

/// The submission as it would be created on completion (signed, but stored nowhere): before
/// saving, the reviewer sees exactly the file that goes out.
async fn preview(State(st): State<AppRef>, Path(id): Path<i64>) -> ApiResult<Json<J>> {
    let tool = crate::api::with_conn(&st, |c| Ok(tool(c))).await?;
    notes(&st, false, move |n, s| {
        let rk = reviewer::load_reviewer(&vdir(s)?)
            .map_err(bad)?
            .ok_or_else(|| bad("Reviewer missing: enter alias and name"))?;
        let sess = n
            .verification_session(id)
            .map_err(case_err)?
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Session not found".into()))?;
        let sub = flown6_case::verification::store::build_submission(&sess, tool, &rk)
            .map_err(case_err)?;
        Ok(Json(json!({ "submission": sub.to_pretty() })))
    })
    .await
}

async fn submission_file(
    State(st): State<AppRef>,
    Actor(actor): Actor,
    Path(id): Path<i64>,
) -> ApiResult<Response> {
    notes(&st, false, move |n, _| {
        let sess = n
            .verification_session(id)
            .map_err(case_err)?
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Session not found".into()))?;
        let body = sess
            .submission
            .ok_or_else(|| bad("The session is not finished"))?;
        n.log(
            &actor,
            "verification.export",
            None,
            Some(&format!("Download {}", sess.uuid)),
        )
        .map_err(case_err)?;
        Ok((
            [
                (header::CONTENT_TYPE, "application/json".to_string()),
                (
                    header::CONTENT_DISPOSITION,
                    format!(
                        "attachment; filename=\"flown6-verification-{}.json\"",
                        sess.uuid
                    ),
                ),
            ],
            body,
        )
            .into_response())
    })
    .await
}

#[derive(Deserialize)]
struct ReviewerReq {
    alias: String,
    name: String,
    #[serde(default)]
    organisation: String,
    #[serde(default)]
    contact: String,
}

async fn set_reviewer(
    State(st): State<AppRef>,
    Json(req): Json<ReviewerReq>,
) -> ApiResult<Json<J>> {
    let dir = vdir(&st)?;
    let r = tokio::task::spawn_blocking(move || {
        reviewer::save_reviewer(
            &dir,
            req.alias.trim(),
            &Identity {
                name: req.name,
                organisation: req.organisation,
                contact: req.contact,
            },
        )
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(bad)?;
    Ok(Json(json!({
        "alias": r.alias,
        "name": r.identity.name,
        "organisation": r.identity.organisation,
        "contact": r.identity.contact,
        "publicKey": r.public_key(),
    })))
}

async fn import_coverage(State(st): State<AppRef>, body: Bytes) -> ApiResult<Json<J>> {
    let dir = vdir(&st)?;
    if body.len() > MAX_COVERAGE_BYTES {
        return Err(bad("Snapshot too large"));
    }
    let c = tokio::task::spawn_blocking(move || reviewer::save_coverage(&dir, &body))
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(bad)?;
    Ok(Json(
        json!({ "generatedAt": c.generated_at, "entries": c.entries.len() }),
    ))
}

// ------------------------------------------------------------------ Matching via the CLI

/// Address of the central DB (`FLOWN6_VERIFICATION_SERVER`); without it there is only the offline way.
pub fn server_url() -> Option<String> {
    std::env::var("FLOWN6_VERIFICATION_SERVER")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

async fn sync(State(st): State<AppRef>) -> ApiResult<Json<J>> {
    let server = server_url().ok_or_else(|| {
        bad("No central DB configured (FLOWN6_VERIFICATION_SERVER). Save the submission as a file and import it through the website.")
    })?;
    let cli =
        crate::cli_session::cli_path().ok_or_else(|| bad("CLI `flowN6` not found (FLOWN6_CLI)"))?;
    let config = st
        .config_dir
        .clone()
        .ok_or_else(|| bad("No configuration folder"))?;
    let out = tokio::task::spawn_blocking(move || {
        let mut cmd = std::process::Command::new(cli);
        cmd.args([
            "verification",
            "sync",
            "--json",
            "--server",
            &server,
            "--config-dir",
        ])
        .arg(crate::launcher::arg_path(&config))
        .stdin(std::process::Stdio::null());
        crate::launcher::no_console_window(&mut cmd);
        cmd.output()
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("CLI: {e}")))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let parsed = stdout.lines().rev().find_map(|l| {
        serde_json::from_str::<J>(l.trim())
            .ok()
            .filter(J::is_object)
    });
    st.bump();
    match parsed {
        Some(v) if out.status.success() => Ok(Json(v)),
        _ => {
            let err = String::from_utf8_lossy(&out.stderr);
            let msg = err
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("Matching failed");
            Err(ApiError(StatusCode::BAD_GATEWAY, msg.to_string()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_from_detected_names() {
        assert_eq!(version_from_name("iOS 17.4").as_deref(), Some("17.4"));
        assert_eq!(
            version_from_name("Android 14 (Google Pixel 7)").as_deref(),
            Some("14")
        );
        assert_eq!(
            version_from_name("Ubuntu 24.04.1 LTS").as_deref(),
            Some("24.04.1")
        );
        assert_eq!(version_from_name("Windows"), None);
    }

    /// The records to check are drawn from the exhibit's own IDs: over all exhibits, half of the
    /// draws for the second one fell before it and always gave its first record.
    #[test]
    fn records_are_drawn_within_the_exhibit() {
        const YAML: &str = r#"
schema: 1
id: windows/com.example.log/lines
version: 1
app: { package: com.example.log, versions: [] }
platform: windows
category: notes
source: { kind: text, path_glob: "log.txt", pattern: "(?P<a>.*)" }
fields:
  id: { from: a, type: string, key: true }
fixtures: [fixtures/x/log.txt]
ground_truth: [truth/x/t.jsonl]
"#;
        let dir = tempfile::tempdir().expect("tmp");
        let desc = flown6_catalog::parse_yaml(YAML).expect("yaml");
        let mut fall =
            flown6_case::fall::Fall::create(&dir.path().join("fall"), "F", None).expect("fall");
        for name in ["A1", "A2"] {
            let sub = dir.path().join(name);
            std::fs::create_dir(&sub).expect("dir");
            let case = sub.join("case.db");
            let w = flown6_case::CaseWriter::create(&case).expect("case");
            w.set_meta("created_at", "2026-11-27T00:00:00Z")
                .expect("meta");
            w.add_description(&desc.id, 1, "abc", YAML).expect("desc");
            let sf = w
                .add_source_file(&flown6_case::SourceFileRow {
                    path: "log.txt".into(),
                    size: 1,
                    sha256: "a".repeat(64),
                    md5: "b".repeat(32),
                    ..Default::default()
                })
                .expect("file");
            for i in 0..40 {
                w.add_artifact(&flown6_case::ArtifactRow {
                    description_id: desc.id.clone(),
                    source_file_id: sf,
                    source_ref: format!("0:{i}"),
                    data: format!("{{\"id\":\"{name}-{i}\"}}"),
                    ..Default::default()
                })
                .expect("record");
            }
            w.finish(&[&desc]).expect("finish");
            fall.add_exhibit(name, name, &case, None, "t").expect("add");
        }
        let st = crate::prepare(&crate::ViewOptions::new(fall.dir.clone())).expect("open");
        let c = st.pool.connect().expect("conn");
        let d = st.catalog.get(&desc.id).expect("desc");
        for src in sources(&c, &st) {
            let first: i64 = c
                .query_row(
                    "SELECT min(a.id) FROM artifacts a JOIN source_files s ON s.id = a.source_file_id \
                     WHERE s.path LIKE ?1 || '%'",
                    [&src.prefix],
                    |r| r.get(0),
                )
                .expect("first");
            let base = PlannedCheck {
                id: String::new(),
                check: Check::Record,
                description_id: None,
                description_version: None,
                description_sha256: None,
                variant: None,
                app: None,
                app_label: None,
                target: None,
                artifact_id: None,
                thread: None,
                hint: J::Null,
            };
            let mut hits = 0;
            for seed in 0..40 {
                let mut rng = Rng::new(seed);
                let v = record_checks(&c, &st, &src, d, &base, &mut rng, 5).expect("checks");
                assert_eq!(v.len(), 5, "{}", src.source);
                for x in &v {
                    let id = x.artifact_id.expect("id");
                    assert!((first..first + 40).contains(&id), "{}", src.source);
                    hits += usize::from(id == first);
                }
            }
            // 5 of 40 records: about every eighth session.
            assert!(hits < 20, "{}: first record in {hits} of 40", src.source);
        }
    }

    #[test]
    fn rng_is_reproducible() {
        let mut a = Rng::new(7);
        let mut b = Rng::new(7);
        let xs: Vec<u64> = (0..5).map(|_| a.below(100)).collect();
        let ys: Vec<u64> = (0..5).map(|_| b.below(100)).collect();
        assert_eq!(xs, ys);
        assert!(xs.iter().all(|x| *x < 100));
    }
}
