//! `flowN6 verify <description.yaml> --against <verification-dir>`: run a description file against
//! someone else's verification package and compare with its `truth.jsonl`.

use crate::{ContribError, Result};
use flown6_catalog::{Issue, Verification};
use flown6_engine::validate::{check_truth, run_single};
use serde::Serialize;
use std::path::Path;

#[derive(Debug, Clone, Serialize)]
pub struct VerifyReport {
    pub id: String,
    pub description: String,
    pub package_dir: String,
    pub passed: bool,
    pub rows: u64,
    pub conversion_errors: u64,
    pub truth_entries: usize,
    pub truth_matched: usize,
    pub issues: Vec<Issue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manifest: Option<serde_json::Value>,
    /// Non-deterministic data (date) lives only here.
    pub meta: VerifyMeta,
}

#[derive(Debug, Clone, Serialize)]
pub struct VerifyMeta {
    /// Entry for `verified_by` in the description file (only on success; not added automatically).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified_by: Option<Verification>,
}

/// Package label relative to the catalog (`verification/<package>/<version>`), else the path.
fn package_label(dir: &Path) -> String {
    let canon = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let parts: Vec<String> = canon
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    match parts.iter().rposition(|p| p == "verification") {
        Some(i) => parts[i..].join("/"),
        None => dir.display().to_string(),
    }
}

pub fn verify(description: &Path, against: &Path, by: Option<&str>) -> Result<VerifyReport> {
    let loaded = flown6_catalog::load_file(description)
        .map_err(|e| ContribError::Input(format!("{}: {e}", description.display())))?;
    if !against.is_dir() {
        return Err(ContribError::Input(format!(
            "Verification package not found: {}",
            against.display()
        )));
    }
    let truth_path = against.join("truth.jsonl");
    let entries = flown6_catalog::truth::load_truth(&truth_path)
        .map_err(|e| ContribError::Input(format!("truth.jsonl of the package: {e}")))?;
    let manifest: Option<serde_json::Value> =
        std::fs::read_to_string(against.join("manifest.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok());
    let root = flown6_catalog::find_catalog_root(description).unwrap_or_else(|| {
        description
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default()
    });
    let tmp = tempfile::tempdir()?;
    let (report, artifacts) = run_single(&loaded, &root, against, &tmp.path().join("verify.db"))
        .map_err(ContribError::Input)?;
    let d = &loaded.desc;
    let mine: Vec<_> = artifacts
        .iter()
        .filter(|a| a.description_id == d.id)
        .collect();
    let entries: Vec<_> = entries.into_iter().filter(|e| e.artifact == d.id).collect();
    let mut issues = Vec::new();
    let rows: u64 = report.results.iter().map(|r| r.rows).sum();
    let errors: u64 = report.results.iter().map(|r| r.errors).sum();
    for r in &report.results {
        for f in &r.files {
            if let Some(e) = &f.error {
                issues.push(Issue::new(
                    "verify",
                    &f.path,
                    format!("File not processable: {e}"),
                ));
            }
            if let Some(u) = &f.uncovered {
                issues.push(Issue::new(
                    "verify",
                    &f.path,
                    format!("Structure not covered: {}", u.reason),
                ));
            }
        }
    }
    if rows == 0 {
        issues.push(Issue::new(
            "verify",
            "",
            "zero rows in the verification package",
        ));
    }
    if entries.is_empty() {
        issues.push(Issue::new(
            "verify",
            "truth.jsonl",
            format!("no ground-truth row for `{}`", d.id),
        ));
    }
    let (matched, gt) = check_truth(d, &entries, &mine);
    issues.extend(gt);
    let passed = issues.is_empty();
    let app_version = manifest
        .as_ref()
        .and_then(|m| m.get("app_version"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let verified_by = passed.then(|| Verification {
        by: by.unwrap_or("<github-user>").to_string(),
        package: package_label(against),
        date: crate::today(),
        app_version,
    });
    Ok(VerifyReport {
        id: d.id.clone(),
        description: description.display().to_string(),
        package_dir: against.display().to_string(),
        passed,
        rows,
        conversion_errors: errors,
        truth_entries: entries.len(),
        truth_matched: matched,
        issues,
        manifest,
        meta: VerifyMeta { verified_by },
    })
}
