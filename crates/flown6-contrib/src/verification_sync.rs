//! Sync of device verification with the central DB (ADR 0024): upload the outbox,
//! fetch the coverage snapshot. `flowN6 verification sync|push|pull`.
//!
//! Second and last place with network access besides [`crate::model`]. FLOW Explore starts the CLI
//! for it as a child process, only on a button press; `run`, `view` and `export` never reach this
//! code (rule 2).
//!
//! Only the signed submissions of the outbox are sent, exactly as they are on disk, plus
//! a `User-Agent` with the FLOW version. No other identifiers.

use crate::{ContribError, Result};
use flown6_case::verification::reviewer;
use serde::Serialize;
use std::path::Path;
use std::time::Duration;

/// Environment variable with the address of the central DB.
pub const SERVER_ENV: &str = "FLOWN6_VERIFICATION_SERVER";
const TIMEOUT: Duration = Duration::from_secs(30);
/// Upper limit for a snapshot when reading the response.
const MAX_COVERAGE_BYTES: u64 = 64 * 1024 * 1024;

/// Result of the sync (fields in camelCase, as FLOW Explore reads it).
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SyncReport {
    /// Uploaded (or already present on the server) and moved to `sent/`.
    pub uploaded: usize,
    /// Rejected by the server; they stay in the outbox.
    pub rejected: Vec<Rejected>,
    /// Unreadable or invalid files in the outbox (not sent).
    pub outbox_errors: Vec<String>,
    /// Fetched snapshot; `null` if not fetched or failed.
    pub coverage: Option<CoverageInfo>,
    pub coverage_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Rejected {
    pub file: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CoverageInfo {
    pub entries: usize,
    pub generated_at: String,
}

/// What gets synced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Upload the outbox and fetch the snapshot.
    Sync,
    /// Only upload the outbox.
    Push,
    /// Only fetch the snapshot.
    Pull,
}

/// Address from `--server`, else from [`SERVER_ENV`]; checked and without trailing `/`.
pub fn server_url(flag: Option<&str>) -> Result<String> {
    let raw = flag
        .map(str::to_string)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var(SERVER_ENV)
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .ok_or_else(|| {
            ContribError::Input(format!(
                "No address of the central DB: pass --server or set {SERVER_ENV}. \
                 Without an address only the offline path remains (import the file via the website)."
            ))
        })?;
    check_url(raw.trim())
}

/// Only `https://`; `http://` only for 127.0.0.1, localhost and [::1] (tests, local operation).
pub fn check_url(url: &str) -> Result<String> {
    let bad = |why: &str| ContribError::Input(format!("Address of the central DB `{url}`: {why}"));
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(bad("contains whitespace"));
    }
    let (https, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(bad("only https:// allowed"));
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return Err(bad("host missing"));
    }
    if authority.contains('@') {
        return Err(bad("no credentials in the address"));
    }
    if rest.contains(['?', '#']) {
        return Err(bad("specify without query and fragment"));
    }
    if !https && !is_loopback(authority) {
        return Err(bad(
            "http:// only for 127.0.0.1 or localhost, otherwise use https://",
        ));
    }
    Ok(url.trim_end_matches('/').to_string())
}

fn host_of(authority: &str) -> &str {
    if let Some(r) = authority.strip_prefix('[') {
        return r.split(']').next().unwrap_or("");
    }
    authority.split(':').next().unwrap_or("")
}

fn is_loopback(authority: &str) -> bool {
    matches!(
        host_of(authority).to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "::1"
    )
}

fn agent(server: &str) -> ureq::Agent {
    let authority = server
        .split_once("://")
        .map(|(_, r)| r.split('/').next().unwrap_or(""))
        .unwrap_or("");
    let mut b = ureq::Agent::config_builder()
        .timeout_global(Some(TIMEOUT))
        .http_status_as_error(false)
        .max_redirects(0)
        .user_agent(format!("flown6/{}", env!("CARGO_PKG_VERSION")));
    if is_loopback(authority) {
        // Local server: never through a proxy from the environment.
        b = b.proxy(None);
    }
    b.build().into()
}

fn not_reachable(server: &str, e: ureq::Error) -> ContribError {
    ContribError::Internal(format!("Central DB not reachable ({server}): {e}"))
}

/// `error` (and `code`) from a JSON error response of the server, else the start of the text.
fn server_error(status: u16, body: &[u8]) -> String {
    let v: Option<serde_json::Value> = serde_json::from_slice(body).ok();
    let code = v
        .as_ref()
        .and_then(|v| v.get("code"))
        .and_then(|c| c.as_str())
        .map(str::to_string);
    let msg = v
        .as_ref()
        .and_then(|v| v.get("error"))
        .and_then(|c| c.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| String::from_utf8_lossy(body).chars().take(200).collect());
    match code {
        Some(c) => format!("HTTP {status} ({c}): {msg}"),
        None => format!("HTTP {status}: {msg}"),
    }
}

