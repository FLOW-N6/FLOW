//! Findings: knowledge that is not yet a description file
//! (`catalog/findings/<platform>/<package>/<app-version>.jsonl`).
//!
//! Findings are data, never instructions: they are handed to the agent as JSON and
//! pass through the PII gate like fixtures.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    pub kind: FindingKind,
    pub path: String,
    pub detail: String,
    pub evidence: Evidence,
    pub by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated_by: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FindingKind {
    SchemaChange,
    ColumnType,
    Caveat,
    Unparsed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub fixture_sha256: String,
    pub app_version: String,
}

/// A finding with its source file.
#[derive(Debug, Clone, Serialize)]
pub struct LocatedFinding {
    pub platform: String,
    pub package: String,
    pub app_version: String,
    pub file: String,
    pub line: usize,
    #[serde(flatten)]
    pub finding: Finding,
}

#[derive(Debug, thiserror::Error)]
pub enum FindingsError {
    #[error("{0}: {1}")]
    Io(PathBuf, std::io::Error),
    #[error("{0}:{1}: {2}")]
    Parse(PathBuf, usize, String),
}

/// All findings of all packages (PII gate in CI), sorted by platform, package, version.
pub fn load_all(catalog_root: &Path) -> Result<Vec<LocatedFinding>, FindingsError> {
    let mut packages: Vec<String> = Vec::new();
    if let Ok(platforms) = std::fs::read_dir(catalog_root.join("findings")) {
        for p in platforms.filter_map(|e| e.ok()) {
            if let Ok(pkgs) = std::fs::read_dir(p.path()) {
                packages.extend(
                    pkgs.filter_map(|e| e.ok())
                        .filter(|e| e.path().is_dir())
                        .map(|e| e.file_name().to_string_lossy().into_owned()),
                );
            }
        }
    }
    packages.sort();
    packages.dedup();
    let mut out = Vec::new();
    for pkg in packages {
        out.extend(load_for_package(catalog_root, &pkg)?);
    }
    out.sort_by(|a, b| {
        (&a.platform, &a.package, &a.file, a.line).cmp(&(&b.platform, &b.package, &b.file, b.line))
    });
    Ok(out)
}

/// All findings for a package, across all platforms and app versions, sorted.
pub fn load_for_package(
    catalog_root: &Path,
    package: &str,
) -> Result<Vec<LocatedFinding>, FindingsError> {
    let base = catalog_root.join("findings");
    let mut out = Vec::new();
    let Ok(platforms) = std::fs::read_dir(&base) else {
        return Ok(out);
    };
    let mut platforms: Vec<PathBuf> = platforms
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    platforms.sort();
    for p in platforms {
        let dir = p.join(package);
        let Ok(files) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut files: Vec<PathBuf> = files
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|f| f.extension().is_some_and(|x| x == "jsonl"))
            .collect();
        files.sort();
        for f in files {
            let text = std::fs::read_to_string(&f).map_err(|e| FindingsError::Io(f.clone(), e))?;
            for (i, line) in text.lines().enumerate() {
                if line.trim().is_empty() {
                    continue;
                }
                let finding: Finding = serde_json::from_str(line)
                    .map_err(|e| FindingsError::Parse(f.clone(), i + 1, e.to_string()))?;
                out.push(LocatedFinding {
                    platform: p
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    package: package.to_string(),
                    app_version: f
                        .file_stem()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    file: f
                        .strip_prefix(catalog_root)
                        .unwrap_or(&f)
                        .display()
                        .to_string(),
                    line: i + 1,
                    finding,
                });
            }
        }
    }
    Ok(out)
}