/// Syncs. `verification_dir` is `<config>/verification` ([`reviewer::dir`]).
///
/// Partial errors (rejected submissions, invalid snapshot) are in the report. If the
/// server is not reachable, the sync ends with [`ContribError::Internal`]; submissions
/// uploaded until then are already in `sent/`.
pub fn sync(server: &str, verification_dir: &Path, mode: Mode) -> Result<SyncReport> {
    let server = check_url(server)?;
    let agent = agent(&server);
    let mut rep = SyncReport::default();
    if mode != Mode::Pull {
        push(&agent, &server, verification_dir, &mut rep)?;
    }
    if mode != Mode::Push {
        pull(&agent, &server, verification_dir, &mut rep)?;
    }
    Ok(rep)
}

fn push(agent: &ureq::Agent, server: &str, dir: &Path, rep: &mut SyncReport) -> Result<()> {
    let (files, errors) = reviewer::outbox(dir);
    rep.outbox_errors = errors;
    let url = format!("{server}/api/v1/submissions");
    for (path, sub) in files {
        let file = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| path.display().to_string());
        // Exactly the file FLOW Explore showed, not re-serialized.
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => {
                rep.outbox_errors.push(format!("{}: {e}", path.display()));
                continue;
            }
        };
        let mut resp = agent
            .post(&url)
            .header("content-type", "application/json")
            .send(&bytes[..])
            .map_err(|e| not_reachable(server, e))?;
        let status = resp.status().as_u16();
        let body = resp
            .body_mut()
            .with_config()
            .limit(64 * 1024)
            .read_to_vec()
            .unwrap_or_default();
        // Only 200/201 counts as stored (200 also: already present or older version replaced).
        // Everything else, including 409 `id_conflict`, stays in the outbox and is listed under `rejected`.
        if matches!(status, 200 | 201) {
            match reviewer::mark_sent(dir, &path) {
                Ok(_) => rep.uploaded += 1,
                Err(e) => rep.rejected.push(Rejected {
                    file,
                    error: format!("uploaded ({}), but not moved to sent/: {e}", sub.id),
                }),
            }
        } else {
            rep.rejected.push(Rejected {
                file,
                error: server_error(status, &body),
            });
        }
    }
    Ok(())
}

fn pull(agent: &ureq::Agent, server: &str, dir: &Path, rep: &mut SyncReport) -> Result<()> {
    let mut resp = agent
        .get(format!("{server}/api/v1/coverage"))
        .header("accept", "application/json")
        .call()
        .map_err(|e| not_reachable(server, e))?;
    let status = resp.status().as_u16();
    let body = match resp
        .body_mut()
        .with_config()
        .limit(MAX_COVERAGE_BYTES)
        .read_to_vec()
    {
        Ok(b) => b,
        Err(e) => {
            rep.coverage_error = Some(format!("Snapshot not readable: {e}"));
            return Ok(());
        }
    };
    if status != 200 {
        rep.coverage_error = Some(server_error(status, &body));
        return Ok(());
    }
    match reviewer::save_coverage(dir, &body) {
        Ok(c) => {
            rep.coverage = Some(CoverageInfo {
                entries: c.entries.len(),
                generated_at: c.generated_at,
            })
        }
        Err(e) => rep.coverage_error = Some(format!("Snapshot invalid: {e}")),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(
            check_url("https://hub.example.org/").expect("ok"),
            "https://hub.example.org"
        );
        assert!(check_url("http://127.0.0.1:8080").is_ok());
        assert!(check_url("http://localhost:1/x").is_ok());
        assert!(check_url("http://[::1]:9").is_ok());
        assert!(check_url("http://hub.example.org").is_err());
        assert!(check_url("http://127.0.0.1.evil.org").is_err());
        assert!(check_url("ftp://x").is_err());
        assert!(check_url("https://user:pw@hub.example.org").is_err());
        assert!(check_url("https://").is_err());
        assert!(check_url("https://a b").is_err());
    }

    #[test]
    fn report_shape() {
        let v = serde_json::to_value(SyncReport::default()).expect("json");
        let keys: Vec<&String> = v.as_object().expect("obj").keys().collect();
        assert_eq!(
            keys,
            [
                "uploaded",
                "rejected",
                "outboxErrors",
                "coverage",
                "coverageError"
            ]
        );
    }
}
